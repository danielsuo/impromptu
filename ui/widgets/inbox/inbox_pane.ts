import {
  buildStoreQuery,
  createBadge,
  createBanner,
  createButton,
  createCard,
  createChip,
  createDetailKV,
  createDrawerHost,
  createField,
  createList,
  createSkeleton,
  createStateCard,
  createTabs,
  createToolbar,
  fmtRelTime,
  kindBadgeLabel,
  type ImpButton,
} from '@imp/components';

import {buildPromptForm} from './schema_form';
import {ensureInboxPaneStyles} from './styles';
import type {
  InboxBlockedPromptRequest,
  InboxHostAdapter,
  InboxItem,
  InboxKind,
  InboxKindCounts,
  InboxListResponse,
  InboxOpenOptions,
  InboxPaneApi,
  InboxUploadedMedia,
} from './types';

const KIND_FILTERS: ReadonlyArray<{
  readonly id: InboxKind | 'all';
  readonly label: string;
}> = [
  {id: 'all', label: 'All'},
  {id: 'input_request', label: 'Questions'},
  {id: 'tool_access_request', label: 'Approvals'},
  {id: 'review_request', label: 'Reviews'},
  {id: 'digest', label: 'Digests'},
];

const storeQuery = (
  host: InboxHostAdapter,
  extra?: Record<string, string | undefined>,
): string => buildStoreQuery(host.getStoreId?.(), extra);

/**
 * Creates the collapsible right-hand Input Prompts drawer and inline `input-prompt` renderer.
 * @param {!InboxHostAdapter} host Shell host adapter.
 * @return {{api: !InboxPaneApi, mountInto: function(!HTMLElement, ('drawer'|'inline')): function(): void}}
 */
