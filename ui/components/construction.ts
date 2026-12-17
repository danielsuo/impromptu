import {
  animateEnter,
  animateFlip,
  cancelMotion,
  prefersReducedMotion,
  type MotionFlipOpts,
  type MotionResult,
} from './motion';

/** Ordered lifecycle stages for Construction Mode choreography. */
export type ConstructionStage = 'shell' | 'skeleton' | 'controls' | 'live';

/** Door reversibility marker used during the `controls` construction stage. */
export type ConstructionDoorKind = 'two-way' | 'one-way';

/** Descriptor for a keyed element reconciled by `reconcileConstructionTree`. */
export interface ConstructionKeyedItem<T extends HTMLElement = HTMLElement> {
  key: string;
  create: () => T;
  update?: (el: T, isNew: boolean) => void;
  stage?: ConstructionStage;
  door?: ConstructionDoorKind;
  delayMs?: number;
  onEnter?: (el: T) => void;
}

/** Options controlling `reconcileConstructionTree`. */
export interface ReconcileConstructionOpts {
  defaultStage?: ConstructionStage;
  staggerMs?: number;
  maxStaggerItems?: number;
  animate?: boolean;
  door?: ConstructionDoorKind;
}

/** Result returned by `reconcileConstructionTree`. */
export interface ReconcileConstructionResult {
  elements: HTMLElement[];
  inserted: HTMLElement[];
  retained: HTMLElement[];
  removed: HTMLElement[];
}

/** Options controlling `animateConstructionStage`. */
export interface ConstructionStageOpts {
  durationMs?: number;
  delayMs?: number;
  door?: ConstructionDoorKind;
  crossFade?: boolean;
}

/** Public construction mode helper API exposed on `IMP_COMPONENTS.construction`. */
export interface ImpConstructionApi {
  isEnabled: () => boolean;
  setEnabled: (enabled: boolean, opts?: { persistLocal?: boolean }) => boolean;
  syncFromConfig: (enabled: unknown) => boolean;
  shouldAnimate: (target?: Element | null) => boolean;
  ensureStyles: () => void;
  reconcile: <T extends HTMLElement = HTMLElement>(
    parent: HTMLElement,
    items: ReadonlyArray<ConstructionKeyedItem<T>>,
    opts?: ReconcileConstructionOpts,
  ) => ReconcileConstructionResult;
  animateStage: (
    el: HTMLElement | null | undefined,
    stage: ConstructionStage,
    opts?: ConstructionStageOpts,
  ) => Promise<MotionResult>;
  animateFlip: (
    elements: HTMLElement | readonly HTMLElement[],
    mutate: () => void,
    opts?: MotionFlipOpts,
  ) => Promise<MotionResult>;
  cancel: (el: HTMLElement | null | undefined) => void;
}

const CONSTRUCTION_STYLE_ID = 'imp-construction-css';
const CONSTRUCTION_STORAGE_KEY = 'imp_construction_mode';
const MAX_STAGE_DURATION_MS = 220;
const MAX_STAGGER_DELAY_MS = 120;

let constructionConfigDefault = true;

/** Layer-2 stylesheet for staged Construction Mode indicators and reduced-motion opt-outs. */
export const CONSTRUCTION_CSS = `@layer components {
  html:not([data-construction-mode="0"]):not([data-motion-reduced="1"]) [data-build-stage="shell"].imp-build-shell {
    outline: 1px dashed color-mix(in oklch, var(--accent) 48%, transparent);
    outline-offset: -1px;
  }
  html:not([data-construction-mode="0"]):not([data-motion-reduced="1"]) [data-build-stage="skeleton"].imp-build-skeleton {
    opacity: 0.96;
  }
  html:not([data-construction-mode="0"]):not([data-motion-reduced="1"]) [data-build-stage="controls"].imp-build-controls {
    box-shadow: 0 0 0 1px color-mix(in oklch, var(--accent) 34%, transparent);
    border-radius: var(--imp-radius-sm, 6px);
  }
  html:not([data-construction-mode="0"]):not([data-motion-reduced="1"]) [data-build-stage="controls"][data-build-door="one-way"].imp-build-controls {
    box-shadow: 0 0 0 1px color-mix(in oklch, var(--warn) 44%, transparent);
  }
  html[data-construction-mode="0"] [data-build-stage],
  html[data-motion-reduced="1"] [data-build-stage] {
    outline: none;
    box-shadow: none;
    transition: none;
  }
  @media (prefers-reduced-motion: reduce) {
    html [data-build-stage].imp-build-shell,
    html [data-build-stage].imp-build-controls,
    [data-build-stage] {
      outline: none;
      box-shadow: none;
      transition: none;
    }
  }
}`;

