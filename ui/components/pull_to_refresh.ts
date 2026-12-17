const PTR_STYLE_ID = 'imp-ptr-css';
const PTR_SVG_NS = 'http://www.w3.org/2000/svg';
const PTR_ARROW_DOWN_PATHS = ['M12 5v14', 'm19 12-7 7-7-7'];
const PTR_REFRESH_PATHS = ['M21 12a9 9 0 1 1-2.64-6.36', 'M21 3v6h-6'];
const PTR_SPINNER_PATHS = ['M21 12a9 9 0 1 1-6.219-8.56'];

const DEFAULT_TRIGGER_PX = 56;
const DEFAULT_MAX_PX = 88;
const DEFAULT_WHEEL_TRIGGER_PX = 120;
const DEFAULT_WHEEL_VISIBLE_MIN_PX = 24;
const DEFAULT_WHEEL_AT_TOP_GRACE_MS = 180;
const DEFAULT_WHEEL_INERTIA_IDLE_MS = 180;
const DEFAULT_COOLDOWN_MS = 150;
const DEFAULT_MIN_REFRESH_MS = 280;
const DEFAULT_SAFETY_TIMEOUT_MS = 12_000;
const DEFAULT_IGNORE_SELECTOR =
  'input, textarea, select, [contenteditable="true"], pre, .imp-md-codeblock';
const DEFAULT_MOUSE_IGNORE_SELECTOR =
  'button, a, label, [role="button"], input, textarea, select, [contenteditable="true"], pre, code, .imp-md-codeblock';

const PTR_CSS = `@layer components {
  .imp-ptr-host {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .imp-ptr-host > .imp-ptr-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overscroll-behavior-y: contain;
    overflow-anchor: none;
    transition: padding-top 0.16s ease;
  }
  .imp-ptr-host.is-ptr-active > .imp-ptr-scroll {
    padding-top: 40px;
  }
  [data-imp-ptr-self="1"] {
    overscroll-behavior-y: contain;
    transition: padding-top 0.16s ease;
  }
  [data-imp-ptr-self="1"].is-ptr-active {
    padding-top: 40px;
  }
  .imp-ptr-sticky-slot {
    position: sticky;
    top: 0;
    left: 0;
    width: 100%;
    height: 0;
    overflow: visible;
    z-index: 8;
    pointer-events: none;
    display: block;
  }
  .imp-ptr {
    position: absolute;
    top: 8px;
    left: 50%;
    transform: translate(-50%, -44px);
    opacity: 0;
    visibility: hidden;
    pointer-events: none;
    z-index: 8;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 5px 12px;
    border-radius: 999px;
    border: 1px solid var(--imp-hairline, var(--bd));
    background: var(--imp-surface-base, var(--surface));
    color: var(--muted);
    font-size: var(--imp-fs-xs, 11.5px);
    font-weight: 600;
    box-shadow: 0 2px 8px color-mix(in srgb, var(--fg) 12%, transparent);
    transition: transform 0.16s ease, opacity 0.16s ease, border-color 0.16s ease, color 0.16s ease, visibility 0s linear 0.16s;
    white-space: nowrap;
  }
  .imp-ptr.is-visible {
    opacity: 1;
    visibility: visible;
    transition: transform 0.16s ease, opacity 0.16s ease, border-color 0.16s ease, color 0.16s ease, visibility 0s linear 0s;
  }
  .imp-ptr.is-ready,
  .imp-ptr.is-refreshing {
    color: var(--accent);
    border-color: var(--accent);
  }
  @keyframes imp-ptr-spin {
    to {
      transform: rotate(360deg);
    }
  }
  .imp-ptr.is-refreshing svg {
    animation: imp-ptr-spin 0.85s linear infinite;
    transform-origin: center;
  }
  .imp-ptr-status {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--imp-fs-xs, 11.5px);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    line-height: 1.3;
    min-width: 0;
  }
  .imp-ptr-status.is-idle {
    height: 0;
    min-height: 0;
    opacity: 0;
    overflow: hidden;
    visibility: hidden;
    pointer-events: none;
  }
  .imp-ptr-status-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
    opacity: 0.75;
    flex-shrink: 0;
  }
  .imp-ptr-status.is-refreshing,
  .imp-ptr-status.is-ready {
    color: var(--accent);
  }
  .imp-ptr-status.is-error {
    color: var(--bad);
  }
  .imp-ptr-status.is-updated .imp-ptr-status-dot {
    background: var(--working);
    opacity: 0.9;
  }
  @media (prefers-reduced-motion: reduce) {
    .imp-ptr,
    .imp-ptr-host > .imp-ptr-scroll,
    [data-imp-ptr-self="1"] {
      transition: none !important;
    }
    .imp-ptr.is-refreshing svg {
      animation: none !important;
    }
  }
}`;

