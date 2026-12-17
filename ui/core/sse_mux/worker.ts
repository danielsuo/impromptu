/**
 * Impromptu Browser SharedWorker SSE Multiplexer (`/sse_mux_worker.js`).
 * Maintains a single upstream `EventSource('/api/events')` connection shared across
 * all open same-origin browser tabs, tracks `lastEventId` for reconnect `?since=`,
 * fans out named SSE events (including `resync`), and prunes closed tab ports.
 */

interface MuxPort {
  postMessage: (data: unknown) => void;
  onmessage: ((ev: MessageEvent) => void) | null;
  start?: () => void;
}

const FORWARDED_EVENTS: readonly string[] = [
  'ready',
  'resync',
  'store_event',
  'store_changed',
  'refresh',
  'ui_construct',
  'plugin_status',
  'frontend_reload',
  'update_available',
  'upgrade_log',
  'upgrade_done',
  'upgrade_failed',
  'upgrade_progress',
  'upgrade_complete',
  'upgrade_error',
  'trace_delta',
  'trace_reset',
];

const ports = new Set<MuxPort>();
let es: EventSource | null = null;
let lastEventId = '';
let lastReadyData: string | null = null;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let reconnectDelayMs = 800;

function broadcast(msg: Record<string, unknown>): void {
  for (const port of Array.from(ports)) {
    try {
      port.postMessage(msg);
    } catch {
      ports.delete(port);
    }
  }
}

function broadcastStatus(): void {
  broadcast({
    type: 'status',
    mode: 'shared-worker',
    portCount: ports.size,
    lastEventId,
    connected: Boolean(es && es.readyState === 1),
  });
}

function closeUpstream(): void {
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (es) {
    try {
      es.close();
    } catch {
      // Ignore close errors during worker teardown.
    }
    es = null;
  }
}

function scheduleReconnect(): void {
  if (ports.size === 0 || reconnectTimer) return;
  const delay = reconnectDelayMs;
  reconnectDelayMs = Math.min(reconnectDelayMs * 2, 8000);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    if (ports.size > 0) connectUpstream();
  }, delay);
}

function connectUpstream(): void {
  if (es || ports.size === 0) return;
  const qs = lastEventId ? `?since=${encodeURIComponent(lastEventId)}` : '';
  const src = new EventSource(`/api/events${qs}`);
  es = src;

  src.onopen = () => {
    reconnectDelayMs = 800;
    broadcastStatus();
  };

  for (const eventName of FORWARDED_EVENTS) {
    src.addEventListener(eventName, (ev: Event) => {
      const mev = ev as MessageEvent<string>;
      if (mev.lastEventId) {
        lastEventId = mev.lastEventId;
      }
      if (eventName === 'ready') {
        lastReadyData = mev.data;
      }
      broadcast({
        type: 'sse',
        event: eventName,
        data: mev.data,
        lastEventId: mev.lastEventId || lastEventId,
      });
    });
  }

  src.onerror = () => {
    if (src.readyState === 2) {
      es = null;
      broadcast({type: 'sse_closed', lastEventId});
      scheduleReconnect();
    }
  };
}

function detachPort(port: MuxPort): void {
  ports.delete(port);
  if (ports.size === 0) {
    closeUpstream();
  } else {
    broadcastStatus();
  }
}

(globalThis as unknown as {onconnect: (ev: MessageEvent) => void}).onconnect = (
  ev: MessageEvent,
): void => {
  const port = ev.ports[0] as unknown as MuxPort | undefined;
  if (!port) return;
  ports.add(port);
  port.onmessage = (msgEv: MessageEvent) => {
    const d = (msgEv.data || {}) as {type?: string};
    if (d.type === 'disconnect') {
      detachPort(port);
    } else if (d.type === 'reconnect') {
      closeUpstream();
      connectUpstream();
    } else if (d.type === 'ping') {
      port.postMessage({
        type: 'status',
        mode: 'shared-worker',
        portCount: ports.size,
        lastEventId,
        connected: Boolean(es && es.readyState === 1),
      });
    }
  };
  port.start?.();

  if (!es) {
    connectUpstream();
  } else if (lastReadyData !== null) {
    // Late-joining tab immediately receives the cached ready payload + live status.
    port.postMessage({
      type: 'sse',
      event: 'ready',
      data: lastReadyData,
      lastEventId,
    });
  }
  broadcastStatus();
};
