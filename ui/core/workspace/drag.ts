import { propose } from '@imp/doors';
import { animateFlip, prefersReducedMotion } from '@imp/motion';
import { WORKSPACE_DOORS } from './actions';
import { collectPanes } from './layout';
import type {
  DragMode,
  DragSession,
  DragSessionSeed,
  SlotRecord,
  WorkspaceDragHandle,
  WorkspaceHostAdapter,
} from './types';

const TOUCH_HOLD_MS = 150;
const PILL_TOUCH_HOLD_MS = 350;
const PILL_DRAG_SLOP_PX = 14;
const GRIP_DRAG_SLOP_PX = 3;
const PILL_SCROLL_CANCEL_PX = 8;
const PANE_HOLD_CANCEL_PX = 10;
const SWAP_HYSTERESIS_PX = 6;
const AUTO_SCROLL_EDGE_PX = 56;
const AUTO_SCROLL_MAX_PX = 14;
const PANE_DRAG_SCALE = 0.96;
const PANE_TO_PILL_SCALE = 0.48;
const PILL_DRAG_SCALE = 1.04;
const FLIP_MS = 180;
const FLIP_EASE = 'cubic-bezier(0.22, 1, 0.36, 1)';

const INTERACTIVE_SELECTOR =
  'button, select, input, textarea, a, label, option, [role="button"]:not(.pane-grip), [contenteditable="true"]';

function getViewportWidth(): number {
  return window.innerWidth || document.documentElement.clientWidth || 1024;
}

function getViewportHeight(): number {
  return window.innerHeight || document.documentElement.clientHeight || 768;
}

function getTouchById(list: TouchList, id: number): Touch | null {
  for (let i = 0; i < list.length; i += 1) {
    const t = list[i];
    if (t && t.identifier === id) return t;
  }
  return null;
}

function isRectHit(x: number, y: number, r: DOMRect, pad = 0): boolean {
  return x >= r.left - pad && x <= r.right + pad && y >= r.top - pad && y <= r.bottom + pad;
}

function getDragOrigin(el: HTMLElement): { x: number; y: number } {
  const prev = el.style.transform;
  el.style.transform = '';
  const r = el.getBoundingClientRect();
  el.style.transform = prev;
  return { x: r.left, y: r.top };
}

function pickNearestSlot(
  slots: SlotRecord[],
  x: number,
  y: number,
  currentId: string | null,
): SlotRecord | null {
  if (!slots.length) return null;
  for (const s of slots) {
    if (isRectHit(x, y, s.rect, 0)) return s;
  }
  let best = slots[0];
  let bestDist = Infinity;
  let curDist = Infinity;
  let curSlot: SlotRecord | null = null;
  for (const s of slots) {
    const cx = (s.rect.left + s.rect.right) / 2;
    const cy = (s.rect.top + s.rect.bottom) / 2;
    const d = Math.hypot(x - cx, y - cy);
    if (s.id === currentId) {
      curDist = d;
      curSlot = s;
    }
    if (d < bestDist) {
      bestDist = d;
      best = s;
    }
  }
  if (curSlot && best.id !== curSlot.id && curDist - bestDist < SWAP_HYSTERESIS_PX) {
    return curSlot;
  }
  return best;
}

function findDropPill(
  switcher: HTMLElement | null,
  x: number,
  y: number,
  excludeId: string,
): HTMLElement | null {
  if (!switcher) return null;
  const pills = Array.from(switcher.querySelectorAll<HTMLElement>('.pane-pill[data-pane-id]')).filter(
    (p) => p.dataset.paneId !== excludeId,
  );
  if (!pills.length) return null;
  for (const p of pills) {
    if (isRectHit(x, y, p.getBoundingClientRect(), 6)) return p;
  }
  const barRect = switcher.getBoundingClientRect();
  if (!isRectHit(x, y, barRect, 36)) return null;
  let best = pills[0];
  let bestDist = Infinity;
  for (const p of pills) {
    const r = p.getBoundingClientRect();
    const cx = (r.left + r.right) / 2;
    const cy = (r.top + r.bottom) / 2;
    const d = Math.hypot(x - cx, y - cy);
    if (d < bestDist) {
      bestDist = d;
      best = p;
    }
  }
  return best;
}

