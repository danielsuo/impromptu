/**
 * Browser SSE Multiplexer client & viewer presence heartbeat (`/core/sse_mux/index.js`).
 * Connects tabs through `/sse_mux_worker.js` (`SharedWorker`) so multiple open tabs
 * share a single `/api/events` upstream stream, with automatic fallback to direct
 * single-tab `EventSource` when `SharedWorker` is unavailable.
 */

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

/** Diagnostic snapshot of the active SSE multiplexer connection. */
export interface SseMuxStatus {
  readonly mode: 'shared-worker' | 'direct';
  readonly clientId: string;
  readonly portCount: number;
  readonly resyncCount: number;
  readonly lastEventId: string;
  readonly connected: boolean;
}

/** Callbacks invoked for incoming multiplexed SSE events. */
export interface SseMuxHandlers {
  readonly onEvent: (event: string, data: string, lastEventId: string) => void;
  readonly onClosed?: () => void;
  readonly onStatus?: (status: SseMuxStatus) => void;
  readonly postPresence?: (
    payload: Record<string, unknown>,
    keepalive: boolean,
  ) => void;
  readonly disableSharedWorker?: boolean;
}

/** Active SSE multiplexer handle returned by `connectSseMux`. */
export interface SseMuxHandle {
  readonly close: () => void;
  readonly status: () => SseMuxStatus;
  readonly sendPresence: (active: boolean, reason: string) => void;
}

function makeClientId(): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 12)
      : Math.random().toString(36).slice(2, 12);
  return `tab-${rand}`;
}