/** Inject Construction Mode CSS styles once into `document.head`. */
export function ensureConstructionStyles(): void {
  if (
    typeof document === 'undefined' ||
    document.getElementById(CONSTRUCTION_STYLE_ID)
  ) {
    return;
  }
  const style = document.createElement('style');
  style.id = CONSTRUCTION_STYLE_ID;
  style.textContent = CONSTRUCTION_CSS;
  document.head.appendChild(style);
}

/**
 * Read the browser-local Construction Mode override from `localStorage`.
 * @return {?boolean} Stored boolean override or `null` if unset.
 */
function readLocalConstructionPreference(): boolean | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    const raw = window.localStorage.getItem(CONSTRUCTION_STORAGE_KEY);
    if (raw === '0' || raw === 'false') return false;
    if (raw === '1' || raw === 'true') return true;
    return null;
  } catch {
    return null;
  }
}

/**
 * Reflect the active Construction Mode state onto `<html data-construction-mode>`.
 * @param {boolean} enabled Whether Construction Mode is enabled.
 */
function applyConstructionDataset(enabled: boolean): void {
  if (typeof document === 'undefined' || !document.documentElement) return;
  document.documentElement.dataset.constructionMode = enabled ? '1' : '0';
}

/**
 * Return true when Construction Mode is enabled (default ON unless opted out).
 * @return {boolean} Active Construction Mode flag.
 */
export function isConstructionModeEnabled(): boolean {
  if (typeof document !== 'undefined' && document.documentElement) {
    const raw = document.documentElement.dataset.constructionMode;
    if (raw === '0') return false;
    if (raw === '1') return true;
  }
  const local = readLocalConstructionPreference();
  if (local !== null) return local;
  return constructionConfigDefault;
}

/**
 * Toggle Construction Mode on/off and emit `imp-construction-mode-change`.
 * @param {boolean} enabled Desired enabled state.
 * @param {!Object=} opts Persistence options.
 * @return {boolean} Resulting enabled state.
 */
export function setConstructionModeEnabled(
  enabled: boolean,
  opts: { persistLocal?: boolean } = {},
): boolean {
  const next = Boolean(enabled);
  applyConstructionDataset(next);
  if (opts.persistLocal !== false) {
    try {
      if (typeof window !== 'undefined' && window.localStorage) {
        window.localStorage.setItem(CONSTRUCTION_STORAGE_KEY, next ? '1' : '0');
      }
    } catch {
      // Ignore storage access errors in restricted frames.
    }
  }
  if (typeof window !== 'undefined' && typeof CustomEvent === 'function') {
    window.dispatchEvent(
      new CustomEvent('imp-construction-mode-change', { detail: { enabled: next } }),
    );
  }
  return next;
}

/**
 * Sync the `[ui].construction_mode` server default without overriding an
 * explicit per-browser `localStorage` preference.
 * @param {*} enabled Server `[ui].construction_mode` boolean value.
 * @return {boolean} Effective Construction Mode state.
 */
export function syncConstructionModeFromConfig(enabled: unknown): boolean {
  if (typeof enabled === 'boolean') {
    constructionConfigDefault = enabled;
  }
  const local = readLocalConstructionPreference();
  if (typeof enabled === 'boolean' && local === null) {
    applyConstructionDataset(enabled);
  } else if (
    typeof document !== 'undefined' &&
    document.documentElement &&
    !document.documentElement.dataset.constructionMode
  ) {
    applyConstructionDataset(local ?? constructionConfigDefault);
  }
  return isConstructionModeEnabled();
}

/**
 * Return true when construction animations should run for `target`.
 * @param {?Element=} target Optional target element to check for instant motion gates.
 * @return {boolean} True when construction choreography should animate.
 */
export function shouldAnimateConstruction(target?: Element | null): boolean {
  if (!isConstructionModeEnabled() || prefersReducedMotion()) return false;
  if (target && target.closest('[data-motion-gate="instant"]')) return false;
  return true;
}

