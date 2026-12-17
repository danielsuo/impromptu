import {
  buildStoreQuery,
  createBadge,
  createBanner,
  createButton,
  createCard,
  createChip,
  createDrawerHost,
  createField,
  createList,
  createSkeleton,
  createStateCard,
  createToolbar,
} from '@imp/components';

import {ensureBranchPaneStyles} from './styles';
import type {
  LineageMessage,
  BranchNodeSummary,
  BranchesHostAdapter,
  BranchesPaneApi,
  ThreadForkResponse,
  ThreadLineageResponse,
} from './types';

const storeQuery = (
  host: BranchesHostAdapter,
  extra?: Record<string, string | undefined>,
): string => buildStoreQuery(host.getStoreId?.(), extra);

function splitLines(raw: string): string[] {
  return raw
    .split('\n')
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

/** Creates the collapsible Branch Lineage & Forking drawer and inline `thread-branches` widget. */
export function createBranchesController(host: BranchesHostAdapter): {
  api: BranchesPaneApi;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
} {
  ensureBranchPaneStyles();

  let open = false;
  let activeThreadId: string | null = null;
  let pendingAnchorId: string | null = null;
  let showForkForm = false;
  let loading = false;
  let loadSeq = 0;
  let lineageResp: ThreadLineageResponse | null = null;
  let allBranches: BranchNodeSummary[] = [];
  const drawerHost = createDrawerHost({
    ariaLabel: 'Thread Branches & Lineage',
    width: 'min(560px, 95vw)',
    className: 'w-branch-backdrop',
    cardClassName: 'w-branch-drawer',
    dataAttr: 'branchDrawer',
    mountInto,
    onClose: () => api.close(),
  });
  const listeners = new Set<() => void>();

  const notify = (): void => {
    for (const fn of listeners) fn();
  };

  async function loadAllBranches(): Promise<void> {
    try {
      const data = await host.api<{items?: BranchNodeSummary[]}>(
        `/api/threads/branches${storeQuery(host)}`,
      );
      allBranches = Array.isArray(data?.items) ? data.items : [];
    } catch {
      // Non-fatal fallback for branch switcher list.
    }
  }

  async function fetchLineage(targetId: string | null): Promise<void> {
    const seq = ++loadSeq;
    loading = true;
    notify();
    try {
      if (!targetId) {
        await loadAllBranches();
        if (seq !== loadSeq) return;
        if (allBranches.length > 0) {
          activeThreadId = allBranches[0].id;
          targetId = activeThreadId;
        } else {
          lineageResp = null;
          return;
        }
      }
      if (targetId) {
        activeThreadId = targetId;
      }
      const qs = storeQuery(host, {
        include_messages: 'true',
        include_ancestors: 'true',
      });
      const resp = await host.api<ThreadLineageResponse>(
        `/api/threads/${encodeURIComponent(targetId)}/lineage${qs}`,
      );
      if (seq !== loadSeq) return;
      lineageResp = resp;
      activeThreadId = resp.id;
      if (Array.isArray(resp.tree_branches) && resp.tree_branches.length > 0) {
        allBranches = [...resp.tree_branches];
      } else {
        await loadAllBranches();
      }
    } catch (err) {
      if (seq !== loadSeq) return;
      host.toast(
        `Failed to load branch lineage: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      if (seq === loadSeq) {
        loading = false;
        notify();
      }
    }
  }

  function renderForkForm(data: ThreadLineageResponse): HTMLElement {
    const titleField = createField({
      label: 'Branch Title',
      type: 'text',
      placeholder: 'e.g. Alternative caching strategy',
    });
    if (titleField.controlEl) titleField.controlEl.dataset.forkTitle = '1';

    const anchorOptions: FieldOption[] = [
      {value: '', label: 'Fork from latest message'},
    ];
    for (const m of data.messages) {
      if (m.is_root) continue;
      const snippet = m.text.replace(/\s+/g, ' ').slice(0, 48);
      anchorOptions.push({value: m.id, label: `${m.sender}: ${snippet}`});
    }
    const anchorField = createField({
      label: 'Branch Anchor (optional message cutoff)',
      type: 'select',
      options: anchorOptions,
      value:
        pendingAnchorId && anchorOptions.some((o) => o.value === pendingAnchorId)
          ? pendingAnchorId
          : '',
    });
    if (anchorField.controlEl) anchorField.controlEl.dataset.forkAnchor = '1';

    const sumField = createField({
      label: 'Branch Summary (carried forward to descendants)',
      type: 'textarea',
      rows: 3,
      placeholder: 'Why are we branching? Key context to carry forward…',
    });
    if (sumField.controlEl) sumField.controlEl.dataset.forkSummary = '1';

    const lessonsField = createField({
      label: 'Lessons / Open Questions (optional, one per line)',
      type: 'textarea',
      rows: 2,
      placeholder: 'One lesson per line…',
    });
    if (lessonsField.controlEl) lessonsField.controlEl.dataset.forkLessons = '1';

    const wakeField = createField({
      label:
        'Isolated Wake Targets (optional comma-separated agents, blank = private)',
      type: 'text',
      placeholder: 'Leave blank for isolated branch, or e.g. worker1',
    });
    if (wakeField.controlEl) wakeField.controlEl.dataset.forkWakeTargets = '1';

    const errBanner = createBanner({tone: 'bad', message: ''});
    errBanner.classList.add('w-branch-err');
    errBanner.hidden = true;

    const cancelBtn = createButton({
      label: 'Cancel',
      variant: 'ghost',
      size: 'sm',
      onClick: () => {
        showForkForm = false;
        pendingAnchorId = null;
        notify();
      },
    });
    const submitBtn = createButton({
      label: 'Create Fork',
      variant: 'filled',
      size: 'sm',
      onClick: async () => {
        errBanner.hidden = true;
        const summaryText = sumField.value.trim();
        const lessons = splitLines(lessonsField.value);
        const wakeTargets = wakeField.value
          .split(',')
          .map((s) => s.trim())
          .filter((s) => s.length > 0);
        const payload: Record<string, unknown> = {
          expected_parent_version: data.node_version,
        };
        if (titleField.value.trim()) payload.title = titleField.value.trim();
        if (anchorField.value) payload.branch_anchor = anchorField.value;
        if (summaryText || lessons.length > 0) {
          payload.summary = {
            summary: summaryText || lessons[0],
            lessons,
            abandoned_attempts: [],
            open_questions: [],
          };
        }
        if (wakeTargets.length > 0) payload.wake_targets = wakeTargets;

        submitBtn.setLoading(true);
        try {
          const created = await host.api<ThreadForkResponse>(
            `/api/threads/${encodeURIComponent(data.id)}/fork${storeQuery(host)}`,
            {method: 'POST', body: payload},
          );
          showForkForm = false;
          pendingAnchorId = null;
          activeThreadId = created.branch.id;
          host.toast(
            `Forked ${created.branch.title || created.branch.id}`,
            'ok',
          );
          await fetchLineage(created.branch.id);
        } catch (err) {
          errBanner.config = {
            tone: 'bad',
            message: String((err as Error)?.message || err),
          };
          errBanner.classList.add('w-branch-err');
          errBanner.hidden = false;
          submitBtn.setLoading(false);
        }
      },
    });
    submitBtn.dataset.forkSubmit = '1';

    const footerBar = createToolbar([], [cancelBtn, submitBtn], {
      ariaLabel: 'Fork actions',
    });
    footerBar.classList.add('w-branch-actions');

    const box = createCard({
      elevation: 'low',
      className: 'w-branch-fork-box',
      title: 'Fork Thread Branch',
      body: [
        titleField,
        anchorField,
        sumField,
        lessonsField,
        wakeField,
        errBanner,
      ],
      footer: footerBar,
    });
    box.dataset.branchForkForm = '1';
    return box;
  }

  function mountInto(
    container: HTMLElement,
    mode: 'drawer' | 'inline',
  ): () => void {
    const root = document.createElement('div');
    root.className = 'w-branch-inline';
    root.dataset.branchRoot = mode;

    const titleEl = document.createElement('h2');
    titleEl.className = 'w-branch-title';
    titleEl.textContent = 'Thread Branches';
    const isoBadge = createBadge('Isolated', {variant: 'state', state: 'idle'});
    isoBadge.hidden = true;

    const forkToggleBtn = createButton({
      label: '+ Fork',
      variant: 'filled',
      size: 'sm',
      onClick: () => {
        showForkForm = !showForkForm;
        notify();
      },
    });
    forkToggleBtn.dataset.branchToggleFork = '1';
    let closeBtn: HTMLElement | null = null;
    if (mode === 'drawer') {
      closeBtn = createButton({
        label: 'Collapse',
        variant: 'ghost',
        size: 'sm',
        ariaLabel: 'Collapse Thread Branches Drawer',
        onClick: () => api.close(),
      });
      closeBtn.dataset.branchClose = '1';
    }
    const hdr = createToolbar(
      [titleEl, isoBadge],
      [forkToggleBtn, closeBtn],
      {ariaLabel: 'Thread Branches header'},
    );
    hdr.classList.add('w-branch-hdr');

    const crumbs = document.createElement('div');
    crumbs.className = 'w-branch-crumbs';
    crumbs.dataset.branchCrumbs = '1';

    const switcher = document.createElement('div');
    switcher.className = 'w-branch-switcher';
    switcher.dataset.branchSwitcher = '1';

    const scroll = document.createElement('div');
    scroll.className = 'w-branch-scroll';

    const replyDock = document.createElement('div');
    replyDock.className = 'w-branch-reply-dock';
    const replyField = createField({
      label: 'Branch Reply',
      type: 'textarea',
      rows: 2,
      placeholder:
        'Reply inside this branch (isolated — Cmd/Ctrl+Enter to send)…',
    });
    replyField.classList.add('w-branch-reply-field');
    const replyTa = replyField.controlEl as HTMLTextAreaElement;
    replyTa.dataset.branchReplyInput = '1';
    let pendingReplyDedupe: {sig: string; key: string} | null = null;
    const nextDedupeKey = (threadId: string, body: string): string => {
      const sig = `${threadId}\0${body}`;
      if (!pendingReplyDedupe || pendingReplyDedupe.sig !== sig) {
        const rand =
          typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
            ? crypto.randomUUID().replace(/-/g, '').slice(0, 16)
            : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
        pendingReplyDedupe = {sig, key: `branch-${rand}`};
      }
      return pendingReplyDedupe.key;
    };
    const sendReply = async (): Promise<void> => {
      const text = replyField.value.trim();
      if (!text || !activeThreadId) return;
      replyBtn.setLoading(true);
      try {
        await host.api(`/api/reply${storeQuery(host)}`, {
          method: 'POST',
          body: {
            thread_id: activeThreadId,
            body: text,
            send_dedupe: nextDedupeKey(activeThreadId, text),
          },
        });
        pendingReplyDedupe = null;
        replyField.value = '';
        await fetchLineage(activeThreadId);
      } catch (err) {
        host.toast(
          `Reply failed: ${String((err as Error)?.message || err)}`,
          'err',
        );
      } finally {
        replyBtn.setLoading(false);
      }
    };
    replyTa.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        void sendReply();
      }
    });
    const replyBtn = createButton({
      label: 'Send to Branch',
      variant: 'filled',
      size: 'sm',
      onClick: () => void sendReply(),
    });
    replyBtn.dataset.branchReplySend = '1';
    const replyActions = createToolbar([], [replyBtn], {
      ariaLabel: 'Branch reply actions',
    });
    replyActions.classList.add('w-branch-actions');
    replyDock.append(replyField, replyActions);

    root.append(hdr, crumbs, switcher, scroll, replyDock);
    container.replaceChildren(root);

    let lastSig = '';
    const draw = (): void => {
      if (!root.isConnected) {
        listeners.delete(draw);
        return;
      }
      const data = lineageResp;
      isoBadge.hidden = !(data && data.is_branch);
      if (data?.branch?.wake_targets && data.branch.wake_targets.length > 0) {
        isoBadge.textContent = `Wake: ${data.branch.wake_targets.join(', ')}`;
      } else {
        isoBadge.textContent = 'Isolated';
      }
      forkToggleBtn.hidden = !data;
      replyDock.hidden = !data;
      crumbs.hidden = !data;
      switcher.hidden = !data;

      const sig = JSON.stringify({
        id: data?.id ?? null,
        nv: data?.node_version ?? 0,
        loading,
        showForkForm,
        pendingAnchorId,
        msgs: data?.messages.map((m) => `${m.id}:${m.inherited ? 1 : 0}`) ?? [],
        tree: data?.tree_branches.map((b) => `${b.id}:${b.node_version}`) ?? [],
        all: allBranches.map((b) => b.id),
      });
      if (sig === lastSig) return;
      lastSig = sig;

      crumbs.replaceChildren();
      switcher.replaceChildren();
      scroll.replaceChildren();

      if (loading && !data) {
        scroll.append(
          createSkeleton({variant: 'list', lines: 4}),
          createStateCard({
            state: 'loading',
            title: 'Loading branch lineage…',
          }),
        );
        return;
      }

      if (!data) {
        scroll.appendChild(
          createStateCard({
            state: 'empty',
            title: 'No branches yet',
            message:
              'Click "Fork" on any channel thread to start an isolated branch.',
          }),
        );
        return;
      }

      // 1. Breadcrumb Lineage Bar (root -> hop_1 -> ... -> current).
      const addCrumb = (id: string, label: string, isActive: boolean): void => {
        const btn = createChip({
          label,
          pressed: isActive,
          title: id,
          onClick: () => {
            showForkForm = false;
            void fetchLineage(id);
          },
        });
        btn.classList.add('w-branch-crumb');
        btn.classList.toggle('is-active', isActive);
        btn.dataset.crumbId = id;
        crumbs.appendChild(btn);
      };
      addCrumb(
        data.lineage.root_id,
        `root (${data.lineage.root_id})`,
        data.id === data.lineage.root_id,
      );
      const hops = Array.isArray(data.lineage?.hops) ? data.lineage.hops : [];
      for (const hop of hops) {
        const sep = document.createElement('span');
        sep.className = 'w-branch-sep';
        sep.textContent = '→';
        crumbs.appendChild(sep);
        addCrumb(
          hop.branch_id,
          hop.title || hop.branch_id,
          data.id === hop.branch_id,
        );
      }

      // 2. Branch Switcher Pills (root + all branches in tree).
      const addSwitchPill = (
        id: string,
        label: string,
        isActive: boolean,
      ): void => {
        const pill = createChip({
          label,
          pressed: isActive,
          onClick: () => {
            showForkForm = false;
            void fetchLineage(id);
          },
        });
        pill.classList.add('w-branch-pill');
        pill.classList.toggle('is-active', isActive);
        pill.dataset.switchBranchId = id;
        switcher.appendChild(pill);
      };
      addSwitchPill(
        data.lineage.root_id,
        'Root Thread',
        data.id === data.lineage.root_id,
      );
      for (const b of data.tree_branches) {
        addSwitchPill(b.id, b.title || b.id, data.id === b.id);
      }

      // 3. Optional Fork Composer panel.
      if (showForkForm) {
        scroll.appendChild(renderForkForm(data));
      }

      // 4. Inherited Branch Summaries across ancestor hops.
      const inheritedSummaries = Array.isArray(
        data.lineage?.inherited_summaries,
      )
        ? data.lineage.inherited_summaries
        : [];
      for (let i = 0; i < inheritedSummaries.length; i += 1) {
        const sum = inheritedSummaries[i];
        const bodyNodes: Node[] = [document.createTextNode(sum.summary)];
        if (sum.lessons && sum.lessons.length > 0) {
          bodyNodes.push(
            createList<string>({
              items: sum.lessons,
              gap: 'none',
              className: 'w-branch-summary-list',
              ariaLabel: 'Branch lessons',
              getKey: (_lesson, idx) => String(idx),
              renderItem: (lesson) => document.createTextNode(lesson),
            }),
          );
        }
        const card = createCard({
          elevation: 'low',
          className: 'w-branch-summary-card',
          title: 'Branch Context Summary',
          body: bodyNodes,
        });
        card.dataset.branchSummary = String(i);
        scroll.appendChild(card);
      }

      // 5. Zero-duplication stitched timeline (inherited ancestor msgs + branch-local msgs).
      scroll.appendChild(
        createList<LineageMessage>({
          items: data.messages,
          gap: 'sm',
          ariaLabel: 'Branch timeline',
          getKey: (msg) => msg.id,
          empty: {
            state: 'empty',
            title: 'No messages on this branch yet',
          },
          renderItem: (msg) => {
            const badges: Node[] = [];
            if (msg.inherited) {
              badges.push(createBadge('inherited'));
            } else if (data.is_branch) {
              badges.push(
                createBadge('branch', {variant: 'state', state: 'idle'}),
              );
            }
            const card = createCard({
              elevation: msg.inherited ? 'low' : 'base',
              className: `w-branch-msg${msg.inherited ? ' is-inherited' : ''}`,
              title: `@${msg.sender}`,
              actions: badges.length > 0 ? badges : undefined,
              body: msg.text,
            });
            card.dataset.msgId = msg.id;
            card.dataset.msgInherited = msg.inherited ? '1' : '0';
            return card;
          },
        }),
      );
    };

    listeners.add(draw);
    draw();
    return () => {
      listeners.delete(draw);
    };
  }

  const api: BranchesPaneApi = {
    async open(opts): Promise<void> {
      drawerHost.ensure();
      open = true;
      showForkForm = opts?.mode === 'fork';
      pendingAnchorId = opts?.anchorId ?? null;
      const targetId =
        opts?.threadId ?? activeThreadId ?? host.getActiveThreadId?.() ?? null;
      drawerHost.open();
      await fetchLineage(targetId);
    },
    close(): void {
      if (!open) return;
      open = false;
      drawerHost.close();
    },
    toggle(): void {
      if (open) api.close();
      else void api.open();
    },
    isOpen: () => open,
    refresh: () => fetchLineage(activeThreadId),
    activeId: () => activeThreadId,
  };

  return {api, mountInto};
}
