import {getTopOpenPopup} from '@imp/components';
import {type PaletteHostAdapter} from './types';

// 1-click `[dev]` rebuild trigger pill & live SSE log-stream popup (`task-4751`).
// Pure ES2022 module mounted from `ui/widgets/palette/index.ts`, routing API calls
// through `PaletteHostAdapter.api(...)` so `--auth-token` & CSRF headers apply cleanly.

interface DevRebuildLogLine {
  seq: number;
  ts_ms: number;
  line: string;
}

interface DevRebuildSnapshot {
  ok: boolean;
  enabled: boolean;
  configured: boolean;
  running: boolean;
  run_id: number;
  status: string;
  exit_code: number | null;
  started_ms: number | null;
  finished_ms: number | null;
  restart_after_rebuild: boolean;
  error: string | null;
  logs: DevRebuildLogLine[];
}

const BTN_ID = 'impDevRebuildBtn';
const POPUP_ID = 'impDevRebuildPopup';
const LOG_ID = 'impDevRebuildLog';
const MAX_RENDERED_LINES = 400;

/** Handle for tearing down the floating `[dev] Rebuild` trigger and live log popup. */
export interface DevRebuildController {
  destroy(): void;
}

/**
 * Probes `GET /api/dev/rebuild/status` and mounts the 1-click `[dev] Rebuild`
 * floating button and SSE live log-stream popup when `[dev]` rebuild is enabled.
 *
 * @param {!PaletteHostAdapter} host Palette host adapter for authenticated API calls.
 * @return {!DevRebuildController} Controller with `destroy()` teardown hook.
 */
