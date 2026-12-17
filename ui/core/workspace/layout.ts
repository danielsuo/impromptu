import { prefersReducedMotion } from '@imp/motion';
import type {
  ChromeMode,
  CollapseMode,
  PaneSurface,
  PaneSvgKind,
  SavedDraft,
  WorkspaceHostAdapter,
  WorkspaceState,
} from './types';

/** Parses an untrusted `chrome` spec value into a typed `ChromeMode` or `null`. */
export function parseChromeMode(raw: unknown): ChromeMode | null {
  if (typeof raw !== 'string') return null;
  const v = raw.trim();
  return v === 'pane' || v === 'window' || v === 'none' ? v : null;
}

/** Parses an untrusted `surface` spec value into a typed `PaneSurface` or `null`. */
export function parsePaneSurface(raw: unknown): PaneSurface | null {
  if (typeof raw !== 'string') return null;
  const v = raw.trim();
  return v === 'canvas' || v === 'low' || v === 'base' || v === 'high' ? v : null;
}

/** Resolves effective pane chrome (pane override -> window param -> `'pane'`). */
export function resolvePaneChrome(
  pane: Pick<TmuxPane, 'spec'> | null | undefined,
  win?: Pick<TmuxWindowRef, 'params'> | null,
): ChromeMode {
  return parseChromeMode(pane?.spec?.chrome) ?? parseChromeMode(win?.params?.chrome) ?? 'pane';
}

/** Resolves optional tonal surface step declared in `pane.spec.surface`. */
export function resolvePaneSurface(
  pane: Pick<TmuxPane, 'spec'> | null | undefined,
): PaneSurface | null {
  return parsePaneSurface(pane?.spec?.surface);
}

/** Resolves effective window-level chrome mode from pane specs and window params. */
export function resolveWindowChrome(
  win: Pick<TmuxWindowRef, 'root' | 'params'> | null | undefined,
  panesOverride?: TmuxPane[],
): ChromeMode {
  if (!win) return 'pane';
  const panes = panesOverride ?? collectPanes(win.root);
  if (panes.length > 0) {
    const first = resolvePaneChrome(panes[0], win);
    if (panes.every((p) => resolvePaneChrome(p, win) === first)) {
      return first;
    }
    const explicit = parseChromeMode(win.params?.chrome);
    if (explicit) return explicit;
    return panes.some((p) => resolvePaneChrome(p, win) === 'pane') ? 'pane' : 'window';
  }
  return parseChromeMode(win.params?.chrome) ?? 'pane';
}

export const COMPANION_PREFS: Record<string, string[]> = {
  projects: ['project-detail', 'nodes', 'health', 'roadmap'],
  'project-detail': ['projects', 'nodes', 'health', 'roadmap', 'conversation'],
  agents: ['agent-detail', 'trajectory', 'conversation', 'models'],
  'agent-detail': ['agent-manager', 'agents', 'trajectory', 'conversation', 'skills'],
  'agent-manager': ['agent-detail', 'models', 'agents'],
  nodes: ['node-detail', 'conversation', 'agent-detail', 'edges'],
  'node-detail': ['nodes', 'conversation', 'edges', 'agent-detail'],
  conversation: ['nodes', 'node-detail', 'agent-detail', 'agents'],
  trajectory: ['agent-detail', 'agent-manager', 'agents', 'conversation'],
  skills: ['agent-detail', 'agent-manager', 'models', 'node-detail'],
  models: [
    'model-agents',
    'agent-manager',
    'skills',
    'agent-detail',
    'agents',
    'usage-quota',
  ],
  'model-agents': ['models', 'agent-manager', 'usage-quota'],
  'usage-quota': ['models', 'model-agents', 'agent-manager'],
  edges: ['node-detail', 'nodes', 'events'],
  events: ['edges', 'node-detail', 'agents'],
  health: ['roadmap', 'nodes'],
  roadmap: ['health', 'nodes'],
  channels: ['channel-feed', 'thread'],
  'channel-feed': ['thread', 'channels'],
  thread: ['channel-feed', 'channels'],
};

const SLACK_NAV_KINDS = new Set(['channels', 'channel-feed', 'thread']);

let cachedViewportWidth: number | null = null;
let viewportWidthResizeBound = false;
let viewportWidthObserverBound = false;
let lastObservedDocWidth = -1;

function invalidateViewportWidth(): void {
  cachedViewportWidth = null;
}

function ensureViewportWidthListeners(): void {
  if (typeof window === 'undefined') return;
  if (!viewportWidthResizeBound) {
    viewportWidthResizeBound = true;
    window.addEventListener('resize', invalidateViewportWidth, { capture: true, passive: true });
    window.visualViewport?.addEventListener('resize', invalidateViewportWidth, {
      capture: true,
      passive: true,
    });
  }
  if (
    !viewportWidthObserverBound &&
    typeof ResizeObserver === 'function' &&
    typeof document !== 'undefined' &&
    document.documentElement
  ) {
    viewportWidthObserverBound = true;
    const ro = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      const nextDocWidth = entry ? Math.round(entry.contentRect.width) : -1;
      if (lastObservedDocWidth < 0) {
        lastObservedDocWidth = nextDocWidth;
        return;
      }
      if (nextDocWidth !== lastObservedDocWidth) {
        lastObservedDocWidth = nextDocWidth;
        cachedViewportWidth = null;
      }
    });
    ro.observe(document.documentElement);
  }
}

/** Returns cached `window.innerWidth`, invalidated on `resize`, `visualViewport.resize`, and `documentElement` resize. */
export function getViewportWidth(): number {
  if (typeof window === 'undefined') return 1024;
  ensureViewportWidthListeners();
  if (cachedViewportWidth === null) {
    cachedViewportWidth = window.innerWidth;
  }
  return cachedViewportWidth;
}

export function isSlackNavWindow(panes: TmuxPane[]): boolean {
  return panes.length >= 2 && panes.every((p) => SLACK_NAV_KINDS.has(p.kind));
}

/** Returns whether the panes should use the mobile Slack-style nav shell at `width`. */
export function isSlackMobileNav(panes: TmuxPane[], width: number = getViewportWidth()): boolean {
  return width <= 768 && isSlackNavWindow(panes);
}

/** Classifies the workspace layout mode ('phone', 'fold', or 'desktop') for `width`. */
export function getViewportMode(width: number = getViewportWidth()): ViewportMode {
  if (width <= 540) return 'phone';
  if (width <= 960) return 'fold';
  return 'desktop';
}

export function isPaneNode(v: unknown): v is TmuxPaneNode {
  if (!v || typeof v !== 'object') return false;
  const o = v as Record<string, unknown>;
  return o.node === 'pane' && typeof o.id === 'string';
}