function flipElements(els: HTMLElement[], mutate: () => void): void {
  const unique = Array.from(new Set(els.filter((el) => el && el.isConnected)));
  if (!unique.length || prefersReducedMotion()) {
    mutate();
    return;
  }
  const before = new Map<HTMLElement, DOMRect>();
  for (const el of unique) {
    el.style.transition = '';
    el.style.transform = '';
    before.set(el, el.getBoundingClientRect());
  }
  mutate();
  for (const el of unique) {
    if (!el.isConnected) continue;
    const prev = before.get(el);
    if (!prev) continue;
    const next = el.getBoundingClientRect();
    const dx = prev.left - next.left;
    const dy = prev.top - next.top;
    if (Math.abs(dx) < 1 && Math.abs(dy) < 1) continue;
    el.style.transition = 'none';
    el.style.transform = `translate3d(${dx.toFixed(1)}px, ${dy.toFixed(1)}px, 0)`;
    el.getBoundingClientRect();
    el.style.transition = `transform ${FLIP_MS}ms ${FLIP_EASE}`;
    el.style.transform = '';
    window.setTimeout(() => {
      if (el.style.transition.includes(`${FLIP_MS}ms`)) el.style.transition = '';
    }, FLIP_MS + 40);
  }
}

export function createWorkspaceDrag(host: WorkspaceHostAdapter): WorkspaceDragHandle {
  const boundStages = new WeakSet<HTMLElement>();
  let stageRef: HTMLElement | null = null;
  let latestCtx: ImpPaneDragContext | null = null;
  let session: DragSession | null = null;
  let suppressClickUntil = 0;
  let lastTouchStartTs = 0;
  let renderDeferred = false;

  function canDragPanes(): boolean {
    if (!latestCtx?.win) return false;
    if (latestCtx.win.zoomed_pane) return false;
    return collectPanes(latestCtx.win.root).length > 1;
  }

  function hasMultiVisiblePanes(): boolean {
    return Boolean(
      canDragPanes() &&
        stageRef &&
        stageRef.querySelectorAll('.pane[data-pane-id]').length > 1,
    );
  }

  function setFloatingPosition(s: DragSession): void {
    const r = s.dragEl.getBoundingClientRect();
    const origW = s.dragEl.offsetWidth || r.width || 240;
    const origH = s.dragEl.offsetHeight || r.height || 44;
    const dx = s.lastClientX - s.startX;
    const dy = s.lastClientY - s.startY;
    const scrollDelta = s.scrollContainer ? s.scrollContainer.scrollTop - s.startScrollTop : 0;
    const vw = getViewportWidth();
    const vh = getViewportHeight();
    let tx = dx;
    let ty = dy + (s.mode === 'pill' ? 0 : scrollDelta);
    const origin = getDragOrigin(s.dragEl);
    const left = origin.x + tx;
    const top = origin.y + ty;
    const minLeft = -origW * 0.65;
    const maxLeft = vw - origW * 0.35;
    const minTop = 4;
    const maxTop = vh - Math.min(48, origH);
    if (left < minLeft) tx += minLeft - left;
    else if (left > maxLeft) tx += maxLeft - left;
    if (top < minTop) ty += minTop - top;
    else if (top > maxTop) ty += maxTop - top;
    s.dragEl.style.transform = `translate3d(${tx.toFixed(1)}px, ${ty.toFixed(1)}px, 0) scale(${s.scale})`;
  }

  function refreshSlotRects(s: DragSession): void {
    for (const slot of s.slots) {
      if (slot.slotEl.isConnected) {
        slot.rect = slot.slotEl.getBoundingClientRect();
      }
    }
  }

  function collectPaneSlots(stage: HTMLElement): SlotRecord[] {
    const out: SlotRecord[] = [];
    const panes = Array.from(stage.querySelectorAll<HTMLElement>('.pane[data-pane-id]'));
    for (const paneEl of panes) {
      const id = paneEl.dataset.paneId || '';
      const slotEl = paneEl.parentElement;
      if (!id || !slotEl) continue;
      const title =
        paneEl.querySelector('.pane-title')?.textContent?.trim() ||
        paneEl.dataset.paneKind ||
        id;
      out.push({
        id,
        label: title,
        rect: slotEl.getBoundingClientRect(),
        slotEl,
        paneEl,
      });
    }
    return out;
  }

  function collectPillSlots(switcher: HTMLElement): SlotRecord[] {
    const out: SlotRecord[] = [];
    const pills = Array.from(switcher.querySelectorAll<HTMLElement>('.pane-pill[data-pane-id]'));
    for (const pillEl of pills) {
      const id = pillEl.dataset.paneId || '';
      if (!id) continue;
      out.push({
        id,
        label: pillEl.textContent?.trim() || id,
        rect: pillEl.getBoundingClientRect(),
        slotEl: pillEl,
        paneEl: pillEl,
      });
    }
    return out;
  }

  function previewPaneSwap(s: DragSession, targetId: string | null): void {
    const normalized = targetId === s.srcId ? null : targetId;
    if (s.hoverTargetId === normalized) return;
    const prevTargetId = s.hoverTargetId;
    s.hoverTargetId = normalized;

    const srcRec = s.slots.find((r) => r.id === s.srcId);
    const prevRec = prevTargetId ? s.slots.find((r) => r.id === prevTargetId) : null;
    const nextRec = normalized ? s.slots.find((r) => r.id === normalized) : null;
    if (!srcRec || !s.placeholder) return;

    const animated: HTMLElement[] = [];
    if (prevRec) animated.push(prevRec.paneEl);
    if (nextRec) animated.push(nextRec.paneEl);

    flipElements(animated, () => {
      if (prevRec && prevRec.slotEl.isConnected && prevRec.paneEl.parentElement !== prevRec.slotEl) {
        if (prevRec.originMarker?.parentNode === prevRec.slotEl) {
          prevRec.slotEl.insertBefore(prevRec.paneEl, prevRec.originMarker);
        } else {
          prevRec.slotEl.appendChild(prevRec.paneEl);
        }
      }
      if (nextRec && nextRec.slotEl.isConnected && srcRec.slotEl.isConnected) {
        if (srcRec.originMarker?.parentNode === srcRec.slotEl) {
          srcRec.slotEl.insertBefore(nextRec.paneEl, srcRec.originMarker);
        } else {
          srcRec.slotEl.appendChild(nextRec.paneEl);
        }
        if (nextRec.originMarker?.parentNode === nextRec.slotEl) {
          nextRec.slotEl.insertBefore(s.placeholder!, nextRec.originMarker);
        } else {
          nextRec.slotEl.appendChild(s.placeholder!);
        }
        s.placeholder!.textContent = `Drop to swap with ${nextRec.label}`;
        s.placeholder!.classList.add('is-target');
      } else if (srcRec.slotEl.isConnected) {
        if (srcRec.originMarker?.parentNode === srcRec.slotEl) {
          srcRec.slotEl.insertBefore(s.placeholder!, srcRec.originMarker);
        } else {
          srcRec.slotEl.appendChild(s.placeholder!);
        }
        s.placeholder!.textContent = `Drop to keep ${srcRec.label} here`;
        s.placeholder!.classList.remove('is-target');
      }
    });
    if (s.switcherEl) {
      s.switcherEl.querySelectorAll<HTMLElement>('.pane-pill[data-pane-id]').forEach((p) => {
        p.classList.toggle('is-drop-target', Boolean(normalized && p.dataset.paneId === normalized));
      });
    }
  }

  function previewPillHover(s: DragSession, targetId: string | null): void {
    const normalized = targetId === s.srcId ? null : targetId;
    if (s.hoverTargetId === normalized) return;
    s.hoverTargetId = normalized;
    if (!s.switcherEl) return;
    s.switcherEl.querySelectorAll<HTMLElement>('.pane-pill[data-pane-id]').forEach((p) => {
      p.classList.toggle('is-drop-target', Boolean(normalized && p.dataset.paneId === normalized));
    });
  }

  function startAutoScroll(s: DragSession): void {
    if (s.autoScrollRaf !== null || !s.scrollContainer) return;
    const step = (): void => {
      if (!session || session !== s || !s.started || !s.scrollContainer) {
        s.autoScrollRaf = null;
        return;
      }
      const box = s.scrollContainer.getBoundingClientRect();
      const topDist = s.lastClientY - box.top;
      const botDist = box.bottom - s.lastClientY;
      let delta = 0;
      if (topDist < AUTO_SCROLL_EDGE_PX) {
        delta = -Math.ceil(
          ((AUTO_SCROLL_EDGE_PX - Math.max(0, topDist)) / AUTO_SCROLL_EDGE_PX) * AUTO_SCROLL_MAX_PX,
        );
      } else if (botDist < AUTO_SCROLL_EDGE_PX) {
        delta = Math.ceil(
          ((AUTO_SCROLL_EDGE_PX - Math.max(0, botDist)) / AUTO_SCROLL_EDGE_PX) * AUTO_SCROLL_MAX_PX,
        );
      }
      if (delta !== 0) {
        const prevTop = s.scrollContainer.scrollTop;
        s.scrollContainer.scrollTop = prevTop + delta;
        if (s.scrollContainer.scrollTop !== prevTop) {
          refreshSlotRects(s);
          updateDragHit(s);
        }
      }
      s.autoScrollRaf = window.requestAnimationFrame(step);
    };
    s.autoScrollRaf = window.requestAnimationFrame(step);
  }

  function updateDragHit(s: DragSession): void {
    if (!s.started) return;
    if (s.mode === 'pane-multi') {
      refreshSlotRects(s);
      if (s.switcherEl && isRectHit(s.lastClientX, s.lastClientY, s.switcherEl.getBoundingClientRect(), 0)) {
        const pillHit = findDropPill(s.switcherEl, s.lastClientX, s.lastClientY, s.srcId);
        if (pillHit?.dataset.paneId && s.slots.some((sl) => sl.id === pillHit.dataset.paneId)) {
          previewPaneSwap(s, pillHit.dataset.paneId);
          return;
        }
      }
      const nearest = pickNearestSlot(s.slots, s.lastClientX, s.lastClientY, s.hoverTargetId || s.srcId);
      previewPaneSwap(s, nearest ? nearest.id : null);
    } else if (s.mode === 'pane-to-pill' || s.mode === 'pill') {
      const pill = findDropPill(s.switcherEl, s.lastClientX, s.lastClientY, s.srcId);
      previewPillHover(s, pill?.dataset.paneId || null);
    }
  }

  function activateDrag(s: DragSession): void {
    if (s.started || !stageRef) return;
    if (s.holdTimer !== null) {
      window.clearTimeout(s.holdTimer);
      s.holdTimer = null;
    }
    window.getSelection()?.removeAllRanges();
    s.started = true;
    suppressClickUntil = Date.now() + 450;
    document.body.classList.add('is-pane-dragging');
    s.dragEl.classList.remove('is-pane-holding', 'is-pill-holding');

    if (s.inputKind === 'pointer' && s.pointerType !== 'touch' && !s.captured) {
      try {
        stageRef.setPointerCapture(s.pointerId);
        s.captured = true;
      } catch {
        // Ignore if pointer capture is unavailable on synthetic events.
      }
    }

    const r = s.dragEl.getBoundingClientRect();
    const stackBody = stageRef.querySelector<HTMLElement>('.pane-stage-body.is-phone-stack');
    s.scrollContainer = stackBody && stackBody.contains(s.dragEl) ? stackBody : null;
    s.startScrollTop = s.scrollContainer ? s.scrollContainer.scrollTop : 0;

    if (s.mode === 'pane-multi') {
      s.slots = collectPaneSlots(stageRef);
      for (const slot of s.slots) {
        if (slot.slotEl.isConnected) {
          const marker = document.createComment(`pane-drag-origin:${slot.id}`);
          slot.slotEl.insertBefore(marker, slot.paneEl.nextSibling);
          slot.originMarker = marker;
        }
      }
      const srcRec = s.slots.find((x) => x.id === s.srcId);
      s.srcSlot = srcRec ? srcRec.slotEl : s.dragEl.parentElement;
      const ph = document.createElement('div');
      ph.className = 'pane-drop-slot';
      ph.dataset.dropPaneId = s.srcId;
      ph.style.minHeight = `${Math.max(60, Math.round(r.height))}px`;
      ph.textContent = `Drop to keep ${srcRec?.label || s.srcId} here`;
      s.placeholder = ph;
      if (s.srcSlot && s.dragEl.parentElement === s.srcSlot) {
        s.srcSlot.insertBefore(ph, s.dragEl);
      }
      s.dragEl.classList.add('is-dragged-pane');
      s.dragEl.style.position = 'fixed';
      s.dragEl.style.left = `${r.left}px`;
      s.dragEl.style.top = `${r.top}px`;
      s.dragEl.style.width = `${r.width}px`;
      s.dragEl.style.height = `${r.height}px`;
      s.dragEl.style.margin = '0';
      s.dragEl.style.zIndex = '55';
      s.dragEl.style.pointerEvents = 'none';
      s.dragEl.style.transformOrigin = s.transformOrigin;
      if (s.switcherEl) s.switcherEl.classList.add('is-drop-zone');
      startAutoScroll(s);
    } else if (s.mode === 'pane-to-pill') {
      s.srcSlot = s.dragEl.parentElement;
      const ph = document.createElement('div');
      ph.className = 'pane-drop-slot';
      ph.dataset.dropPaneId = s.srcId;
      ph.style.minHeight = `${Math.max(120, Math.round(r.height))}px`;
      ph.textContent = 'Drop onto a tab above to swap';
      s.placeholder = ph;
      if (s.srcSlot && s.dragEl.parentElement === s.srcSlot) {
        s.srcSlot.insertBefore(ph, s.dragEl);
      }
      s.dragEl.classList.add('is-dragged-pane');
      s.dragEl.style.position = 'fixed';
      s.dragEl.style.left = `${r.left}px`;
      s.dragEl.style.top = `${r.top}px`;
      s.dragEl.style.width = `${r.width}px`;
      s.dragEl.style.height = `${Math.min(r.height, 260)}px`;
      s.dragEl.style.margin = '0';
      s.dragEl.style.zIndex = '55';
      s.dragEl.style.pointerEvents = 'none';
      s.dragEl.style.transformOrigin = s.transformOrigin;
      if (s.switcherEl) s.switcherEl.classList.add('is-drop-zone');
    } else if (s.mode === 'pill') {
      if (s.switcherEl) s.slots = collectPillSlots(s.switcherEl);
      s.srcSlot = s.dragEl.parentElement;
      const ph = document.createElement('span');
      ph.className = 'pane-pill-drop-slot';
      ph.style.width = `${Math.round(r.width)}px`;
      ph.style.height = `${Math.round(r.height)}px`;
      s.placeholder = ph;
      if (s.srcSlot && s.dragEl.parentElement === s.srcSlot) {
        s.srcSlot.insertBefore(ph, s.dragEl);
      }
      s.dragEl.classList.add('is-dragged-pill');
      s.dragEl.style.position = 'fixed';
      s.dragEl.style.left = `${r.left}px`;
      s.dragEl.style.top = `${r.top}px`;
      s.dragEl.style.width = `${r.width}px`;
      s.dragEl.style.height = `${r.height}px`;
      s.dragEl.style.margin = '0';
      s.dragEl.style.zIndex = '60';
      s.dragEl.style.pointerEvents = 'none';
      s.dragEl.style.transformOrigin = 'center center';
      if (s.switcherEl) s.switcherEl.classList.add('is-drop-zone');
    }

    if (
      typeof navigator !== 'undefined' &&
      typeof navigator.vibrate === 'function' &&
      s.pointerType === 'touch'
    ) {
      try {
        navigator.vibrate(12);
      } catch {
        // Ignore blocked vibration.
      }
    }
    setFloatingPosition(s);
    updateDragHit(s);
  }

  function clearFloatingStyles(el: HTMLElement): void {
    el.classList.remove('is-dragged-pane', 'is-dragged-pill', 'is-pane-holding', 'is-pill-holding');
    el.style.position = '';
    el.style.left = '';
    el.style.top = '';
    el.style.width = '';
    el.style.height = '';
    el.style.margin = '';
    el.style.zIndex = '';
    el.style.pointerEvents = '';
    el.style.transform = '';
    el.style.transformOrigin = '';
    el.style.transition = '';
  }

  function commitSwap(srcId: string, dstId: string, mode: DragMode): void {
    const win = latestCtx?.win;
    const wasActive = win?.active_pane === srcId;
    if (win && (wasActive || win.active_pane === dstId)) {
      latestCtx?.onSwapPinned(win.id, dstId, srcId);
    }
    const runCmd = latestCtx?.helpers?.runCmd || host.getRunCmd();
    if (!runCmd || !srcId || !dstId || srcId === dstId) return;
    void propose(WORKSPACE_DOORS.swapPane, {
      runCmd,
      a: srcId,
      b: dstId,
      selectAfter: wasActive || mode === 'pane-to-pill',
    }).catch(() => {});
  }

  function cleanupDrag(commit: boolean): void {
    const s = session;
    if (!s) return;
    session = null;
    if (s.holdTimer !== null) {
      window.clearTimeout(s.holdTimer);
      s.holdTimer = null;
    }
    if (s.autoScrollRaf !== null) {
      window.cancelAnimationFrame(s.autoScrollRaf);
      s.autoScrollRaf = null;
    }
    if (s.captured && s.inputKind === 'pointer' && stageRef) {
      try {
        stageRef.releasePointerCapture(s.pointerId);
      } catch {
        // Ignore if capture was already released.
      }
    }
    document.body.classList.remove('is-pane-dragging');
    s.dragEl.classList.remove('is-pane-holding', 'is-pill-holding');
    if (s.switcherEl) {
      s.switcherEl.classList.remove('is-drop-zone');
      s.switcherEl.querySelectorAll('.pane-pill.is-drop-target').forEach((p) => {
        p.classList.remove('is-drop-target');
      });
    }

    const wasStarted = s.started;
    const dstId = commit && wasStarted ? s.hoverTargetId : null;
    const shouldSwap = Boolean(dstId && dstId !== s.srcId);
    const dragMode = s.mode;
    const srcId = s.srcId;

    if (wasStarted) {
      const placeBack = (): void => {
        if (s.mode === 'pane-multi') {
          if (shouldSwap && dstId) {
            const dstRec = s.slots.find((r) => r.id === dstId);
            if (dstRec && dstRec.slotEl.isConnected) {
              if (s.placeholder && s.placeholder.parentElement === dstRec.slotEl) {
                dstRec.slotEl.insertBefore(s.dragEl, s.placeholder);
              } else {
                dstRec.slotEl.appendChild(s.dragEl);
              }
            }
          } else {
            for (const slot of s.slots) {
              if (slot.id === s.srcId) continue;
              if (slot.slotEl.isConnected && slot.paneEl.parentElement !== slot.slotEl) {
                if (slot.originMarker?.parentNode === slot.slotEl) {
                  slot.slotEl.insertBefore(slot.paneEl, slot.originMarker);
                } else {
                  slot.slotEl.appendChild(slot.paneEl);
                }
              }
            }
            const srcRec = s.slots.find((r) => r.id === s.srcId);
            if (srcRec && srcRec.slotEl.isConnected) {
              if (s.placeholder && s.placeholder.parentElement === srcRec.slotEl) {
                srcRec.slotEl.insertBefore(s.dragEl, s.placeholder);
              } else if (srcRec.originMarker?.parentNode === srcRec.slotEl) {
                srcRec.slotEl.insertBefore(s.dragEl, srcRec.originMarker);
              } else {
                srcRec.slotEl.appendChild(s.dragEl);
              }
            }
          }
        } else if (s.mode === 'pill') {
          if (s.srcSlot?.isConnected) {
            if (s.placeholder && s.placeholder.parentElement === s.srcSlot) {
              s.srcSlot.insertBefore(s.dragEl, s.placeholder);
            } else {
              s.srcSlot.appendChild(s.dragEl);
            }
          }
        } else if (
          s.mode === 'pane-to-pill' &&
          s.srcSlot?.isConnected &&
          s.dragEl.parentElement !== s.srcSlot
        ) {
          if (s.placeholder && s.placeholder.parentElement === s.srcSlot) {
            s.srcSlot.insertBefore(s.dragEl, s.placeholder);
          } else {
            s.srcSlot.appendChild(s.dragEl);
          }
        }
        if (s.placeholder?.parentElement) s.placeholder.remove();
        for (const slot of s.slots) {
          if (slot.originMarker?.parentNode) slot.originMarker.remove();
        }
        clearFloatingStyles(s.dragEl);
      };

      if (!prefersReducedMotion() && s.dragEl.isConnected) {
        animateFlip([s.dragEl], placeBack, { durationMs: FLIP_MS });
      } else {
        placeBack();
      }
    }

    if (shouldSwap && dstId) {
      suppressClickUntil = Date.now() + 500;
      commitSwap(srcId, dstId, dragMode);
    }
    if (renderDeferred) {
      renderDeferred = false;
      window.requestAnimationFrame(() => {
        if (!session) {
          if (latestCtx?.onRequestRerender) latestCtx.onRequestRerender();
          else host.getRerender()?.();
        }
      });
    }
  }

  function beginCandidateSession(seed: DragSessionSeed): void {
    session = {
      ...seed,
      lastClientX: seed.startX,
      lastClientY: seed.startY,
      started: false,
      captured: false,
      holdTimer: null,
      autoScrollRaf: null,
      slots: [],
      scrollContainer: null,
      startScrollTop: 0,
      srcSlot: null,
      placeholder: null,
      hoverTargetId: null,
    };

    if (session.pointerType === 'touch') {
      if (session.allowImmediateTouchDrag) {
        session.dragEl.classList.add('is-pane-holding');
      } else {
        session.dragEl.classList.add(session.mode === 'pill' ? 'is-pill-holding' : 'is-pane-holding');
      }
      const sRef = session;
      const holdMs = sRef.mode === 'pill' ? PILL_TOUCH_HOLD_MS : TOUCH_HOLD_MS;
      sRef.holdTimer = window.setTimeout(() => {
        if (session !== sRef || sRef.started) return;
        sRef.holdTimer = null;
        activateDrag(sRef);
      }, holdMs);
    }
  }

  function buildSessionSeedFromTarget(
    stage: HTMLElement,
    target: HTMLElement,
    clientX: number,
    clientY: number,
    pointerType: string,
    inputKind: 'touch' | 'pointer',
    pointerId: number,
    touchId: number | null,
  ): DragSessionSeed | null {
    const switcherEl = stage.querySelector<HTMLElement>('.pane-switcher');
    const pill = target.closest<HTMLElement>('.pane-pill[data-pane-id]');
    if (pill && stage.contains(pill) && pill.dataset.paneId) {
      return {
        mode: 'pill',
        inputKind,
        pointerId,
        touchId,
        pointerType,
        fromGrip: false,
        slopPx: PILL_DRAG_SLOP_PX,
        startX: clientX,
        startY: clientY,
        dragEl: pill,
        srcId: pill.dataset.paneId,
        allowImmediateTouchDrag: false,
        switcherEl,
        scale: PILL_DRAG_SCALE,
        transformOrigin: 'center center',
      };
    }

    if (target.closest(INTERACTIVE_SELECTOR)) return null;
    const grip = target.closest<HTMLElement>('.pane-grip');
    if (!grip || !stage.contains(grip)) return null;
    const paneEl = grip.closest<HTMLElement>('.pane[data-pane-id]');
    if (!paneEl || !paneEl.dataset.paneId) return null;

    const multiVisible = hasMultiVisiblePanes();
    const mode: DragMode = multiVisible ? 'pane-multi' : 'pane-to-pill';
    if (mode === 'pane-to-pill' && !switcherEl) return null;
    const rect = paneEl.getBoundingClientRect();
    const ox = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const oy = Math.max(0, Math.min(rect.height, clientY - rect.top));
    return {
      mode,
      inputKind,
      pointerId,
      touchId,
      pointerType,
      fromGrip: true,
      slopPx: GRIP_DRAG_SLOP_PX,
      startX: clientX,
      startY: clientY,
      dragEl: paneEl,
      srcId: paneEl.dataset.paneId,
      allowImmediateTouchDrag: true,
      switcherEl,
      scale: mode === 'pane-to-pill' ? PANE_TO_PILL_SCALE : PANE_DRAG_SCALE,
      transformOrigin: `${ox.toFixed(1)}px ${oy.toFixed(1)}px`,
    };
  }

  function advanceActiveSession(
    s: DragSession,
    clientX: number,
    clientY: number,
    preventDefault: () => void,
  ): void {
    s.lastClientX = clientX;
    s.lastClientY = clientY;
    const dist = Math.hypot(clientX - s.startX, clientY - s.startY);

    if (!s.started) {
      if (s.pointerType === 'touch' && !s.allowImmediateTouchDrag) {
        const cancelSlop = s.mode === 'pill' ? PILL_SCROLL_CANCEL_PX : PANE_HOLD_CANCEL_PX;
        if (dist > cancelSlop) cleanupDrag(false);
        return;
      }
      if (dist >= s.slopPx) {
        activateDrag(s);
        preventDefault();
      }
      return;
    }

    preventDefault();
    setFloatingPosition(s);
    updateDragHit(s);
  }

  function onTouchStart(ev: TouchEvent): void {
    lastTouchStartTs = Date.now();
    suppressClickUntil = 0;
    const stage = ev.currentTarget as HTMLElement | null;
    if (!stage || !canDragPanes()) return;
    if (ev.touches.length > 1) {
      if (session && session.inputKind === 'touch' && !session.started) {
        cleanupDrag(false);
      }
      return;
    }
    if (session) {
      if (!session.started || !session.dragEl.isConnected) {
        cleanupDrag(false);
      } else {
        return;
      }
    }
    const touch = ev.changedTouches[0] || ev.touches[0];
    const target = ev.target as HTMLElement | null;
    if (!touch || !target) return;
    const seed = buildSessionSeedFromTarget(
      stage,
      target,
      touch.clientX,
      touch.clientY,
      'touch',
      'touch',
      -1,
      touch.identifier,
    );
    if (!seed) return;
    if (seed.fromGrip && ev.cancelable) {
      ev.preventDefault();
    }
    beginCandidateSession(seed);
  }

  function onTouchMove(ev: TouchEvent): void {
    const s = session;
    if (!s || s.inputKind !== 'touch' || s.touchId === null) return;
    const touch = getTouchById(ev.changedTouches, s.touchId) || getTouchById(ev.touches, s.touchId);
    if (!touch) return;
    if (!s.started && (s.allowImmediateTouchDrag || s.fromGrip) && ev.cancelable) {
      ev.preventDefault();
    }
    advanceActiveSession(s, touch.clientX, touch.clientY, () => {
      if (ev.cancelable) ev.preventDefault();
    });
  }

  function onTouchEnd(ev: TouchEvent): void {
    const s = session;
    if (!s || s.inputKind !== 'touch' || s.touchId === null) return;
    const touch = getTouchById(ev.changedTouches, s.touchId);
    if (!touch && ev.touches.length > 0) return;
    if (touch) {
      s.lastClientX = touch.clientX;
      s.lastClientY = touch.clientY;
    }
    if (s.started && ev.cancelable) ev.preventDefault();
    cleanupDrag(true);
  }

  function onTouchCancel(): void {
    const s = session;
    if (!s || s.inputKind !== 'touch') return;
    cleanupDrag(false);
  }

  function onPointerDown(ev: PointerEvent): void {
    const stage = ev.currentTarget as HTMLElement | null;
    if (!stage || !canDragPanes()) return;
    if (
      ev.pointerType === 'touch' &&
      (session?.inputKind === 'touch' || Date.now() - lastTouchStartTs < 100)
    ) {
      return;
    }
    suppressClickUntil = 0;
    if (session) {
      if (!session.started || !session.dragEl.isConnected) {
        cleanupDrag(false);
      } else {
        return;
      }
    }
    if (ev.pointerType === 'mouse' && ev.button !== 0) return;
    const target = ev.target as HTMLElement | null;
    if (!target) return;
    const seed = buildSessionSeedFromTarget(
      stage,
      target,
      ev.clientX,
      ev.clientY,
      ev.pointerType || 'mouse',
      'pointer',
      ev.pointerId,
      null,
    );
    if (!seed) return;
    beginCandidateSession(seed);
  }

  function onPointerMove(ev: PointerEvent): void {
    const s = session;
    if (!s || s.inputKind !== 'pointer' || ev.pointerId !== s.pointerId) return;
    advanceActiveSession(s, ev.clientX, ev.clientY, () => {
      ev.preventDefault();
    });
  }

  function onPointerUp(ev: PointerEvent): void {
    const s = session;
    if (!s || s.inputKind !== 'pointer' || ev.pointerId !== s.pointerId) return;
    s.lastClientX = ev.clientX;
    s.lastClientY = ev.clientY;
    cleanupDrag(true);
  }

  function onPointerCancel(ev: PointerEvent): void {
    const s = session;
    if (!s || s.inputKind !== 'pointer' || ev.pointerId !== s.pointerId) return;
    cleanupDrag(false);
  }

  function onKeyDown(ev: KeyboardEvent): void {
    if (ev.key === 'Escape' && session) {
      ev.preventDefault();
      cleanupDrag(false);
    }
  }

  function onClickCapture(ev: MouseEvent): void {
    if (Date.now() < suppressClickUntil) {
      ev.preventDefault();
      ev.stopPropagation();
    }
  }

  function onSelectStart(ev: Event): void {
    const raw = ev.target;
    const target = raw instanceof Element ? raw : raw instanceof Node ? raw.parentElement : null;
    if (!target || target.closest('input, textarea, select, [contenteditable]')) return;
    if (session || target.closest('.pane-grip, .pane-switcher')) {
      ev.preventDefault();
    }
  }

  function onDragStart(ev: DragEvent): void {
    const raw = ev.target;
    const target = raw instanceof Element ? raw : raw instanceof Node ? raw.parentElement : null;
    if (!target || target.closest('input, textarea, select, [contenteditable]')) return;
    if (target.closest('.pane-grip, .pane-switcher')) {
      ev.preventDefault();
    }
  }

  function onContextMenu(ev: MouseEvent): void {
    const target = ev.target as HTMLElement | null;
    if (
      session?.started ||
      (session?.pointerType === 'touch' && target?.closest('.pane-grip, .pane-pill[data-pane-id]'))
    ) {
      ev.preventDefault();
    }
  }

  function onLostPointerCapture(ev: PointerEvent): void {
    if (ev.target !== stageRef) return;
    if (session && session.captured && ev.pointerId === session.pointerId) {
      session.captured = false;
      cleanupDrag(false);
    }
  }

  const onBlur = (): void => cleanupDrag(false);

  window.addEventListener('pointermove', onPointerMove, { passive: false });
  window.addEventListener('pointerup', onPointerUp);
  window.addEventListener('pointercancel', onPointerCancel);
  window.addEventListener('touchmove', onTouchMove, { passive: false });
  window.addEventListener('touchend', onTouchEnd, { passive: false });
  window.addEventListener('touchcancel', onTouchCancel);
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('blur', onBlur);

  return {
    bindStage(stage: HTMLElement): void {
      stageRef = stage;
      if (boundStages.has(stage)) return;
      boundStages.add(stage);
      stage.addEventListener('pointerdown', onPointerDown);
      stage.addEventListener('touchstart', onTouchStart, { passive: false });
      stage.addEventListener('click', onClickCapture, true);
      stage.addEventListener('selectstart', onSelectStart, true);
      stage.addEventListener('dragstart', onDragStart);
      stage.addEventListener('contextmenu', onContextMenu);
      stage.addEventListener('lostpointercapture', onLostPointerCapture);
    },
    syncContext(ctx: ImpPaneDragContext): void {
      latestCtx = ctx;
      stageRef = ctx.stage;
    },
    isDragging(): boolean {
      return Boolean(session?.started);
    },
    isActive(): boolean {
      return Boolean(
        session &&
          latestCtx?.stage &&
          session.dragEl.isConnected &&
          latestCtx.stage.contains(session.dragEl),
      );
    },
    cancelPending(): void {
      if (
        session &&
        (!session.dragEl.isConnected ||
          !latestCtx?.stage ||
          !latestCtx.stage.contains(session.dragEl))
      ) {
        cleanupDrag(false);
      }
    },
    deferRender(): void {
      renderDeferred = true;
    },
    destroy(): void {
      cleanupDrag(false);
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerup', onPointerUp);
      window.removeEventListener('pointercancel', onPointerCancel);
      window.removeEventListener('touchmove', onTouchMove);
      window.removeEventListener('touchend', onTouchEnd);
      window.removeEventListener('touchcancel', onTouchCancel);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('blur', onBlur);
    },
  };
}