interface PtrSharedState {
  refreshing: boolean;
  pullPx: number;
  source: 'touch' | 'mouse' | 'wheel' | null;
  cooldownUntil: number;
  wheelInertiaLatched: boolean;
  epoch: number;
  lastRefreshedAt: number | null;
  lastError: string | null;
  status: PullToRefreshStatus;
}

interface ActivePtrMount {
  key: string;
  container: HTMLElement;
  scroller: HTMLElement;
  pill: HTMLElement;
  abort: AbortController;
  cancelPendingPull: () => void;
}

const ptrStates = new Map<string, PtrSharedState>();
const activeMounts = new Map<HTMLElement, ActivePtrMount>();
const activePillByKey = new Map<string, HTMLElement>();
let fallbackKeySeq = 0;
let globalListenersBound = false;

function getPtrState(key: string): PtrSharedState {
  let st = ptrStates.get(key);
  if (!st) {
    st = {
      refreshing: false,
      pullPx: 0,
      source: null,
      cooldownUntil: 0,
      wheelInertiaLatched: false,
      epoch: 0,
      lastRefreshedAt: null,
      lastError: null,
      status: 'idle',
    };
    ptrStates.set(key, st);
  }
  return st;
}

function pruneDisconnectedMounts(): void {
  for (const [scroller, entry] of activeMounts) {
    if (!scroller.isConnected) {
      entry.abort.abort();
      activeMounts.delete(scroller);
      if (activePillByKey.get(entry.key) === entry.pill) {
        activePillByKey.delete(entry.key);
      }
    }
  }
}

function ensureGlobalListeners(): void {
  if (globalListenersBound || typeof window === 'undefined' || typeof document === 'undefined') {
    return;
  }
  globalListenersBound = true;
  window.addEventListener('blur', () => {
    pruneDisconnectedMounts();
    for (const entry of activeMounts.values()) entry.cancelPendingPull();
  });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') {
      pruneDisconnectedMounts();
      for (const entry of activeMounts.values()) entry.cancelPendingPull();
    }
  });
}