export function isSplitBranch(v: unknown): v is TmuxSplitBranch {
  if (!v || typeof v !== 'object') return false;
  const o = v as Record<string, unknown>;
  return o.node === 'split' && o.a !== undefined && o.b !== undefined;
}

export function collectPanes(node: unknown, out: TmuxPane[] = []): TmuxPane[] {
  if (isPaneNode(node)) {
    out.push({
      id: node.id,
      kind: node.kind,
      title: node.title,
      spec: node.spec,
    });
    return out;
  }
  if (isSplitBranch(node)) {
    collectPanes(node.a, out);
    collectPanes(node.b, out);
  }
  return out;
}

const prunedBlankPaneIdsByState = new WeakMap<WorkspaceState, Set<string>>();

/** Returns whether a pane is a stale unconfigured `blank` placeholder (`spec == null` or `{}`). */
export function isStaleBlankPane(pane: Pick<TmuxPane, 'kind' | 'spec'> | null | undefined): boolean {
  if (!pane || pane.kind !== 'blank') return false;
  if (pane.spec == null) return true;
  if (typeof pane.spec === 'object' && !Array.isArray(pane.spec)) {
    return Object.keys(pane.spec).length === 0;
  }
  return false;
}

/** Returns the per-workspace set of stale `blank` pane IDs pruned on boot restore. */
export function getPrunedBlankPaneIds(state: WorkspaceState): Set<string> {
  let set = prunedBlankPaneIdsByState.get(state);
  if (!set) {
    set = new Set<string>();
    prunedBlankPaneIdsByState.set(state, set);
  }
  return set;
}

/** Records stale `blank` pane IDs in a mixed window for `kill-pane` cleanup on boot restore. */
export function recordStaleBlankPanesForWindow(
  state: WorkspaceState,
  win: Pick<TmuxWindowRef, 'root'> | null | undefined,
): string[] {
  if (!win?.root) return [];
  const panes = collectPanes(win.root);
  if (!panes.some((p) => !isStaleBlankPane(p))) return [];
  const set = getPrunedBlankPaneIds(state);
  const added: string[] = [];
  for (const p of panes) {
    if (isStaleBlankPane(p) && !set.has(p.id)) {
      set.add(p.id);
      added.push(p.id);
    }
  }
  return added;
}

function pruneNodeByIds(node: unknown, skipIds: Set<string>): Record<string, unknown> | null {
  if (!node) return null;
  if (isPaneNode(node)) {
    return skipIds.has(node.id) ? null : (node as unknown as Record<string, unknown>);
  }
  if (isSplitBranch(node)) {
    const a = pruneNodeByIds(node.a, skipIds);
    const b = pruneNodeByIds(node.b, skipIds);
    if (!a && !b) return null;
    if (!a) return b;
    if (!b) return a;
    if (a === (node.a as unknown) && b === (node.b as unknown)) {
      return node as unknown as Record<string, unknown>;
    }
    return { ...node, a, b } as unknown as Record<string, unknown>;
  }
  return null;
}

/** Returns `win` with stale `blank` panes pruned from non-blank windows without mutating state. */
export function pruneBlankPanesFromWin(state: WorkspaceState, win: TmuxWindowRef): TmuxWindowRef {
  if (!win.root) return win;
  const recorded = prunedBlankPaneIdsByState.get(state);
  let skipIds: Set<string> | null = recorded && recorded.size > 0 ? recorded : null;
  if (!state.bootRestoreDone) {
    const panes = collectPanes(win.root);
    if (panes.some((p) => !isStaleBlankPane(p))) {
      for (const p of panes) {
        if (isStaleBlankPane(p)) {
          if (!skipIds || skipIds === recorded) {
            skipIds = new Set<string>(recorded);
          }
          skipIds.add(p.id);
        }
      }
    }
  }
  if (!skipIds || skipIds.size === 0) return win;
  const nextRoot = pruneNodeByIds(win.root, skipIds);
  if (!nextRoot || nextRoot === win.root) return win;
  const remaining = collectPanes(nextRoot);
  const nextActive = remaining.some((p) => p.id === win.active_pane)
    ? win.active_pane
    : remaining[0]?.id || win.active_pane;
  const nextZoomed =
    win.zoomed_pane && skipIds.has(win.zoomed_pane) ? undefined : win.zoomed_pane;
  return {
    ...win,
    root: nextRoot,
    active_pane: nextActive,
    zoomed_pane: nextZoomed,
  };
}

export function collapseKey(winId: string, paneId: string): string {
  return `${winId}:${paneId}`;
}

export function syncChildrenInPlace(parent: Element, desired: Node[]): void {
  const cur = parent.children;
  if (cur.length === desired.length && desired.every((n, i) => cur[i] === n)) {
    return;
  }
  parent.replaceChildren(...desired);
}

export function getPhoneStackWeights(state: WorkspaceState, key: string, count: number): number[] {
  const existing = state.phoneStackWeights.get(key);
  if (existing && existing.length === count) return existing;
  const fresh = Array.from({ length: count }, () => 1);
  state.phoneStackWeights.set(key, fresh);
  return fresh;
}

export function applyPhoneStackFlex(body: HTMLElement, weights: number[]): void {
  const slots = Array.from(body.querySelectorAll<HTMLElement>(':scope > .phone-pane-slot'));
  const gutters = Array.from(body.querySelectorAll<HTMLElement>(':scope > .phone-stack-gutter'));
  slots.forEach((slot, i) => {
    const collapsed = Boolean(slot.querySelector(':scope > .pane.is-collapsed'));
    slot.classList.toggle('is-slot-collapsed', collapsed);
    const w = weights[i] ?? 1;
    slot.style.flex = collapsed ? '0 0 auto' : `${w.toFixed(4)} 1 0px`;
  });
  gutters.forEach((gutter, i) => {
    const w0 = weights[i] ?? 1;
    const w1 = weights[i + 1] ?? 1;
    const pct = Math.round((w0 / Math.max(0.01, w0 + w1)) * 100);
    gutter.setAttribute('aria-valuenow', String(pct));
  });
}

