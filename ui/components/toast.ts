import {animateDismiss, animateEnter} from './motion';
import {syncTopLayerToasts} from './popup';

/** Auto-dismissing toast notification custom element (`<imp-toast>`). */
export class ImpToast extends HTMLElement {
  connectedCallback(): void {
    this.classList.add('imp-toast');
  }
}

/**
 * Return true when the browser prefers reduced motion.
 * @return {boolean} Whether reduced motion is active.
 */
function toastPrefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

/**
 * Show an auto-dismissing toast notification with smooth enter and `.is-leaving` exit.
 * @param {string} text Toast message text.
 * @param {string=} level Severity level ('info', 'ok', 'warn', 'err').
 * @param {number=} durationMs Auto-dismiss delay in milliseconds.
 * @return {?HTMLElement} Created toast element, or null when delegated.
 */
export function showToast(
  text: string,
  level: ToastLevel = 'info',
  durationMs = 3500,
): ImpToast | null {
  if (!text) return null;
  if (typeof window.TMUX_TOAST === 'function') {
    window.TMUX_TOAST(text, level, durationMs);
    return null;
  }
  let stack = document.getElementById('imp-toast-stack');
  if (!stack) {
    stack = document.createElement('div');
    stack.id = 'imp-toast-stack';
    stack.className = 'imp-toast-stack';
    stack.setAttribute('role', 'status');
    stack.setAttribute('aria-live', 'polite');
    stack.setAttribute('aria-atomic', 'false');
    document.body.appendChild(stack);
  }
  const el = document.createElement('imp-toast') as ImpToast;
  el.className = `imp-toast ${level || 'info'}`;
  el.textContent = String(text);

  let leaving = false;
  let timer: number | null = null;
  const dismiss = (): void => {
    if (leaving) return;
    leaving = true;
    if (timer !== null) {
      window.clearTimeout(timer);
      timer = null;
    }
    if (!el.parentNode) return;
    if (el.isConnected) {
      void animateDismiss(el, 'toast', () => {
        el.remove();
      });
      return;
    }
    if (toastPrefersReducedMotion()) {
      el.remove();
      return;
    }
    el.classList.add('is-leaving');
    let removed = false;
    const finish = (): void => {
      if (removed) return;
      removed = true;
      el.remove();
    };
    el.addEventListener('transitionend', finish, {once: true});
    window.setTimeout(finish, 220);
  };

  el.onclick = dismiss;
  stack.appendChild(el);
  syncTopLayerToasts();
  animateEnter(el, 'toast');
  const rawMs = Number(durationMs);
  const clampedMs = Number.isFinite(rawMs)
    ? Math.min(30_000, Math.max(400, rawMs))
    : 3500;
  timer = window.setTimeout(dismiss, clampedMs);
  return el;
}