export function createInboxController(host: InboxHostAdapter): {
  api: InboxPaneApi;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
} {
  ensureInboxPaneStyles();

  let open = false;
  let tab: 'pending' | 'resolved' = 'pending';
  let kindFilter: InboxKind | 'all' = 'all';
  let items: InboxItem[] = [];
  let pendingCountVal = 0;
  let byKind: InboxKindCounts = {
    input_request: 0,
    tool_access_request: 0,
    review_request: 0,
    digest: 0,
  };
  let loading = false;
  let listSeq = 0;
  const drawerHost = createDrawerHost({
    ariaLabel: 'Input Prompts Inbox',
    width: 'min(500px, 94vw)',
    className: 'w-inbox-backdrop',
    cardClassName: 'w-inbox-drawer',
    dataAttr: 'inboxDrawer',
    mountInto,
    onClose: () => api.close(),
  });
  let notifyRaf = 0;
  const listeners = new Set<() => void>();

  const notify = (): void => {
    if (notifyRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(notifyRaf);
      notifyRaf = 0;
    }
    for (const fn of listeners) fn();
  };

  const scheduleNotify = (): void => {
    if (typeof requestAnimationFrame !== 'function') {
      notify();
      return;
    }
    if (notifyRaf) return;
    notifyRaf = requestAnimationFrame(() => {
      notifyRaf = 0;
      for (const fn of listeners) fn();
    });
  };

  async function fetchList(): Promise<void> {
    const seq = ++listSeq;
    let skeletonTimer: ReturnType<typeof setTimeout> | null = null;
    if (items.length === 0) {
      skeletonTimer = setTimeout(() => {
        if (seq === listSeq && items.length === 0) {
          loading = true;
          scheduleNotify();
        }
      }, 60);
    }
    try {
      const qs = storeQuery(host, {
        status: tab,
      });
      const data = await host.api<InboxListResponse>(`/api/inbox${qs}`);
      if (seq !== listSeq) return;
      items = Array.isArray(data?.items) ? [...data.items] : [];
      pendingCountVal = Number(
        data?.pending_count ?? data?.pending_input_count ?? 0,
      );
      if (data?.by_kind) {
        byKind = {
          input_request: Number(data.by_kind.input_request ?? 0),
          tool_access_request: Number(data.by_kind.tool_access_request ?? 0),
          review_request: Number(data.by_kind.review_request ?? 0),
          digest: Number(data.by_kind.digest ?? 0),
        };
      }
      host.onPendingChange?.(pendingCountVal);
    } catch (err) {
      if (seq !== listSeq) return;
      host.toast(
        `Failed to load inbox: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      if (skeletonTimer !== null) clearTimeout(skeletonTimer);
      if (seq === listSeq) {
        loading = false;
        scheduleNotify();
      }
    }
  }

  function renderPromptCard(item: InboxItem): HTMLElement {
    const decorateCard = (card: HTMLElement): HTMLElement => {
      card.dataset.inboxId = item.id;
      card.dataset.inboxStatus = item.status;
      card.dataset.inboxKind = item.kind;
      if (item.blocked_kind) card.dataset.blockedKind = item.blocked_kind;
      return card;
    };

    const meta = document.createElement('div');
    meta.className = 'w-inbox-meta';
    meta.append(
      createBadge(`@${item.agent}`, {variant: 'state', state: 'idle'}),
      createBadge(kindBadgeLabel(item.kind, 'inbox')),
    );
    if (item.blocked_kind && item.blocked_kind !== item.kind) {
      meta.appendChild(
        createBadge(`blocked:${item.blocked_kind}`, {
          variant: 'state',
          state: 'blocked',
        }),
      );
    }
    meta.append(
      createBadge(item.status),
      document.createTextNode(`${item.id} · ${fmtRelTime(item.updated_ms)}`),
    );

    const cardTitle =
      item.title && item.title !== item.prompt ? item.title : undefined;
    const promptEl = document.createElement('p');
    promptEl.className = 'w-inbox-prompt';
    promptEl.textContent =
      item.summary || item.prompt || item.reason || '(no prompt text)';

    const bodyNodes: Node[] = [meta, promptEl];

    if (item.status !== 'pending') {
      const pre = document.createElement('pre');
      pre.className = 'w-inbox-answer-pre';
      if (item.status === 'cancelled') {
        pre.textContent = 'Cancelled by human.';
      } else if (item.verdict) {
        pre.textContent = item.comment
          ? `${item.verdict}: ${item.comment}`
          : String(item.verdict);
      } else {
        const val =
          item.response?.value ??
          item.response?.text ??
          item.response ??
          item.status;
        pre.textContent =
          typeof val === 'string' ? val : JSON.stringify(val, null, 2);
      }
      bodyNodes.push(pre);
      return decorateCard(
        createCard({
          elevation: 'low',
          className: 'w-inbox-card',
          title: cardTitle,
          body: bodyNodes,
        }),
      );
    }

    const errBanner = createBanner({tone: 'bad', message: ''});
    errBanner.classList.add('w-inbox-err');
    errBanner.hidden = true;
    const showError = (msg: string): void => {
      errBanner.config = {tone: 'bad', message: msg};
      errBanner.classList.add('w-inbox-err');
      errBanner.hidden = false;
    };

    const setButtonsDisabled = (btns: ImpButton[], disabled: boolean): void => {
      for (const b of btns) {
        b.config = {...b.config, disabled};
      }
    };

    const postAction = async (
      payload: Record<string, unknown>,
      toastText: string,
      buttons: ImpButton[],
    ): Promise<void> => {
      errBanner.hidden = true;
      setButtonsDisabled(buttons, true);
      try {
        await host.api(
          `/api/inbox/${encodeURIComponent(item.id)}/respond${storeQuery(host)}`,
          {method: 'POST', body: payload},
        );
        host.toast(toastText, 'ok');
        await fetchList();
      } catch (err) {
        showError(String((err as Error)?.message || err));
        setButtonsDisabled(buttons, false);
      }
    };

    const makeActionFooter = (label: string, btns: Node[]): HTMLElement => {
      const bar = createToolbar([], btns, {ariaLabel: label});
      bar.classList.add('w-inbox-actions');
      return bar;
    };

    if (item.kind === 'tool_access_request') {
      const pairs: DetailKVPair[] = [];
      if (item.tool) pairs.push(['Tool', item.tool]);
      if (item.scope) pairs.push(['Scope', item.scope]);
      if (pairs.length > 0) bodyNodes.push(createDetailKV(pairs));
      bodyNodes.push(errBanner);

      const denyBtn = createButton({
        label: 'Deny',
        variant: 'ghost',
        size: 'sm',
        onClick: () =>
          void postAction({decision: 'deny'}, `Denied ${item.id}`, [
            denyBtn,
            onceBtn,
            sessionBtn,
          ]),
      });
      denyBtn.dataset.inboxAodDecision = 'deny';
      const onceBtn = createButton({
        label: 'Allow Once',
        variant: 'ghost',
        size: 'sm',
        onClick: () =>
          void postAction({decision: 'allow_once'}, `Allowed once for ${item.id}`, [
            denyBtn,
            onceBtn,
            sessionBtn,
          ]),
      });
      onceBtn.dataset.inboxAodDecision = 'allow_once';
      const sessionBtn = createButton({
        label: 'Allow Session',
        variant: 'filled',
        size: 'sm',
        onClick: () =>
          void postAction(
            {decision: 'allow_session'},
            `Allowed session for ${item.id}`,
            [denyBtn, onceBtn, sessionBtn],
          ),
      });
      sessionBtn.dataset.inboxAodDecision = 'allow_session';
      return decorateCard(
        createCard({
          elevation: 'low',
          className: 'w-inbox-card',
          title: cardTitle,
          body: bodyNodes,
          footer: makeActionFooter('Tool access actions', [
            denyBtn,
            onceBtn,
            sessionBtn,
          ]),
        }),
      );
    }

    if (item.kind === 'review_request') {
      const pairs: DetailKVPair[] = [];
      if (item.target_ref) pairs.push(['Target', item.target_ref]);
      if (Array.isArray(item.reviewers) && item.reviewers.length > 0) {
        pairs.push(['Reviewers', item.reviewers.join(', ')]);
      }
      if (pairs.length > 0) bodyNodes.push(createDetailKV(pairs));

      const commentField = createField({
        label: 'Review comment',
        type: 'text',
        placeholder: 'Optional review comment…',
      });
      commentField.classList.add('w-inbox-sr-label');
      if (commentField.controlEl) {
        commentField.controlEl.dataset.inboxReviewComment = '1';
      }
      bodyNodes.push(commentField, errBanner);

      const changesBtn = createButton({
        label: 'Request Changes',
        variant: 'ghost',
        size: 'sm',
        onClick: () =>
          void postAction(
            {
              verdict: 'changes',
              ...(commentField.value.trim()
                ? {comment: commentField.value.trim()}
                : {}),
            },
            `Requested changes on ${item.id}`,
            [changesBtn, approveBtn],
          ),
      });
      changesBtn.dataset.inboxReviewVerdict = 'changes';
      const approveBtn = createButton({
        label: 'Approve',
        variant: 'filled',
        size: 'sm',
        onClick: () =>
          void postAction(
            {
              verdict: 'approve',
              ...(commentField.value.trim()
                ? {comment: commentField.value.trim()}
                : {}),
            },
            `Approved ${item.id}`,
            [changesBtn, approveBtn],
          ),
      });
      approveBtn.dataset.inboxReviewVerdict = 'approve';
      return decorateCard(
        createCard({
          elevation: 'low',
          className: 'w-inbox-card',
          title: cardTitle,
          body: bodyNodes,
          footer: makeActionFooter('Review actions', [changesBtn, approveBtn]),
        }),
      );
    }

    if (item.kind === 'digest') {
      if (item.source) {
        bodyNodes.push(createDetailKV([['Source', item.source]]));
      }
      bodyNodes.push(errBanner);

      const dismissBtn = createButton({
        label: 'Dismiss',
        variant: 'ghost',
        size: 'sm',
        onClick: () =>
          void postAction({action: 'dismiss'}, `Dismissed ${item.id}`, [
            dismissBtn,
            ackBtn,
          ]),
      });
      dismissBtn.dataset.inboxDigestAction = 'dismiss';
      const ackBtn = createButton({
        label: 'Acknowledge',
        variant: 'filled',
        size: 'sm',
        onClick: () =>
          void postAction({action: 'acknowledge'}, `Acknowledged ${item.id}`, [
            dismissBtn,
            ackBtn,
          ]),
      });
      ackBtn.dataset.inboxDigestAction = 'acknowledge';
      return decorateCard(
        createCard({
          elevation: 'low',
          className: 'w-inbox-card',
          title: cardTitle,
          body: bodyNodes,
          footer: makeActionFooter('Digest actions', [dismissBtn, ackBtn]),
        }),
      );
    }

    const uploadedMedia: InboxUploadedMedia[] = [];

    let busy = false;
    const submitResponse = async (cancelled: boolean): Promise<void> => {
      if (busy) return;
      errBanner.hidden = true;
      let payload: Record<string, unknown>;
      if (cancelled) {
        payload = {status: 'cancelled'};
      } else {
        const read = form.read();
        if (!read.ok) {
          showError(read.error || 'Invalid response');
          return;
        }
        payload = {
          value: read.value,
          ...(read.text !== undefined ? {text: read.text} : {}),
          ...(uploadedMedia.length > 0
            ? {
                media: uploadedMedia.map((m) => ({
                  blob_sha256: m.blob_sha256,
                  mime_type: m.mime_type,
                })),
              }
            : {}),
        };
      }

      busy = true;
      cancelBtn.config = {...cancelBtn.config, disabled: true};
      submitBtn.config = {
        ...submitBtn.config,
        label: cancelled ? 'Submit' : 'Sending…',
        loading: !cancelled,
        disabled: true,
      };
      try {
        await host.api(
          `/api/inbox/${encodeURIComponent(item.id)}/respond${storeQuery(host)}`,
          {
            method: 'POST',
            body: payload,
          },
        );
        host.toast(
          cancelled ? `Cancelled ${item.id}` : `Responded to ${item.id}`,
          'ok',
        );
        await fetchList();
      } catch (err) {
        showError(String((err as Error)?.message || err));
        busy = false;
        cancelBtn.config = {...cancelBtn.config, disabled: false};
        submitBtn.config = {
          ...submitBtn.config,
          label: 'Submit',
          loading: false,
          disabled: false,
        };
      }
    };

    const form = buildPromptForm(
      item.input_schema,
      () => void submitResponse(false),
    );
    bodyNodes.push(form.element);

    const acceptMedia = Array.isArray(item.accept_media)
      ? item.accept_media.filter(
          (x): x is string => typeof x === 'string' && x.trim().length > 0,
        )
      : [];
    if (acceptMedia.length > 0) {
      const fileIn = document.createElement('input');
      fileIn.type = 'file';
      fileIn.accept = acceptMedia.join(',');
      fileIn.dataset.inboxFileInput = '1';
      const fileField = createField({
        label: 'Attachments',
        control: fileIn,
        hint: `Accepted: ${acceptMedia.join(', ')}`,
      });

      const chips = document.createElement('div');
      chips.className = 'w-inbox-media-chips';

      const redrawChips = (): void => {
        chips.replaceChildren();
        uploadedMedia.forEach((m, idx) => {
          const rmBtn = createChip({
            label: `${m.filename} (${m.mime_type}) ×`,
            pressed: true,
            title: `Remove ${m.filename}`,
            onClick: () => {
              uploadedMedia.splice(idx, 1);
              redrawChips();
            },
          });
          rmBtn.setAttribute('aria-label', `Remove ${m.filename}`);
          rmBtn.dataset.mediaSha = m.blob_sha256;
          chips.appendChild(rmBtn);
        });
      };

      fileIn.onchange = async () => {
        const files = Array.from(fileIn.files || []);
        fileIn.value = '';
        for (const f of files) {
          try {
            const uploaded = await host.uploadBlob(
              f,
              host.getStoreId?.() ?? null,
            );
            uploadedMedia.push(uploaded);
            redrawChips();
          } catch (err) {
            showError(
              `Upload failed: ${String((err as Error)?.message || err)}`,
            );
          }
        }
      };

      const mediaCard = createCard({
        elevation: 'base',
        className: 'w-inbox-media-box',
        body: [fileField, chips],
      });
      mediaCard.dataset.inboxMediaBox = '1';
      bodyNodes.push(mediaCard);
    }

    bodyNodes.push(errBanner);

    const cancelBtn = createButton({
      label: 'Cancel',
      variant: 'ghost',
      size: 'sm',
      onClick: () => void submitResponse(true),
    });
    cancelBtn.dataset.inboxCancel = '1';
    const submitBtn = createButton({
      label: 'Submit',
      variant: 'filled',
      size: 'sm',
      onClick: () => void submitResponse(false),
    });
    submitBtn.dataset.inboxSubmit = '1';

    return decorateCard(
      createCard({
        elevation: 'low',
        className: 'w-inbox-card',
        title: cardTitle,
        body: bodyNodes,
        footer: makeActionFooter('Prompt actions', [cancelBtn, submitBtn]),
      }),
    );
  }

  function mountInto(
    container: HTMLElement,
    mode: 'drawer' | 'inline',
  ): () => void {
    const root = document.createElement('div');
    root.className = 'w-inbox-inline';
    root.dataset.inboxRoot = mode;

    const titleEl = document.createElement('h2');
    titleEl.className = 'w-inbox-title';
    titleEl.textContent = 'Inbox';
    const countBadge = createBadge('0', {variant: 'state', state: 'idle'});

    const refreshBtn = createButton({
      label: 'Refresh',
      variant: 'ghost',
      size: 'sm',
      onClick: () => void fetchList(),
    });
    let closeBtn: HTMLElement | null = null;
    if (mode === 'drawer') {
      closeBtn = createButton({
        label: 'Collapse',
        variant: 'ghost',
        size: 'sm',
        ariaLabel: 'Collapse Input Prompts Drawer',
        onClick: () => api.close(),
      });
      closeBtn.dataset.inboxClose = '1';
    }
    const hdr = createToolbar(
      [titleEl, countBadge],
      [refreshBtn, closeBtn],
      {ariaLabel: 'Inbox header'},
    );
    hdr.classList.add('w-inbox-hdr');

    const statusTabs = createTabs({
      ariaLabel: 'Inbox status',
      variant: 'pills',
      activeId: tab,
      items: [
        {id: 'pending', label: 'Pending', badge: pendingCountVal > 0 ? pendingCountVal : undefined},
        {id: 'resolved', label: 'Resolved'},
      ],
      onSelect: (nextId) => {
        tab = nextId === 'resolved' ? 'resolved' : 'pending';
        void fetchList();
      },
    });
    statusTabs.classList.add('w-inbox-tabs');
    const decorateTabButtons = (): void => {
      for (const btn of statusTabs.querySelectorAll<HTMLButtonElement>(
        '[role="tab"]',
      )) {
        btn.classList.add('w-inbox-tab');
        if (btn.dataset.tabId) btn.dataset.inboxTab = btn.dataset.tabId;
      }
    };
    decorateTabButtons();

    const filters = document.createElement('div');
    filters.className = 'w-inbox-filters';
    const filterBtns = new Map<string, HTMLButtonElement>();
    for (const def of KIND_FILTERS) {
      const btn = createChip({
        label: def.label,
        pressed: kindFilter === def.id,
        onClick: () => {
          kindFilter = def.id;
          notify();
        },
      });
      btn.classList.add('w-inbox-filter-btn');
      btn.dataset.inboxFilter = def.id;
      filterBtns.set(def.id, btn);
      filters.appendChild(btn);
    }

    const customChipBtn = createChip({
      label: '',
      pressed: true,
      onClick: () => {
        kindFilter = 'all';
        notify();
      },
    });
    customChipBtn.classList.add('w-inbox-filter-btn', 'is-active');
    customChipBtn.hidden = true;
    filters.appendChild(customChipBtn);

    const scroll = document.createElement('div');
    scroll.className = 'w-inbox-scroll';
    const itemList = createList<InboxItem>({
      items: [],
      gap: 'sm',
      ariaLabel: 'Inbox items',
      getKey: (it) => `${it.id}:${it.status}:${it.node_version}`,
      renderItem: renderPromptCard,
    });
    root.append(hdr, statusTabs, filters, scroll);
    container.replaceChildren(root);

    let lastTabActive: 'pending' | 'resolved' | '' = tab;
    let lastPendingBadge = pendingCountVal;
    let lastRenderSig = '';
    const syncPendingTabBadge = (count: number): void => {
      const pendingBtn = statusTabs.querySelector<HTMLButtonElement>(
        '[role="tab"][data-tab-id="pending"]',
      );
      if (!pendingBtn) return;
      let badgeEl = pendingBtn.querySelector<HTMLElement>('.imp-tab-badge');
      if (count > 0) {
        const nextTxt = String(count);
        if (!badgeEl) {
          badgeEl = document.createElement('span');
          badgeEl.className = 'imp-tab-badge imp-num';
          pendingBtn.appendChild(badgeEl);
        }
        if (badgeEl.textContent !== nextTxt) badgeEl.textContent = nextTxt;
      } else if (badgeEl) {
        badgeEl.remove();
      }
    };
    const draw = (): void => {
      if (!root.isConnected) {
        listeners.delete(draw);
        return;
      }
      if (mode === 'drawer' && !open) return;
      const badgeText = String(pendingCountVal);
      if (countBadge.textContent !== badgeText) countBadge.textContent = badgeText;
      const badgeState = pendingCountVal > 0 ? 'warn' : 'idle';
      if (countBadge.getAttribute('state') !== badgeState) {
        countBadge.setAttribute('state', badgeState);
      }
      if (lastPendingBadge !== pendingCountVal) {
        lastPendingBadge = pendingCountVal;
        syncPendingTabBadge(pendingCountVal);
        statusTabs.setActive(tab);
      }
      if (lastTabActive !== tab) {
        lastTabActive = tab;
        statusTabs.setActive(tab);
      }

      const tabTotal = tab === 'pending' ? pendingCountVal : items.length;
      const resolvedCounts: Record<string, number> = {};
      if (tab === 'resolved') {
        for (const it of items) {
          resolvedCounts[it.kind] = (resolvedCounts[it.kind] ?? 0) + 1;
        }
      }
      for (const def of KIND_FILTERS) {
        const btn = filterBtns.get(def.id);
        if (!btn) continue;
        const isActive = kindFilter === def.id;
        btn.classList.toggle('is-active', isActive);
        btn.classList.toggle('active', isActive);
        const pressedVal = isActive ? 'true' : 'false';
        if (btn.getAttribute('aria-pressed') !== pressedVal) {
          btn.setAttribute('aria-pressed', pressedVal);
        }
        const cnt =
          def.id === 'all'
            ? tabTotal
            : tab === 'pending'
              ? Number(
                  (byKind as unknown as Record<string, number>)[def.id] ?? 0,
                )
              : Number(resolvedCounts[def.id] ?? 0);
        const nextLabel = cnt > 0 ? `${def.label} (${cnt})` : def.label;
        if (btn.textContent !== nextLabel) btn.textContent = nextLabel;
      }
      const isBuiltInFilter = KIND_FILTERS.some((d) => d.id === kindFilter);
      if (!isBuiltInFilter) {
        if (customChipBtn.hidden) customChipBtn.hidden = false;
        customChipBtn.classList.add('is-active', 'active');
        if (customChipBtn.getAttribute('aria-pressed') !== 'true') {
          customChipBtn.setAttribute('aria-pressed', 'true');
        }
        if (customChipBtn.dataset.inboxFilterCustom !== kindFilter) {
          customChipBtn.dataset.inboxFilterCustom = kindFilter;
        }
        const customLbl = `blocked:${kindFilter} ×`;
        if (customChipBtn.textContent !== customLbl) {
          customChipBtn.textContent = customLbl;
        }
      } else {
        if (!customChipBtn.hidden) customChipBtn.hidden = true;
        if ('inboxFilterCustom' in customChipBtn.dataset) {
          delete customChipBtn.dataset.inboxFilterCustom;
        }
      }

      const visible =
        kindFilter === 'all'
          ? items
          : items.filter(
              (i) => i.kind === kindFilter || i.blocked_kind === kindFilter,
            );

      const sig = `${tab}|${kindFilter}|${
        loading && items.length === 0
          ? 'loading'
          : visible.map((i) => `${i.id}:${i.status}:${i.node_version}`).join(',')
      }`;
      if (sig === lastRenderSig) return;
      lastRenderSig = sig;

      if (loading && items.length === 0) {
        scroll.replaceChildren(
          createSkeleton({variant: 'list', lines: 4}),
          createStateCard({state: 'loading', title: 'Loading inbox…'}),
        );
        return;
      }
      itemList.config = {
        ...itemList.config,
        items: visible,
        empty: {
          state: 'empty',
          title:
            tab === 'pending'
              ? 'No pending inbox items right now.'
              : 'No resolved inbox items yet.',
        },
      };
      if (itemList.parentElement !== scroll) {
        scroll.replaceChildren(itemList);
      }
    };

    listeners.add(draw);
    draw();
    return () => {
      listeners.delete(draw);
    };
  }

  const api: InboxPaneApi = {
    async open(itemIdOrOpts?: string | InboxOpenOptions): Promise<void> {
      const opts: InboxOpenOptions =
        typeof itemIdOrOpts === 'string'
          ? {itemId: itemIdOrOpts}
          : (itemIdOrOpts ?? {});
      if (opts.kind || opts.blockedKind) {
        kindFilter = opts.kind ?? opts.blockedKind ?? 'all';
      } else if (!KIND_FILTERS.some((d) => d.id === kindFilter)) {
        kindFilter = 'all';
      }
      drawerHost.ensure();
      open = true;
      tab = 'pending';
      drawerHost.open();
      if (items.length > 0) notify();
      await fetchList();
      const bodyEl = drawerHost.getPopup()?.bodyEl;
      if (opts.itemId && bodyEl) {
        notify();
        const target = bodyEl.querySelector<HTMLElement>(
          `[data-inbox-id="${CSS.escape(opts.itemId)}"]`,
        );
        target?.scrollIntoView({block: 'nearest'});
      }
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
    refresh: () => fetchList(),
    pendingCount: () => pendingCountVal,
    setKindFilter(kind: InboxKind | 'all'): void {
      kindFilter = kind;
      notify();
    },
    async promptBlocked(req: InboxBlockedPromptRequest): Promise<void> {
      const filter = req.kind ?? req.blockedKind ?? 'all';
      if (req.prompt) {
        host.toast(
          req.blockedKind
            ? `[${req.blockedKind}] ${req.prompt}`
            : req.prompt,
          'warn',
        );
      }
      await api.open({
        itemId: req.itemId,
        kind: filter,
        blockedKind: req.blockedKind,
      });
    },
  };

  return {api, mountInto};
}