export function captureScrollAndFocus(state: WorkspaceState, stage: HTMLElement): SavedDraft | null {
  if (stage.dataset.scrollTracked !== '1') {
    const stackEl = stage.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
    const stackWinId = stackEl?.dataset.winId;
    if (stackEl && stackWinId) {
      state.savedStackScroll.set(stackWinId, stackEl.scrollTop);
    }
    stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]').forEach((paneEl) => {
      const pid = paneEl.dataset.paneId;
      const body = paneEl.querySelector<HTMLElement>('.pane-body');
      if (pid && body) {
        const top = body.scrollTop;
        const left = body.scrollLeft;
        if (top !== 0 || left !== 0) {
          state.savedScroll.set(pid, { top, left });
        } else {
          state.savedScroll.delete(pid);
        }
      }
    });
  }
  const active = document.activeElement;
  if (
    active &&
    stage.contains(active) &&
    active instanceof HTMLElement &&
    (active instanceof HTMLInputElement ||
      active instanceof HTMLTextAreaElement ||
      active.isContentEditable)
  ) {
    const paneEl = active.closest<HTMLElement>('.pane[data-pane-id]');
    const pid = paneEl?.dataset.paneId;
    if (paneEl && pid) {
      const inputs = Array.from(
        paneEl.querySelectorAll<HTMLElement>('input, textarea, [contenteditable="true"]'),
      );
      const idx = inputs.indexOf(active);
      if (idx >= 0) {
        if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
          return {
            paneId: pid,
            tag: active instanceof HTMLTextAreaElement ? 'TEXTAREA' : 'INPUT',
            indexInPane: idx,
            value: active.value,
            selStart: active.selectionStart,
            selEnd: active.selectionEnd,
          };
        }
        return {
          paneId: pid,
          tag: 'CONTENTEDITABLE',
          indexInPane: idx,
          value: '',
          selStart: null,
          selEnd: null,
        };
      }
    }
  }
  return null;
}

export function restoreScrollAndFocus(
  state: WorkspaceState,
  stage: HTMLElement,
  winId: string,
  draft: SavedDraft | null,
): void {
  const stackEl = stage.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
  const stackTop = state.savedStackScroll.get(winId);
  const hasStackScroll = Boolean(stackEl && typeof stackTop === 'number' && stackTop > 0);
  const paneTargets: Array<{ body: HTMLElement; pos: { top: number; left: number } }> = [];
  if (state.savedScroll.size > 0) {
    stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]').forEach((paneEl) => {
      const pid = paneEl.dataset.paneId;
      const pos = pid ? state.savedScroll.get(pid) : undefined;
      if (!pos) return;
      const body = paneEl.querySelector<HTMLElement>('.pane-body');
      if (body) paneTargets.push({ body, pos });
    });
  }
  const hasPaneScroll = paneTargets.length > 0;
  const applyScroll = (): void => {
    if (stackEl && typeof stackTop === 'number' && stackEl.scrollTop !== stackTop) {
      stackEl.scrollTop = stackTop;
    }
    for (const { body, pos } of paneTargets) {
      if (body.scrollTop !== pos.top) body.scrollTop = pos.top;
      if (body.scrollLeft !== pos.left) body.scrollLeft = pos.left;
    }
  };
  if (hasStackScroll || hasPaneScroll) {
    applyScroll();
  }
  if (hasStackScroll || hasPaneScroll || state.pendingFocusPaneId) {
    window.requestAnimationFrame(() => {
      if (hasStackScroll || hasPaneScroll) applyScroll();
      if (state.pendingFocusPaneId) {
        const target = stage.querySelector<HTMLElement>(
          `.pane[data-pane-id="${state.pendingFocusPaneId}"]`,
        );
        state.pendingFocusPaneId = null;
        target?.scrollIntoView({
          block: 'nearest',
          behavior: prefersReducedMotion() ? 'auto' : 'smooth',
        });
      }
    });
  }

  if (draft) {
    const paneEl = stage.querySelector<HTMLElement>(`.pane[data-pane-id="${draft.paneId}"]`);
    if (paneEl) {
      const inputs = Array.from(
        paneEl.querySelectorAll<HTMLElement>('input, textarea, [contenteditable="true"]'),
      );
      const target = inputs[draft.indexInPane];
      if (target && draft.tag === 'CONTENTEDITABLE' && target.isContentEditable) {
        target.focus({ preventScroll: true });
        const sel = window.getSelection();
        if (sel) {
          let cur: Node = target;
          while (cur.nodeType === Node.ELEMENT_NODE && cur.lastChild) {
            const lc = cur.lastChild;
            if (lc.nodeType === Node.TEXT_NODE) {
              cur = lc;
              break;
            }
            const ltag = (lc as HTMLElement).tagName?.toLowerCase();
            if (
              ltag === 'div' ||
              ltag === 'p' ||
              ltag === 'li' ||
              ltag === 'blockquote' ||
              ltag === 'pre' ||
              ltag === 'code'
            ) {
              cur = lc;
            } else {
              break;
            }
          }
          const r = document.createRange();
          if (cur.nodeType === Node.TEXT_NODE) {
            r.setStart(cur, (cur as Text).data.length);
          } else {
            r.selectNodeContents(cur);
            r.collapse(false);
          }
          r.collapse(true);
          sel.removeAllRanges();
          sel.addRange(r);
        }
      } else if (
        target &&
        (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) &&
        target.tagName === draft.tag
      ) {
        if (!target.value && draft.value) {
          target.value = draft.value;
        }
        target.focus({ preventScroll: true });
        if (draft.selStart !== null && draft.selEnd !== null) {
          try {
            target.setSelectionRange(draft.selStart, draft.selEnd);
          } catch {
            // Ignore selection restore on input types without selection support.
          }
        }
      }
    }
  }
}

export function pickCompanionPane(
  state: WorkspaceState,
  win: TmuxWindowRef,
  panes: TmuxPane[],
  activePane: TmuxPane,
): TmuxPane {
  const pinned = state.pinnedCompanionByWin.get(win.id);
  if (pinned && pinned.activeId === activePane.id) {
    const match = panes.find((p) => p.id !== activePane.id && p.id === pinned.companionId);
    if (match) {
      state.lastCompanionByWin.set(win.id, match.id);
      return match;
    }
  } else if (pinned) {
    state.pinnedCompanionByWin.delete(win.id);
  }
  const prefs = COMPANION_PREFS[activePane.kind] || [];
  for (const kind of prefs) {
    const match = panes.find((p) => p.id !== activePane.id && p.kind === kind);
    if (match) {
      state.lastCompanionByWin.set(win.id, match.id);
      return match;
    }
  }
  const rememberedId = state.lastCompanionByWin.get(win.id);
  if (rememberedId && rememberedId !== activePane.id) {
    const rem = panes.find((p) => p.id === rememberedId);
    if (rem) return rem;
  }
  const idx = panes.findIndex((p) => p.id === activePane.id);
  const fallback = panes[idx + 1] || panes[idx - 1] || panes[0];
  if (fallback && fallback.id !== activePane.id) {
    state.lastCompanionByWin.set(win.id, fallback.id);
  }
  return fallback;
}