function makePtrSvg(paths: readonly string[], size = 12): SVGSVGElement {
  const svg = document.createElementNS(PTR_SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of paths) {
    const p = document.createElementNS(PTR_SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

function setPillIconLabel(el: HTMLElement, paths: readonly string[], text: string): void {
  el.textContent = '';
  const span = document.createElement('span');
  span.textContent = text;
  el.append(makePtrSvg(paths), span);
}

function formatRelTime(ms: number): string {
  const impFmt = (window.IMP as { fmtRelTime?: (m: number) => string } | undefined)?.fmtRelTime;
  if (typeof impFmt === 'function') {
    const s = impFmt(ms);
    if (s) return s;
  }
  const sec = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (sec < 10) return 'just now';
  if (sec < 60) return `${sec}s ago`;
  const min = Math.round(sec / 60);
  if (min < 60) return `${min}m ago`;
  const hr = Math.round(min / 60);
  return `${hr}h ago`;
}

function renderStatusElement(
  el: HTMLElement | null | undefined,
  status: PullToRefreshStatus,
  lastRefreshedAt: number | null,
  errorText: string | null,
  labels: { pull: string; ready: string; refreshing: string; idleHint: string },
): void {
  if (!el) return;
  el.classList.add('imp-ptr-status');
  el.classList.remove('is-idle', 'is-pulling', 'is-ready', 'is-refreshing', 'is-updated', 'is-error');
  el.classList.add(`is-${status}`);
  let text: string;
  if (status === 'refreshing') {
    text = `${labels.refreshing}…`;
  } else if (status === 'ready') {
    text = labels.ready;
  } else if (status === 'pulling') {
    text = labels.pull;
  } else if (status === 'error') {
    text = errorText ? `Refresh failed (${errorText})` : 'Refresh failed — pull to retry';
  } else if (lastRefreshedAt !== null) {
    text = `Updated ${formatRelTime(lastRefreshedAt)} · ${labels.idleHint}`;
  } else {
    text = labels.idleHint;
  }
  let dot = el.querySelector<HTMLElement>('.imp-ptr-status-dot');
  let txtEl = el.querySelector<HTMLElement>('.imp-ptr-status-text');
  if (!dot || !txtEl) {
    el.textContent = '';
    dot = document.createElement('span');
    dot.className = 'imp-ptr-status-dot';
    dot.setAttribute('aria-hidden', 'true');
    txtEl = document.createElement('span');
    txtEl.className = 'imp-ptr-status-text';
    el.append(dot, txtEl);
  }
  if (txtEl.textContent !== text) txtEl.textContent = text;
}

function isAtScrollTop(scroller: HTMLElement): boolean {
  if (scroller.scrollTop > 1) return false;
  const phoneStack = scroller.closest<HTMLElement>('.pane-stage-body.is-phone-stack');
  if (phoneStack && phoneStack !== scroller && phoneStack.scrollTop > 1) {
    return false;
  }
  return true;
}

/** Inject shared Pull-to-Refresh component styles into `document.head` once. */
export function ensurePullToRefreshStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(PTR_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = PTR_STYLE_ID;
  style.textContent = PTR_CSS;
  document.head.appendChild(style);
}

/**
 * Create a reusable status badge/line element for Pull-to-Refresh state.
 * @param {string=} initialText Optional initial idle hint text.
 * @return {!HTMLElement} Status element (`role="status"`).
 */
export function createPullToRefreshStatus(initialText = 'Pull to refresh'): HTMLElement {
  ensurePullToRefreshStyles();
  const el = document.createElement('div');
  el.className = 'imp-ptr-status is-idle';
  el.setAttribute('role', 'status');
  el.setAttribute('aria-live', 'polite');
  renderStatusElement(el, 'idle', null, null, {
    pull: 'Pull to refresh',
    ready: 'Release to refresh',
    refreshing: 'Refreshing',
    idleHint: initialText,
  });
  return el;
}

/**
 * Attach latched Pull-to-Refresh (touch drag, optional mouse drag, and desktop wheel overscroll)
 * to a scrollable container and indicator host.
 * @param {!Object} opts Pull-to-refresh attachment options.
 * @return {!Object} Handle exposing `pill`, `triggerRefresh()`, `cancelPendingPull()`, `destroy()`.
 */
export function attachPullToRefresh(opts: PullToRefreshOptions): PullToRefreshHandle {
  ensurePullToRefreshStyles();
  ensureGlobalListeners();
  pruneDisconnectedMounts();

  const existing = activeMounts.get(opts.scroller);
  if (existing) {
    existing.abort.abort();
    activeMounts.delete(opts.scroller);
  }

  const key = opts.key || opts.scroller.dataset.impPtrKey || `ptr:${++fallbackKeySeq}`;
  opts.scroller.dataset.impPtrKey = key;

  const triggerPx = Math.max(24, Number(opts.triggerPx ?? DEFAULT_TRIGGER_PX));
  const maxPx = Math.max(triggerPx, Number(opts.maxPx ?? DEFAULT_MAX_PX));
  const wheelTriggerPx = Math.max(40, Number(opts.wheelTriggerPx ?? DEFAULT_WHEEL_TRIGGER_PX));
  const wheelVisibleMinPx = Math.max(4, Number(opts.wheelVisibleMinPx ?? DEFAULT_WHEEL_VISIBLE_MIN_PX));
  const wheelAtTopGraceMs = Math.max(0, Number(opts.wheelAtTopGraceMs ?? DEFAULT_WHEEL_AT_TOP_GRACE_MS));
  const wheelInertiaIdleMs = Math.max(60, Number(opts.wheelInertiaIdleMs ?? DEFAULT_WHEEL_INERTIA_IDLE_MS));
  const cooldownMs = Math.max(0, Number(opts.cooldownMs ?? DEFAULT_COOLDOWN_MS));
  const minRefreshMs = Math.max(0, Number(opts.minRefreshMs ?? DEFAULT_MIN_REFRESH_MS));
  const timeoutMs = Math.max(1000, Number(opts.timeoutMs ?? DEFAULT_SAFETY_TIMEOUT_MS));
  const ignoreSelector = opts.ignoreSelector || DEFAULT_IGNORE_SELECTOR;
  const mouseIgnoreSelector = opts.ignoreSelector || DEFAULT_MOUSE_IGNORE_SELECTOR;
  const labels = {
    pull: opts.labels?.pull || 'Pull to refresh',
    ready: opts.labels?.ready || 'Release to refresh',
    refreshing: opts.labels?.refreshing || 'Refreshing',
    idleHint: opts.labels?.idleHint || 'Pull to refresh',
  };

  const selfScrolling = opts.container === opts.scroller;
  if (selfScrolling) {
    opts.scroller.dataset.impPtrSelf = '1';
  }

  const findExistingPill = (): HTMLElement | null => {
    if (opts.pillClass) {
      const byCustom = opts.container.querySelector<HTMLElement>(`.${opts.pillClass}`);
      if (byCustom) return byCustom;
    }
    return opts.container.querySelector<HTMLElement>('[data-imp-ptr="1"]');
  };

  let pill = findExistingPill();
  if (!pill) {
    pill = document.createElement('div');
    pill.className = opts.pillClass ? `imp-ptr ${opts.pillClass}` : 'imp-ptr';
    pill.setAttribute('data-imp-ptr', '1');
    pill.setAttribute('aria-live', 'polite');
    if (opts.pillDataset) {
      for (const [dk, dv] of Object.entries(opts.pillDataset)) {
        pill.dataset[dk] = dv;
      }
    }
    if (selfScrolling) {
      let slot = opts.container.querySelector<HTMLElement>(':scope > [data-imp-ptr-slot="1"]');
      if (!slot) {
        slot = document.createElement('div');
        slot.className = 'imp-ptr-sticky-slot';
        slot.dataset.impPtrSlot = '1';
        opts.container.prepend(slot);
      }
      slot.appendChild(pill);
    } else {
      opts.container.appendChild(pill);
    }
  } else {
    pill.classList.add('imp-ptr');
    if (opts.pillClass) pill.classList.add(opts.pillClass);
    if (!pill.dataset.impPtr) pill.dataset.impPtr = '1';
    if (opts.pillDataset) {
      for (const [dk, dv] of Object.entries(opts.pillDataset)) {
        pill.dataset[dk] = dv;
      }
    }
  }

  activePillByKey.set(key, pill);

  const emitStatus = (st: PullToRefreshStatus): void => {
    const shared = getPtrState(key);
    shared.status = st;
    renderStatusElement(opts.statusEl, st, shared.lastRefreshedAt, shared.lastError, labels);
    opts.onStatusChange?.(st, shared.lastRefreshedAt, shared.lastError || undefined);
  };

  const applyPillVisual = (
    targetPill: HTMLElement | null,
    pullPx: number,
    refreshing: boolean,
    wheelMode = false,
  ): void => {
    if (!targetPill) return;
    const visible = refreshing || pullPx > 4;
    const ready = !refreshing && !wheelMode && pullPx >= triggerPx;
    targetPill.classList.toggle('is-visible', visible);
    targetPill.classList.toggle('is-ready', ready);
    targetPill.classList.toggle('is-refreshing', refreshing);
    const activeHost = selfScrolling ? opts.container : targetPill.parentElement;
    activeHost?.classList.toggle('is-ptr-active', visible);
    if (refreshing) {
      targetPill.style.transform = 'translate(-50%, 0px)';
      const pKey = `refreshing:${labels.refreshing}`;
      if (targetPill.dataset.ptrKey !== pKey) {
        targetPill.dataset.ptrKey = pKey;
        setPillIconLabel(targetPill, PTR_SPINNER_PATHS, labels.refreshing);
      }
    } else if (visible) {
      const y = Math.min(24, Math.round(pullPx * 0.36) - 18);
      targetPill.style.transform = `translate(-50%, ${y}px)`;
      const text = ready ? labels.ready : labels.pull;
      const pKey = `${ready ? 'ready' : 'pull'}:${text}`;
      if (targetPill.dataset.ptrKey !== pKey) {
        targetPill.dataset.ptrKey = pKey;
        setPillIconLabel(targetPill, ready ? PTR_REFRESH_PATHS : PTR_ARROW_DOWN_PATHS, text);
      }
    } else {
      targetPill.style.transform = 'translate(-50%, -44px)';
    }
  };

  const livePill = (): HTMLElement => activePillByKey.get(key) || pill!;

  const syncVisualFromShared = (): void => {
    const shared = getPtrState(key);
    const p = livePill();
    if (shared.refreshing) {
      applyPillVisual(p, triggerPx, true);
    } else if (shared.pullPx > 4) {
      applyPillVisual(p, shared.pullPx, false, shared.source === 'wheel');
    } else {
      applyPillVisual(p, 0, false);
    }
    renderStatusElement(opts.statusEl, shared.status, shared.lastRefreshedAt, shared.lastError, labels);
  };

  syncVisualFromShared();

  const triggerRefresh = async (): Promise<void> => {
    const shared = getPtrState(key);
    if (shared.refreshing || opts.disabled?.()) return;
    shared.refreshing = true;
    shared.pullPx = 0;
    shared.source = null;
    shared.lastError = null;
    const startedAt = performance.now();
    const epoch = ++shared.epoch;

    const syncRefreshPills = (active: boolean): void => {
      const lp = activePillByKey.get(key) || null;
      if (active) {
        applyPillVisual(lp, triggerPx, true);
        if (pill && pill !== lp) applyPillVisual(pill, triggerPx, true);
      } else {
        applyPillVisual(lp, 0, false);
        if (pill && pill !== lp) applyPillVisual(pill, 0, false);
      }
    };

    syncRefreshPills(true);
    emitStatus('refreshing');
    let safetyTimer: number | null = null;
    let failedErr: string | null = null;
    try {
      await Promise.race([
        opts.onRefresh(),
        new Promise<void>((_, reject) => {
          safetyTimer = window.setTimeout(() => {
            reject(new Error('Refresh timed out'));
          }, timeoutMs);
        }),
      ]);
    } catch (err) {
      failedErr = err instanceof Error && err.message ? err.message : 'Refresh failed';
    } finally {
      if (safetyTimer !== null) window.clearTimeout(safetyTimer);
      if (shared.epoch === epoch) {
        const remainingMs = minRefreshMs - (performance.now() - startedAt);
        if (remainingMs > 0) {
          await new Promise<void>((resolve) => window.setTimeout(resolve, remainingMs));
        }
        if (shared.epoch === epoch) {
          shared.refreshing = false;
          shared.pullPx = 0;
          shared.source = null;
          shared.cooldownUntil = performance.now() + cooldownMs;
          if (failedErr) {
            shared.lastError = failedErr;
            syncRefreshPills(false);
            emitStatus('error');
          } else {
            shared.lastRefreshedAt = Date.now();
            shared.lastError = null;
            syncRefreshPills(false);
            emitStatus('updated');
          }
        }
      }
    }
  };

  const ac = new AbortController();
  const sig = ac.signal;

  // Defer initial `scrollTop` measurement (`-1` sentinel) so attaching pull-to-refresh during a
  // surface mount never forces a synchronous reflow, while resolving to `mountedAt` if the
  // scroller was already at the top when the first scroll/wheel interaction arrives.
  const mountedAt = Date.now();
  let atTopSince = -1;
  let wheelPullPx = 0;
  let wheelDecayTimer: number | null = null;
  let wheelInertiaTimer: number | null = null;
  let lastWheelAt = 0;
  let wheelStreamCrossedTop = false;

  const bumpWheelInertia = (): void => {
    if (wheelInertiaTimer !== null) window.clearTimeout(wheelInertiaTimer);
    wheelInertiaTimer = window.setTimeout(() => {
      wheelInertiaTimer = null;
      getPtrState(key).wheelInertiaLatched = false;
      wheelStreamCrossedTop = false;
    }, wheelInertiaIdleMs);
  };

  const clearPullProgress = (hideVisual: boolean): void => {
    if (wheelDecayTimer !== null) {
      window.clearTimeout(wheelDecayTimer);
      wheelDecayTimer = null;
    }
    wheelPullPx = 0;
    const shared = getPtrState(key);
    shared.pullPx = 0;
    shared.source = null;
    if (hideVisual && !shared.refreshing) {
      applyPillVisual(livePill(), 0, false);
      emitStatus(shared.lastError ? 'error' : shared.lastRefreshedAt !== null ? 'updated' : 'idle');
    }
  };

  opts.scroller.addEventListener(
    'scroll',
    () => {
      if (!opts.scroller.isConnected) return;
      if (isAtScrollTop(opts.scroller)) {
        if (atTopSince <= 0) {
          atTopSince = Date.now();
          if (lastWheelAt > 0 && performance.now() - lastWheelAt < wheelInertiaIdleMs) {
            wheelStreamCrossedTop = true;
            bumpWheelInertia();
          }
        }
      } else {
        atTopSince = 0;
        wheelStreamCrossedTop = false;
        getPtrState(key).wheelInertiaLatched = false;
      }
    },
    { passive: true, signal: sig },
  );

  opts.scroller.addEventListener(
    'wheel',
    (e: WheelEvent) => {
      if (!opts.scroller.isConnected || opts.disabled?.()) return;
      if (e.ctrlKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) return;
      const shared = getPtrState(key);
      const nowPerf = performance.now();
      lastWheelAt = nowPerf;
      if (e.deltaY < -2) {
        opts.onWheelUp?.();
      }
      if (
        shared.refreshing ||
        nowPerf < shared.cooldownUntil ||
        shared.wheelInertiaLatched ||
        wheelStreamCrossedTop
      ) {
        if (isAtScrollTop(opts.scroller) && e.deltaY < 0) bumpWheelInertia();
        if (wheelPullPx > 0) clearPullProgress(!shared.refreshing);
        return;
      }
      const atTop = isAtScrollTop(opts.scroller);
      if (atTopSince === -1) {
        atTopSince = atTop ? mountedAt : 0;
      }
      if (atTop && e.deltaY < 0) {
        if (atTopSince > 0 && Date.now() - atTopSince >= wheelAtTopGraceMs) {
          wheelPullPx = Math.min(
            Math.max(maxPx + 40, wheelTriggerPx),
            wheelPullPx + Math.abs(e.deltaY),
          );
          if (wheelPullPx >= wheelTriggerPx) {
            clearPullProgress(false);
            shared.wheelInertiaLatched = true;
            bumpWheelInertia();
            void triggerRefresh();
            return;
          }
          if (wheelDecayTimer !== null) window.clearTimeout(wheelDecayTimer);
          wheelDecayTimer = window.setTimeout(() => {
            clearPullProgress(true);
          }, 240);
          if (wheelPullPx > wheelVisibleMinPx) {
            const visPull = Math.max(5, Math.min(maxPx, wheelPullPx * 0.5));
            shared.pullPx = visPull;
            shared.source = 'wheel';
            applyPillVisual(livePill(), visPull, false, true);
            emitStatus('pulling');
          }
        }
      } else if (e.deltaY > 2 && wheelPullPx > 0) {
        clearPullProgress(true);
      }
    },
    { passive: true, signal: sig },
  );

  let touchStartY = 0;
  let touchStartX = 0;
  let touchActive = false;
  let touchPullPx = 0;

  opts.scroller.addEventListener(
    'touchstart',
    (e: TouchEvent) => {
      if (e.touches.length !== 1 || opts.disabled?.()) return;
      const target = e.target as Node | null;
      const elTarget = target instanceof Element ? target : target?.parentElement || null;
      if (elTarget?.closest(ignoreSelector)) {
        touchActive = false;
        return;
      }
      touchStartY = e.touches[0]!.clientY;
      touchStartX = e.touches[0]!.clientX;
      touchActive = true;
      touchPullPx = 0;
      if (!getPtrState(key).refreshing) {
        const shared = getPtrState(key);
        shared.pullPx = 0;
        shared.source = null;
      }
    },
    { passive: false, signal: sig },
  );

  opts.scroller.addEventListener(
    'touchmove',
    (e: TouchEvent) => {
      if (!opts.scroller.isConnected || !touchActive || e.touches.length !== 1) return;
      const shared = getPtrState(key);
      if (shared.refreshing || opts.disabled?.()) return;
      const dy = e.touches[0]!.clientY - touchStartY;
      const dx = e.touches[0]!.clientX - touchStartX;
      if (dy > 3 && Math.abs(dy) > Math.abs(dx) * 1.1) {
        opts.onPullStart?.();
        if (isAtScrollTop(opts.scroller)) {
          touchPullPx = Math.min(maxPx, (dy - 3) * 0.55);
          shared.pullPx = touchPullPx;
          shared.source = 'touch';
          applyPillVisual(livePill(), touchPullPx, false, false);
          emitStatus(touchPullPx >= triggerPx ? 'ready' : 'pulling');
          if (e.cancelable) e.preventDefault();
        }
      } else if (touchPullPx > 0 && dy < -4) {
        touchPullPx = 0;
        clearPullProgress(true);
      }
    },
    { passive: false, signal: sig },
  );

  const endTouch = (): void => {
    if (!touchActive) return;
    touchActive = false;
    const pulled = touchPullPx;
    touchPullPx = 0;
    const shared = getPtrState(key);
    shared.pullPx = 0;
    shared.source = null;
    if (pulled >= triggerPx && !shared.refreshing) {
      void triggerRefresh();
    } else if (!shared.refreshing) {
      applyPillVisual(livePill(), 0, false);
      emitStatus(shared.lastError ? 'error' : shared.lastRefreshedAt !== null ? 'updated' : 'idle');
    }
  };
  opts.scroller.addEventListener('touchend', endTouch, { passive: true, signal: sig });
  opts.scroller.addEventListener('touchcancel', endTouch, { passive: true, signal: sig });

  let mouseStartY = 0;
  let mouseStartX = 0;
  let mouseActive = false;
  let mousePullPx = 0;

  if (opts.mouseDrag) {
    opts.scroller.addEventListener(
      'mousedown',
      (e: MouseEvent) => {
        if (e.button !== 0 || opts.disabled?.() || !isAtScrollTop(opts.scroller)) return;
        const target = e.target as Node | null;
        const elTarget = target instanceof Element ? target : target?.parentElement || null;
        if (elTarget?.closest(mouseIgnoreSelector)) {
          mouseActive = false;
          return;
        }
        mouseStartY = e.clientY;
        mouseStartX = e.clientX;
        mouseActive = true;
        mousePullPx = 0;
      },
      { passive: true, signal: sig },
    );

    window.addEventListener(
      'mousemove',
      (e: MouseEvent) => {
        if (!mouseActive || !opts.scroller.isConnected) return;
        if ((e.buttons & 1) === 0) {
          mouseActive = false;
          mousePullPx = 0;
          if (!getPtrState(key).refreshing) clearPullProgress(true);
          return;
        }
        const shared = getPtrState(key);
        if (shared.refreshing || opts.disabled?.()) return;
        const dy = e.clientY - mouseStartY;
        const dx = e.clientX - mouseStartX;
        if (dy > 6 && Math.abs(dy) > Math.abs(dx) * 1.1 && isAtScrollTop(opts.scroller)) {
          opts.onPullStart?.();
          mousePullPx = Math.min(maxPx, (dy - 6) * 0.55);
          shared.pullPx = mousePullPx;
          shared.source = 'mouse';
          applyPillVisual(livePill(), mousePullPx, false, false);
          emitStatus(mousePullPx >= triggerPx ? 'ready' : 'pulling');
          window.getSelection()?.removeAllRanges();
        } else if (mousePullPx > 0 && dy < 0) {
          mousePullPx = 0;
          clearPullProgress(true);
        }
      },
      { passive: true, signal: sig },
    );

    const endMouse = (): void => {
      if (!mouseActive) return;
      mouseActive = false;
      const pulled = mousePullPx;
      mousePullPx = 0;
      const shared = getPtrState(key);
      shared.pullPx = 0;
      shared.source = null;
      if (pulled >= triggerPx && !shared.refreshing) {
        void triggerRefresh();
      } else if (!shared.refreshing) {
        applyPillVisual(livePill(), 0, false);
        emitStatus(shared.lastError ? 'error' : shared.lastRefreshedAt !== null ? 'updated' : 'idle');
      }
    };
    window.addEventListener('mouseup', endMouse, { passive: true, signal: sig });
  }

  const cancelPendingPull = (): void => {
    if (wheelInertiaTimer !== null) {
      window.clearTimeout(wheelInertiaTimer);
      wheelInertiaTimer = null;
    }
    touchActive = false;
    touchPullPx = 0;
    mouseActive = false;
    mousePullPx = 0;
    wheelStreamCrossedTop = false;
    getPtrState(key).wheelInertiaLatched = false;
    clearPullProgress(true);
  };

  activeMounts.set(opts.scroller, {
    key,
    container: opts.container,
    scroller: opts.scroller,
    pill,
    abort: ac,
    cancelPendingPull,
  });

  sig.addEventListener(
    'abort',
    () => {
      if (wheelDecayTimer !== null) {
        window.clearTimeout(wheelDecayTimer);
        wheelDecayTimer = null;
      }
      if (wheelInertiaTimer !== null) {
        window.clearTimeout(wheelInertiaTimer);
        wheelInertiaTimer = null;
      }
      const shared = getPtrState(key);
      shared.pullPx = 0;
      shared.source = null;
      shared.wheelInertiaLatched = false;
      if (!shared.refreshing) {
        const boundPill = activePillByKey.get(key) || pill;
        if (
          boundPill &&
          (boundPill.classList.contains('is-visible') ||
            boundPill.classList.contains('is-refreshing'))
        ) {
          applyPillVisual(boundPill, 0, false);
        }
      }
      activeMounts.delete(opts.scroller);
    },
    { once: true },
  );

  return {
    pill,
    statusEl: opts.statusEl || null,
    triggerRefresh,
    cancelPendingPull,
    isRefreshing: () => getPtrState(key).refreshing,
    getLastRefreshedAt: () => getPtrState(key).lastRefreshedAt,
    syncStatus: () => {
      const shared = getPtrState(key);
      renderStatusElement(opts.statusEl, shared.status, shared.lastRefreshedAt, shared.lastError, labels);
    },
    destroy: () => {
      ac.abort();
    },
  };
}

/**
 * Reusable `<imp-pull-to-refresh>` Web Component wrapper.
 * Wraps arbitrary scrollable child content or attaches to an explicit `scroller`.
 */
export class ImpPullToRefresh extends HTMLElement {
  private _built = false;
  private _cfg: PullToRefreshElementConfig = {};
  private _handle: PullToRefreshHandle | null = null;
  private _hostEl: HTMLElement | null = null;
  private _scrollEl: HTMLElement | null = null;
  private _statusEl: HTMLElement | null = null;

  connectedCallback(): void {
    ensurePullToRefreshStyles();
    if (!this._built || !this._handle) this.setup();
  }

  disconnectedCallback(): void {
    this._handle?.destroy();
    this._handle = null;
  }

  set config(cfg: PullToRefreshElementConfig) {
    this._cfg = cfg || {};
    this._handle?.destroy();
    this._handle = null;
    this._built = false;
    if (this.isConnected) this.setup();
  }

  get config(): PullToRefreshElementConfig {
    return this._cfg;
  }

  get scrollerEl(): HTMLElement | null {
    return this._scrollEl;
  }

  get statusEl(): HTMLElement | null {
    return this._statusEl;
  }

  get handle(): PullToRefreshHandle | null {
    return this._handle;
  }

  triggerRefresh(): Promise<void> {
    return this._handle ? this._handle.triggerRefresh() : Promise.resolve();
  }

  private setup(): void {
    this._built = true;
    const cfg = this._cfg || {};
    this.classList.add('imp-ptr-host');

    if (cfg.showStatus !== false && (cfg.showStatus || this.hasAttribute('show-status'))) {
      if (!this._statusEl) {
        this._statusEl = createPullToRefreshStatus(
          cfg.labels?.idleHint || this.getAttribute('idle-hint') || 'Pull to refresh',
        );
        this.prepend(this._statusEl);
      }
    }

    let scroll = cfg.scroller || this.querySelector<HTMLElement>(':scope > .imp-ptr-scroll');
    if (!scroll) {
      const existingChildren = Array.from(this.childNodes).filter((n) => n !== this._statusEl);
      scroll = document.createElement('div');
      scroll.className = 'imp-ptr-scroll';
      for (const ch of existingChildren) scroll.appendChild(ch);
      this.appendChild(scroll);
    }
    this._hostEl = this;
    this._scrollEl = scroll;

    const runRefresh = async (): Promise<void> => {
      if (typeof cfg.onRefresh === 'function') {
        await cfg.onRefresh();
        return;
      }
      const waits: Array<Promise<unknown>> = [];
      const ev = new CustomEvent('imp-refresh', {
        bubbles: true,
        cancelable: true,
        detail: {
          waitUntil: (p: Promise<unknown>) => {
            if (p && typeof p.then === 'function') waits.push(p);
          },
        },
      });
      this.dispatchEvent(ev);
      if (waits.length) await Promise.all(waits);
    };

    this._handle = attachPullToRefresh({
      container: this._hostEl,
      scroller: this._scrollEl,
      key: cfg.key || this.getAttribute('key') || undefined,
      statusEl: cfg.statusEl !== undefined ? cfg.statusEl : this._statusEl,
      mouseDrag: cfg.mouseDrag ?? this.hasAttribute('mouse-drag'),
      labels: cfg.labels,
      onPullStart: cfg.onPullStart,
      onWheelUp: cfg.onWheelUp,
      onRefresh: runRefresh,
      onStatusChange: cfg.onStatusChange,
    });
  }
}

/**
 * Create a `<imp-pull-to-refresh>` custom element configured with `cfg`.
 * @param {!Object=} cfg Optional Pull-to-Refresh element configuration.
 * @return {!ImpPullToRefresh} Configured `<imp-pull-to-refresh>` element.
 */
export function createPullToRefresh(cfg: PullToRefreshElementConfig = {}): ImpPullToRefresh {
  const el = document.createElement('imp-pull-to-refresh') as ImpPullToRefresh;
  el.config = cfg;
  return el;
}
