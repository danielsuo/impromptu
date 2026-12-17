/**
 * `@imp` Bar & Navigation Feature Slice (`ui/widgets/bar/`) — pure ES2022 module.
 * Owns topbar actions, Update & Hot-Restart OneWay doors, window tabs/pickers,
 * floating `window-bar`/`toast`/`popup`, `IMP_NAV` history, and pane decorators.
 */
import { registerBarDecorators } from './decorators';
import { createFloatingController } from './floating';
import { barIconSvg, createHeaderActionsController } from './header_actions';
import { createBarHelpers } from './shared';
import { ensureBarStyles } from './styles';
import type {
  BarFeatureHandle,
  BarHostAdapter,
  BarWindowApi,
  ExtendedFloatingNavApi,
} from './types';
import { createBarUpdateController, type BarUpdateController } from './update_dialog';
import { createWindowBarController, type WindowBarController } from './window_bar';

export { registerBarDecorators } from './decorators';
export { createFloatingController, type FloatingController } from './floating';
export { createHeaderActionsController, type HeaderActionsController } from './header_actions';
export { createBarHelpers, type BarDomHelpers } from './shared';
export { ensureBarStyles } from './styles';
export type {
  BarFeatureHandle,
  BarHostAdapter,
  BarUpdateStatus,
  BarWindowApi,
  ExtendedFloatingNavApi,
  PluginBarSnapshot,
  UpdateDialogMode,
} from './types';
export { createBarUpdateController, type BarUpdateController } from './update_dialog';
export { createWindowBarController, type WindowBarController } from './window_bar';