export function collectHorizontalColumns(node: HTMLElement, cols: HTMLElement[]): void {
  if (node.classList.contains('split') && node.classList.contains('horizontal')) {
    for (const ch of Array.from(node.children)) {
      if (ch instanceof HTMLElement && ch.classList.contains('split-child')) {
        const inner = Array.from(ch.children).find(
          (el): el is HTMLElement =>
            el instanceof HTMLElement &&
            (el.classList.contains('split') || el.classList.contains('pane')),
        );
        if (inner) collectHorizontalColumns(inner, cols);
      }
    }
    return;
  }
  cols.push(node);
}

export function classifyStageCollapseModes(
  stage: HTMLElement,
  allowCollapse: boolean,
  isPhoneStack: boolean,
): Map<string, CollapseMode> {
  const modes = new Map<string, CollapseMode>();
  const allPanes = Array.from(stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]'));
  for (const p of allPanes) {
    const pid = p.dataset.paneId || '';
    if (pid) modes.set(pid, 'none');
  }
  if (!allowCollapse || allPanes.length < 2) return modes;

  if (isPhoneStack) {
    for (const pid of modes.keys()) modes.set(pid, 'vertical');
    return modes;
  }

  const stageBody = stage.querySelector<HTMLElement>('.pane-stage-body');
  const container = stageBody || stage;
  const rootEl = Array.from(container.children).find(
    (ch): ch is HTMLElement =>
      ch instanceof HTMLElement &&
      (ch.classList.contains('split') || ch.classList.contains('pane')),
  );
  if (!rootEl || rootEl.classList.contains('pane')) return modes;

  const cols: HTMLElement[] = [];
  collectHorizontalColumns(rootEl, cols);
  const totalCols = cols.length;
  cols.forEach((colEl, colIdx) => {
    if (colEl.classList.contains('pane')) {
      const pid = colEl.dataset.paneId || '';
      if (!pid) return;
      if (totalCols >= 2 && colIdx === 0) modes.set(pid, 'left');
      else if (totalCols >= 2 && colIdx === totalCols - 1) modes.set(pid, 'right');
      return;
    }
    const colPanes = Array.from(colEl.querySelectorAll<HTMLElement>('.pane[data-pane-id]'));
    for (const paneEl of colPanes) {
      const pid = paneEl.dataset.paneId || '';
      if (!pid) continue;
      const closestSplit = paneEl.closest<HTMLElement>('.split');
      const isVert = Boolean(
        closestSplit &&
          closestSplit.classList.contains('vertical') &&
          colEl.contains(closestSplit),
      );
      if (isVert) modes.set(pid, 'vertical');
    }
  });
  return modes;
}

export function syncCollapsedSplitAncestors(stage: HTMLElement): void {
  stage.querySelectorAll<HTMLElement>('.split-child').forEach((sc) => {
    if (sc.dataset.impBaseFlex !== undefined) {
      sc.style.flex = sc.dataset.impBaseFlex;
      delete sc.dataset.impBaseFlex;
    }
    sc.classList.remove('is-collapsed-split-h', 'is-collapsed-split-v', 'is-expanded-split-sibling');
  });
  stage.querySelectorAll<HTMLElement>('.gutter').forEach((g) => {
    g.classList.remove('is-collapsed-gutter');
  });

  const isHorizontalCollapsed = (el: Element): boolean => {
    if (el.classList.contains('pane')) {
      return (
        el.classList.contains('is-collapsed') &&
        (el.classList.contains('is-collapsed-left') || el.classList.contains('is-collapsed-right'))
      );
    }
    if (el.classList.contains('split')) {
      const kids = Array.from(el.children).filter((c) => c.classList.contains('split-child'));
      return kids.length > 0 && kids.every((c) => c.classList.contains('is-collapsed-split-h'));
    }
    return false;
  };

  const isVerticalCollapsed = (el: Element): boolean => {
    if (el.classList.contains('pane')) {
      return el.classList.contains('is-collapsed') && el.classList.contains('is-collapsed-vertical');
    }
    if (el.classList.contains('split')) {
      const kids = Array.from(el.children).filter((c) => c.classList.contains('split-child'));
      return kids.length > 0 && kids.every((c) => c.classList.contains('is-collapsed-split-v'));
    }
    return false;
  };

  const splits = Array.from(stage.querySelectorAll<HTMLElement>('.split')).reverse();
  for (const sp of splits) {
    const isHoriz = sp.classList.contains('horizontal');
    const kids = Array.from(sp.children).filter((c): c is HTMLElement =>
      c.classList.contains('split-child'),
    );
    let anyCollapsed = false;
    for (const sc of kids) {
      const inner = Array.from(sc.children).find(
        (el) => el.classList.contains('pane') || el.classList.contains('split'),
      );
      if (!inner) continue;
      if (isHoriz && isHorizontalCollapsed(inner)) {
        sc.classList.add('is-collapsed-split-h');
        if (sc.dataset.impBaseFlex === undefined) sc.dataset.impBaseFlex = sc.style.flex;
        sc.style.flex = '0 0 38px';
        anyCollapsed = true;
      } else if (!isHoriz && isVerticalCollapsed(inner)) {
        sc.classList.add('is-collapsed-split-v');
        if (sc.dataset.impBaseFlex === undefined) sc.dataset.impBaseFlex = sc.style.flex;
        sc.style.flex = '0 0 auto';
        anyCollapsed = true;
      }
    }
    if (anyCollapsed) {
      for (const sc of kids) {
        const isChildCollapsed = isHoriz
          ? sc.classList.contains('is-collapsed-split-h')
          : sc.classList.contains('is-collapsed-split-v');
        if (!isChildCollapsed) {
          sc.classList.add('is-expanded-split-sibling');
          if (sc.dataset.impBaseFlex === undefined) sc.dataset.impBaseFlex = sc.style.flex;
          sc.style.flex = '1 1 0%';
        }
      }
      Array.from(sp.children).forEach((ch) => {
        if (ch instanceof HTMLElement && ch.classList.contains('gutter')) {
          ch.classList.add('is-collapsed-gutter');
        }
      });
    }
  }
}

