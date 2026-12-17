import { animateHeight } from '@imp/motion';
import { renderRichPostBody as defaultRenderRichPostBody } from './channel_markdown';
import { channelsHost } from './types';

function I() {
  return channelsHost();
}
const CSS_ID = 'imp-slack-live-css';

export function ensureSlackLiveStyles(): void {
  if (typeof document === 'undefined' || !document.head) return;
  if (document.getElementById(CSS_ID)) return;
  const css = document.createElement('style');
  css.id = CSS_ID;
  css.textContent = `
      @keyframes w-slack-live-pulse {
        0%, 100% { opacity: 1; transform: scale(1); }
        50% { opacity: 0.45; transform: scale(0.84); }
      }
      @keyframes w-slack-caret-blink {
        0%, 49% { opacity: 1; }
        50%, 100% { opacity: 0.15; }
      }
      .w-slack-live-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--accent); display: inline-block; flex-shrink: 0; animation: w-slack-live-pulse 1.3s ease-in-out infinite; }
      .w-slack-live-caret { display: inline-block; margin-left: 2px; color: var(--accent); animation: w-slack-caret-blink 1s step-end infinite; }

      .w-slack-live-strip { position: relative; display: inline-flex; align-items: center; gap: 5px; padding: 2px 6px; margin-top: 2px; border-radius: 999px; border: 0; background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 10%, transparent)); font-size: var(--imp-fs-xs); line-height: 1.25; min-height: 20px; min-width: 0; max-width: 100%; }
      .imp-feed-hdr .w-slack-live-strip { margin-top: 0; padding: 1px 7px; min-height: 19px; gap: 4px; flex: 0 1 auto; max-width: 190px; overflow: hidden; }
      .imp-feed-hdr .w-slack-live-agent { max-width: 96px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .imp-feed-hdr .w-slack-live-phase { max-width: 80px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .w-slack-live-strip.is-clickable { width: auto; font: inherit; font-size: var(--imp-fs-xs); text-align: left; color: inherit; cursor: pointer; }
      .w-slack-live-strip.is-clickable:active:not(:disabled) { transform: none; background-color: var(--imp-state-press); }
      @media (max-width: 768px) {
        .imp-feed-hdr .w-slack-live-strip { padding: 1px 6px; max-width: 136px; }
        .imp-feed-hdr .w-slack-live-agent { max-width: 72px; }
        .imp-feed-hdr .w-slack-live-time,
        .imp-feed-hdr .w-slack-live-go { display: none; }
      }
      .w-slack-live-strip.is-clickable:focus-visible,
      .w-slack-live-toggle:focus-visible,
      .w-slack-settled-toggle:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
      .w-slack-live-banner { display: flex; flex-direction: row; flex-wrap: wrap; align-items: center; gap: 4px; padding: 2px 6px; flex-shrink: 0; }
      .w-slack-live-banner[data-channel-thread-live] { flex-direction: column; align-items: stretch; padding: 3px 8px; }
      @media (max-width: 768px) {
        .w-slack-live-banner[data-channel-thread-live] { padding: 2px 6px; }
      }
      .w-slack-live-agent { font-weight: 700; font-family: ui-monospace, monospace; font-size: var(--imp-fs-xs); color: var(--accent); flex-shrink: 0; }
      .w-slack-live-phase { font-size: 10px; font-weight: 600; padding: 0 5px; border-radius: 999px; border: 0; background: var(--imp-surface-high, var(--soft)); color: var(--fg); flex-shrink: 0; text-transform: lowercase; line-height: 15px; }
      .w-slack-live-time { font-size: 10px; font-family: ui-monospace, monospace; font-variant-numeric: tabular-nums; color: var(--muted); flex-shrink: 0; }
      .w-slack-live-go { font-size: 11px; color: var(--muted); flex-shrink: 0; }

      .w-slack-live-card { display: flex; flex-direction: column; gap: 2px; padding: 4px 7px; border-radius: 6px; border: 1px solid var(--imp-ring-active, color-mix(in oklch, var(--accent) 34%, var(--bd))); background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 6%, var(--soft))); min-width: 0; width: 100%; box-sizing: border-box; }
      .w-slack-settled-activity { display: flex; flex-direction: column; gap: 4px; padding: 2px 8px; border-bottom: 1px solid color-mix(in oklab, var(--imp-hairline, var(--bd)) 55%, transparent); min-width: 0; }
      .w-slack-settled-toggle { position: relative; display: inline-flex; align-items: center; gap: 5px; padding: 2px 0; border: 0; background: transparent; color: var(--muted); font: inherit; font-size: var(--imp-fs-xs); line-height: 1.25; cursor: pointer; text-align: left; min-height: 20px; width: 100%; }
      .w-slack-settled-toggle:hover { color: var(--fg); }
      .w-slack-settled-toggle:active:not(:disabled) { transform: none; color: var(--fg); }
      .w-slack-settled-check { color: var(--ok, var(--accent)); font-weight: 700; flex-shrink: 0; }
      .w-slack-settled-meta { color: var(--muted); font-family: ui-monospace, monospace; font-size: 10px; font-variant-numeric: tabular-nums; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .w-slack-settled-action { margin-left: auto; display: inline-flex; align-items: center; gap: 3px; font-size: 10px; color: var(--muted); flex-shrink: 0; }
      .w-slack-settled-toggle[aria-expanded="false"] .w-slack-live-chev { transform: rotate(-90deg); }
      .w-slack-live-hdr { display: flex; align-items: center; gap: 4px; flex-wrap: wrap; min-width: 0; line-height: 1.25; }
      .w-slack-live-steps { font-size: var(--imp-fs-xs); color: var(--muted); font-family: ui-monospace, monospace; font-variant-numeric: tabular-nums; }
      .w-slack-live-toggle { position: relative; margin-left: auto; display: inline-flex; align-items: center; justify-content: center; gap: 3px; font-family: inherit; font-size: var(--imp-fs-xs); line-height: 1.25; padding: 1px 6px; min-height: 0; border-radius: 4px; border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-base, var(--surface)); color: var(--muted); cursor: pointer; }
      .w-slack-live-chev { transition: transform 160ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)); flex-shrink: 0; }
      .w-slack-live-toggle[aria-expanded="false"] .w-slack-live-chev { transform: rotate(-90deg); }
      .w-slack-live-body { display: flex; flex-direction: column; gap: 3px; min-width: 0; padding-bottom: 0; }
      .w-slack-live-body.hidden { display: none; }
      .w-slack-live-thought { padding: 4px 6px; border-radius: 5px; border-left: 2px solid var(--accent); background: var(--imp-surface-base, var(--surface)); font-size: var(--imp-fs-xs); line-height: 1.35; color: var(--muted); max-height: 120px; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; }
      .w-slack-live-label { font-size: 10px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); margin-bottom: 1px; }
      .w-slack-live-tools { display: flex; flex-wrap: wrap; gap: 3px; }
      .w-slack-live-tool { display: inline-flex; align-items: center; gap: 4px; padding: 1px 6px; border-radius: 999px; border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-base, var(--surface)); font-family: ui-monospace, monospace; font-size: 11px; color: var(--fg); max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
      .w-slack-live-tool.running { border-color: var(--accent); color: var(--accent); }
      .w-slack-live-tool.err { border-color: var(--bad); color: var(--bad); }
      .w-slack-live-stream { padding: 4px 6px; border-radius: 5px; border: 1px solid var(--imp-hairline, var(--bd)); background: var(--imp-surface-base, var(--surface)); font-size: 12.5px; line-height: 1.38; color: var(--fg); max-height: 200px; overflow: auto; overflow-wrap: anywhere; }
      .w-slack-live-status { font-size: var(--imp-fs-xs); line-height: 1.3; color: var(--muted); font-style: italic; }
      @media (pointer: coarse) {
        .w-slack-live-strip.is-clickable::after,
        .w-slack-settled-toggle::after { content: ''; position: absolute; inset: -10px -4px; }
        .w-slack-live-toggle::after { content: ''; position: absolute; inset: -13px -4px; }
      }
      @media (hover: hover) and (pointer: fine) {
        .w-slack-live-toggle:hover,
        .w-slack-live-strip.is-clickable:hover { filter: brightness(0.96); color: var(--fg); }
      }
      @media (prefers-reduced-motion: reduce) {
        .w-slack-live-dot,
        .w-slack-live-caret { animation: none; opacity: 1; transform: none; }
        .w-slack-live-chev { transition: none; }
      }
    `;
    document.head.appendChild(css);
  }

  interface LiveToolEntry {
    name: string;
    args: string;
    done: boolean;
    ok: boolean;
    ms?: number;
  }

  interface SlackIndexSnapshot {
    nodesById: Map<string, StoreNode>;
    replyParentByNode: Map<string, string>;
  }

  interface LiveTraceState {
    agentId: string;
    thought: string;
    streamText: string;
    tools: LiveToolEntry[];
    stepCount: number;
    phase: string;
    error: string;
    startedAtMs: number;
    turnEnded: boolean;
    seenSeq: Set<number>;
    lastSeq: number;
    backfilledAt: number;
  }

  interface LiveRenderContext {
    normalizeChannelName: (raw: string) => string;
    onSelectChannel: (ch: string) => void;
    onSelectThread: (rootId: string) => void;
  }

  const traceByAgent = new Map<string, LiveTraceState>();
  const collapsedByThread = new Map<string, boolean>();
  const activeBackfills = new Map<string, EventSource>();
  let lastCtx: LiveRenderContext | null = null;
  let lastIdx: SlackIndexSnapshot | null = null;
  let tickTimer: number | null = null;

  function getTrace(aid: string): LiveTraceState {
    let s = traceByAgent.get(aid);
    if (!s) {
      s = {
        agentId: aid,
        thought: '',
        streamText: '',
        tools: [],
        stepCount: 0,
        phase: 'working',
        error: '',
        startedAtMs: 0,
        turnEnded: false,
        seenSeq: new Set<number>(),
        lastSeq: 0,
        backfilledAt: 0,
      };
      traceByAgent.set(aid, s);
    }
    return s;
  }

  function makeLiveSvg(paths: string[], cls = '', size = 12): SVGSVGElement {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('width', String(size));
    svg.setAttribute('height', String(size));
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '1.75');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    if (cls) svg.setAttribute('class', cls);
    for (const d of paths) {
      const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
      p.setAttribute('d', d);
      svg.appendChild(p);
    }
    return svg;
  }

  function summarizeToolArgs(args: unknown): string {
    if (!args || typeof args !== 'object') return typeof args === 'string' ? args.slice(0, 40) : '';
    const rec = args as Record<string, unknown>;
    for (const k of ['path', 'file_path', 'command', 'pattern', 'query', 'task_id', 'url']) {
      if (typeof rec[k] === 'string' && rec[k]) {
        const v = String(rec[k]);
        return v.length > 36 ? `${v.slice(0, 35)}…` : v;
      }
    }
    return '';
  }

  function ingestTraceRow(row: TraceRow): boolean {
    const aid = String(row.agent_id || '').trim();
    if (!aid) return false;
    const s = getTrace(aid);
    const seq = typeof row.seq === 'number' ? row.seq : null;
    if (seq !== null) {
      if (s.seenSeq.has(seq)) return false;
      s.seenSeq.add(seq);
      if (seq > s.lastSeq) s.lastSeq = seq;
    }
    const kind = String(row.kind || '');
    const p = (row.payload && typeof row.payload === 'object' ? row.payload : {}) as Record<string, unknown>;

    if (kind === 'turn.start') {
      s.thought = '';
      s.streamText = '';
      s.tools = [];
      s.stepCount = 0;
      s.phase = 'thinking';
      s.error = '';
      s.startedAtMs = Date.now();
      s.turnEnded = false;
      return true;
    }
    if (kind === 'model.thought') {
      const txt = typeof p.text === 'string' ? p.text : '';
      if (txt) s.thought = s.thought ? `${s.thought}${txt}` : txt;
      s.phase = 'thinking';
      if (!s.startedAtMs) s.startedAtMs = Date.now();
      s.turnEnded = false;
      return true;
    }
    if (kind === 'model.chunk') {
      const txt = typeof p.text === 'string' ? p.text : '';
      if (txt) s.streamText = s.streamText ? `${s.streamText}${txt}` : txt;
      s.phase = 'responding';
      if (!s.startedAtMs) s.startedAtMs = Date.now();
      s.turnEnded = false;
      return true;
    }
    if (kind === 'tool.call') {
      const name = String(p.name || p.tool || 'tool');
      s.tools.push({ name, args: summarizeToolArgs(p.args), done: false, ok: true });
      if (s.tools.length > 10) s.tools.shift();
      s.stepCount += 1;
      s.phase = `calling ${name}`;
      if (!s.startedAtMs) s.startedAtMs = Date.now();
      s.turnEnded = false;
      return true;
    }
    if (kind === 'tool.done') {
      const name = String(p.name || p.tool || 'tool');
      const ok = p.ok !== false && !p.error;
      const ms = typeof p.ms === 'number' ? p.ms : undefined;
      for (let i = s.tools.length - 1; i >= 0; i--) {
        if (s.tools[i].name === name && !s.tools[i].done) {
          s.tools[i].done = true;
          s.tools[i].ok = ok;
          s.tools[i].ms = ms;
          break;
        }
      }
      s.phase = 'thinking';
      return true;
    }
    if (kind === 'model.error' || (kind === 'step.done' && typeof p.error === 'string')) {
      s.error = String(p.error || p.message || 'error');
      return true;
    }
    if (kind === 'turn.done' || kind === 'turn.preempted') {
      s.turnEnded = true;
      return true;
    }
    return false;
  }

  function ensureBackfill(aid: string): void {
    const s = getTrace(aid);
    const now = Date.now();
    if (activeBackfills.has(aid) || (s.backfilledAt > 0 && now - s.backfilledAt < 4000)) return;
    if (!I().openTrajectoryStream) return;
    s.backfilledAt = now;
    const es = I().openTrajectoryStream!(aid, s.lastSeq, 40);
    activeBackfills.set(aid, es);
    let dirty = false;
    es.addEventListener('trace', (ev: MessageEvent<string>) => {
      if (activeBackfills.get(aid) !== es) return;
      try {
        const row = JSON.parse(ev.data) as TraceRow;
        if (ingestTraceRow(row)) dirty = true;
      } catch {
        // Ignore malformed trajectory event.
      }
    });
    const finish = (): void => {
      if (activeBackfills.get(aid) === es) activeBackfills.delete(aid);
      try {
        es.close();
      } catch {
        // Ignore close error.
      }
      if (dirty) scheduleLiveRefresh();
    };
    es.addEventListener('ready', finish);
    es.onerror = () => {
      if (es.readyState === EventSource.CLOSED) finish();
    };
  }

  function isAgentWorking(a: AgentSummary): boolean {
    if (a.offline || a.stale) return false;
    const ls = String(a.live_status || '').toLowerCase();
    return ls === 'working' || a.meta?.active_turn === true || Boolean(a.working_on);
  }

  interface LiveSnapshot {
    agent: AgentSummary;
    phase: string;
    thought: string;
    streamText: string;
    tools: LiveToolEntry[];
    stepCount: number;
    statusLine: string;
    startedAtMs: number;
    targetNodeId: string | null;
    targetChannel: string | null;
  }

  function eventActorId(ev: StoreEventRow): string {
    const p = ev.payload && typeof ev.payload === 'object' ? ev.payload : {};
    const raw = String(p.agent_id || p.agent || ev.actor || '').trim();
    return raw.startsWith('agent:') ? raw.slice(6) : raw;
  }

  function buildAgentLiveSnapshot(
    a: AgentSummary,
    st: StoreState,
    idx: SlackIndexSnapshot,
    normCh: (r: string) => string,
  ): LiveSnapshot {
    const aid = String(a.id || '');
    const tr = traceByAgent.get(aid);
    const meta: Record<string, unknown> = {
      ...(a.spec && typeof a.spec === 'object' ? a.spec : {}),
      ...(a.meta && typeof a.meta === 'object' ? a.meta : {}),
    };
    const relEvents = (st.events || []).filter((ev) => eventActorId(ev) === aid);
    const latestEv = relEvents.length ? relEvents[relEvents.length - 1] : null;
    const evP = (latestEv?.payload && typeof latestEv.payload === 'object' ? latestEv.payload : {}) as Record<
      string,
      unknown
    >;

    let targetNodeId: string | null = null;
    let targetChannel: string | null = null;
    const candidates: unknown[] = [
      a.working_on,
      meta.thread_id,
      meta.node_id,
      meta.reply_to,
      meta.post_id,
      evP.thread_id,
      evP.root_id,
      evP.node_id,
      evP.reply_to,
      evP.post_id,
    ];
    for (let i = relEvents.length - 2; i >= Math.max(0, relEvents.length - 10); i--) {
      const ev = relEvents[i];
      const k = String(ev?.kind || '').toLowerCase();
      if (k === 'turn.done' || k === 'turn.preempted') break;
      const ep = (ev?.payload && typeof ev.payload === 'object' ? ev.payload : null) as Record<string, unknown> | null;
      if (!ep) continue;
      candidates.push(ep.thread_id, ep.root_id, ep.node_id, ep.reply_to, ep.post_id);
    }
    for (const c of candidates) {
      if (typeof c !== 'string' || !c.trim()) continue;
      const v = c.trim();
      if (idx.nodesById.has(v)) {
        targetNodeId = idx.replyParentByNode.get(v) || v;
        break;
      }
      if (v.startsWith('#')) {
        targetChannel = normCh(v);
        break;
      }
    }
    if (!targetNodeId) {
      for (const c of [
        meta.thread_id,
        evP.thread_id,
        evP.root_id,
        a.working_on,
        meta.node_id,
        meta.reply_to,
        meta.post_id,
      ]) {
        if (typeof c !== 'string' || !c.trim()) continue;
        const v = c.trim();
        if (v.startsWith('#')) continue;
        if (v.startsWith('node-') || v.startsWith('post-')) {
          targetNodeId = idx.replyParentByNode.get(v) || v;
          break;
        }
      }
    }
    if (!targetChannel) {
      const mc = typeof meta.channel === 'string' ? meta.channel : typeof evP.channel === 'string' ? evP.channel : '';
      if (mc) targetChannel = normCh(mc);
    }
    if (!targetNodeId && typeof a.working_on === 'string' && a.working_on.startsWith('#')) {
      targetChannel = normCh(a.working_on);
    }

    const activeTrace = tr && !tr.turnEnded ? tr : null;
    let evThought = '';
    let evStream = '';
    const evTools: LiveToolEntry[] = [];
    for (const ev of relEvents.slice(-15)) {
      const ep = (ev.payload && typeof ev.payload === 'object' ? ev.payload : {}) as Record<string, unknown>;
      const k = String(ev.kind || '').toLowerCase();
      if (k === 'turn.done' || k === 'turn.preempted') {
        evThought = '';
        evStream = '';
        evTools.length = 0;
        continue;
      }
      if (typeof ep.thought === 'string' && ep.thought) evThought = ep.thought;
      else if (k.includes('thought') && typeof ep.text === 'string') evThought = ep.text;
      if (typeof ep.delta === 'string' && ep.delta) evStream += ep.delta;
      else if (k.includes('chunk') && typeof ep.text === 'string') evStream += ep.text;
      if (k.includes('tool') && (typeof ep.tool === 'string' || typeof ep.name === 'string')) {
        const tn = String(ep.tool || ep.name);
        if (k.includes('done')) {
          const hit = [...evTools].reverse().find((t) => t.name === tn && !t.done);
          if (hit) {
            hit.done = true;
            hit.ok = ep.ok !== false && !ep.error;
            hit.ms = typeof ep.ms === 'number' ? ep.ms : undefined;
          }
        } else {
          evTools.push({ name: tn, args: summarizeToolArgs(ep.args), done: false, ok: true });
        }
      }
    }

    const thought = activeTrace?.thought || evThought;
    const streamText = activeTrace?.streamText || evStream;
    const tools = activeTrace?.tools.length ? activeTrace.tools : evTools;
    const stepCount = activeTrace?.stepCount || tools.length;
    const pendingTool = [...tools].reverse().find((t) => !t.done);
    const phase =
      activeTrace?.phase ||
      (typeof meta.turn_phase === 'string' && meta.turn_phase) ||
      (typeof evP.phase === 'string' && evP.phase) ||
      (pendingTool ? `calling ${pendingTool.name}` : streamText ? 'responding' : thought ? 'thinking' : 'working');
    const statusLine =
      (typeof meta.active_form === 'string' && meta.active_form) ||
      (typeof evP.active_form === 'string' && evP.active_form) ||
      (typeof evP.summary === 'string' && evP.summary) ||
      (a.working_on ? `Working on ${a.working_on}` : 'Thinking');
    const startedAtMs =
      activeTrace?.startedAtMs ||
      (typeof a.updated_at === 'number' && a.updated_at > 0 ? a.updated_at : Date.now());

    return {
      agent: a,
      phase,
      thought,
      streamText,
      tools,
      stepCount,
      statusLine,
      startedAtMs,
      targetNodeId,
      targetChannel,
    };
  }

  function formatElapsed(sinceMs: number): string {
    return I().relTime(sinceMs);
  }

  interface StreamMdCache {
    stableSources: string[];
    stableEls: HTMLElement[];
    tailEl: HTMLElement | null;
    lastTail: string;
    caretEl: HTMLElement | null;
  }

  const streamMdCacheByBox = new WeakMap<HTMLElement, StreamMdCache>();
  let liveRafId: number | null = null;
  let liveFallbackTimer: number | null = null;

  function cancelScheduledLiveRefresh(): void {
    if (liveRafId !== null && typeof globalThis.cancelAnimationFrame === 'function') {
      globalThis.cancelAnimationFrame(liveRafId);
    }
    liveRafId = null;
    if (liveFallbackTimer !== null) {
      globalThis.clearTimeout(liveFallbackTimer);
      liveFallbackTimer = null;
    }
  }

  function scheduleLiveRefresh(): void {
    if (liveRafId !== null || liveFallbackTimer !== null) return;
    if (typeof globalThis.requestAnimationFrame === 'function') {
      liveRafId = globalThis.requestAnimationFrame(() => {
        liveRafId = null;
        refreshMountedLive();
      });
    } else {
      liveFallbackTimer = globalThis.setTimeout(() => {
        liveFallbackTimer = null;
        refreshMountedLive();
      }, 16);
    }
  }

  function splitStreamingMarkdownBlocks(text: string): { stable: string[]; tail: string } {
    if (!text) return { stable: [], tail: '' };
    const lines = text.split('\n');
    const stable: string[] = [];
    let buf: string[] = [];
    let inFence = false;
    let fenceMarker = '```';
    const flushBuf = (): void => {
      if (!buf.length) return;
      const joined = buf.join('\n').trim();
      if (joined) stable.push(joined);
      buf = [];
    };
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      const hasMoreLines = i < lines.length - 1;
      const fenceMatch = line.match(/^\s*(`{3,}|~{3,})/);
      if (fenceMatch) {
        if (!inFence) {
          if (buf.length && buf.every((l) => l.trim() === '')) buf = [];
          else if (buf.length) flushBuf();
          inFence = true;
          fenceMarker = fenceMatch[1][0];
          buf.push(line);
          continue;
        }
        if (line.trim().startsWith(fenceMarker)) {
          buf.push(line);
          inFence = false;
          if (hasMoreLines) flushBuf();
          continue;
        }
      }
      if (inFence) {
        buf.push(line);
        continue;
      }
      if (line.trim() === '') {
        if (buf.length) flushBuf();
        continue;
      }
      buf.push(line);
    }
    const tail = buf.join('\n');
    return { stable, tail };
  }

  function renderMarkdownSegment(
    text: string,
    normCh: (r: string) => string,
    onCh: (c: string) => void,
    extraClass: string,
  ): HTMLElement {
    const renderFn = I().renderRichPostBodyOverride?.() || defaultRenderRichPostBody;
    const el = renderFn(text, normCh, onCh);
    el.classList.add(extraClass);
    return el;
  }

  function renderStreamingMarkdown(
    sBox: HTMLElement,
    streamText: string,
    isResponding: boolean,
    normCh: (r: string) => string,
    onCh: (c: string) => void,
  ): void {
    let cache = streamMdCacheByBox.get(sBox);
    if (!cache) {
      cache = { stableSources: [], stableEls: [], tailEl: null, lastTail: '', caretEl: null };
      streamMdCacheByBox.set(sBox, cache);
      sBox.innerHTML = '';
    }
    const { stable, tail } = splitStreamingMarkdownBlocks(streamText);
    let prefix = 0;
    while (
      prefix < cache.stableSources.length &&
      prefix < stable.length &&
      cache.stableSources[prefix] === stable[prefix]
    ) {
      prefix++;
    }
    for (let i = prefix; i < cache.stableEls.length; i++) {
      cache.stableEls[i].remove();
    }
    cache.stableSources.length = prefix;
    cache.stableEls.length = prefix;

    const anchorBefore = cache.tailEl || cache.caretEl || null;
    for (let i = prefix; i < stable.length; i++) {
      const el = renderMarkdownSegment(stable[i], normCh, onCh, 'w-slack-live-block');
      sBox.insertBefore(el, anchorBefore);
      cache.stableSources.push(stable[i]);
      cache.stableEls.push(el);
    }

    if (!tail) {
      if (cache.tailEl) {
        cache.tailEl.remove();
        cache.tailEl = null;
      }
      cache.lastTail = '';
    } else if (tail !== cache.lastTail || !cache.tailEl) {
      const nextTail = renderMarkdownSegment(tail, normCh, onCh, 'w-slack-live-tail');
      if (cache.tailEl && cache.tailEl.parentElement === sBox) {
        sBox.replaceChild(nextTail, cache.tailEl);
      } else {
        sBox.insertBefore(nextTail, cache.caretEl || null);
      }
      cache.tailEl = nextTail;
      cache.lastTail = tail;
    }

    if (isResponding) {
      if (!cache.caretEl) {
        cache.caretEl = I().el('span', { class: 'w-slack-live-caret' }, '▍');
      }
      if (cache.caretEl.parentElement !== sBox || sBox.lastElementChild !== cache.caretEl) {
        sBox.appendChild(cache.caretEl);
      }
    } else if (cache.caretEl) {
      cache.caretEl.remove();
      cache.caretEl = null;
    }
  }

  function updateStripEl(strip: HTMLElement, snap: LiveSnapshot, clickableRoot?: string): void {
    const phaseEl = strip.querySelector<HTMLElement>('[data-live-phase]');
    if (phaseEl && phaseEl.textContent !== snap.phase) phaseEl.textContent = snap.phase;
    const timeEl = strip.querySelector<HTMLElement>('[data-live-since]');
    if (timeEl) {
      const nextSince = String(snap.startedAtMs);
      if (timeEl.dataset.liveSince !== nextSince) timeEl.dataset.liveSince = nextSince;
      const elapsed = formatElapsed(snap.startedAtMs);
      if (timeEl.textContent !== elapsed) timeEl.textContent = elapsed;
    }
    if (clickableRoot && lastCtx) {
      strip.dataset.slackLivePost = clickableRoot;
      strip.onclick = (e: MouseEvent) => {
        e.stopPropagation();
        lastCtx?.onSelectThread(clickableRoot);
      };
    } else {
      strip.onclick = null;
    }
  }

  function buildStripEl(snap: LiveSnapshot, opts: { clickableRoot?: string }): HTMLElement {
    // Compact live working indicator in the channel feed (pulsing dot + agent + phase + elapsed).
    // Full thinking, tool calls, and streaming prose stay scoped inside the Thread view.
    const isClickable = Boolean(opts.clickableRoot);
    const strip = isClickable
      ? I().el('button', {
          type: 'button',
          class: 'w-slack-live-strip is-clickable imp-row-control',
          'data-live-agent': snap.agent.id,
          'data-slack-live-post': opts.clickableRoot!,
          'aria-label': `Open live thread for ${snap.agent.id}`,
        })
      : I().el('div', {
          class: 'w-slack-live-strip',
          'data-live-agent': snap.agent.id,
        });
    strip.append(
      I().el('span', { class: 'w-slack-live-dot', 'aria-hidden': 'true' }),
      I().el('span', { class: 'w-slack-live-agent' }, `@${snap.agent.id}`),
      I().el('span', { class: 'w-slack-live-phase', 'data-live-phase': '1' }, snap.phase),
      I().el('span', { class: 'w-slack-live-time', 'data-live-since': String(snap.startedAtMs) }, ''),
      ...(isClickable ? [I().el('span', { class: 'w-slack-live-go', 'aria-hidden': 'true' }, '›')] : []),
    );
    updateStripEl(strip, snap, opts.clickableRoot);
    return strip;
  }

  function buildToolsSig(tools: LiveToolEntry[]): string {
    return tools
      .slice(-6)
      .map((t) => `${t.name}|${t.args || ''}|${t.done ? 1 : 0}|${t.ok ? 1 : 0}|${t.ms ?? ''}`)
      .join(';');
  }

  function populateToolsEl(tWrap: HTMLElement, tools: LiveToolEntry[]): void {
    tWrap.innerHTML = '';
    for (const t of tools.slice(-6)) {
      const cls = `w-slack-live-tool${t.done ? (t.ok ? '' : ' err') : ' running'}`;
      const suffix = t.done ? (typeof t.ms === 'number' ? ` (${t.ms}ms)` : '') : ' (running)';
      const label = t.args ? `${t.name} ${t.args}${suffix}` : `${t.name}${suffix}`;
      const pill = I().el('span', { class: cls });
      if (t.done && t.ok && typeof t.ms !== 'number') {
        pill.append(makeLiveSvg(['M20 6 9 17l-5-5'], '', 11));
      }
      pill.appendChild(document.createTextNode(label));
      tWrap.appendChild(pill);
    }
  }

  function updateThreadCardEl(
    card: HTMLElement,
    snap: LiveSnapshot,
    threadKey: string,
    normCh: (r: string) => string,
    onCh: (c: string) => void,
  ): void {
    const collapseKey = `${threadKey}:${snap.agent.id}`;
    const isCollapsed = collapsedByThread.get(collapseKey) === true;
    const hdr = card.querySelector<HTMLElement>('.w-slack-live-hdr');
    const body = card.querySelector<HTMLElement>('[data-live-body]');
    if (!hdr || !body) return;

    const phaseEl = hdr.querySelector<HTMLElement>('[data-live-phase]');
    if (phaseEl && phaseEl.textContent !== snap.phase) phaseEl.textContent = snap.phase;

    let stepsEl = hdr.querySelector<HTMLElement>('.w-slack-live-steps');
    const timeEl = hdr.querySelector<HTMLElement>('[data-live-since]');
    if (snap.stepCount > 0) {
      const stepsTxt = `${snap.stepCount} step${snap.stepCount === 1 ? '' : 's'}`;
      if (!stepsEl) {
        stepsEl = I().el('span', { class: 'w-slack-live-steps' }, stepsTxt);
        hdr.insertBefore(stepsEl, timeEl || null);
      } else if (stepsEl.textContent !== stepsTxt) {
        stepsEl.textContent = stepsTxt;
      }
    } else if (stepsEl) {
      stepsEl.remove();
    }

    if (timeEl) {
      const nextSince = String(snap.startedAtMs);
      if (timeEl.dataset.liveSince !== nextSince) timeEl.dataset.liveSince = nextSince;
      const elapsed = formatElapsed(snap.startedAtMs);
      if (timeEl.textContent !== elapsed) timeEl.textContent = elapsed;
    }

    const toggle = hdr.querySelector<HTMLButtonElement>('[data-live-toggle]');
    const toggleLabel = toggle?.querySelector<HTMLElement>('span');
    if (body.dataset.motionLeaving !== '1') {
      body.classList.toggle('hidden', isCollapsed);
    }
    if (toggle) {
      toggle.setAttribute('aria-expanded', isCollapsed ? 'false' : 'true');
      if (toggleLabel) toggleLabel.textContent = isCollapsed ? 'Show details' : 'Hide details';
      toggle.onclick = () => {
        const next = !collapsedByThread.get(collapseKey);
        collapsedByThread.set(collapseKey, next);
        if (body.isConnected) {
          void animateHeight(body, !next, {
            durationMs: next ? 145 : 175,
            hiddenClass: 'hidden',
          });
        } else {
          body.classList.toggle('hidden', next);
        }
        toggle.setAttribute('aria-expanded', next ? 'false' : 'true');
        if (toggleLabel) toggleLabel.textContent = next ? 'Show details' : 'Hide details';
      };
    }

    let thoughtBox = body.querySelector<HTMLElement>('[data-live-thought]');
    if (snap.thought) {
      if (!thoughtBox) {
        thoughtBox = I().el('div', { class: 'w-slack-live-thought', 'data-live-thought': '1' });
        thoughtBox.append(
          I().el('div', { class: 'w-slack-live-label' }, 'Thinking'),
          I().el('span', { 'data-live-thought-text': '1' }, ''),
        );
        body.insertBefore(thoughtBox, body.firstChild);
      }
      const txtEl = thoughtBox.querySelector<HTMLElement>('[data-live-thought-text]');
      if (txtEl && txtEl.textContent !== snap.thought) txtEl.textContent = snap.thought;
      let tCaret = thoughtBox.querySelector<HTMLElement>('.w-slack-live-caret');
      if (snap.phase === 'thinking') {
        if (!tCaret) {
          tCaret = I().el('span', { class: 'w-slack-live-caret' }, '▍');
          thoughtBox.appendChild(tCaret);
        }
      } else if (tCaret) {
        tCaret.remove();
      }
    } else if (thoughtBox) {
      thoughtBox.remove();
    }

    let toolsBox = body.querySelector<HTMLElement>('[data-live-tools]');
    if (snap.tools.length) {
      const nextSig = buildToolsSig(snap.tools);
      if (!toolsBox) {
        toolsBox = I().el('div', { class: 'w-slack-live-tools', 'data-live-tools': '1' });
        const streamEl = body.querySelector('[data-live-stream]');
        body.insertBefore(toolsBox, streamEl || null);
      }
      if (toolsBox.dataset.toolsSig !== nextSig) {
        toolsBox.dataset.toolsSig = nextSig;
        populateToolsEl(toolsBox, snap.tools);
      }
    } else if (toolsBox) {
      toolsBox.remove();
    }

    let sBox = body.querySelector<HTMLElement>('[data-live-stream]');
    if (snap.streamText) {
      if (!sBox) {
        sBox = I().el('div', { class: 'w-slack-live-stream', 'data-live-stream': '1' });
        body.appendChild(sBox);
      }
      renderStreamingMarkdown(sBox, snap.streamText, snap.phase === 'responding', normCh, onCh);
    } else if (sBox) {
      sBox.remove();
    }

    let statusEl = body.querySelector<HTMLElement>('.w-slack-live-status');
    if (!snap.thought && !snap.tools.length && !snap.streamText) {
      if (!statusEl) {
        statusEl = I().el('div', { class: 'w-slack-live-status' }, snap.statusLine);
        body.appendChild(statusEl);
      } else if (statusEl.textContent !== snap.statusLine) {
        statusEl.textContent = snap.statusLine;
      }
    } else if (statusEl) {
      statusEl.remove();
    }
  }

  function buildThreadCardEl(
    snap: LiveSnapshot,
    threadKey: string,
    normCh: (r: string) => string,
    onCh: (c: string) => void,
  ): HTMLElement {
    const collapseKey = `${threadKey}:${snap.agent.id}`;
    const isCollapsed = collapsedByThread.get(collapseKey) === true;
    const bodyId = `imp-live-body-${snap.agent.id}-${threadKey}`.replace(/[^a-zA-Z0-9_-]/g, '_');
    const card = I().el('div', {
      class: 'w-slack-live-card',
      'data-slack-live-card': snap.agent.id,
    });
    const hdr = I().el('div', { class: 'w-slack-live-hdr' });
    const toggle = I().el('button', {
      type: 'button',
      class: 'w-slack-live-toggle',
      'data-live-toggle': snap.agent.id,
      'aria-expanded': isCollapsed ? 'false' : 'true',
      'aria-controls': bodyId,
    });
    toggle.append(
      makeLiveSvg(['m6 9 6 6 6-6'], 'w-slack-live-chev', 12),
      I().el('span', {}, isCollapsed ? 'Show details' : 'Hide details'),
    );
    hdr.append(
      I().el('span', { class: 'w-slack-live-dot' }),
      I().el('span', { class: 'w-slack-live-agent' }, `@${snap.agent.id}`),
      I().el('span', { class: 'w-slack-live-phase', 'data-live-phase': '1' }, snap.phase),
      I().el('span', { class: 'w-slack-live-time', 'data-live-since': String(snap.startedAtMs) }, ''),
      toggle,
    );
    const body = I().el('div', {
      id: bodyId,
      class: `w-slack-live-body${isCollapsed ? ' hidden' : ''}`,
      'data-live-body': snap.agent.id,
    });
    card.append(hdr, body);
    updateThreadCardEl(card, snap, threadKey, normCh, onCh);
    return card;
  }

  interface SettledActivitySummary {
    agentId: string;
    rootId: string;
    thought: string;
    tools: LiveToolEntry[];
    stepCount: number;
    durationMs: number;
    finishedAtMs: number;
  }

  const MAX_SETTLED_THREADS = 32;
  const lastWorkingSnapByAgent = new Map<string, LiveSnapshot>();
  const settledByThread = new Map<string, Map<string, SettledActivitySummary>>();
  const expandedSettledByKey = new Set<string>();

  function settledKey(rootId: string, agentId: string): string {
    return `${rootId}::${agentId}`;
  }

  function recordSettledFromSnap(prev: LiveSnapshot): void {
    const rootId = prev.targetNodeId;
    if (!rootId) return;
    const tr = traceByAgent.get(prev.agent.id);
    const thought = (tr && tr.thought ? tr.thought : prev.thought).trim();
    const rawTools = tr && tr.tools.length >= prev.tools.length ? tr.tools : prev.tools;
    const tools = rawTools.map((t) => ({ ...t, done: true }));
    if (!thought && !tools.length) return;
    let bucket = settledByThread.get(rootId);
    if (!bucket) {
      if (settledByThread.size >= MAX_SETTLED_THREADS) {
        const oldest = settledByThread.keys().next().value;
        if (oldest) settledByThread.delete(oldest);
      }
      bucket = new Map();
      settledByThread.set(rootId, bucket);
    }
    const now = Date.now();
    bucket.set(prev.agent.id, {
      agentId: prev.agent.id,
      rootId,
      thought,
      tools,
      stepCount: Math.max(prev.stepCount, tr?.stepCount || 0, tools.length),
      durationMs: Math.max(0, now - (prev.startedAtMs || now)),
      finishedAtMs: now,
    });
  }

  function settledForThread(rootId: string, activeAgentIds: Set<string>): SettledActivitySummary[] {
    const bucket = settledByThread.get(rootId);
    if (!bucket) return [];
    const out: SettledActivitySummary[] = [];
    for (const s of bucket.values()) {
      if (!activeAgentIds.has(s.agentId)) out.push(s);
    }
    out.sort((a, b) => a.finishedAtMs - b.finishedAtMs);
    return out;
  }

  function formatSettledSummary(s: SettledActivitySummary): string {
    const parts: string[] = [];
    if (s.tools.length) parts.push(`${s.tools.length} tool${s.tools.length === 1 ? '' : 's'}`);
    else if (s.stepCount > 0) parts.push(`${s.stepCount} step${s.stepCount === 1 ? '' : 's'}`);
    else parts.push('thinking');
    const totalToolMs = s.tools.reduce((acc, t) => acc + (t.ms || 0), 0);
    const ms = totalToolMs > 0 ? totalToolMs : s.durationMs;
    if (ms > 0) parts.push(ms < 1000 ? `${ms}ms` : `${Math.round(ms / 1000)}s`);
    return parts.join(' · ');
  }

  function buildSettledActivityEl(s: SettledActivitySummary): HTMLElement {
    const key = settledKey(s.rootId, s.agentId);
    const isExpanded = expandedSettledByKey.has(key);
    const bodyId = `slack-settled-body-${s.agentId.replace(/[^a-zA-Z0-9_-]/g, '_')}`;
    const actionLabel = I().el('span', {}, isExpanded ? 'Hide activity' : 'Activity');
    const toggle = I().el(
      'button',
      {
        type: 'button',
        class: 'w-slack-settled-toggle',
        'data-settled-toggle': s.agentId,
        'aria-expanded': isExpanded ? 'true' : 'false',
        'aria-controls': bodyId,
      },
      I().el('span', { class: 'w-slack-settled-check', 'aria-hidden': 'true' }, '✓'),
      I().el('span', { class: 'w-slack-live-agent' }, `@${s.agentId}`),
      I().el('span', { class: 'w-slack-settled-meta' }, formatSettledSummary(s)),
      I().el(
        'span',
        { class: 'w-slack-settled-action' },
        actionLabel,
        makeLiveSvg(['m6 9 6 6 6-6'], 'w-slack-live-chev', 12),
      ),
    );
    const body = I().el('div', {
      id: bodyId,
      class: isExpanded ? 'w-slack-live-body' : 'w-slack-live-body hidden',
      'data-settled-body': s.agentId,
    });
    if (s.thought) {
      const thoughtBox = I().el('div', { class: 'w-slack-live-thought' });
      thoughtBox.append(I().el('div', { class: 'w-slack-live-label' }, 'Thinking'), document.createTextNode(s.thought));
      body.appendChild(thoughtBox);
    }
    if (s.tools.length) {
      const wrap = I().el('div', {});
      wrap.appendChild(I().el('div', { class: 'w-slack-live-label' }, 'Tools'));
      const row = I().el('div', { class: 'w-slack-live-tools' });
      for (const t of s.tools) {
        const cls = t.ok ? 'w-slack-live-tool' : 'w-slack-live-tool err';
        const icon = t.ok ? '✓' : '✕';
        const label = `${icon} ${t.name}${t.args ? `(${t.args})` : ''}${t.ms !== undefined ? ` ${t.ms}ms` : ''}`;
        row.appendChild(I().el('span', { class: cls, title: label }, label));
      }
      wrap.appendChild(row);
      body.appendChild(wrap);
    }
    toggle.onclick = () => {
      if (expandedSettledByKey.has(key)) expandedSettledByKey.delete(key);
      else expandedSettledByKey.add(key);
      const next = expandedSettledByKey.has(key);
      toggle.setAttribute('aria-expanded', next ? 'true' : 'false');
      actionLabel.textContent = next ? 'Hide activity' : 'Activity';
      body.classList.toggle('hidden', !next);
    };
    return I().el(
      'div',
      {
        class: 'w-slack-settled-activity',
        'data-slack-settled-activity': s.agentId,
        'data-settled-sig': `${s.finishedAtMs}:${s.tools.length}:${s.thought.length}`,
      },
      toggle,
      body,
    );
  }

  function activeSnapshots(st: StoreState, idx: SlackIndexSnapshot, normCh: (r: string) => string): LiveSnapshot[] {
    const working = (st.agents || []).filter(isAgentWorking);
    for (const a of working) ensureBackfill(a.id);
    ensureTimer(working.length > 0);
    const snaps = working.map((a) => buildAgentLiveSnapshot(a, st, idx, normCh));
    const workingNow = new Set<string>();
    for (const snap of snaps) {
      workingNow.add(snap.agent.id);
      const prev = lastWorkingSnapByAgent.get(snap.agent.id);
      if (prev && prev.targetNodeId && prev.targetNodeId !== snap.targetNodeId) {
        recordSettledFromSnap(prev);
      }
      if (snap.targetNodeId) {
        lastWorkingSnapByAgent.set(snap.agent.id, snap);
        settledByThread.get(snap.targetNodeId)?.delete(snap.agent.id);
      } else if (prev) {
        lastWorkingSnapByAgent.delete(snap.agent.id);
      }
    }
    for (const [aid, prev] of Array.from(lastWorkingSnapByAgent.entries())) {
      if (!workingNow.has(aid)) {
        recordSettledFromSnap(prev);
        lastWorkingSnapByAgent.delete(aid);
      }
    }
    return snaps;
  }

  function ensureTimer(needed: boolean): void {
    if (needed && tickTimer === null) {
      tickTimer = globalThis.setInterval(() => {
        const els = document.querySelectorAll<HTMLElement>('[data-live-since]');
        if (!els.length && tickTimer !== null) {
          globalThis.clearInterval(tickTimer);
          tickTimer = null;
          return;
        }
        els.forEach((el) => {
          const ms = Number(el.dataset.liveSince || 0);
          if (ms > 0) el.textContent = formatElapsed(ms);
        });
      }, 1000);
    } else if (!needed && tickTimer !== null) {
      globalThis.clearInterval(tickTimer);
      tickTimer = null;
    }
  }

  function reconcileStrips(
    container: HTMLElement,
    snaps: LiveSnapshot[],
    opts: { clickableRoot?: string; insertBeforeEl?: Element | null },
  ): void {
    const existing = new Map<string, HTMLElement>();
    const wanted = new Set(snaps.map((s) => s.agent.id));
    for (const ch of Array.from(container.children)) {
      if (!(ch instanceof HTMLElement)) continue;
      const aid = ch.dataset.liveAgent;
      if (!aid) continue;
      if (!wanted.has(aid) || existing.has(aid)) ch.remove();
      else existing.set(aid, ch);
    }
    const anchor = opts.insertBeforeEl && opts.insertBeforeEl.parentElement === container ? opts.insertBeforeEl : null;
    for (const snap of snaps) {
      let strip = existing.get(snap.agent.id);
      if (!strip) {
        strip = buildStripEl(snap, { clickableRoot: opts.clickableRoot });
        container.insertBefore(strip, anchor);
      } else {
        updateStripEl(strip, snap, opts.clickableRoot);
        if (anchor && strip.nextSibling !== anchor) {
          container.insertBefore(strip, anchor);
        }
      }
    }
  }

  function reconcileThreadCards(
    slot: HTMLElement,
    snaps: LiveSnapshot[],
    rootId: string,
    normCh: (r: string) => string,
    onCh: (c: string) => void,
  ): void {
    const existingLive = new Map<string, HTMLElement>();
    const existingSettled = new Map<string, HTMLElement>();
    const activeIds = new Set(snaps.map((s) => s.agent.id));
    const settled = settledForThread(rootId, activeIds);
    const wantedSettled = new Set(settled.map((s) => s.agentId));
    for (const ch of Array.from(slot.children)) {
      if (!(ch instanceof HTMLElement)) continue;
      const liveId = ch.dataset.slackLiveCard;
      const settledId = ch.dataset.slackSettledActivity;
      if (liveId) {
        if (!activeIds.has(liveId) || existingLive.has(liveId)) ch.remove();
        else existingLive.set(liveId, ch);
      } else if (settledId) {
        if (!wantedSettled.has(settledId) || existingSettled.has(settledId)) ch.remove();
        else existingSettled.set(settledId, ch);
      } else {
        ch.remove();
      }
    }
    let idx = 0;
    for (const s of settled) {
      const nextSig = `${s.finishedAtMs}:${s.tools.length}:${s.thought.length}`;
      let el = existingSettled.get(s.agentId);
      if (!el || el.dataset.settledSig !== nextSig) {
        const fresh = buildSettledActivityEl(s);
        if (el) el.replaceWith(fresh);
        el = fresh;
      }
      const curAtIdx = slot.children[idx] || null;
      if (curAtIdx !== el) slot.insertBefore(el, curAtIdx);
      idx++;
    }
    for (const snap of snaps) {
      let card = existingLive.get(snap.agent.id);
      if (!card) {
        card = buildThreadCardEl(snap, rootId, normCh, onCh);
      } else {
        updateThreadCardEl(card, snap, rootId, normCh, onCh);
      }
      const curAtIdx = slot.children[idx] || null;
      if (curAtIdx !== card) slot.insertBefore(card, curAtIdx);
      idx++;
    }
  }

  function isBodyAgentTargetHandle(raw: string): boolean {
    const h = raw.trim().toLowerCase();
    if (!h || h === 'human' || h === '*') return false;
    return h.startsWith('agent:') || h.startsWith('role:') || !h.includes(':');
  }

  function isEdgeAgentTargetHandle(raw: string): boolean {
    const h = raw.trim().toLowerCase();
    return h.startsWith('agent:') || h.startsWith('role:');
  }

  function collectNodeExplicitAgentTargets(
    nodeId: string,
    st: StoreState,
    idx: SlackIndexSnapshot,
    targets: Set<string>,
  ): void {
    const node = idx.nodesById.get(nodeId) || (st.nodes || []).find((n) => n.id === nodeId);
    const body = node && typeof node.body === 'object' && node.body ? (node.body as Record<string, unknown>) : null;
    if (body) {
      const rawTo = Array.isArray(body.to) ? body.to : typeof body.to === 'string' ? [body.to] : [];
      for (const t of rawTo) {
        if (typeof t === 'string' && isBodyAgentTargetHandle(t)) targets.add(t.trim().toLowerCase());
      }
    }
    for (const e of st.edges || []) {
      if (e.src === nodeId && typeof e.dst === 'string' && isEdgeAgentTargetHandle(e.dst)) {
        targets.add(e.dst.trim().toLowerCase());
      }
    }
  }

  function threadExplicitAgentTargets(rootId: string, st: StoreState, idx: SlackIndexSnapshot): Set<string> {
    const targets = new Set<string>();
    if (!rootId) return targets;
    collectNodeExplicitAgentTargets(rootId, st, idx, targets);
    idx.replyParentByNode.forEach((parentId, replyId) => {
      if (parentId === rootId) collectNodeExplicitAgentTargets(replyId, st, idx, targets);
    });
    return targets;
  }

  function agentMatchesExplicitTargets(agent: AgentSummary, targets: Set<string>): boolean {
    if (targets.size === 0) return true;
    const id = (agent.id || '').trim().toLowerCase();
    if (id && (targets.has(id) || targets.has(`agent:${id}`))) return true;
    const role = (I().agentRole(agent) || '').trim().toLowerCase();
    if (role && (targets.has(role) || targets.has(`role:${role}`))) return true;
    for (const h of agent.handles || []) {
      const norm = String(h || '').trim().toLowerCase();
      if (!norm) continue;
      if (targets.has(norm)) return true;
      if (norm.startsWith('agent:') && targets.has(norm.slice(6))) return true;
      if (norm.startsWith('role:') && targets.has(norm.slice(5))) return true;
    }
    return false;
  }

  function matchesPostFallback(
    snap: LiveSnapshot,
    rootId: string,
    channel: string | undefined,
    st: StoreState,
    idx: SlackIndexSnapshot,
  ): boolean {
    if (snap.targetNodeId) return false;
    if (snap.targetChannel) return snap.targetChannel === channel;
    const explicitTargets = threadExplicitAgentTargets(rootId, st, idx);
    return agentMatchesExplicitTargets(snap.agent, explicitTargets);
  }

  export function renderPostLive(
    slot: HTMLElement,
    rootId: string,
    st: StoreState,
    idx: SlackIndexSnapshot,
    ctx: LiveRenderContext,
    opts?: { channel?: string; includeChannelFallback?: boolean },
  ): void {
    lastCtx = ctx;
    lastIdx = idx;
    const snaps = activeSnapshots(st, idx, ctx.normalizeChannelName).filter(
      (s) =>
        s.targetNodeId === rootId ||
        Boolean(opts?.includeChannelFallback && matchesPostFallback(s, rootId, opts.channel, st, idx)),
    );
    const foot = slot.querySelector('.w-slack-post-foot');
    reconcileStrips(slot, snaps, { clickableRoot: rootId, insertBeforeEl: foot });
  }

  export function renderFeedBanner(
    bannerEl: HTMLElement,
    ch: string,
    st: StoreState,
    idx: SlackIndexSnapshot,
    ctx: LiveRenderContext,
    hasPosts = false,
  ): void {
    lastCtx = ctx;
    lastIdx = idx;
    if (hasPosts) {
      if (!bannerEl.classList.contains('hidden')) bannerEl.classList.add('hidden');
      reconcileStrips(bannerEl, [], {});
      return;
    }
    const snaps = activeSnapshots(st, idx, ctx.normalizeChannelName).filter(
      (s) => !s.targetNodeId && (!s.targetChannel || s.targetChannel === ch),
    );
    const shouldHide = snaps.length === 0;
    if (bannerEl.classList.contains('hidden') !== shouldHide) {
      bannerEl.classList.toggle('hidden', shouldHide);
    }
    reconcileStrips(bannerEl, snaps, {});
  }

  export function renderThreadLive(
    slot: HTMLElement,
    ch: string,
    rootId: string,
    st: StoreState,
    idx: SlackIndexSnapshot,
    ctx: LiveRenderContext,
  ): void {
    lastCtx = ctx;
    lastIdx = idx;
    const snaps = activeSnapshots(st, idx, ctx.normalizeChannelName).filter(
      (s) => s.targetNodeId === rootId || matchesPostFallback(s, rootId, ch, st, idx),
    );
    const activeIds = new Set(snaps.map((s) => s.agent.id));
    const settled = settledForThread(rootId, activeIds);
    const shouldHide = snaps.length === 0 && settled.length === 0;
    if (slot.classList.contains('hidden') !== shouldHide) {
      slot.classList.toggle('hidden', shouldHide);
    }
    reconcileThreadCards(slot, snaps, rootId, ctx.normalizeChannelName, ctx.onSelectChannel);
  }

  function refreshMountedLive(): void {
    cancelScheduledLiveRefresh();
    if (!lastCtx) return;
    const st = I().state();
    const mdRoot = document.querySelector<HTMLElement>('[data-channel-thread-live]');
    const feedBanner = document.querySelector<HTMLElement>('[data-channel-live-feed]');
    const feedPosts = document.querySelectorAll<HTMLElement>(
      '[data-widget="channel-feed"] article.imp-feed-item[data-post-id]',
    );
    if (!mdRoot && !feedBanner && !feedPosts.length) return;
    const idxSnap: SlackIndexSnapshot = lastIdx || {
      nodesById: new Map((st.nodes || []).map((n) => [n.id, n])),
      replyParentByNode: new Map(),
    };
    const snaps = activeSnapshots(st, idxSnap, lastCtx.normalizeChannelName);
    const feedCh = feedBanner?.dataset.channelTag || 'general';
    const latestPostId =
      feedPosts.length > 0 ? feedPosts[feedPosts.length - 1].dataset.postId || '' : '';
    feedPosts.forEach((p) => {
      const pid = p.dataset.postId || '';
      const liveSlot = p.querySelector<HTMLElement>('[data-channel-post-live]');
      const targetContainer = liveSlot || p;
      const postSnaps = snaps.filter(
        (s) =>
          s.targetNodeId === pid ||
          (pid === latestPostId && matchesPostFallback(s, pid, feedCh, st, idxSnap)),
      );
      reconcileStrips(targetContainer, postSnaps, { clickableRoot: pid });
    });
    if (mdRoot) {
      const rootId = mdRoot.dataset.rootId || '';
      const ch = mdRoot.dataset.channelTag || 'general';
      const filtered = snaps.filter(
        (s) => s.targetNodeId === rootId || matchesPostFallback(s, rootId, ch, st, idxSnap),
      );
      const activeIds = new Set(filtered.map((s) => s.agent.id));
      const settled = settledForThread(rootId, activeIds);
      const shouldHide = filtered.length === 0 && settled.length === 0;
      if (mdRoot.classList.contains('hidden') !== shouldHide) {
        mdRoot.classList.toggle('hidden', shouldHide);
      }
      reconcileThreadCards(mdRoot, filtered, rootId, lastCtx.normalizeChannelName, lastCtx.onSelectChannel);
    }
    if (feedBanner) {
      if (feedPosts.length > 0) {
        if (!feedBanner.classList.contains('hidden')) feedBanner.classList.add('hidden');
        reconcileStrips(feedBanner, [], {});
      } else {
        const ch = feedBanner.dataset.channelTag || 'general';
        const filtered = snaps.filter((s) => !s.targetNodeId && (!s.targetChannel || s.targetChannel === ch));
        const shouldHide = filtered.length === 0;
        if (feedBanner.classList.contains('hidden') !== shouldHide) {
          feedBanner.classList.toggle('hidden', shouldHide);
        }
        reconcileStrips(feedBanner, filtered, {});
      }
    }
  }

  let liveListenersBound = false;

  export function bindSlackLiveListeners(): void {
    ensureSlackLiveStyles();
    if (liveListenersBound || typeof globalThis.addEventListener !== 'function') return;
    liveListenersBound = true;
    globalThis.addEventListener('imp-trace-delta', (ev: Event) => {
      const row = (ev as CustomEvent<TraceRow>).detail;
      if (row && ingestTraceRow(row)) scheduleLiveRefresh();
    });
    globalThis.addEventListener('imp-trace-reset', () => {
      traceByAgent.clear();
      lastWorkingSnapByAgent.clear();
      settledByThread.clear();
      expandedSettledByKey.clear();
      cancelScheduledLiveRefresh();
    });
  }