/**
 * Clamp a construction stage duration into `[1, MAX_STAGE_DURATION_MS]`.
 * @param {number|undefined} raw Requested duration in ms.
 * @param {number} fallback Default duration in ms.
 * @return {number} Clamped duration in ms.
 */
function clampDuration(raw: number | undefined, fallback: number): number {
  const n = typeof raw === 'number' && Number.isFinite(raw) ? raw : fallback;
  return Math.max(1, Math.min(MAX_STAGE_DURATION_MS, n));
}

/**
 * Clamp a construction stagger delay into `[0, MAX_STAGGER_DELAY_MS]`.
 * @param {number|undefined} raw Requested delay in ms.
 * @return {number} Clamped delay in ms.
 */
function clampDelay(raw: number | undefined): number {
  const n = typeof raw === 'number' && Number.isFinite(raw) ? raw : 0;
  return Math.max(0, Math.min(MAX_STAGGER_DELAY_MS, n));
}

/**
 * Remove transient stage classes from `el`.
 * @param {!HTMLElement} el Target element.
 */
function clearBuildStageClasses(el: HTMLElement): void {
  el.classList.remove('imp-build-shell', 'imp-build-skeleton', 'imp-build-controls');
}

/**
 * Apply one of the 4 construction stages (`shell -> skeleton -> controls -> live`)
 * capped at `<= 220ms`, settling immediately when Construction Mode is off or
 * `prefersReducedMotion()` is active.
 * @param {?HTMLElement=} el Target element.
 * @param {string} stage Construction stage identifier.
 * @param {!Object=} opts Timing and door options.
 * @return {!Promise<!MotionResult>} Motion completion promise.
 */
export function animateConstructionStage(
  el: HTMLElement | null | undefined,
  stage: ConstructionStage,
  opts: ConstructionStageOpts = {},
): Promise<MotionResult> {
  if (!el) return Promise.resolve({ finished: true, cancelled: false });
  ensureConstructionStyles();
  clearBuildStageClasses(el);
  if (opts.door) {
    el.dataset.buildDoor = opts.door;
  }

  if (!shouldAnimateConstruction(el)) {
    el.dataset.buildStage = stage === 'skeleton' ? 'skeleton' : 'live';
    return Promise.resolve({ finished: true, cancelled: false });
  }

  const delayMs = clampDelay(opts.delayMs);

  if (stage === 'shell') {
    el.classList.add('imp-build-shell');
    el.dataset.buildStage = 'shell';
    return animateEnter(el, 'fade', {
      durationMs: clampDuration(opts.durationMs, 130),
      delayMs,
    }).then((res) => {
      if (!res.cancelled && el.dataset.buildStage === 'shell') {
        el.classList.remove('imp-build-shell');
        el.dataset.buildStage = 'live';
      }
      return res;
    });
  }

  if (stage === 'skeleton') {
    el.classList.add('imp-build-skeleton');
    el.dataset.buildStage = 'skeleton';
    return animateEnter(el, 'item', {
      durationMs: clampDuration(opts.durationMs, 160),
      delayMs,
    });
  }

  if (stage === 'controls') {
    el.classList.add('imp-build-controls');
    el.dataset.buildStage = 'controls';
    return animateEnter(el, 'pop', {
      durationMs: clampDuration(opts.durationMs, 160),
      delayMs,
      direction: 'up',
      distancePx: 6,
    }).then((res) => {
      if (!res.cancelled && el.dataset.buildStage === 'controls') {
        el.classList.remove('imp-build-controls');
        el.dataset.buildStage = 'live';
      }
      return res;
    });
  }

  el.dataset.buildStage = 'live';
  if (opts.crossFade) {
    return animateEnter(el, 'fade', {
      durationMs: clampDuration(opts.durationMs, 150),
      delayMs,
    });
  }
  return Promise.resolve({ finished: true, cancelled: false });
}

/**
 * Keyed `data-build-key` DOM reconciler: preserves existing keyed elements in
 * place without re-animating them, removes stale keyed nodes, and stages only
 * newly inserted elements through `animateConstructionStage`.
 * @param {!HTMLElement} parent Parent container element.
 * @param {!Array<!ConstructionKeyedItem>} items Desired keyed item descriptors.
 * @param {!Object=} opts Reconciliation options.
 * @return {!ReconcileConstructionResult} Reconciled element lists.
 */