export function applyPaneCollapseUi(
  paneEl: HTMLElement,
  btn: HTMLButtonElement | null,
  mode: CollapseMode,
  isCollapsed: boolean,
  mkIcon: (kind: PaneSvgKind) => SVGSVGElement,
): void {
  const collapsed = isCollapsed && mode !== 'none';
  paneEl.dataset.collapseMode = mode;
  paneEl.classList.toggle('is-collapsed', collapsed);
  paneEl.classList.toggle('is-collapsed-vertical', isCollapsed && mode === 'vertical');
  paneEl.classList.toggle('is-collapsed-left', isCollapsed && mode === 'left');
  paneEl.classList.toggle('is-collapsed-right', isCollapsed && mode === 'right');
  paneEl.classList.toggle(
    'is-collapsed-h',
    isCollapsed && (mode === 'left' || mode === 'right'),
  );
  const bodyEl = paneEl.querySelector<HTMLElement>(':scope > .pane-body');
  if (bodyEl) bodyEl.inert = collapsed;
  if (!btn) return;
  btn.classList.add('pane-icon-btn');
  btn.dataset.collapseDir = mode;
  btn.setAttribute('aria-expanded', isCollapsed ? 'false' : 'true');
  let svgKind: 'chev-left' | 'chev-right' | 'chev-down' = 'chev-down';
  if (isCollapsed) {
    svgKind = mode === 'right' ? 'chev-left' : 'chev-right';
    btn.title = 'Expand pane';
  } else if (mode === 'left') {
    svgKind = 'chev-left';
    btn.title = 'Collapse pane left';
  } else if (mode === 'right') {
    svgKind = 'chev-right';
    btn.title = 'Collapse pane right';
  } else {
    svgKind = 'chev-down';
    btn.title = 'Collapse pane';
  }
  btn.setAttribute('aria-label', btn.title);
  btn.replaceChildren(mkIcon(svgKind));
}

const SCROLL_TRACKED_STAGES = new WeakSet<HTMLElement>();
const SCROLLED_ELEMENTS_BY_PANE = new WeakMap<HTMLElement, Set<HTMLElement>>();
const SCROLLABLE_PANE_SELECTOR =
  '.pane-body, .w-skills-list, .imp-mf-scroller, .imp-feed-wrap, .imp-table-wrap, imp-feed, [data-scroll-preserve]';

/** Attaches a passive capture-phase scroll listener on `#stage` to track scrolled elements per pane. */
export function ensureStageInnerScrollTracker(stage: HTMLElement): void {
  if (SCROLL_TRACKED_STAGES.has(stage)) return;
  SCROLL_TRACKED_STAGES.add(stage);
  stage.addEventListener(
    'scroll',
    (ev: Event) => {
      const target = ev.target;
      if (!(target instanceof HTMLElement)) return;
      const paneEl = target.closest<HTMLElement>('.pane[data-pane-id]');
      if (!paneEl) return;
      let set = SCROLLED_ELEMENTS_BY_PANE.get(paneEl);
      if (!set) {
        set = new Set();
        SCROLLED_ELEMENTS_BY_PANE.set(paneEl, set);
      }
      set.add(target);
    },
    { capture: true, passive: true },
  );
}

export function snapshotInnerScrolls(
  paneEl: HTMLElement,
): Array<{ el: HTMLElement; top: number; left: number }> {
  const out: Array<{ el: HTMLElement; top: number; left: number }> = [];
  const seen = new Set<HTMLElement>();
  const check = (el: HTMLElement): void => {
    if (seen.has(el)) return;
    seen.add(el);
    const top = el.scrollTop;
    const left = el.scrollLeft;
    if (top > 0 || left > 0) {
      out.push({ el, top, left });
    }
  };
  const tracked = SCROLLED_ELEMENTS_BY_PANE.get(paneEl);
  if (tracked) {
    for (const el of tracked) {
      if (paneEl.contains(el)) {
        check(el);
      } else {
        tracked.delete(el);
      }
    }
  }
  const candidates = paneEl.querySelectorAll<HTMLElement>(SCROLLABLE_PANE_SELECTOR);
  for (let i = 0; i < candidates.length; i++) {
    check(candidates[i]);
  }
  return out;
}

export function getSessionWindows(host: WorkspaceHostAdapter): TmuxWindowRef[] {
  const snap = host.tmuxState();
  const st = (snap?.state || host.state() || null) as {
    active_session?: string;
    sessions?: TmuxSessionRef[];
  } | null;
  const sessions = Array.isArray(st?.sessions) ? st.sessions : [];
  const sess = sessions.find((s) => s.id === st?.active_session) || sessions[0];
  return Array.isArray(sess?.windows) ? sess.windows : [];
}

export function buildTmuxCtx(
  host: WorkspaceHostAdapter,
  win: TmuxWindowRef,
  helpers: TmuxStageHelpers,
): TmuxWidgetContext {
  const tmuxSnap = host.tmuxState();
  const tmuxSt = (tmuxSnap?.state || host.state() || null) as Record<string, unknown> | null;
  const sessList = (tmuxSt as { sessions?: TmuxSessionRef[] } | null)?.sessions;
  const sess = sessList?.find((s) => s.windows?.some((w) => w.id === win.id)) || null;
  return {
    sess,
    win,
    state: tmuxSt as TmuxWidgetContext['state'],
    events: Array.isArray(tmuxSnap?.events) ? tmuxSnap.events : [],
    runCmd: helpers.runCmd,
    emit: helpers.emitUiEvent,
  };
}

export function stageWinConfirmKey(host: WorkspaceHostAdapter, win: TmuxWindowRef): string {
  const snap = host.tmuxState();
  const evs = Array.isArray(snap?.events)
    ? snap.events.filter((e) => (e as { kind?: string })?.kind !== 'window.selected')
    : [];
  const lastContentEv = evs.length ? (evs[evs.length - 1] as { seq?: number })?.seq ?? evs.length : 0;
  const st = host.state();
  const nodesLen = Array.isArray(st?.nodes) ? st.nodes.length : 0;
  return `${win.id}:${win.active_pane || ''}:${win.zoomed_pane || ''}:${evs.length}:${lastContentEv}:${nodesLen}:${JSON.stringify(win.root || null)}`;
}

function findTmuxWindowBy(
  host: WorkspaceHostAdapter,
  predicate: (win: TmuxWindowRef) => boolean,
): TmuxWindowRef | null {
  const snap = host.tmuxState();
  const st = snap?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
  const sessions = st?.sessions;
  if (!sessions?.length) return null;
  const activeSessId = st?.active_session;
  const activeSess = activeSessId ? sessions.find((s) => s.id === activeSessId) : null;
  const ordered = activeSess ? [activeSess, ...sessions.filter((s) => s !== activeSess)] : sessions;
  for (const s of ordered) {
    const hit = s.windows?.find(predicate);
    if (hit) return hit;
  }
  return null;
}

const USAGE_WINDOW_NAME_RE = /^usage(?:\s*&\s*quota(?:\s*explorer)?)?$/i;
const USAGE_MODE_VALUES = new Set(['explore', 'slots', 'pools', 'guardrails']);

