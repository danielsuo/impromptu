import {
  createBadge,
  createButton,
  createDetailKV,
  createItemRow,
  createStateCard,
  createTabs,
  showToast,
} from '@imp/components';
import {propose, TwoWay} from '@imp/doors';
import {ensureFeedbackHostStyles} from './styles';
import type {FeedbackHostAdapter} from './types';

type TriageFilter = 'all' | FeedbackStatus;

interface TriageMountOpts {
  onSwitchToCompose?: () => void;
}

const STATUS_LABEL: Record<FeedbackStatus, string> = {
  open: 'Open',
  triaged: 'Triaged',
  resolved: 'Resolved',
  archived: 'Archived',
};

const STATUS_BADGE_STATE: Record<FeedbackStatus, string> = {
  open: 'waiting',
  triaged: 'working',
  resolved: 'done',
  archived: 'idle',
};

function formatTimestampPt(ms: number | undefined): string {
  if (!ms || !Number.isFinite(ms)) return '—';
  try {
    return (
      new Date(ms).toLocaleString('en-US', {
        timeZone: 'America/Los_Angeles',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      }) + ' PT'
    );
  } catch {
    return new Date(ms).toISOString();
  }
}

function summarizePaneContext(item: FeedbackItem): string {
  const pane = (item.context?.pane ?? null) as Record<string, unknown> | null;
  if (!pane) return String(item.context?.scope || 'viewport');
  const title = typeof pane.title === 'string' ? pane.title : '';
  const widget = typeof pane.widget === 'string' ? pane.widget : '';
  const pid = typeof pane.pane_id === 'string' ? pane.pane_id : '';
  const parts = [title, widget, pid].filter(Boolean);
  return parts.length ? parts.join(' · ') : 'pane';
}

function formatHookStatus(hook: FeedbackHookInfo): string {
  if (hook.status === 'failed') {
    const err = typeof hook.error === 'string' ? hook.error.trim() : '';
    return err ? `Failed (${err})` : 'Failed';
  }
  if (hook.status === 'sent' || (hook.executed && !hook.status)) {
    return 'Sent';
  }
  if (hook.status === 'disabled') {
    return 'Disabled';
  }
  return 'Pending';
}

function defaultCounts(): FeedbackCounts {
  return {open: 0, triaged: 0, resolved: 0, archived: 0, total: 0};
}

const SAFE_BLOB_ID_RE = /^[0-9a-f]{64}$/;
const SAFE_BLOB_URL_RE =
  /^\/api\/blobs\/[0-9a-f]{64}(\?store_id=[A-Za-z0-9._~%-]+)?$/;

/**
 * Validates a feedback attachment record and derives a safe same-origin
 * `/api/blobs/<64-hex>` URL (propagating non-default `store_id`), or returns `null`.
 */
export function safeFeedbackAttachmentUrl(
  att: Partial<FeedbackAttachmentItem> | null | undefined,
  storeId?: string,
): string | null {
  if (!att || typeof att !== 'object') return null;
  const sid = typeof storeId === 'string' ? storeId.trim() : '';
  const suffix =
    sid && sid !== 'default' ? `?store_id=${encodeURIComponent(sid)}` : '';
  if (typeof att.blob_id === 'string' && SAFE_BLOB_ID_RE.test(att.blob_id)) {
    return `/api/blobs/${att.blob_id}${suffix}`;
  }
  if (typeof att.url === 'string' && SAFE_BLOB_URL_RE.test(att.url)) {
    if (suffix && !att.url.includes('?store_id=')) {
      return `${att.url}${suffix}`;
    }
    return att.url;
  }
  return null;
}

/**
 * Mounts the Store-backed in-UI Feedback Triage workspace (`feedback-triage` pane
 * and Feedback Modal `Triage` tab).
 */