export function reconcileConstructionTree<T extends HTMLElement = HTMLElement>(
  parent: HTMLElement,
  items: ReadonlyArray<ConstructionKeyedItem<T>>,
  opts: ReconcileConstructionOpts = {},
): ReconcileConstructionResult {
  ensureConstructionStyles();
  const existingByKey = new Map<string, HTMLElement>();
  for (const child of Array.from(parent.children)) {
    if (child instanceof HTMLElement && child.dataset.buildKey) {
      existingByKey.set(child.dataset.buildKey, child);
    }
  }

  const elements: HTMLElement[] = [];
  const inserted: HTMLElement[] = [];
  const retained: HTMLElement[] = [];
  const usedKeys = new Set<string>();

  for (const item of items) {
    usedKeys.add(item.key);
    const prev = existingByKey.get(item.key) as T | undefined;
    if (prev) {
      prev.dataset.buildKey = item.key;
      item.update?.(prev, false);
      elements.push(prev);
      retained.push(prev);
    } else {
      const next = item.create();
      next.dataset.buildKey = item.key;
      item.update?.(next, true);
      elements.push(next);
      inserted.push(next);
    }
  }

  const removed: HTMLElement[] = [];
  for (const [k, el] of existingByKey.entries()) {
    if (!usedKeys.has(k)) removed.push(el);
  }

  const targetSet = new Set<Node>(elements);
  for (const child of Array.from(parent.childNodes)) {
    if (!targetSet.has(child)) parent.removeChild(child);
  }
  for (let i = 0; i < elements.length; i++) {
    const want = elements[i];
    const atIdx = parent.children[i];
    if (atIdx !== want) {
      parent.insertBefore(want, atIdx ?? null);
    }
  }

  const shouldRunAnim = opts.animate !== false;
  const staggerMs = typeof opts.staggerMs === 'number' ? Math.max(0, opts.staggerMs) : 20;
  const maxStagger = typeof opts.maxStaggerItems === 'number' ? Math.max(0, opts.maxStaggerItems) : 5;
  const insertedSet = new Set(inserted);
  let insertOrd = 0;

  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const el = elements[i] as T;
    if (!insertedSet.has(el)) continue;
    if (shouldRunAnim) {
      const delayMs =
        typeof item.delayMs === 'number'
          ? item.delayMs
          : Math.min(insertOrd, maxStagger) * staggerMs;
      void animateConstructionStage(el, item.stage ?? opts.defaultStage ?? 'controls', {
        delayMs,
        door: item.door ?? opts.door,
      });
    } else if (!el.dataset.buildStage) {
      el.dataset.buildStage = 'live';
    }
    item.onEnter?.(el);
    insertOrd += 1;
  }

  return { elements, inserted, retained, removed };
}

/**
 * Compositor-only FLIP transition gated by `shouldAnimateConstruction()`.
 * @param {!HTMLElement|!Array<!HTMLElement>} elements Elements to FLIP.
 * @param {function(): void} mutate Synchronous DOM mutation callback.
 * @param {!Object=} opts FLIP timing options.
 * @return {!Promise<!MotionResult>} Motion completion promise.
 */
export function animateConstructionFlip(
  elements: HTMLElement | readonly HTMLElement[],
  mutate: () => void,
  opts: MotionFlipOpts = {},
): Promise<MotionResult> {
  if (!shouldAnimateConstruction()) {
    mutate();
    return Promise.resolve({ finished: true, cancelled: false });
  }
  return animateFlip(elements, mutate, {
    durationMs: clampDuration(opts.durationMs, 130),
    scale: opts.scale ?? false,
    easing: opts.easing,
  });
}

/** Public Construction Mode API exposed on `IMP_COMPONENTS.construction`. */
export const IMP_CONSTRUCTION: ImpConstructionApi = {
  isEnabled: isConstructionModeEnabled,
  setEnabled: setConstructionModeEnabled,
  syncFromConfig: syncConstructionModeFromConfig,
  shouldAnimate: shouldAnimateConstruction,
  ensureStyles: ensureConstructionStyles,
  reconcile: reconcileConstructionTree,
  animateStage: animateConstructionStage,
  animateFlip: animateConstructionFlip,
  cancel: cancelMotion,
};