/** Returns whether the given tmux window hosts Usage & Quota views. */
export function isUsageWindowRef(win: TmuxWindowRef | null | undefined): boolean {
  if (!win) return false;
  if (USAGE_WINDOW_NAME_RE.test((win.name || '').trim())) return true;
  const panes = win.root ? collectPanes(win.root) : [];
  return panes.some((p) => p.kind === 'usage-quota' || p.kind === 'usage');
}

/** Finds the first tmux window (active session first) hosting Usage & Quota panes. */
export function findUsageWindow(host: WorkspaceHostAdapter): TmuxWindowRef | null {
  return findTmuxWindowBy(host, (w) => isUsageWindowRef(w));
}

export function findTmuxWindow(host: WorkspaceHostAdapter, target: string): TmuxWindowRef | null {
  const exact = findTmuxWindowBy(host, (w) => w.id === target || w.name === target);
  if (exact) return exact;
  const norm = target.trim().toLowerCase();
  if (!norm) return null;
  const ci = findTmuxWindowBy(host, (w) => (w.name || '').trim().toLowerCase() === norm);
  if (ci) return ci;
  if (USAGE_WINDOW_NAME_RE.test(norm)) {
    return findUsageWindow(host);
  }
  return null;
}

/** Finds the first tmux window (active session first) hosting channel panes. */
export function findChannelWindow(host: WorkspaceHostAdapter): TmuxWindowRef | null {
  return findTmuxWindowBy(host, (w) => isSlackWindowRef(w));
}

/** Returns whether the given tmux window hosts any channel panes. */
export function isSlackWindowRef(win: TmuxWindowRef | null | undefined): boolean {
  const panes = win?.root ? collectPanes(win.root) : [];
  return panes.some(
    (p) => p.kind === 'channels' || p.kind === 'channel-feed' || p.kind === 'thread',
  );
}

interface PendingUrlSync {
  scheduled: boolean;
  deleteKeys: Set<string>;
  deleteWindowIf: {
    targetWin: TmuxWindowRef | null | undefined;
    hasSlack: boolean;
    hasUsageOrDetail: boolean;
  } | null;
  slack: {
    win: TmuxWindowRef | null | undefined;
    opts: {
      channelTag?: string | null;
      threadRootId?: string | null;
      slackView?: 'channels' | 'channel-feed' | 'thread' | null;
      forceWindowParam?: boolean;
    };
  } | null;
}

const pendingUrlSync: PendingUrlSync = {
  scheduled: false,
  deleteKeys: new Set<string>(),
  deleteWindowIf: null,
  slack: null,
};

function flushPendingUrlSync(): void {
  pendingUrlSync.scheduled = false;
  const deleteKeys = Array.from(pendingUrlSync.deleteKeys);
  const deleteWindowIf = pendingUrlSync.deleteWindowIf;
  const slack = pendingUrlSync.slack;
  pendingUrlSync.deleteKeys.clear();
  pendingUrlSync.deleteWindowIf = null;
  pendingUrlSync.slack = null;

  if (typeof window === 'undefined' || !window.history?.replaceState) return;
  try {
    const url = new URL(window.location.href);
    const sp = url.searchParams;
    const liveUrl = `${window.location.pathname}${window.location.search}${window.location.hash}`;
    for (const k of deleteKeys) {
      sp.delete(k);
    }
    if (deleteWindowIf && sp.has('window')) {
      const curWinParam = (sp.get('window') || '').trim();
      const targetWinId = (deleteWindowIf.targetWin?.id || '').trim();
      const targetWinName = (deleteWindowIf.targetWin?.name || '').trim();
      const matchesTargetWin =
        Boolean(curWinParam) &&
        (curWinParam === targetWinId ||
          curWinParam === targetWinName ||
          (Boolean(targetWinName) && curWinParam.toLowerCase() === targetWinName.toLowerCase()) ||
          (deleteWindowIf.hasUsageOrDetail && USAGE_WINDOW_NAME_RE.test(curWinParam)));
      const keepChannelWin = deleteWindowIf.hasSlack && matchesTargetWin;
      const keepUsageWin =
        deleteWindowIf.hasUsageOrDetail &&
        (matchesTargetWin ||
          (Boolean(curWinParam) && USAGE_TW_VALUES.has(curWinParam.toLowerCase())));
      if (!keepChannelWin && !keepUsageWin) {
        sp.delete('window');
      }
    }
    if (slack && isSlackWindowRef(slack.win)) {
      const win = slack.win;
      const opts = slack.opts;
      const ch = opts.channelTag ? normalizeViewChannelTag(opts.channelTag) : '';
      const tr = typeof opts.threadRootId === 'string' ? opts.threadRootId.trim() : '';
      const hasNonDefaultSlack = Boolean(tr || (ch && ch !== 'general'));
      const alreadyHasSlackUrl =
        (sp.get('window') || '').trim() === (win?.name || 'Channels') ||
        sp.has('channel') ||
        sp.has('thread');

      if (hasNonDefaultSlack || opts.forceWindowParam || alreadyHasSlackUrl) {
        sp.set('window', win?.name || 'Channels');
        if (ch) sp.set('channel', ch);
        else sp.delete('channel');
        if (tr) sp.set('thread', tr);
        else sp.delete('thread');
        sp.delete('slackView');
      } else {
        sp.delete('channel');
        sp.delete('thread');
        sp.delete('slackView');
        if ((sp.get('window') || '').trim() === (win?.name || 'Channels')) {
          sp.delete('window');
        }
      }
    }
    const nextSearch = sp.toString() ? `?${sp.toString()}` : '';
    const nextUrl = `${url.pathname}${nextSearch}${url.hash}`;
    if (nextUrl !== liveUrl) {
      window.history.replaceState(window.history.state, '', nextUrl);
    }
  } catch {
    // Ignore URL manipulation restrictions in non-browser harnesses.
  }
}

function schedulePendingUrlSync(): void {
  if (typeof queueMicrotask === 'function') {
    if (!pendingUrlSync.scheduled) {
      pendingUrlSync.scheduled = true;
      queueMicrotask(flushPendingUrlSync);
    }
  } else {
    flushPendingUrlSync();
  }
}