export function mountDevRebuildController(host: PaletteHostAdapter): DevRebuildController {
  let destroyed = false;
  let enabled = false;
  let configured = false;
  let running = false;
  let statusText = 'idle';
  let lastExitCode: number | null = null;
  let lastError: string | null = null;
  let restartingNotice = false;
  let seenSeq = 0;
  let lines: string[] = [];
  let es: EventSource | null = null;

  let triggerBtn: HTMLButtonElement | null = null;
  let popupEl: HTMLDivElement | null = null;
  let badgeEl: HTMLSpanElement | null = null;
  let logEl: HTMLPreElement | null = null;
  let runAgainBtn: HTMLButtonElement | null = null;

  const updateUi = (): void => {
    if (triggerBtn) {
      triggerBtn.hidden = !(enabled && configured);
      triggerBtn.dataset.status = statusText;
      triggerBtn.textContent = running ? '[dev] Rebuilding…' : '[dev] Rebuild';
    }
    if (badgeEl) {
      badgeEl.dataset.status = statusText;
      if (running) {
        badgeEl.textContent = 'Rebuilding…';
      } else if (statusText === 'succeeded') {
        badgeEl.textContent = restartingNotice
          ? 'Succeeded — restarting…'
          : 'Succeeded (exit 0)';
      } else if (statusText === 'failed') {
        badgeEl.textContent =
          lastExitCode !== null
            ? `Failed (exit ${lastExitCode})`
            : `Failed${lastError ? `: ${lastError}` : ''}`;
      } else {
        badgeEl.textContent = 'Idle';
      }
    }
    if (runAgainBtn) {
      runAgainBtn.disabled = running || !enabled || !configured;
      runAgainBtn.textContent = running ? 'Running…' : 'Rebuild now';
    }
    if (logEl) {
      logEl.textContent = lines.length
        ? lines.join('\n')
        : running
          ? 'Waiting for build output…'
          : 'No rebuild output yet.';
      logEl.scrollTop = logEl.scrollHeight;
    }
  };

  const appendLine = (seq: number, line: string): void => {
    if (seq > 0 && seq <= seenSeq) return;
    if (seq > seenSeq) seenSeq = seq;
    lines.push(line);
    if (lines.length > MAX_RENDERED_LINES) {
      lines = lines.slice(lines.length - MAX_RENDERED_LINES);
    }
    updateUi();
  };

  const applySnapshot = (snap: DevRebuildSnapshot): void => {
    enabled = !!snap.enabled;
    configured = !!snap.configured;
    running = !!snap.running;
    statusText = snap.status || 'idle';
    lastExitCode = typeof snap.exit_code === 'number' ? snap.exit_code : null;
    lastError = snap.error || null;
    if (Array.isArray(snap.logs)) {
      lines = snap.logs.map((e) => e.line);
      seenSeq = snap.logs.reduce((acc, e) => (e.seq > acc ? e.seq : acc), seenSeq);
    }
    ensureTriggerButton();
    updateUi();
  };

  const closeStream = (): void => {
    if (es) {
      try {
        es.close();
      } catch (_) {}
      es = null;
    }
  };

  const openStream = (): void => {
    if (es || destroyed) return;
    const src = new EventSource('/api/dev/rebuild/stream');
    es = src;
    src.addEventListener('rebuild_snapshot', (ev: Event) => {
      try {
        const snap = JSON.parse((ev as MessageEvent).data) as DevRebuildSnapshot;
        applySnapshot(snap);
      } catch (_) {}
    });
    src.addEventListener('rebuild_start', () => {
      running = true;
      statusText = 'running';
      lastExitCode = null;
      lastError = null;
      restartingNotice = false;
      lines = [];
      updateUi();
    });
    src.addEventListener('rebuild_log', (ev: Event) => {
      try {
        const msg = JSON.parse((ev as MessageEvent).data) as {
          seq?: number;
          line?: string;
        };
        if (typeof msg.line === 'string') {
          appendLine(Number(msg.seq || 0), msg.line);
        }
      } catch (_) {}
    });
    src.addEventListener('rebuild_done', (ev: Event) => {
      try {
        const msg = JSON.parse((ev as MessageEvent).data) as {
          exit_code?: number;
          restarting?: boolean;
        };
        running = false;
        statusText = 'succeeded';
        lastExitCode = typeof msg.exit_code === 'number' ? msg.exit_code : 0;
        lastError = null;
        restartingNotice = !!msg.restarting;
        updateUi();
      } catch (_) {}
    });
    src.addEventListener('rebuild_failed', (ev: Event) => {
      try {
        const msg = JSON.parse((ev as MessageEvent).data) as {
          exit_code?: number | null;
          error?: string | null;
        };
        running = false;
        statusText = 'failed';
        lastExitCode = typeof msg.exit_code === 'number' ? msg.exit_code : null;
        lastError = msg.error || 'rebuild failed';
        restartingNotice = false;
        updateUi();
      } catch (_) {}
    });
  };

  const triggerRebuild = async (): Promise<void> => {
    if (running) return;
    running = true;
    statusText = 'running';
    lastExitCode = null;
    lastError = null;
    restartingNotice = false;
    lines = [];
    updateUi();
    try {
      const res = await host.api('/api/dev/rebuild', {
        body: {},
        skipStateRefresh: true,
      });
      if (!res.ok) {
        if (res.status === 409) {
          // A 409 may come from either an already-running dev rebuild OR a concurrent
          // `/api/upgrade` / `/api/restart` holding `upgrade_lock`; re-check status so
          // the UI does not stay stuck in `running = true` if no rebuild stream fires.
          const stRes = await host
            .api('/api/dev/rebuild/status', { method: 'GET', skipStateRefresh: true })
            .catch(() => null);
          const snap = stRes?.ok
            ? (stRes.data as unknown as DevRebuildSnapshot | undefined)
            : undefined;
          if (snap?.running) {
            applySnapshot(snap);
            return;
          }
        }
        running = false;
        statusText = 'failed';
        lastError = String(
          (res.data as { error?: string } | null | undefined)?.error || `HTTP ${res.status}`,
        );
        appendLine(0, `[error] ${lastError}`);
        updateUi();
      }
    } catch (err) {
      running = false;
      statusText = 'failed';
      lastError = String(err);
      appendLine(0, `[error] ${lastError}`);
      updateUi();
    }
  };

  const closePopup = (restoreFocus = false): void => {
    if (popupEl) {
      popupEl.hidden = true;
    }
    closeStream();
    if (restoreFocus && triggerBtn && triggerBtn.isConnected && !triggerBtn.hidden) {
      triggerBtn.focus({ preventScroll: true });
    }
  };

  const ensurePopup = (): HTMLDivElement => {
    if (popupEl) return popupEl;
    const el = document.createElement('div');
    el.id = POPUP_ID;
    el.className = 'imp-dev-rebuild-popup';
    el.setAttribute('role', 'dialog');
    el.setAttribute('aria-label', 'Dev Rebuild Log Stream');
    el.hidden = true;

    const hdr = document.createElement('div');
    hdr.className = 'imp-dev-rebuild-hdr';

    const titleWrap = document.createElement('div');
    titleWrap.className = 'imp-dev-rebuild-title-wrap';
    const title = document.createElement('strong');
    title.className = 'imp-dev-rebuild-title';
    title.textContent = '[dev] Rebuild';
    const badge = document.createElement('span');
    badge.className = 'imp-dev-rebuild-badge';
    badge.dataset.status = statusText;
    badge.textContent = 'Idle';
    badgeEl = badge;
    titleWrap.append(title, badge);

    const actions = document.createElement('div');
    actions.className = 'imp-dev-rebuild-actions';
    const runBtn = document.createElement('button');
    runBtn.type = 'button';
    runBtn.className = 'imp-dev-rebuild-action-btn';
    runBtn.textContent = 'Rebuild now';
    runBtn.addEventListener('click', () => {
      void triggerRebuild();
    });
    runAgainBtn = runBtn;

    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'imp-dev-rebuild-close-btn';
    closeBtn.setAttribute('aria-label', 'Close rebuild log');
    closeBtn.textContent = '×';
    closeBtn.addEventListener('click', () => closePopup(true));

    actions.append(runBtn, closeBtn);
    hdr.append(titleWrap, actions);

    const pre = document.createElement('pre');
    pre.id = LOG_ID;
    pre.className = 'imp-dev-rebuild-log';
    logEl = pre;

    el.append(hdr, pre);
    document.body.appendChild(el);
    popupEl = el;
    return el;
  };

  const openPopup = (autoTrigger: boolean): void => {
    const el = ensurePopup();
    el.hidden = false;
    openStream();
    updateUi();
    if (autoTrigger && enabled && configured && !running) {
      void triggerRebuild();
    }
  };

  const ensureTriggerButton = (): void => {
    if (!enabled || !configured) {
      if (triggerBtn) triggerBtn.hidden = true;
      return;
    }
    if (!triggerBtn) {
      const btn = document.createElement('button');
      btn.id = BTN_ID;
      btn.type = 'button';
      btn.className = 'imp-dev-rebuild-btn';
      btn.title = 'Trigger [dev] rebuild and stream live build logs';
      btn.textContent = '[dev] Rebuild';
      btn.addEventListener('click', () => {
        openPopup(true);
      });
      document.body.appendChild(btn);
      triggerBtn = btn;
    }
    triggerBtn.hidden = false;
  };

  const onOpenEvent = (ev: Event): void => {
    const detail = (ev as CustomEvent<{ trigger?: boolean }>).detail || {};
    openPopup(detail.trigger !== false);
  };

  const onKeyDown = (ev: KeyboardEvent): void => {
    if (
      ev.key === 'Escape' &&
      !ev.defaultPrevented &&
      popupEl &&
      !popupEl.hidden &&
      !getTopOpenPopup()
    ) {
      ev.preventDefault();
      ev.stopPropagation();
      closePopup(true);
    }
  };

  window.addEventListener('imp:dev-rebuild-open', onOpenEvent);
  document.addEventListener('keydown', onKeyDown);

  void host
    .api('/api/dev/rebuild/status', { method: 'GET', skipStateRefresh: true })
    .then((res) => {
      if (destroyed || !res.ok || !res.data) return;
      applySnapshot(res.data as unknown as DevRebuildSnapshot);
    })
    .catch(() => {});

  return {
    destroy(): void {
      destroyed = true;
      closeStream();
      window.removeEventListener('imp:dev-rebuild-open', onOpenEvent);
      document.removeEventListener('keydown', onKeyDown);
      triggerBtn?.remove();
      popupEl?.remove();
      triggerBtn = null;
      popupEl = null;
    },
  };
}
