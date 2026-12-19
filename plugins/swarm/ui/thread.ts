// swarm.thread — Collapsible reply thread over `reply_to` edges (zero chrome when idle; zero second composer; WORKBENCH.md §5.3).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, effect } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import '@imp/components/drawer.js';
import type { ImpDrawer } from '@imp/components/drawer.js';
import { type ImpFeed, defineFeed } from '@imp/components/feed.js';
import type { FrameHostBridge } from '@imp/components/frame.js';
import { defineIcon } from '@imp/components/icon.js';
import { type ImpNavStack, defineNavStack } from '@imp/components/nav_stack.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { showToast } from '@imp/components/toast.js';
import {
  type KnowledgeDoc,
  type StreamRow,
  buildThreadRows,
  projectStoreGraph,
} from './graph.js';
import {
  type FrameChordDetail,
  type MessageRenderHooks,
  type RestoreDraftHandler,
  acquireSwarmBus,
  attachControlTooltip,
  collectGraphEdges,
  collectOutboxEntries,
  createAuxOverlayController,
  createStreamRowStabilizer,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryNodes,
  readRouteParam,
  renderStreamRow,
  restoreFailedDraft,
  retrySwarmSend,
} from './message_body.js';

export const SWARM_THREAD_KIND = 'swarm.thread' as const;

export type ThreadLayoutMode = 'split' | 'drawer' | 'stack';

export function resolveThreadLayout(viewportWidth: number): ThreadLayoutMode {
  if (viewportWidth < 768) return 'stack';
  if (viewportWidth < 1024) return 'drawer';
  return 'split';
}

export interface ThreadOmniboxContext {
  readonly active: boolean;
  readonly threadId: string;
  readonly label: string;
  readonly clearCommand: 'swarm.thread.close';
}

const RAW_INTERNAL_ID_RE = /^(?:node|msg|post|thread)[-_][a-z0-9_-]+$/i;

/** Returns a concise human thread title when explicitly provided on the root node, else `'Thread'`. */
export function resolveThreadHeaderTitle(rootNode: NodeRecord | null | undefined): string {
  const body = rootNode?.body;
  if (body && typeof body === 'object' && !Array.isArray(body)) {
    const rec = body as Readonly<Record<string, unknown>>;
    const raw = typeof rec['subject'] === 'string'
      ? rec['subject']
      : (typeof rec['title'] === 'string' ? rec['title'] : '');
    const clean = raw.replace(/\s+/g, ' ').trim();
    if (clean.length > 0 && !RAW_INTERNAL_ID_RE.test(clean) && !/^#\d+(?:-\d+)?$/.test(clean)) {
      return clean;
    }
  }
  return 'Thread';
}

export function buildThreadOmniboxContext(threadId: string): ThreadOmniboxContext {
  const clean = threadId.trim();
  if (!clean) {
    return Object.freeze({ active: false, threadId: '', label: '', clearCommand: 'swarm.thread.close' });
  }
  return Object.freeze({
    active: true,
    threadId: clean,
    label: 'Replying in thread',
    clearCommand: 'swarm.thread.close',
  });
}

export const SWARM_THREAD_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    thread: Object.freeze({ type: 'string', maxLength: 128 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
  }),
});

export const SWARM_THREAD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_THREAD_KIND,
  title: 'Thread',
  description: 'Collapsible reply thread view over Store reply_to edges.',
  icon: 'message-circle',
  mode: 'module',
  entry: 'ui/dist/thread.js',
  slot: 'aside',
  order: 20,
  paramsSchema: SWARM_THREAD_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.clipboard', 'state.read', 'state.write',
    ]),
    reads: Object.freeze(['*']),
    writes: Object.freeze(['message', 'reply_to', 'mentions', 'cites', 'about']),
  }),
});

const KNOWLEDGE_ANY_TAGS = Object.freeze([
  'knowledge', 'artifact', 'aux', 'doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note',
]);

export interface SwarmThreadMountOptions {
  readonly frameBridge?: FrameHostBridge;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly onRestoreDraft?: RestoreDraftHandler;
}