export function clearForeignWindowQueryParams(targetWin: TmuxWindowRef | null | undefined): void {
  if (!targetWin) return;
  try {
    const panes = targetWin?.root ? collectPanes(targetWin.root) : [];
    const hasModels = panes.some((p) => p.kind === 'models');
    const hasUsageOrDetail = panes.some(
      (p) =>
        p.kind === 'usage' ||
        p.kind === 'usage-quota' ||
        p.kind === 'model-agents',
    );
    const hasSlack = panes.some(
      (p) => p.kind === 'channels' || p.kind === 'channel-feed' || p.kind === 'thread',
    );
    const url = new URL(window.location.href);
    let changed = false;
    if (!hasModels) {
      for (const k of [
        'mobsFilter',
        'mobsFilters',
        'mobsProvider',
        'mobsQuery',
        'mobsGroupBy',
        'mobsSort',
      ]) {
        pendingUrlSync.deleteKeys.add(k);
        if (url.searchParams.has(k)) changed = true;
      }
    } else {
      for (const k of [
        'mobsFilter',
        'mobsFilters',
        'mobsProvider',
        'mobsQuery',
        'mobsGroupBy',
        'mobsSort',
      ]) {
        pendingUrlSync.deleteKeys.delete(k);
      }
    }
    if (!hasUsageOrDetail) {
      for (const k of [
        'metric',
        'agent',
        'model',
        'endpoint',
        'quotaScope',
        'mode',
        'group',
        'q',
        'focus',
        'tw',
        'scale',
        'layer',
        'qtl',
        'slot',
        'pool',
        'slots',
      ]) {
        pendingUrlSync.deleteKeys.add(k);
        if (url.searchParams.has(k)) changed = true;
      }
    } else {
      for (const k of [
        'metric',
        'agent',
        'model',
        'endpoint',
        'quotaScope',
        'mode',
        'group',
        'q',
        'focus',
        'tw',
        'scale',
        'layer',
        'qtl',
        'slot',
        'pool',
        'slots',
      ]) {
        pendingUrlSync.deleteKeys.delete(k);
      }
    }
    if (!hasSlack) {
      for (const k of ['channel', 'thread', 'slackView']) {
        pendingUrlSync.deleteKeys.add(k);
        if (url.searchParams.has(k)) changed = true;
      }
      pendingUrlSync.slack = null;
    } else {
      for (const k of ['channel', 'thread', 'slackView']) {
        pendingUrlSync.deleteKeys.delete(k);
      }
    }
    pendingUrlSync.deleteWindowIf = { targetWin, hasSlack, hasUsageOrDetail };
    if (url.searchParams.has('window')) {
      const curWinParam = (url.searchParams.get('window') || '').trim();
      const targetWinId = (targetWin?.id || '').trim();
      const targetWinName = (targetWin?.name || '').trim();
      const matchesTargetWin =
        Boolean(curWinParam) &&
        (curWinParam === targetWinId ||
          curWinParam === targetWinName ||
          (Boolean(targetWinName) && curWinParam.toLowerCase() === targetWinName.toLowerCase()) ||
          (hasUsageOrDetail && USAGE_WINDOW_NAME_RE.test(curWinParam)));
      const keepChannelWin = hasSlack && matchesTargetWin;
      const keepUsageWin =
        hasUsageOrDetail &&
        (matchesTargetWin ||
          (Boolean(curWinParam) && USAGE_TW_VALUES.has(curWinParam.toLowerCase())));
      if (!keepChannelWin && !keepUsageWin) {
        changed = true;
      }
    }
    if (changed || pendingUrlSync.scheduled) {
      schedulePendingUrlSync();
    } else {
      pendingUrlSync.deleteKeys.clear();
      pendingUrlSync.deleteWindowIf = null;
    }
  } catch {
    // Ignore URL manipulation restrictions in non-browser harnesses.
  }
}

/** Persisted per-store workspace and Slack view state stored in localStorage. */
export interface PersistedWorkspaceViewState {
  v: 1;
  storeId: string;
  windowId?: string;
  windowName?: string;
  channelTag?: string | null;
  threadRootId?: string | null;
  slackView?: 'channels' | 'channel-feed' | 'thread' | null;
  desktopThreadCollapsed?: boolean;
  updatedAt: number;
}

const VIEW_STATE_STORAGE_PREFIX = 'imp_view_state_v1:';
const VIEW_STATE_ACTIVE_STORE_KEY = 'imp_view_state_active_store_v1';
const WARM_STATE_ACTIVE_KEY = 'imp_warm_state_active_v1';
const USAGE_TW_VALUES = new Set(['15m', '1h', '6h', '20h', '24h', 'all']);

/** Normalizes a store identifier, defaulting empty inputs to `'default'`. */
export function normalizeViewStoreId(raw: unknown): string {
  const s = typeof raw === 'string' ? raw.trim() : '';
  return s || 'default';
}