/** Initializes and wires all `ui/widgets/bar/` widgets, doors, navigation, and decorators. */
export function registerBarFeature(host: BarHostAdapter): BarFeatureHandle {
  ensureBarStyles();
  const helpers = createBarHelpers(host);

  let navApiRef: ExtendedFloatingNavApi | null = null;
  let refreshWindowBarHostsFn: () => void = () => {};
  let windowBarCtrl: WindowBarController;
  let updateCtrl: BarUpdateController;

  windowBarCtrl = createWindowBarController(host, helpers, {
    getNavApi: () => navApiRef,
    refreshWindowBarHosts: () => refreshWindowBarHostsFn(),
  });
  updateCtrl = createBarUpdateController(host, helpers, windowBarCtrl.openAnchoredBarMenu);
  const headerCtrl = createHeaderActionsController(host, helpers, updateCtrl, windowBarCtrl);
  const floatingCtrl = createFloatingController(host, helpers, {
    mountRollup: headerCtrl.mountRollup,
  });

  navApiRef = floatingCtrl.navApi;
  refreshWindowBarHostsFn = floatingCtrl.refreshWindowBarHosts;

  const barApi: BarWindowApi = {
    mountRollup: headerCtrl.mountRollup,
    mkBtn: helpers.mkBtn,
    svgEl: helpers.svgEl,
    activateWindow: windowBarCtrl.activateWindowTarget,
    refreshWindowBarHosts: floatingCtrl.refreshWindowBarHosts,
    jumpTrail: floatingCtrl.jumpToTrailIndex,
  };

  registerBarDecorators(host, helpers);

  // Lazily load `ui/widgets/aux/` and expose the Aux controller on `BarFeatureHandle`.
  let auxApiPromise: Promise<NonNullable<Window['IMP_AUX']>> | null = null;
  let auxApiResolved: NonNullable<Window['IMP_AUX']> | null = null;
  const loadAux = (): Promise<NonNullable<Window['IMP_AUX']>> => {
    if (auxApiResolved) return Promise.resolve(auxApiResolved);
    if (!auxApiPromise) {
      const auxUrl = '/widgets/aux/index.js';
        auxApiPromise = (
          import(auxUrl) as Promise<{
            registerAuxFeature: (adapter: {
              registerWidget: BarHostAdapter['registerWidget'];
              api: <T = unknown>(path: string, init?: ApiRequestOptions) => Promise<T>;
              toast: (msg: string, level?: ToastLevel) => void;
              getStoreId?: () => string | null;
            }) => NonNullable<Window['IMP_AUX']>;
          }>
        ).then((mod) => {
          auxApiResolved = mod.registerAuxFeature({
            registerWidget: (desc) => {
              host.registerWidget?.(desc);
            },
            api: async <T = unknown>(path: string, init?: ApiRequestOptions): Promise<T> => {
              const res = await host.api(path, { ...(init || {}), skipStateRefresh: true });
              if (!res || !res.ok) {
                const errData = res?.data as { error?: string } | undefined;
                throw new Error(errData?.error || `HTTP ${res?.status ?? 0}`);
              }
              return res.data as T;
            },
            toast: (msg, level) => host.toast?.(msg, level),
            getStoreId: () => host.getState()?.active_store_id ?? null,
          });
          return auxApiResolved;
        });
    }
    return auxApiPromise;
  };
  const auxApi: NonNullable<Window['IMP_AUX']> = {
    open: async (id?: string, ver?: number) => {
      const api = await loadAux();
      await api.open(id, ver);
    },
    close: () => auxApiResolved?.close(),
    toggle: () => {
      if (auxApiResolved) auxApiResolved.toggle();
      else void loadAux().then((api) => api.open());
    },
    isOpen: () => Boolean(auxApiResolved?.isOpen()),
    openArtifact: async (id: string, ver?: number) => {
      const api = await loadAux();
      await api.openArtifact(id, ver);
    },
    openBlob: async (sha: string, label?: string) => {
      const api = await loadAux();
      await api.openBlob(sha, label);
    },
    refresh: async () => {
      if (auxApiResolved) await auxApiResolved.refresh();
    },
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:aux-open', (ev: Event) => {
      const detail = (ev as CustomEvent<{
        artifactId?: string;
        version?: number;
        blobSha?: string;
        toggle?: boolean;
        closeIfOpen?: boolean;
      }>).detail || {};
      if (detail.closeIfOpen) {
        if (auxApi.isOpen()) {
          auxApi.close();
          ev.preventDefault();
        }
        return;
      }
      if (detail.blobSha) {
        void auxApi.openBlob(detail.blobSha);
      } else if (detail.artifactId) {
        void auxApi.openArtifact(detail.artifactId, detail.version);
      } else if (detail.toggle) {
        auxApi.toggle();
      } else {
        void auxApi.open();
      }
    });
  }
  helpers.registerBarWidget('aux-toggle', 'Aux Pane Toggle', { preserveDom: true }, (body) => {
    if (body.querySelector('#auxToggleBtn')) return;
    body.dataset.preserveDom = 'aux-toggle';
    body.innerHTML = '';
    const btn = host.el('button', {
      type: 'button',
      id: 'auxToggleBtn',
      class: 'w-icon-btn w-aux-toggle-btn',
      title: 'Toggle Aux Artifacts Pane',
      'aria-label': 'Toggle Aux Artifacts Pane',
      'data-aux-toggle': '1',
    });
    btn.appendChild(barIconSvg(['M4 4h16v6H4z', 'M4 14h7v6H4z', 'M15 14h5v6h-5z']));
    btn.appendChild(host.el('span', { class: 'w-aux-toggle-label' }, 'Aux'));
    btn.onclick = () => auxApi.toggle();
    body.appendChild(btn);
  });
  host.registerWidget?.({
    kind: 'aux-pane',
    title: 'Aux Artifacts',
    splitMenu: true,
    preserveDom: true,
    render: (body, pane, ctx) => {
      void loadAux().then(() => {
        host.mountWidget?.(body, pane, ctx, pane);
      });
    },
  });

  // Lazily load `ui/widgets/inbox/` (Input Prompts) and expose its controller on `BarFeatureHandle`.
  let inboxApiPromise: Promise<NonNullable<Window['IMP_INBOX']>> | null = null;
  let inboxApiResolved: NonNullable<Window['IMP_INBOX']> | null = null;
  let pendingBadgeCount = 0;
  const syncInboxBadge = (count: number): void => {
    pendingBadgeCount = Math.max(0, count);
    if (typeof document === 'undefined') return;
    const badge = document.getElementById('inboxPendingBadge');
    if (badge) {
      badge.textContent = String(pendingBadgeCount);
      badge.hidden = pendingBadgeCount === 0;
    }
  };
  const loadInbox = (): Promise<NonNullable<Window['IMP_INBOX']>> => {
    if (inboxApiResolved) return Promise.resolve(inboxApiResolved);
    if (!inboxApiPromise) {
      const inboxUrl = '/widgets/inbox/index.js';
      inboxApiPromise = (
        import(inboxUrl) as Promise<{
          registerInboxFeature: (adapter: {
            registerWidget: BarHostAdapter['registerWidget'];
            api: <T = unknown>(path: string, init?: ApiRequestOptions) => Promise<T>;
            uploadBlob: NonNullable<BarHostAdapter['uploadBlob']>;
            toast: (msg: string, level?: ToastLevel) => void;
            getStoreId?: () => string | null;
            onPendingChange?: (count: number) => void;
          }) => NonNullable<Window['IMP_INBOX']>;
        }>
      ).then((mod) => {
        inboxApiResolved = mod.registerInboxFeature({
          registerWidget: (desc) => {
            host.registerWidget?.(desc);
          },
          api: async <T = unknown>(path: string, init?: ApiRequestOptions): Promise<T> => {
            const res = await host.api(path, { ...(init || {}), skipStateRefresh: true });
            if (!res || !res.ok) {
              const errData = res?.data as { error?: string } | undefined;
              throw new Error(errData?.error || `HTTP ${res?.status ?? 0}`);
            }
            return res.data as T;
          },
          uploadBlob: (file, sid) => {
            if (!host.uploadBlob) {
              return Promise.reject(new Error('Blob upload bridge unavailable'));
            }
            return host.uploadBlob(file, sid);
          },
          toast: (msg, level) => host.toast?.(msg, level),
          getStoreId: () => host.getState()?.active_store_id ?? null,
          onPendingChange: syncInboxBadge,
        });
        return inboxApiResolved;
      });
    }
    return inboxApiPromise;
  };
  const inboxApi: NonNullable<Window['IMP_INBOX']> = {
    open: async (id?: string) => {
      const api = await loadInbox();
      await api.open(id);
    },
    close: () => inboxApiResolved?.close(),
    toggle: () => {
      if (inboxApiResolved) inboxApiResolved.toggle();
      else void loadInbox().then((api) => api.open());
    },
    isOpen: () => Boolean(inboxApiResolved?.isOpen()),
    refresh: async () => {
      if (inboxApiResolved) {
        await inboxApiResolved.refresh();
      } else {
        const sid = host.getState()?.active_store_id;
        const qs = sid ? `?status=pending&kind=input_request&store=${encodeURIComponent(sid)}` : '?status=pending&kind=input_request';
        const res = await host.api<{ pending_input_count?: number }>(`/api/inbox${qs}`, {
          skipStateRefresh: true,
        });
        if (res?.ok && res.data) {
          syncInboxBadge(Number(res.data.pending_input_count ?? 0));
        }
      }
    },
    pendingCount: () => (inboxApiResolved ? inboxApiResolved.pendingCount() : pendingBadgeCount),
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:inbox-open', (ev: Event) => {
      const detail =
        (
          ev as CustomEvent<{
            itemId?: string;
            toggle?: boolean;
            closeIfOpen?: boolean;
          }>
        ).detail || {};
      if (detail.closeIfOpen) {
        if (inboxApi.isOpen()) {
          inboxApi.close();
          ev.preventDefault();
        }
        return;
      }
      if (detail.toggle) {
        inboxApi.toggle();
      } else {
        void inboxApi.open(detail.itemId);
      }
    });

    // Live SSE (`imp-store-event`) and multi-store switch (`imp-store-state`) badge + drawer refresh.
    let inboxRefreshTimer: ReturnType<typeof setTimeout> | null = null;
    const scheduleInboxRefresh = (): void => {
      if (inboxRefreshTimer) return;
      inboxRefreshTimer = setTimeout(() => {
        inboxRefreshTimer = null;
        void inboxApi.refresh();
      }, 80);
    };
    window.addEventListener('imp-store-event', (ev: Event) => {
      const d = (ev as CustomEvent<Record<string, unknown>>).detail || {};
      const kind = typeof d.kind === 'string' ? d.kind : '';
      const target = typeof d.target === 'string' ? d.target : '';
      const nodeKind = typeof d.node_kind === 'string' ? d.node_kind : '';
      if (
        kind === 'input.requested' ||
        kind === 'input.responded' ||
        kind === 'refresh' ||
        nodeKind === 'inbox' ||
        target.startsWith('inbox_')
      ) {
        scheduleInboxRefresh();
      }
    });
    let lastInboxStoreId: string | null = host.getState()?.active_store_id ?? null;
    window.addEventListener('imp-store-state', () => {
      const nextStoreId = host.getState()?.active_store_id ?? null;
      if (nextStoreId !== lastInboxStoreId) {
        lastInboxStoreId = nextStoreId;
        scheduleInboxRefresh();
      }
    });
  }
  helpers.registerBarWidget('inbox-toggle', 'Inbox Prompts Toggle', { preserveDom: true }, (body) => {
    if (body.querySelector('#inboxToggleBtn')) {
      return;
    }
    body.dataset.preserveDom = 'inbox-toggle';
    body.innerHTML = '';
    const btn = host.el('button', {
      type: 'button',
      id: 'inboxToggleBtn',
      class: 'w-icon-btn w-inbox-toggle-btn',
      title: 'Toggle Input Prompts Inbox',
      'aria-label': 'Toggle Input Prompts Inbox',
      'data-inbox-toggle': '1',
    });
    btn.appendChild(
      barIconSvg([
        'M22 12h-6l-2 3h-4l-2-3H2',
        'M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z',
      ]),
    );
    btn.appendChild(host.el('span', { class: 'w-inbox-toggle-label' }, 'Inbox'));
    const badge = host.el('span', {
      id: 'inboxPendingBadge',
      class: 'w-inbox-badge',
    });
    badge.hidden = pendingBadgeCount === 0;
    badge.textContent = String(pendingBadgeCount);
    btn.appendChild(badge);
    btn.onclick = () => inboxApi.toggle();
    body.appendChild(btn);
    void inboxApi.refresh();
  });
  host.registerWidget?.({
    kind: 'input-prompt',
    title: 'Input Prompts',
    splitMenu: true,
    preserveDom: true,
    render: (body, pane, ctx) => {
      void loadInbox().then(() => {
        host.mountWidget?.(body, pane, ctx, pane);
      });
    },
  });

  // Lazily load `ui/widgets/branches/` (Thread Forking & Branch Lineage).
  let branchesApiPromise: Promise<NonNullable<Window['IMP_BRANCHES']>> | null = null;
  let branchesApiResolved: NonNullable<Window['IMP_BRANCHES']> | null = null;
  const loadBranches = (): Promise<NonNullable<Window['IMP_BRANCHES']>> => {
    if (branchesApiResolved) return Promise.resolve(branchesApiResolved);
    if (!branchesApiPromise) {
      const branchesUrl = '/widgets/branches/index.js';
      branchesApiPromise = (
        import(branchesUrl) as Promise<{
          registerBranchesFeature: (adapter: {
            registerWidget: BarHostAdapter['registerWidget'];
            api: <T = unknown>(path: string, init?: ApiRequestOptions) => Promise<T>;
            toast: (msg: string, level?: ToastLevel) => void;
            getStoreId?: () => string | null;
            getActiveThreadId?: () => string | null;
          }) => NonNullable<Window['IMP_BRANCHES']>;
        }>
      ).then((mod) => {
        branchesApiResolved = mod.registerBranchesFeature({
          registerWidget: (desc) => {
            host.registerWidget?.(desc);
          },
          api: async <T = unknown>(path: string, init?: ApiRequestOptions): Promise<T> => {
            const res = await host.api(path, { ...(init || {}), skipStateRefresh: true });
            if (!res || !res.ok) {
              const errData = res?.data as { error?: string } | undefined;
              throw new Error(errData?.error || `HTTP ${res?.status ?? 0}`);
            }
            return res.data as T;
          },
          toast: (msg, level) => host.toast?.(msg, level),
          getStoreId: () => host.getState()?.active_store_id ?? null,
          getActiveThreadId: () => host.getState()?.thread_root_id ?? null,
        });
        return branchesApiResolved;
      });
    }
    return branchesApiPromise;
  };
  const branchesApi: NonNullable<Window['IMP_BRANCHES']> = {
    open: async (opts) => {
      const api = await loadBranches();
      await api.open(opts);
    },
    close: () => branchesApiResolved?.close(),
    toggle: () => {
      if (branchesApiResolved) branchesApiResolved.toggle();
      else void loadBranches().then((api) => api.open());
    },
    isOpen: () => Boolean(branchesApiResolved?.isOpen()),
    refresh: async () => {
      if (branchesApiResolved) await branchesApiResolved.refresh();
    },
    activeId: () => branchesApiResolved?.activeId() ?? null,
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:branch-open', (ev: Event) => {
      const detail =
        (
          ev as CustomEvent<{
            threadId?: string;
            anchorId?: string;
            mode?: 'lineage' | 'fork';
            toggle?: boolean;
            closeIfOpen?: boolean;
          }>
        ).detail || {};
      if (detail.closeIfOpen) {
        if (branchesApi.isOpen()) {
          branchesApi.close();
          ev.preventDefault();
        }
        return;
      }
      if (detail.toggle) {
        branchesApi.toggle();
      } else {
        void branchesApi.open({
          threadId: detail.threadId,
          anchorId: detail.anchorId,
          mode: detail.mode,
        });
      }
    });
    let branchRefreshTimer: ReturnType<typeof setTimeout> | null = null;
    const scheduleBranchRefresh = (): void => {
      if (!branchesApiResolved || !branchesApi.isOpen() || branchRefreshTimer) return;
      branchRefreshTimer = setTimeout(() => {
        branchRefreshTimer = null;
        void branchesApi.refresh();
      }, 100);
    };
    window.addEventListener('imp-store-event', (ev: Event) => {
      const d = (ev as CustomEvent<Record<string, unknown>>).detail || {};
      const kind = typeof d.kind === 'string' ? d.kind : '';
      if (kind === 'thread.forked' || kind === 'message' || kind === 'refresh') {
        scheduleBranchRefresh();
      }
    });
    let lastBranchStoreId: string | null = host.getState()?.active_store_id ?? null;
    window.addEventListener('imp-store-state', () => {
      const nextStoreId = host.getState()?.active_store_id ?? null;
      if (nextStoreId !== lastBranchStoreId) {
        lastBranchStoreId = nextStoreId;
        scheduleBranchRefresh();
      }
    });
  }
  host.registerWidget?.({
    kind: 'thread-branches',
    title: 'Thread Branches',
    splitMenu: true,
    preserveDom: true,
    render: (body, pane, ctx) => {
      void loadBranches().then(() => {
        host.mountWidget?.(body, pane, ctx, pane);
      });
    },
  });

  // Lazily load `ui/widgets/friction/` (Non-noisy Proactive Learning & Friction Diagnosis).
  let frictionApiPromise: Promise<{
    open: () => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    refresh: () => Promise<void>;
    activeCount: () => number;
  }> | null = null;
  let frictionApiResolved: {
    open: () => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    refresh: () => Promise<void>;
    activeCount: () => number;
  } | null = null;
  let frictionCount = 0;
  let frictionBadgePollSeq = 0;
  const syncFrictionTogglePill = (count: number): void => {
    frictionCount = count;
    const btn = document.getElementById('frictionToggleBtn');
    const badge = document.getElementById('frictionActiveBadge');
    const wrap = btn?.closest('.w-header-action-item') as HTMLElement | null;
    if (badge) {
      badge.textContent = count > 99 ? '99+' : String(count);
      badge.hidden = count <= 0;
    }
    if (btn) btn.hidden = count <= 0;
    if (wrap) wrap.hidden = count <= 0;
  };
  const pollFrictionBadge = async (): Promise<void> => {
    const seq = ++frictionBadgePollSeq;
    try {
      const sid = host.getState()?.active_store_id;
      const qs = sid ? `?store=${encodeURIComponent(sid)}` : '';
      const res = await host.api(`/api/friction${qs}`, { skipStateRefresh: true });
      if (seq !== frictionBadgePollSeq) return;
      if (res && res.ok) {
        const d = res.data as { active_count?: number } | undefined;
        syncFrictionTogglePill(typeof d?.active_count === 'number' ? d.active_count : 0);
      }
    } catch {
      // Non-fatal silent badge probe.
    }
  };
  const loadFriction = () => {
    if (frictionApiResolved) return Promise.resolve(frictionApiResolved);
    if (!frictionApiPromise) {
      const frictionUrl = '/widgets/friction/index.js';
      frictionApiPromise = (
        import(frictionUrl) as Promise<{
          registerFrictionFeature: (adapter: {
            registerWidget: BarHostAdapter['registerWidget'];
            api: <T = unknown>(path: string, init?: ApiRequestOptions) => Promise<T>;
            toast: (msg: string, level?: ToastLevel) => void;
            getStoreId?: () => string | null;
            onCountChange?: (count: number, score: number) => void;
          }) => NonNullable<typeof frictionApiResolved>;
        }>
      )
        .then((mod) => {
          frictionApiResolved = mod.registerFrictionFeature({
            registerWidget: (desc) => {
              host.registerWidget?.(desc);
            },
            api: async <T = unknown>(path: string, init?: ApiRequestOptions): Promise<T> => {
              const res = await host.api(path, { ...(init || {}), skipStateRefresh: true });
              if (!res || !res.ok) {
                const errData = res?.data as { error?: string } | undefined;
                throw new Error(errData?.error || `HTTP ${res?.status ?? 0}`);
              }
              return res.data as T;
            },
            toast: (msg, level) => host.toast?.(msg, level),
            getStoreId: () => host.getState()?.active_store_id ?? null,
            onCountChange: (count) => syncFrictionTogglePill(count),
          });
          return frictionApiResolved;
        })
        .catch((err) => {
          frictionApiPromise = null;
          throw err;
        });
    }
    return frictionApiPromise;
  };
  const onFrictionLoadErr = (err: unknown): void => {
    host.toast?.(
      `Failed to load Learning & Friction panel: ${String((err as Error)?.message || err)}`,
      'err',
    );
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:friction-open', (ev: Event) => {
      const detail =
        (ev as CustomEvent<{ toggle?: boolean; closeIfOpen?: boolean; refresh?: boolean }>).detail || {};
      if (detail.closeIfOpen) {
        if (frictionApiResolved?.isOpen()) {
          frictionApiResolved.close();
          ev.preventDefault();
        }
        return;
      }
      if (detail.refresh) {
        if (frictionApiResolved) void frictionApiResolved.refresh();
        else void pollFrictionBadge();
        return;
      }
      if (detail.toggle && frictionApiResolved) {
        frictionApiResolved.toggle();
      } else {
        void loadFriction()
          .then((api) => api.open())
          .catch(onFrictionLoadErr);
      }
    });
    let lastFrictionStoreId: string | null = host.getState()?.active_store_id ?? null;
    window.addEventListener('imp-store-state', () => {
      const nextStoreId = host.getState()?.active_store_id ?? null;
      if (nextStoreId !== lastFrictionStoreId) {
        lastFrictionStoreId = nextStoreId;
        if (frictionApiResolved?.isOpen()) void frictionApiResolved.refresh();
        else void pollFrictionBadge();
      }
    });
  }
  helpers.registerBarWidget('friction-toggle', 'Learning & Friction Toggle', { preserveDom: true }, (body) => {
    if (body.querySelector('#frictionToggleBtn')) {
      syncFrictionTogglePill(frictionCount);
      return;
    }
    body.dataset.preserveDom = 'friction-toggle';
    body.innerHTML = '';
    const btn = host.el('button', {
      type: 'button',
      id: 'frictionToggleBtn',
      class: 'hdr-icon-btn w-friction-toggle-btn',
      title: 'Learning & Friction Insights (/friction)',
      'aria-label': 'Learning & Friction Insights',
      'data-friction-toggle': '1',
    });
    btn.appendChild(
      barIconSvg([
        'M15 14c.2-1 .7-1.7 1.5-2.5 1-.9 1.5-2.2 1.5-3.5A6 6 0 0 0 6 8c0 1 .2 2.2 1.5 3.5.7.7 1.3 1.5 1.5 2.5',
        'M9 18h6',
        'M10 22h4',
      ]),
    );
    const badge = host.el('span', {
      id: 'frictionActiveBadge',
      class: 'w-inbox-badge',
      'data-friction-badge': '1',
    });
    badge.hidden = true;
    btn.appendChild(badge);
    btn.hidden = true;
    btn.onclick = () => {
      void loadFriction()
        .then((api) => api.toggle())
        .catch(onFrictionLoadErr);
    };
    body.appendChild(btn);
    syncFrictionTogglePill(frictionCount);
    void pollFrictionBadge();
  });
  host.registerWidget?.({
    kind: 'friction-insights',
    title: 'Learning & Friction',
    splitMenu: true,
    preserveDom: true,
    render: (body, pane, ctx) => {
      void loadFriction()
        .then(() => {
          host.mountWidget?.(body, pane, ctx, pane);
        })
        .catch(onFrictionLoadErr);
    },
  });

  // Lazily load `ui/widgets/onboarding/` (Getting Started tour & interactive checklist).
  interface OnboardingStateWire {
    dismissed: boolean;
    completed_steps: readonly string[];
    total_steps: number;
    updated_ms: number;
  }
  interface OnboardingApiWire {
    open: () => Promise<void>;
    close: () => void;
    toggle: () => void;
    isOpen: () => boolean;
    refresh: () => Promise<void>;
    reset: () => Promise<void>;
    dismiss: () => Promise<void>;
    getState: () => OnboardingStateWire;
  }
  let onboardingApiPromise: Promise<OnboardingApiWire> | null = null;
  let onboardingApiResolved: OnboardingApiWire | null = null;
  let onboardingPollSeq = 0;
  let onboardingState: OnboardingStateWire = {
    dismissed: false,
    completed_steps: [],
    total_steps: 4,
    updated_ms: 0,
  };
  let onboardingDockEl: HTMLElement | null = null;
  let onboardingPillEl: HTMLElement | null = null;
  let onboardingPillOpenBtn: HTMLButtonElement | null = null;
  let onboardingDrawerOpen = false;
  const syncOnboardingPill = (st: OnboardingStateWire): void => {
    onboardingState = st;
    const total = st.total_steps || 4;
    const done = Array.isArray(st.completed_steps) ? st.completed_steps.length : 0;
    const shouldShow = !st.dismissed && done < total && !onboardingDrawerOpen;
    if (typeof document === 'undefined' || !document.body) return;
    if (!onboardingPillEl || !onboardingPillEl.isConnected) {
      if (!shouldShow) return;
      onboardingPillEl = host.el('div', {
        id: 'impOnboardingPill',
        class: 'w-onboarding-nudge',
        role: 'region',
        'aria-label': 'Getting Started',
        'data-onboarding-pill': '1',
      });
      onboardingPillOpenBtn = host.el('button', {
        type: 'button',
        class: 'w-onboarding-nudge-open',
        'data-onboarding-pill-open': '1',
      }) as HTMLButtonElement;
      onboardingPillOpenBtn.onclick = () => {
        void loadOnboarding()
          .then((api) => api.open())
          .catch(onOnboardingLoadErr);
      };
      const dismissBtn = host.el(
        'button',
        {
          type: 'button',
          class: 'w-onboarding-nudge-dismiss',
          title: 'Dismiss Getting Started (reopen via /onboarding)',
          'aria-label': 'Dismiss Getting Started',
          'data-onboarding-pill-dismiss': '1',
        },
        '×',
      );
      dismissBtn.onclick = () => {
        if (onboardingPillEl) onboardingPillEl.hidden = true;
        onboardingState = { ...onboardingState, dismissed: true };
        const sid = host.getState()?.active_store_id;
        const qs = sid ? `?store=${encodeURIComponent(sid)}` : '';
        void host
          .api(`/api/onboarding${qs}`, {
            method: 'POST',
            body: { dismissed: true },
            skipStateRefresh: true,
          })
          .then((res) => {
            if (res && res.ok && res.data) {
              syncOnboardingPill(res.data as OnboardingStateWire);
            }
          })
          .catch(() => {});
      };
      onboardingPillEl.append(onboardingPillOpenBtn, dismissBtn);
      const appEl = document.querySelector('.app');
      if (appEl) {
        if (!onboardingDockEl || !onboardingDockEl.isConnected) {
          onboardingDockEl = host.el('div', {
            class: 'w-onboarding-dock',
            'data-onboarding-dock': '1',
          });
          const mainEl = appEl.querySelector(':scope > main');
          if (mainEl && mainEl.nextSibling) {
            appEl.insertBefore(onboardingDockEl, mainEl.nextSibling);
          } else {
            appEl.appendChild(onboardingDockEl);
          }
        }
        onboardingDockEl.appendChild(onboardingPillEl);
      } else {
        document.body.appendChild(onboardingPillEl);
      }
    }
    if (onboardingPillOpenBtn) {
      onboardingPillOpenBtn.textContent = `Getting Started · ${done}/${total}`;
    }
    if (onboardingPillEl) {
      onboardingPillEl.hidden = !shouldShow;
    }
  };
  const pollOnboardingState = async (): Promise<void> => {
    const seq = ++onboardingPollSeq;
    try {
      const sid = host.getState()?.active_store_id;
      const qs = sid ? `?store=${encodeURIComponent(sid)}` : '';
      const res = await host.api(`/api/onboarding${qs}`, { skipStateRefresh: true });
      if (seq !== onboardingPollSeq) return;
      if (res && res.ok && res.data) {
        syncOnboardingPill(res.data as OnboardingStateWire);
      }
    } catch {
      // Non-fatal silent onboarding probe.
    }
  };
  const onOnboardingLoadErr = (err: unknown): void => {
    host.toast?.(
      `Failed to load Getting Started tour: ${String((err as Error)?.message || err)}`,
      'err',
    );
  };
  const loadOnboarding = (): Promise<OnboardingApiWire> => {
    if (onboardingApiResolved) return Promise.resolve(onboardingApiResolved);
    if (!onboardingApiPromise) {
      const onboardingUrl = '/widgets/onboarding/index.js';
      onboardingApiPromise = (
        import(onboardingUrl) as Promise<{
          registerOnboardingFeature: (adapter: Record<string, unknown>) => OnboardingApiWire;
        }>
      )
        .then((mod) => {
          onboardingApiResolved = mod.registerOnboardingFeature({
            registerWidget: (desc: WidgetDescriptor) => {
              host.registerWidget?.(desc);
            },
            api: async <T = unknown>(path: string, init?: ApiRequestOptions): Promise<T> => {
              const res = await host.api(path, { ...(init || {}), skipStateRefresh: true });
              if (!res || !res.ok) {
                const errData = res?.data as { error?: string } | undefined;
                throw new Error(errData?.error || `HTTP ${res?.status ?? 0}`);
              }
              return res.data as T;
            },
            toast: (msg: string, level?: ToastLevel) => host.toast?.(msg, level),
            getStoreId: () => host.getState()?.active_store_id ?? null,
            openCommandPalette: (prefill?: string) => {
              const btn = document.querySelector<HTMLButtonElement>('.w-omni-btn');
              btn?.click();
              if (prefill) {
                const applyPrefill = (triesLeft: number): void => {
                  const ta = document.querySelector<HTMLTextAreaElement>(
                    '#floatingLayer [data-widget-kind="omni"] imp-composer textarea, #floatingLayer [data-widget-kind="omni"] .imp-composer-input',
                  );
                  if (ta) {
                    ta.value = prefill;
                    ta.dispatchEvent(new Event('input', { bubbles: true }));
                    ta.focus();
                    return;
                  }
                  if (triesLeft > 0) setTimeout(() => applyPrefill(triesLeft - 1), 35);
                };
                setTimeout(() => applyPrefill(12), 25);
              }
            },
            openInspector: (section?: string) => {
              void host.openSettingsSection?.(section || 'inspector');
            },
            openPlugins: () => {
              void host.openSettingsSection?.('plugins');
            },
            onStateChange: (st: OnboardingStateWire) => syncOnboardingPill(st),
            onOpenChange: (isOpen: boolean) => {
              onboardingDrawerOpen = isOpen;
              syncOnboardingPill(onboardingState);
            },
          });
          return onboardingApiResolved;
        })
        .catch((err) => {
          onboardingApiPromise = null;
          throw err;
        });
    }
    return onboardingApiPromise;
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:onboarding-open', (ev: Event) => {
      const detail =
        (ev as CustomEvent<{ toggle?: boolean; closeIfOpen?: boolean; reset?: boolean }>).detail || {};
      if (detail.closeIfOpen) {
        if (onboardingApiResolved?.isOpen()) {
          onboardingApiResolved.close();
          ev.preventDefault();
        }
        return;
      }
      if (detail.reset) {
        void loadOnboarding()
          .then((api) => api.reset().then(() => api.open()))
          .catch(onOnboardingLoadErr);
        return;
      }
      if (detail.toggle && onboardingApiResolved) {
        onboardingApiResolved.toggle();
      } else {
        void loadOnboarding()
          .then((api) => api.open())
          .catch(onOnboardingLoadErr);
      }
    });
    let lastOnboardingStoreId: string | null = host.getState()?.active_store_id ?? null;
    window.addEventListener('imp-store-state', () => {
      const nextStoreId = host.getState()?.active_store_id ?? null;
      if (nextStoreId !== lastOnboardingStoreId) {
        lastOnboardingStoreId = nextStoreId;
        if (onboardingApiResolved?.isOpen()) void onboardingApiResolved.refresh();
        else void pollOnboardingState();
      }
    });
    void pollOnboardingState();
  }
  host.registerWidget?.({
    kind: 'getting-started',
    title: 'Getting Started',
    splitMenu: true,
    preserveDom: true,
    render: (body, pane, ctx) => {
      void loadOnboarding()
        .then(() => {
          host.mountWidget?.(body, pane, ctx, pane);
        })
        .catch(onOnboardingLoadErr);
    },
  });

  updateCtrl.syncFloatingUpdatePill();

  host.onBarReady?.(barApi);
  host.onOptimisticReady?.({ selectWindow: windowBarCtrl.optimisticSelectWindow });
  host.onNavReady?.(floatingCtrl.navApi, floatingCtrl.onNav);
  host.onFloatingHooksReady?.(floatingCtrl.floatingCleanupHook);

  return {
    barApi,
    auxApi,
    inboxApi,
    branchesApi,
    navApi: floatingCtrl.navApi,
    pushToast: floatingCtrl.pushToast,
    openUpdateDialog: updateCtrl.openUpdateDialog,
    refreshHeaderActions: headerCtrl.refreshHeaderActions,
    refreshWindowBarHosts: floatingCtrl.refreshWindowBarHosts,
  };
}