export function createSwarmThreadFactory(mountOpts: SwarmThreadMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineFeed(); defineButton(); defineIcon(); defineStateCard();
    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);

    const wrap = doc.createElement('aside');
    wrap.className = 'swarm-thread';
    wrap.tabIndex = -1;
    wrap.setAttribute('autofocus', '');
    wrap.dataset['surface'] = SWARM_THREAD_KIND;
    wrap.dataset['open'] = 'false';
    wrap.hidden = true;
    wrap.setAttribute('aria-hidden', 'true');
    wrap.setAttribute('aria-label', 'Thread');

    const updateLayoutAttr = (): void => {
      const w = win?.innerWidth ?? 1280;
      wrap.dataset['layout'] = resolveThreadLayout(w);
    };
    updateLayoutAttr();
    win?.addEventListener('resize', updateLayoutAttr, { passive: true, signal: sig });

    // Minimal 36px single-row header — Thread caption + subtle reply count + trailing icon-only x close (WORKBENCH.md §5.4).
    const header = doc.createElement('header');
    header.className = 'swarm-thread-header';

    const titleEl = Object.assign(doc.createElement('h2'), { className: 'swarm-thread-title', textContent: 'Thread' });
    const countEl = Object.assign(doc.createElement('span'), { className: 'swarm-thread-count' });

    const closeBtn = doc.createElement('imp-button') as ImpButton;
    closeBtn.className = 'swarm-thread-close';
    closeBtn.variant = 'ghost';
    closeBtn.size = 'sm';
    closeBtn.iconOnly = true;
    closeBtn.dataset['action'] = 'close-thread';
    closeBtn.setAttribute('aria-label', 'Close thread');
    closeBtn.appendChild(makeIconEl(doc, 'x'));
    attachControlTooltip(doc, wrap, closeBtn, 'Close thread', 'Escape');

    header.append(titleEl, countEl, closeBtn);

    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.className = 'swarm-thread-state';
    stateCard.kind = 'empty';
    stateCard.icon = 'message-circle';
    stateCard.setAttribute('title', 'Thread not found');
    stateCard.description = 'This message is unavailable or has not synced yet.';
    stateCard.hidden = true;
    const backBtn = doc.createElement('imp-button') as ImpButton;
    backBtn.variant = 'secondary';
    backBtn.size = 'sm';
    backBtn.dataset['action'] = 'back-to-chat';
    backBtn.textContent = 'Back to chat';
    stateCard.appendChild(backBtn);

    const feed = doc.createElement('imp-feed') as ImpFeed<StreamRow>;
    feed.className = 'swarm-thread-stream';
    feed.pin = 'bottom';
    feed.itemKey = (row) => row.key;

    wrap.append(header, stateCard, feed);
    root.replaceChildren(wrap);

    const msgQuery = queryNodes(ctx.state, undefined, sig, ['message', 'post']);
    const knQuery = queryNodes(ctx.state, undefined, sig, KNOWLEDGE_ANY_TAGS);
    let latestKnowledge: ReadonlyMap<string, KnowledgeDoc> = new Map();
    let currentRootId = '';
    let currentRequestedId = '';
    let lastOpenedThread = '';
    let lastContextKey = '';
    let lastRowsRef: readonly StreamRow[] | null = null;

    const closeThread = (restoreFocus = true): string => {
      const closing = currentRootId || currentRequestedId;
      if (!closing) return '';
      if (restoreFocus) bus.restoreFocusTo.value = closing;
      navigateSwarm(doc, bus, ctx, { view: 'chat', thread: '' });
      return closing;
    };

    const handleFrameChord = ({ chord }: FrameChordDetail): void => {
      if (chord === 'Mod+Shift+p') {
        void ctx.dispatch('workbench.omnibox.focus').then((r) => {
          if (!r.ok && r.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
        });
      } else if (chord === 'Mod+Shift+f') {
        void ctx.dispatch('workbench.feedback.open');
      } else if (chord === 'Escape') {
        overlays.close();
        closeThread(true);
      }
    };

    const overlays = createAuxOverlayController(wrap, sig, {
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
    });

    closeBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });
    backBtn.addEventListener('click', () => { closeThread(true); }, { signal: sig });

    // `Escape` or `ArrowLeft` (outside editable controls) dismisses the thread and restores focus to the root message.
    wrap.addEventListener('keydown', (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      const t = e.target as HTMLElement | null;
      const editable = t !== null && (t.isContentEditable || t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT');
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeThread(true);
      } else if (e.key === 'ArrowLeft' && !editable) {
        const rtl = getComputedStyle(wrap).direction === 'rtl';
        if (!rtl) {
          e.preventDefault();
          e.stopPropagation();
          closeThread(true);
        }
      } else if (e.key === 'ArrowRight' && !editable && getComputedStyle(wrap).direction === 'rtl') {
        e.preventDefault();
        e.stopPropagation();
        closeThread(true);
      }
    }, { signal: sig });

    const hooks: MessageRenderHooks = {
      getKnowledge: () => latestKnowledge,
      onOpenThread: () => {
        void ctx.dispatch('workbench.omnibox.focus').then((r) => {
          if (!r.ok && r.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
        });
      },
      onFilter: (q) => navigateSwarm(doc, bus, ctx, { view: 'chat', q }),
      onToggleAudit: () => { /* thread rows show replies chronologically */ },
      onRetry: (m) => { if (m.clientOpId) void retrySwarmSend(ctx.state, bus, m.clientOpId, m); },
      onRestoreDraft: (m) => {
        void restoreFailedDraft(ctx.state, bus, m, {
          dispatch: ctx.dispatch,
          ...(mountOpts.onRestoreDraft ? { onRestoreDraft: mountOpts.onRestoreDraft } : {}),
        }).then(({ restored }) => {
          showToast({
            message: restored ? 'Draft restored' : 'Omnibox unavailable — failed message kept',
            tone: restored ? 'neutral' : 'warn',
            durationMs: 2_500,
            document: doc,
          });
        });
      },
      onOpenAux: (ref, el) => overlays.openAux(ref, el),
      onHoverAux: (ref, el, entering) => overlays.hoverAux(ref, el, entering),
      onZoomImage: (att, el) => overlays.zoomImage(att, el),
      onFrameChord: handleFrameChord,
      ...(mountOpts.frameBridge ? { frameBridge: mountOpts.frameBridge } : {}),
      signal: sig,
    };

    feed.renderItem = (row) => renderStreamRow(doc, row, hooks, { inThread: true });

    const rowStabilizer = createStreamRowStabilizer();
    let lastRenderedThreadId = '';

    const threadIdSig = computed(() => readRouteParam(paramsSig.value, bus.route.value, 'thread', '').trim());
    const selfIdSig = computed(() => {
      const s = paramsSig.value['selfId'];
      return typeof s === 'string' && s.trim() ? s.trim() : 'human';
    });

    const viewModel = computed(() => {
      const threadId = threadIdSig.value;
      if (!threadId) {
        return {
          open: false,
          requestedId: '',
          rootId: '',
          title: 'Thread',
          rows: [] as readonly StreamRow[],
          replyCount: 0,
          hydrating: false,
          missing: false,
          streaming: false,
          knowledge: latestKnowledge,
        };
      }
      const mq = msgQuery.value;
      const kq = knQuery.value;
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      const selfId = selfIdSig.value;
      const nodes: NodeRecord[] = kq.items.length === 0 ? (mq.items as NodeRecord[]) : [...mq.items, ...kq.items];
      const edges = collectGraphEdges(ctx.state, mq.items, [], threadId, mountOpts.getEdges);
      const outbox = collectOutboxEntries(ctx.state, bus);
      const graph = projectStoreGraph(nodes, edges, { outbox, selfId });
      const target = graph.messagesById.get(threadId) ?? null;
      const rootMsg = target ? (target.rootId ? (graph.messagesById.get(target.rootId) ?? target) : target) : null;
      const isOffline = syncPhase === 'offline' || mq.completeness === 'stale-offline';
      const hydrating = rootMsg === null && mq.completeness !== 'complete' && !isOffline;
      const missing = rootMsg === null && !hydrating;
      const rootId = rootMsg?.id ?? threadId;
      const rootNode = rootMsg ? mq.items.find((n) => n.id === rootMsg.id) : undefined;
      const title = resolveThreadHeaderTitle(rootNode);
      const replies = graph.repliesByRoot.get(rootId) ?? [];
      const rows = rootMsg
        ? rowStabilizer.stabilize(buildThreadRows(rootMsg, replies), graph.knowledgeById)
        : ([] as readonly StreamRow[]);
      const streaming = replies.length > 0 && replies[replies.length - 1]!.status === 'streaming';
      return {
        open: true,
        requestedId: threadId,
        rootId,
        title,
        rows,
        replyCount: replies.length,
        hydrating,
        missing,
        streaming,
        knowledge: graph.knowledgeById,
      };
    });

    const drv = attachDrivable(wrap, {
      kind: SWARM_THREAD_KIND,
      key: SWARM_THREAD_KIND,
      label: 'Thread',
      state: () => {
        const vm = viewModel.peek();
        return {
          open: vm.open,
          threadId: vm.rootId,
          replyCount: vm.replyCount,
          missing: vm.missing,
          layout: wrap.dataset['layout'] ?? 'split',
          hasSecondComposer: false,
        };
      },
    }, { signal: sig });

    effect(() => {
      const vm = viewModel.value;
      latestKnowledge = vm.knowledge;
      currentRootId = vm.rootId;
      currentRequestedId = vm.requestedId;

      const ctxKey = vm.open ? vm.rootId : '';
      if (ctxKey !== lastContextKey) {
        lastContextKey = ctxKey;
        doc.dispatchEvent(new CustomEvent<ThreadOmniboxContext>('swarm:thread-context', {
          detail: buildThreadOmniboxContext(ctxKey),
        }));
      }

      if (!vm.open) {
        wrap.hidden = true;
        wrap.dataset['open'] = 'false';
        wrap.setAttribute('aria-hidden', 'true');
        lastOpenedThread = '';
        lastRenderedThreadId = '';
        lastRowsRef = null;
        rowStabilizer.reset();
        drv.bumpEpoch();
        return;
      }

      wrap.hidden = false;
      wrap.dataset['open'] = 'true';
      wrap.removeAttribute('aria-hidden');
      titleEl.textContent = vm.title;
      const retainThreadRows = vm.hydrating
        && lastRenderedThreadId === vm.requestedId
        && lastRowsRef !== null
        && lastRowsRef.length > 0;
      if (!vm.hydrating && !vm.missing) {
        countEl.textContent = vm.replyCount > 0
          ? (vm.replyCount === 1 ? '1 reply' : `${vm.replyCount} replies`)
          : '';
        countEl.hidden = vm.replyCount === 0;
      } else if (!retainThreadRows) {
        countEl.textContent = '';
        countEl.hidden = true;
      }
      stateCard.hidden = !vm.missing;
      feed.hidden = vm.missing || (vm.hydrating && !retainThreadRows);

      if (vm.missing) {
        lastRenderedThreadId = '';
        lastRowsRef = null;
        rowStabilizer.reset();
      } else if (!vm.hydrating) {
        lastRenderedThreadId = vm.requestedId;
        feed.streaming = vm.streaming;
        if (lastRowsRef !== vm.rows) {
          lastRowsRef = vm.rows;
          feed.items = vm.rows;
        }
      }

      if (vm.rootId !== lastOpenedThread) {
        lastOpenedThread = vm.rootId;
        // Anchor keyboard focus on the thread container (not closeBtn, which would pop its tooltip uninvited and block mobile swipe-back)
        // whenever focus isn't already in the omnibox composer, so Escape / ArrowLeft / Tab work immediately.
        const intent = bus.threadOpenIntent.peek();
        const active = doc.activeElement;
        const inOmnibox = active !== null && (active.tagName === 'TEXTAREA' || active.tagName === 'INPUT' || active.closest('imp-omnibox') !== null);
        if (intent === 'inspect' || !inOmnibox) {
          if (wrap.tabIndex < 0) wrap.tabIndex = -1;
          wrap.focus({ preventScroll: true });
        }
      }
      drv.bumpEpoch();
    }, { signal: sig, owner: ctx.owner });

    const closeCmd: CommandSpec = {
      id: 'swarm.thread.close',
      title: 'Close reply thread',
      description: 'Closes the active reply thread and restores focus to the originating message.',
      category: 'Chat',
      icon: 'x-circle',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: { restoreFocus: { type: 'boolean' } },
      },
      run: (args) => {
        const restore = args['restoreFocus'] !== false;
        const closed = closeThread(restore);
        return { closed };
      },
    };
    ctx.registerCommand(closeCmd);
  };
}