/** Normalizes a Slack channel tag by trimming whitespace and leading `#`. */
export function normalizeViewChannelTag(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  return raw.trim().replace(/^#+/, '').toLowerCase();
}

/** Resolves the active store ID from live state or warm-state localStorage keys. */
export function resolveActiveStoreId(host: WorkspaceHostAdapter): string {
  const fromState = host.state()?.active_store_id;
  if (typeof fromState === 'string' && fromState.trim()) {
    return fromState.trim();
  }
  try {
    if (typeof window !== 'undefined' && window.localStorage) {
      const warmActive = window.localStorage.getItem(WARM_STATE_ACTIVE_KEY) || '';
      const warmStore = warmActive.split('|')[0]?.trim();
      if (warmStore) return warmStore;
      const savedActive = window.localStorage.getItem(VIEW_STATE_ACTIVE_STORE_KEY)?.trim();
      if (savedActive) return savedActive;
    }
  } catch {
    // Ignore storage access errors.
  }
  return 'default';
}

/** Reads persisted workspace view state for the given store ID from localStorage. */
export function readPersistedViewState(storeId: string): PersistedWorkspaceViewState | null {
  if (typeof window === 'undefined' || !window.localStorage) return null;
  const sid = normalizeViewStoreId(storeId);
  try {
    const raw = window.localStorage.getItem(`${VIEW_STATE_STORAGE_PREFIX}${sid}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    const rec = parsed as Record<string, unknown>;
    if (rec.v !== 1) return null;
    const slackViewRaw = typeof rec.slackView === 'string' ? rec.slackView : null;
    const slackView =
      slackViewRaw === 'channels' || slackViewRaw === 'channel-feed' || slackViewRaw === 'thread'
        ? slackViewRaw
        : null;
    return {
      v: 1,
      storeId: sid,
      ...(typeof rec.windowId === 'string' && rec.windowId.trim()
        ? { windowId: rec.windowId.trim() }
        : {}),
      ...(typeof rec.windowName === 'string' && rec.windowName.trim()
        ? { windowName: rec.windowName.trim() }
        : {}),
      ...(rec.channelTag === null
        ? { channelTag: null }
        : typeof rec.channelTag === 'string' && rec.channelTag.trim()
          ? { channelTag: normalizeViewChannelTag(rec.channelTag) }
          : {}),
      ...(rec.threadRootId === null
        ? { threadRootId: null }
        : typeof rec.threadRootId === 'string' && rec.threadRootId.trim()
          ? { threadRootId: rec.threadRootId.trim() }
          : {}),
      ...(slackView ? { slackView } : rec.slackView === null ? { slackView: null } : {}),
      ...(typeof rec.desktopThreadCollapsed === 'boolean'
        ? { desktopThreadCollapsed: rec.desktopThreadCollapsed }
        : {}),
      updatedAt:
        typeof rec.updatedAt === 'number' && Number.isFinite(rec.updatedAt) ? rec.updatedAt : 0,
    };
  } catch {
    return null;
  }
}

/** Merges and persists workspace view state for the given store ID in localStorage. */
export function writePersistedViewState(
  storeId: string,
  patch: Partial<PersistedWorkspaceViewState>,
): PersistedWorkspaceViewState | null {
  if (typeof window === 'undefined' || !window.localStorage) return null;
  const sid = normalizeViewStoreId(storeId);
  try {
    const prev = readPersistedViewState(sid);
    const next: PersistedWorkspaceViewState = {
      ...(prev || { v: 1, storeId: sid, updatedAt: 0 }),
      ...patch,
      v: 1,
      storeId: sid,
      updatedAt: Date.now(),
    };
    window.localStorage.setItem(`${VIEW_STATE_STORAGE_PREFIX}${sid}`, JSON.stringify(next));
    window.localStorage.setItem(VIEW_STATE_ACTIVE_STORE_KEY, sid);
    return next;
  } catch {
    return null;
  }
}

/** Parses non-colliding workspace/Slack navigation query parameters from `window.location.search`. */
export function readWorkspaceViewUrlParams(): {
  window?: string;
  hasUsage?: boolean;
  channel?: string;
  thread?: string;
  slackView?: 'channels' | 'channel-feed' | 'thread';
} {
  if (typeof window === 'undefined') return {};
  try {
    const sp = new URLSearchParams(window.location.search);
    const rawWin = (sp.get('window') || '').trim();
    const isUsageWinName = Boolean(rawWin) && USAGE_WINDOW_NAME_RE.test(rawWin);
    const looksLikeTimeWindow = Boolean(rawWin) && USAGE_TW_VALUES.has(rawWin.toLowerCase());
    const modeVal = (sp.get('mode') || '').trim().toLowerCase();
    const slotsVal = (sp.get('slots') || '').trim().toLowerCase();
    const hasMobsParam = [
      'mobsView',
      'mobsQ',
      'mobsQuery',
      'mobsChips',
      'mobsFilter',
      'mobsFilters',
      'mobsProvider',
      'mobsGroupBy',
      'mobsSort',
    ].some((k) => Boolean((sp.get(k) || '').trim()));
    const allowsUsageInference = !rawWin || isUsageWinName || looksLikeTimeWindow;
    const hasUsage = Boolean(
      isUsageWinName ||
        looksLikeTimeWindow ||
        (allowsUsageInference &&
          (USAGE_MODE_VALUES.has(modeVal) ||
            slotsVal === '1' ||
            slotsVal === 'true' ||
            (sp.get('slot') || '').trim() ||
            (sp.get('pool') || '').trim() ||
            (sp.get('agent') || '').trim() ||
            (!hasMobsParam && (sp.get('model') || '').trim()) ||
            (sp.get('metric') || '').trim() ||
            (sp.get('group') || '').trim() ||
            (sp.get('focus') || '').trim() ||
            (sp.get('tw') || '').trim() ||
            (sp.get('quotaScope') || '').trim() ||
            (sp.get('endpoint') || '').trim())),
    );
    const channel = normalizeViewChannelTag(sp.get('channel'));
    const thread = (sp.get('thread') || '').trim();
    const rawView = (sp.get('slackView') || '').trim();
    const slackView =
      rawView === 'channels' || rawView === 'channel-feed' || rawView === 'thread'
        ? rawView
        : undefined;
    return {
      ...(rawWin && !looksLikeTimeWindow ? { window: rawWin } : {}),
      ...(hasUsage ? { hasUsage: true } : {}),
      ...(channel ? { channel } : {}),
      ...(thread ? { thread } : {}),
      ...(slackView ? { slackView } : {}),
    };
  } catch {
    return {};
  }
}

/** Extracts active Slack channel, thread, and mobile view selections from pane specs. */
export function extractSlackSpecFromPanes(panes: TmuxPane[]): {
  channelTag: string | null;
  threadRootId: string | null;
  slackView: 'channels' | 'channel-feed' | 'thread' | null;
} {
  let channelTag: string | null = null;
  let threadRootId: string | null = null;
  let slackView: 'channels' | 'channel-feed' | 'thread' | null = null;
  for (const p of panes) {
    if (p.kind !== 'channels' && p.kind !== 'channel-feed' && p.kind !== 'thread') continue;
    const spec = p.spec && typeof p.spec === 'object' ? p.spec : undefined;
    if (!spec) continue;
    if (!channelTag && typeof spec.channel_tag === 'string' && spec.channel_tag.trim()) {
      channelTag = normalizeViewChannelTag(spec.channel_tag) || null;
    }
    if (!threadRootId && typeof spec.thread_root_id === 'string' && spec.thread_root_id.trim()) {
      threadRootId = spec.thread_root_id.trim();
    }
    if (
      !slackView &&
      (spec.slack_view === 'channels' ||
        spec.slack_view === 'channel-feed' ||
        spec.slack_view === 'thread')
    ) {
      slackView = spec.slack_view;
    }
  }
  return { channelTag, threadRootId, slackView };
}

/** Synchronizes non-default Slack navigation state into URL query parameters via `replaceState`. */
export function syncSlackUrlParams(
  win: TmuxWindowRef | null | undefined,
  opts: {
    channelTag?: string | null;
    threadRootId?: string | null;
    slackView?: 'channels' | 'channel-feed' | 'thread' | null;
    forceWindowParam?: boolean;
  },
): void {
  if (typeof window === 'undefined' || !window.history?.replaceState) return;
  if (!isSlackWindowRef(win)) return;
  try {
    pendingUrlSync.slack = { win, opts: { ...opts } };
    for (const k of ['channel', 'thread', 'slackView']) {
      pendingUrlSync.deleteKeys.delete(k);
    }
    schedulePendingUrlSync();
  } catch {
    // Ignore history restrictions in non-browser harnesses.
  }
}