export function mountFeedbackTriage(
  hostEl: HTMLElement,
  host: FeedbackHostAdapter,
  opts: TriageMountOpts = {},
): () => void {
  ensureFeedbackHostStyles();
  const ac = new AbortController();
  let filter: TriageFilter = 'all';
  let query = '';
  let loading = true;
  let errorMsg = '';
  let items: FeedbackItem[] = [];
  let counts: FeedbackCounts = defaultCounts();
  let selectedId: string | null = null;
  let busy = false;
  const noteDrafts = new Map<string, string>();
  let fetchSeq = 0;

  const root = host.el('div', {
    class: 'w-fb-triage',
    'data-fb-triage': '1',
  });
  hostEl.innerHTML = '';
  hostEl.appendChild(root);

  const notify = (msg: string, level: ToastLevel = 'info'): void => {
    if (host.toast) host.toast(msg, level);
    else showToast(msg, level);
  };

  const activeStoreId = (): string | undefined => {
    const sid = host.getState?.()?.active_store_id;
    return typeof sid === 'string' && sid.trim() ? sid.trim() : undefined;
  };

  async function refresh(): Promise<void> {
    if (ac.signal.aborted) return;
    const seq = ++fetchSeq;
    const params = new URLSearchParams();
    const sid = activeStoreId();
    if (sid) params.set('store_id', sid);
    if (filter !== 'all') params.set('status', filter);
    if (query.trim()) params.set('q', query.trim());
    const qs = params.toString();
    const listUrl = qs ? `/api/feedback?${qs}` : '/api/feedback';
    try {
      const res = await host.api<{
        ok?: boolean;
        items?: FeedbackItem[];
        counts?: FeedbackCounts;
        error?: string;
      }>(listUrl, {signal: ac.signal});
      if (ac.signal.aborted || seq !== fetchSeq) return;
      loading = false;
      if (!res.ok || !res.data?.ok) {
        errorMsg = res.data?.error || `Failed to load feedback (${res.status})`;
        render();
        return;
      }
      errorMsg = '';
      items = Array.isArray(res.data.items) ? res.data.items : [];
      counts = res.data.counts ?? defaultCounts();
      if (!selectedId || !items.some((it) => it.id === selectedId)) {
        selectedId = items[0]?.id ?? null;
      }
      render();
    } catch (err) {
      if (ac.signal.aborted || seq !== fetchSeq) return;
      loading = false;
      errorMsg =
        err instanceof Error ? err.message : String(err || 'network error');
      render();
    }
  }

  async function transitionStatus(
    item: FeedbackItem,
    nextStatus: FeedbackStatus,
  ): Promise<void> {
    if (busy) return;
    const note = noteDrafts.get(item.id) ?? item.triage_note ?? '';
    const prevStatus = item.status;
    const prevNote = item.triage_note ?? '';
    const doorAction = TwoWay<
      {nextStatus: FeedbackStatus; note: string},
      {item?: FeedbackItem}
    >({
      id: `feedback.triage.${nextStatus}`,
      label: STATUS_LABEL[nextStatus],
      capabilities: ['store.write'],
      run: async ({nextStatus: targetStatus, note: targetNote}) => {
        const sid = item.store_id || activeStoreId();
        const baseStatusUrl = `/api/feedback/${encodeURIComponent(item.id)}/status`;
        const statusUrl = sid
          ? `${baseStatusUrl}?store_id=${encodeURIComponent(sid)}`
          : baseStatusUrl;
        const res = await host.api<{
          ok?: boolean;
          item?: FeedbackItem;
          error?: string;
        }>(statusUrl, {
          method: 'POST',
          body: {
            status: targetStatus,
            expected_version: item.version,
            triage_note: targetNote,
          },
        });
        if (!res.ok || !res.data?.ok) {
          throw new Error(res.data?.error || `Update failed (${res.status})`);
        }
        return res.data;
      },
      undo: async (result) => {
        const ver = result.item?.version ?? item.version + 1;
        const sid = item.store_id || activeStoreId();
        const baseStatusUrl = `/api/feedback/${encodeURIComponent(item.id)}/status`;
        const statusUrl = sid
          ? `${baseStatusUrl}?store_id=${encodeURIComponent(sid)}`
          : baseStatusUrl;
        await host.api(statusUrl, {
          method: 'POST',
          body: {
            status: prevStatus,
            expected_version: ver,
            triage_note: prevNote,
          },
        });
        await refresh();
      },
    });

    busy = true;
    render();
    try {
      const outcome = await propose(doorAction, {nextStatus, note});
      if (outcome.ok && outcome.value.item) {
        noteDrafts.set(item.id, outcome.value.item.triage_note ?? '');
      }
      notify(`Marked feedback ${STATUS_LABEL[nextStatus].toLowerCase()}`, 'ok');
      await refresh();
    } catch (err) {
      const msg =
        err instanceof Error ? err.message : String(err || 'update failed');
      notify(msg, 'err');
      await refresh();
    } finally {
      busy = false;
      if (!ac.signal.aborted) render();
    }
  }

  function renderDetail(item: FeedbackItem): HTMLElement {
    const panel = host.el('div', {
      class: 'w-fb-triage-detail',
      'data-fb-triage-detail': item.id,
    });

    const hdr = host.el('div', {class: 'w-fb-triage-detail-hdr'});
    const titleEl = host.el(
      'h4',
      {class: 'w-fb-triage-detail-title'},
      item.title,
    );
    const statusBadge = createBadge(STATUS_LABEL[item.status], {
      variant: 'state',
      state: STATUS_BADGE_STATE[item.status],
    });
    hdr.append(titleEl, statusBadge);
    panel.appendChild(hdr);

    const kvPairs: DetailKVPair[] = [
      {label: 'ID', value: item.id},
      {label: 'Created', value: formatTimestampPt(item.created_ms)},
      {label: 'Context', value: summarizePaneContext(item)},
    ];
    if (item.store_id) kvPairs.push({label: 'Store', value: item.store_id});
    if (item.hook?.configured) {
      kvPairs.push({
        label: 'Hook',
        value: formatHookStatus(item.hook),
      });
    }
    panel.appendChild(createDetailKV(kvPairs));

    if (item.body) {
      panel.appendChild(host.el('div', {class: 'w-fb-triage-body'}, item.body));
    }

    const shots = Array.isArray(item.attachments) ? item.attachments : [];
    const safeShots = shots
      .map((att) => ({
        att,
        url: safeFeedbackAttachmentUrl(att, item.store_id || activeStoreId()),
      }))
      .filter(
        (x): x is {att: FeedbackAttachmentItem; url: string} =>
          typeof x.url === 'string',
      );
    if (safeShots.length > 0) {
      const shotsGrid = host.el('div', {
        class: 'w-fb-triage-shots',
        'data-fb-triage-shots': '1',
      });
      for (const {att, url} of safeShots) {
        const link = host.el('a', {
          class: 'w-fb-triage-shot-link',
          href: url,
          target: '_blank',
          rel: 'noopener noreferrer',
          title: `${att.filename} (${att.size_bytes} bytes)`,
        });
        const img = host.el('img', {
          src: url,
          alt: att.filename || 'Feedback screenshot',
          loading: 'lazy',
        });
        const cap = host.el('span', {}, att.filename || 'screenshot');
        link.append(img, cap);
        shotsGrid.appendChild(link);
      }
      panel.appendChild(shotsGrid);
    }

    const noteWrap = host.el('div', {class: 'w-fb-triage-note-wrap'});
    const noteId = `fb-triage-note-${item.id}`;
    noteWrap.appendChild(
      host.el(
        'label',
        {class: 'w-fb-triage-note-lbl', for: noteId},
        'Triage Note',
      ),
    );
    const noteTa = host.el('textarea', {
      id: noteId,
      class: 'w-fb-triage-note',
      'data-fb-triage-note': '1',
      placeholder: 'Optional triage note or resolution summary…',
    }) as HTMLTextAreaElement;
    noteTa.value = noteDrafts.get(item.id) ?? item.triage_note ?? '';
    noteTa.oninput = () => {
      noteDrafts.set(item.id, noteTa.value);
    };
    noteWrap.appendChild(noteTa);
    panel.appendChild(noteWrap);

    const actions = host.el('div', {class: 'w-fb-triage-actions'});
    const transitions: Array<{
      status: FeedbackStatus;
      label: string;
      primary?: boolean;
    }> = [
      {status: 'triaged', label: 'Mark Triaged'},
      {status: 'resolved', label: 'Resolve', primary: true},
      {status: 'archived', label: 'Archive'},
      {status: 'open', label: 'Reopen'},
    ];
    for (const tr of transitions) {
      if (tr.status === item.status) continue;
      const btn = createButton({
        label: tr.label,
        variant: tr.primary ? 'filled' : 'outlined',
        size: 'sm',
        disabled: busy,
        onClick: () => void transitionStatus(item, tr.status),
      });
      btn.setAttribute('data-fb-triage-action', tr.status);
      actions.appendChild(btn);
    }
    panel.appendChild(actions);
    return panel;
  }

  function render(): void {
    const activeSearch =
      document.activeElement?.getAttribute('data-fb-triage-search') === '1';
    const activeNoteId =
      document.activeElement?.getAttribute('data-fb-triage-note') === '1'
        ? document.activeElement.id
        : null;

    root.innerHTML = '';

    const bar = host.el('div', {class: 'w-fb-triage-bar'});
    const tabs = createTabs({
      variant: 'pills',
      ariaLabel: 'Filter feedback by status',
      activeId: filter,
      items: [
        {id: 'all', label: 'All', badge: counts.total},
        {id: 'open', label: 'Open', badge: counts.open},
        {id: 'triaged', label: 'Triaged', badge: counts.triaged},
        {id: 'resolved', label: 'Resolved', badge: counts.resolved},
        {id: 'archived', label: 'Archived', badge: counts.archived},
      ],
      onSelect: (id) => {
        filter = id as TriageFilter;
        void refresh();
      },
    });
    bar.appendChild(tabs);

    const searchInp = host.el('input', {
      type: 'search',
      class: 'w-fb-triage-search',
      'data-fb-triage-search': '1',
      placeholder: 'Search feedback…',
      'aria-label': 'Search feedback',
    }) as HTMLInputElement;
    searchInp.value = query;
    searchInp.oninput = () => {
      query = searchInp.value;
      void refresh();
    };
    bar.appendChild(searchInp);

    const refreshBtn = createButton({
      label: 'Refresh',
      size: 'sm',
      variant: 'outlined',
      disabled: loading,
      onClick: () => void refresh(),
    });
    refreshBtn.setAttribute('data-fb-triage-refresh', '1');
    bar.appendChild(refreshBtn);

    if (opts.onSwitchToCompose) {
      const composeBtn = createButton({
        label: 'New Report',
        size: 'sm',
        variant: 'tonal',
        onClick: () => opts.onSwitchToCompose?.(),
      });
      composeBtn.setAttribute('data-fb-triage-compose', '1');
      bar.appendChild(composeBtn);
    }
    root.appendChild(bar);

    if (loading) {
      root.appendChild(
        createStateCard({
          state: 'loading',
          title: 'Loading feedback…',
        }),
      );
      return;
    }

    if (errorMsg) {
      root.appendChild(
        createStateCard({
          state: 'error',
          title: 'Could not load feedback',
          message: errorMsg,
          actionLabel: 'Retry',
          onAction: () => void refresh(),
        }),
      );
      return;
    }

    if (items.length === 0) {
      root.appendChild(
        createStateCard({
          state: 'empty',
          title:
            filter === 'all' && !query.trim()
              ? 'No feedback reports yet'
              : 'No matching feedback',
          message:
            filter === 'all' && !query.trim()
              ? 'Submitted bug reports and screenshots appear here automatically.'
              : 'Adjust the status filter or search query to inspect other reports.',
          actionLabel: opts.onSwitchToCompose ? 'Send Feedback' : undefined,
          onAction: opts.onSwitchToCompose,
        }),
      );
      if (activeSearch) searchInp.focus();
      return;
    }

    const split = host.el('div', {class: 'w-fb-triage-split'});
    const listEl = host.el('div', {
      class: 'w-fb-triage-list',
      'data-fb-triage-list': '1',
    });

    for (const item of items) {
      const attCount = Array.isArray(item.attachments)
        ? item.attachments.length
        : 0;
      const tags: Node[] = [
        createBadge(STATUS_LABEL[item.status], {
          variant: 'state',
          state: STATUS_BADGE_STATE[item.status],
        }),
      ];
      if (attCount > 0) {
        tags.push(createBadge(`${attCount} img`, {variant: 'pill'}));
      }
      const row = createItemRow({
        selected: item.id === selectedId,
        title: item.title,
        subtitle: `${summarizePaneContext(item)} · ${formatTimestampPt(item.created_ms)}`,
        tags,
        onClick: () => {
          selectedId = item.id;
          render();
        },
      });
      row.setAttribute('data-fb-triage-item', item.id);
      row.setAttribute('data-fb-triage-status', item.status);
      listEl.appendChild(row);
    }

    const selected = items.find((it) => it.id === selectedId) ?? items[0];
    split.append(listEl, renderDetail(selected));
    root.appendChild(split);

    if (activeSearch) searchInp.focus();
    else if (activeNoteId) {
      const el = root.querySelector<HTMLTextAreaElement>(
        `#${CSS.escape(activeNoteId)}`,
      );
      el?.focus();
    }
  }

  const feedbackNodesSig = (): string => {
    const nodes = host.getState?.()?.nodes;
    if (!Array.isArray(nodes)) return '';
    return nodes
      .filter((n) => n && Array.isArray(n.tags) && n.tags.includes('feedback'))
      .map((n) => `${n.id}:${n.version ?? 0}`)
      .join(',');
  };
  let lastNodesSig = feedbackNodesSig();

  const isInactive = (): boolean =>
    !root.isConnected || Boolean(root.closest('.is-leaving, [hidden]'));

  const onFeedbackSaved = (): void => {
    if (!root.isConnected) {
      ac.abort();
      return;
    }
    if (ac.signal.aborted || isInactive()) return;
    void refresh();
  };
  const onStoreState = (): void => {
    if (!root.isConnected) {
      ac.abort();
      return;
    }
    if (ac.signal.aborted || busy || isInactive()) return;
    const nextSig = feedbackNodesSig();
    if (nextSig !== lastNodesSig) {
      lastNodesSig = nextSig;
      void refresh();
    }
  };
  if (typeof window !== 'undefined') {
    window.addEventListener('imp:feedback-saved', onFeedbackSaved, {
      signal: ac.signal,
    });
  }
  if (typeof document !== 'undefined') {
    document.addEventListener('imp:state', onStoreState, {
      signal: ac.signal,
    });
  }

  render();
  void refresh();

  return () => {
    ac.abort();
  };
}