/** Generates a per-submission `send_dedupe` idempotency key for `POST /api/reply`. */
export function makeSendDedupeKey(prefix = 'reply'): string {
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '').slice(0, 16)
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}-${rand}`;
}

const activeSharedWorkers = new Set<SharedWorker>();

/**
 * Connects to `/api/events` via `SharedWorker` (`/sse_mux_worker.js`) with graceful
 * fallback to direct `EventSource`, and manages viewer presence heartbeats to `POST /api/presence`.
 */
export function connectSseMux(handlers: SseMuxHandlers): SseMuxHandle {
  const clientId = makeClientId();
  let mode: 'shared-worker' | 'direct' = 'direct';
  let portCount = 1;
  let resyncCount = 0;
  let lastEventId = '';
  let connected = false;
  let closed = false;

  let sharedWorkerRef: SharedWorker | null = null;
  let workerPort: MessagePort | null = null;
  let directEs: EventSource | null = null;
  let presenceTimer: ReturnType<typeof setInterval> | null = null;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let workerWatchdog: ReturnType<typeof setInterval> | null = null;
  let pendingPingTimeout: ReturnType<typeof setTimeout> | null = null;

  const getStatus = (): SseMuxStatus => ({
    mode,
    clientId,
    portCount,
    resyncCount,
    lastEventId,
    connected,
  });

  const emitStatus = (): void => {
    handlers.onStatus?.(getStatus());
  };

  const postPresence = (
    active: boolean,
    reason: string,
    keepalive = false,
  ): void => {
    if (!handlers.postPresence) return;
    const visible =
      typeof document !== 'undefined'
        ? document.visibilityState === 'visible'
        : active;
    handlers.postPresence(
      {
        client_id: clientId,
        active,
        visible: active ? visible : false,
        tab_count: active ? 1 : 0,
        reason,
      },
      keepalive,
    );
  };

  const dispatchSseEvent = (
    eventName: string,
    data: string,
    evId: string,
  ): void => {
    const idChanged = Boolean(evId && evId !== lastEventId);
    if (evId) lastEventId = evId;
    if (eventName === 'resync') {
      resyncCount += 1;
      if (typeof window !== 'undefined') {
        let d: Record<string, unknown> = {};
        try {
          d = JSON.parse(data || '{}') as Record<string, unknown>;
        } catch {
          // Ignore malformed resync payload.
        }
        window.dispatchEvent(new CustomEvent('imp-store-resync', {detail: d}));
      }
      emitStatus();
    } else if (eventName === 'ready') {
      connected = true;
      emitStatus();
    } else if (idChanged) {
      emitStatus();
    }
    handlers.onEvent(eventName, data, lastEventId);
  };

  const releaseSharedWorker = (): void => {
    if (sharedWorkerRef) {
      activeSharedWorkers.delete(sharedWorkerRef);
      sharedWorkerRef = null;
    }
  };

  const stopWorkerWatchdog = (): void => {
    if (workerWatchdog) {
      clearInterval(workerWatchdog);
      workerWatchdog = null;
    }
    if (pendingPingTimeout) {
      clearTimeout(pendingPingTimeout);
      pendingPingTimeout = null;
    }
  };

  const startDirectFallback = (): void => {
    if (closed || directEs) return;
    stopWorkerWatchdog();
    releaseSharedWorker();
    if (workerPort) {
      try {
        workerPort.postMessage({type: 'disconnect'});
        workerPort.close();
      } catch {
        // Ignore teardown errors when falling back.
      }
      workerPort = null;
    }
    mode = 'direct';
    portCount = 1;
    const qs = lastEventId ? `?since=${encodeURIComponent(lastEventId)}` : '';
    const es = new EventSource(`/api/events${qs}`);
    directEs = es;
    es.onopen = () => {
      connected = true;
      emitStatus();
    };
    for (const eventName of FORWARDED_EVENTS) {
      es.addEventListener(eventName, (ev: Event) => {
        const mev = ev as MessageEvent<string>;
        dispatchSseEvent(eventName, mev.data, mev.lastEventId || '');
      });
    }
    es.onerror = () => {
      if (es.readyState === 2) {
        connected = false;
        directEs = null;
        emitStatus();
        handlers.onClosed?.();
      }
    };
    emitStatus();
  };

  // Prefer SharedWorker multiplexing across tabs; fall back cleanly if unavailable or blocked.
  const canUseSharedWorker =
    typeof SharedWorker === 'function' && !handlers.disableSharedWorker;

  if (canUseSharedWorker) {
    try {
      const uiVer =
        typeof document !== 'undefined'
          ? document
              .querySelector('meta[name="store-ui-version"]')
              ?.getAttribute('content')
              ?.trim() || ''
          : '';
      const workerUrl = uiVer
        ? `/sse_mux_worker.js?v=${encodeURIComponent(uiVer)}`
        : '/sse_mux_worker.js';
      const worker = new SharedWorker(workerUrl, {
        name: 'imp-sse-mux-v1',
      });
      sharedWorkerRef = worker;
      activeSharedWorkers.add(worker);
      let workerAcked = false;
      worker.onerror = () => {
        if (!closed) startDirectFallback();
      };
      const port = worker.port;
      workerPort = port;
      mode = 'shared-worker';
      port.onmessage = (ev: MessageEvent) => {
        if (closed) return;
        workerAcked = true;
        if (fallbackTimer) {
          clearTimeout(fallbackTimer);
          fallbackTimer = null;
        }
        if (pendingPingTimeout) {
          clearTimeout(pendingPingTimeout);
          pendingPingTimeout = null;
        }
        const msg = (ev.data || {}) as {
          type?: string;
          event?: string;
          data?: string;
          lastEventId?: string;
          portCount?: number;
          connected?: boolean;
        };
        if (msg.type === 'status') {
          if (typeof msg.portCount === 'number') portCount = msg.portCount;
          if (typeof msg.lastEventId === 'string' && msg.lastEventId) {
            lastEventId = msg.lastEventId;
          }
          connected = Boolean(msg.connected);
          emitStatus();
        } else if (msg.type === 'sse' && msg.event) {
          dispatchSseEvent(msg.event, msg.data || '', msg.lastEventId || '');
        } else if (msg.type === 'sse_closed') {
          connected = false;
          emitStatus();
          handlers.onClosed?.();
        }
      };
      port.start();
      port.postMessage({type: 'ping'});
      fallbackTimer = setTimeout(() => {
        fallbackTimer = null;
        if (!workerAcked && !closed) startDirectFallback();
      }, 1500);
      workerWatchdog = setInterval(() => {
        if (closed || !workerPort || directEs || pendingPingTimeout) return;
        try {
          workerPort.postMessage({type: 'ping'});
          pendingPingTimeout = setTimeout(() => {
            pendingPingTimeout = null;
            if (!closed && mode === 'shared-worker') startDirectFallback();
          }, 800);
        } catch {
          startDirectFallback();
        }
      }, 1500);
      emitStatus();
    } catch {
      startDirectFallback();
    }
  } else {
    startDirectFallback();
  }

  // Browser viewer presence heartbeat lifecycle.
  const onVis = (): void => {
    const visible =
      typeof document !== 'undefined'
        ? document.visibilityState === 'visible'
        : true;
    postPresence(visible, visible ? 'visible' : 'hidden');
  };
  const onFocus = (): void => postPresence(true, 'focus');
  const onPageHide = (): void => {
    if (workerPort) {
      try {
        workerPort.postMessage({type: 'disconnect'});
      } catch {
        // Ignore disconnect error on unload.
      }
    }
    postPresence(false, 'pagehide', true);
  };
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVis);
  }
  if (typeof window !== 'undefined') {
    window.addEventListener('focus', onFocus);
    window.addEventListener('pagehide', onPageHide);
  }
  const initiallyVisible =
    typeof document === 'undefined' ? true : document.visibilityState === 'visible';
  postPresence(initiallyVisible, 'connect');
  presenceTimer = setInterval(() => {
    if (closed) return;
    const visible =
      typeof document !== 'undefined'
        ? document.visibilityState === 'visible'
        : true;
    if (visible) postPresence(true, 'heartbeat');
  }, 30_000);

  return {
    close(): void {
      if (closed) return;
      closed = true;
      if (fallbackTimer) {
        clearTimeout(fallbackTimer);
        fallbackTimer = null;
      }
      stopWorkerWatchdog();
      if (presenceTimer) {
        clearInterval(presenceTimer);
        presenceTimer = null;
      }
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVis);
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('focus', onFocus);
        window.removeEventListener('pagehide', onPageHide);
      }
      if (workerPort) {
        try {
          workerPort.postMessage({type: 'disconnect'});
          workerPort.close();
        } catch {
          // Ignore close errors.
        }
        workerPort = null;
      }
      releaseSharedWorker();
      if (directEs) {
        try {
          directEs.close();
        } catch {
          // Ignore close errors.
        }
        directEs = null;
      }
    },
    status: getStatus,
    sendPresence: (active, reason) => postPresence(active, reason),
  };
}

/**
 * Returns an `EventSource`-compatible wrapper backed by `connectSseMux` (`SharedWorker`
 * with direct `EventSource` fallback) and publishes live diagnostics via `onStatus`.
 */
export function openMuxEventSource(opts?: {
  disableSharedWorker?: boolean;
  onStatus?: (status: SseMuxStatus) => void;
  postPresence?: (payload: Record<string, unknown>, keepalive: boolean) => void;
}): EventSource {
  const listeners = new Map<string, Set<EventListener>>();
  const buffered: Array<{event: string; data: string; lastEventId: string}> =
    [];
  let readyState = 0; // CONNECTING
  let onerrorHandler: ((ev: Event) => unknown) | null = null;
  let closed = false;

  const dispatchToListeners = (
    event: string,
    data: string,
    lastEventId: string,
  ): void => {
    const set = listeners.get(event);
    if (!set || set.size === 0) return;
    const mev = new MessageEvent(event, {data, lastEventId});
    for (const fn of Array.from(set)) {
      try {
        fn.call(wrapper, mev);
      } catch {
        // Isolate individual listener failures.
      }
    }
  };

  const handle = connectSseMux({
    disableSharedWorker: opts?.disableSharedWorker,
    postPresence: opts?.postPresence,
    onEvent(event, data, lastEventId) {
      if (closed) return;
      readyState = 1; // OPEN
      if (listeners.has(event)) {
        dispatchToListeners(event, data, lastEventId);
      } else if (event === 'ready' || event === 'resync') {
        buffered.push({event, data, lastEventId});
      }
    },
    onClosed() {
      if (closed) return;
      readyState = 2; // CLOSED
      if (typeof onerrorHandler === 'function') {
        onerrorHandler(new Event('error'));
      }
    },
    onStatus(st) {
      opts?.onStatus?.(st);
      if (st.connected && !closed) readyState = 1;
    },
  });

  opts?.onStatus?.(handle.status());

  const wrapper = {
    get readyState() {
      return readyState;
    },
    get onerror() {
      return onerrorHandler;
    },
    set onerror(fn: ((ev: Event) => unknown) | null) {
      onerrorHandler = fn;
    },
    addEventListener(type: string, fn: EventListener) {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(fn);
      // Replay any buffered `ready`/`resync` frame received before listener registration.
      for (let i = buffered.length - 1; i >= 0; i -= 1) {
        if (buffered[i].event === type) {
          const item = buffered.splice(i, 1)[0];
          dispatchToListeners(item.event, item.data, item.lastEventId);
        }
      }
    },
    removeEventListener(type: string, fn: EventListener) {
      listeners.get(type)?.delete(fn);
    },
    close() {
      if (closed) return;
      closed = true;
      readyState = 2;
      handle.close();
    },
  };

  return wrapper as unknown as EventSource;
}
