// Hosts the native Servers view inside the Workbench `servers` page (`switcher.embed_v1`).
//
// The host app draws its own trusted web view over `.imp-wb-servers-host`; this module only
// reports where that box is. Native content always paints above page content, so the frame is
// hidden while any Workbench overlay is open.

import type { PlatformAdapter, SwitcherFrameSpec } from '@imp/core/host/platform';
import { type ResolvedTheme, getResolvedTheme, onThemeChange } from '@imp/theme';

export const SERVERS_HOST_CLASS = 'imp-wb-servers-host';

const OVERLAY_SELECTOR = [
  'imp-dialog', 'imp-confirm-gate', 'imp-menu', 'imp-sheet', 'imp-drawer', 'imp-popover', 'imp-select', 'imp-omnibox',
].map((tag) => `${tag}[open]`).join(',');

export type ServersHostCloseReason = 'dismissed' | 'refused';

export interface ServersHostOptions {
  readonly container: HTMLElement;
  readonly switcher: NonNullable<PlatformAdapter['switcher']>;
  /**
   * The host app ended the embed. `refused` means it never showed, so the caller should open the
   * full-screen switcher instead.
   */
  readonly onClose: (reason: ServersHostCloseReason) => void;
}

/** Frame to request for `rect`, or hidden when the box is covered, collapsed, or off screen. */
export function resolveServersFrame(
  rect: { readonly left: number; readonly top: number; readonly right: number; readonly bottom: number },
  covered: boolean,
  theme: Pick<ResolvedTheme, 'id' | 'scheme'> & { readonly background?: string | undefined },
): SwitcherFrameSpec {
  const x = Math.max(0, rect.left);
  const y = Math.max(0, rect.top);
  const width = rect.right - x;
  const height = rect.bottom - y;
  if (covered || !(width >= 1) || !(height >= 1)) return { visible: false };
  return {
    visible: true, x, y, width, height,
    theme: theme.id,
    scheme: theme.scheme,
    ...(theme.background ? { backgroundColor: theme.background } : {}),
  };
}

/** Mount the host box and keep the native frame on it. Returns an idempotent teardown. */
export function mountServersHost(opts: ServersHostOptions): () => void {
  const { container, switcher } = opts;
  const doc = container.ownerDocument;
  const win = doc.defaultView;
  const ac = new AbortController();
  const { signal } = ac;
  const host = doc.createElement('section');
  host.className = SERVERS_HOST_CLASS;
  host.setAttribute('aria-label', 'Servers');
  container.appendChild(host);

  let shown = false;
  let sentKey = '';
  let sending = false;
  let dirty = false;
  let raf = 0;

  const covered = (): boolean => {
    // Drawers inside the (hidden) pages underneath do not cover the host box.
    for (const el of doc.querySelectorAll(OVERLAY_SELECTOR)) if (!container.contains(el)) return true;
    return false;
  };

  const finish = (reason: ServersHostCloseReason | null): void => {
    if (signal.aborted) return;
    ac.abort();
    if (raf) win?.cancelAnimationFrame(raf);
    host.remove();
    if (reason !== 'dismissed') void switcher.setFrame({ visible: false }).catch(() => false);
    if (reason) opts.onClose(reason);
  };

  // One request at a time, always followed by the latest state, so frames cannot arrive reordered.
  const push = async (): Promise<void> => {
    if (sending) { dirty = true; return; }
    sending = true;
    try {
      do {
        dirty = false;
        const theme = getResolvedTheme();
        const spec = resolveServersFrame(host.getBoundingClientRect(), covered(), {
          id: theme.id, scheme: theme.scheme, background: theme.colors['--imp-bg'],
        });
        const key = JSON.stringify(spec);
        if (key === sentKey) continue;
        sentKey = key;
        const ok = await switcher.setFrame(spec).catch(() => false);
        if (signal.aborted) return;
        if (!spec.visible) { shown = false; continue; }
        if (ok) {
          // Statuses may be stale from the last visit.
          if (!shown) void switcher.action('refresh').catch(() => false);
          shown = true;
        } else if (!shown) {
          finish('refused');
          return;
        }
        // A refused move keeps the last frame the host accepted.
      } while (dirty);
    } finally {
      sending = false;
    }
  };

  const schedule = (): void => {
    if (raf || signal.aborted) return;
    if (!win) { void push(); return; }
    raf = win.requestAnimationFrame(() => { raf = 0; void push(); });
  };

  const passive = { signal, passive: true } as const;
  win?.addEventListener('resize', schedule, passive);
  win?.addEventListener('scroll', schedule, { ...passive, capture: true });
  win?.visualViewport?.addEventListener('resize', schedule, passive);
  win?.visualViewport?.addEventListener('scroll', schedule, passive);
  if (win?.ResizeObserver) {
    const ro = new win.ResizeObserver(schedule);
    ro.observe(host);
    signal.addEventListener('abort', () => ro.disconnect(), { once: true });
  }
  if (win?.MutationObserver) {
    // Hide without waiting for a frame so an opening menu is never painted under native content.
    const mo = new win.MutationObserver(() => { void push(); });
    mo.observe(doc.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ['open'] });
    signal.addEventListener('abort', () => mo.disconnect(), { once: true });
  }
  onThemeChange(schedule, { signal });
  signal.addEventListener('abort', switcher.onDismiss(() => finish('dismissed')), { once: true });

  void push();
  return () => finish(null);
}