export const mountSwarmThread: WidgetFactory = createSwarmThreadFactory();

export interface ResponsiveChatStageOptions {
  readonly container: HTMLElement;
  readonly feedSlot: HTMLElement;
  readonly threadSlot: HTMLElement;
  readonly signal: AbortSignal;
  readonly onRequestCloseThread: () => void;
}

export interface ResponsiveChatStage {
  readonly layout: () => ThreadLayoutMode;
  sync(threadId: string, viewportWidth?: number): void;
}

/**
 * Adapts a `(swarm.feed, swarm.thread)` pair across the 3 WORKBENCH.md §5.3 breakpoints without remounting:
 * - `>= 1024px`: inline `360px` split pane
 * - `768..1023px`: `<imp-drawer side="end">` overlay sheet
 * - `< 768px`: `<imp-nav-stack>` full-screen push with RTL-aware inline-start edge swipe-back
 */
export function attachResponsiveChatStage(opts: ResponsiveChatStageOptions): ResponsiveChatStage {
  defineNavStack();
  const { container, feedSlot, threadSlot, signal: sig } = opts;
  const doc = container.ownerDocument;
  const win = doc.defaultView;

  container.classList.add('swarm-chat-stage');
  feedSlot.classList.add('swarm-chat-feed-slot');
  threadSlot.classList.add('swarm-chat-thread-slot');

  let drawer: ImpDrawer | null = null;
  let stack: ImpNavStack | null = null;
  let currentMode: ThreadLayoutMode | null = null;
  let currentThread = '';
  let syncing = false;

  const ensureDrawer = (): ImpDrawer => {
    if (drawer) return drawer;
    drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.className = 'swarm-chat-drawer';
    drawer.side = 'end';
    drawer.setAttribute('aria-label', 'Thread');
    drawer.addEventListener('imp-close', () => {
      if (!syncing && currentMode === 'drawer' && currentThread) opts.onRequestCloseThread();
    }, { signal: sig });
    return drawer;
  };

  const ensureStack = (): ImpNavStack => {
    if (stack) return stack;
    stack = doc.createElement('imp-nav-stack') as ImpNavStack;
    stack.className = 'swarm-chat-nav-stack';
    stack.keepAlive = true;
    stack.addEventListener('imp-pop', () => {
      if (!syncing && currentMode === 'stack' && currentThread) opts.onRequestCloseThread();
    }, { signal: sig });
    return stack;
  };

  const sync = (threadId: string, viewportWidth = win?.innerWidth ?? 1280): void => {
    const mode = resolveThreadLayout(viewportWidth);
    const open = threadId.trim().length > 0;
    const prevScroll = feedSlot.querySelector<HTMLElement>('.imp-feed-viewport')?.scrollTop ?? null;
    syncing = true;
    try {
      currentThread = threadId.trim();
      container.dataset['layout'] = mode;
      container.dataset['threadOpen'] = open ? 'true' : 'false';

      if (mode !== currentMode) {
        currentMode = mode;
        if (drawer) drawer.open = false;
        if (mode === 'split') {
          container.replaceChildren(feedSlot, threadSlot);
        } else if (mode === 'drawer') {
          const d = ensureDrawer();
          d.replaceChildren(threadSlot);
          container.replaceChildren(feedSlot, d);
        } else {
          const s = ensureStack();
          container.replaceChildren(s);
          s.stack = [{ id: 'chat', title: 'Chat', view: feedSlot }];
        }
      }

      if (mode === 'split') {
        threadSlot.hidden = !open;
      } else if (mode === 'drawer') {
        threadSlot.hidden = false;
        const d = ensureDrawer();
        if (d.open !== open) d.open = open;
      } else {
        threadSlot.hidden = false;
        const s = ensureStack();
        if (open) {
          const id = `thread:${currentThread}`;
          if (s.activeId !== id) {
            s.stack = [
              { id: 'chat', title: 'Chat', view: feedSlot },
              { id, title: 'Thread', view: threadSlot },
            ];
          }
        } else if (s.canPop) {
          s.pop();
        }
      }

      if (prevScroll !== null) {
        const vp = feedSlot.querySelector<HTMLElement>('.imp-feed-viewport');
        if (vp && Math.abs(vp.scrollTop - prevScroll) > 1) vp.scrollTop = prevScroll;
      }
    } finally {
      syncing = false;
    }
  };

  win?.addEventListener('resize', () => sync(currentThread), { passive: true, signal: sig });
  sync('', win?.innerWidth ?? 1280);

  return {
    layout: () => currentMode ?? 'split',
    sync,
  };
}
