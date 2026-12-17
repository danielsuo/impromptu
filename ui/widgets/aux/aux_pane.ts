import {
  buildStoreQuery,
  createBadge,
  createButton,
  createCard,
  createChip,
  createDetailKV,
  createDrawerHost,
  createField,
  createList,
  createSkeleton,
  createStateCard,
  createToolbar,
  fmtRelTime,
} from '@imp/components';
import {confirmOneWay} from '@imp/doors';

import {renderArtifactContent} from './renderers';
import {ensureAuxPaneStyles} from './styles';
import type {
  AuxArtifactDetail,
  AuxArtifactHeader,
  AuxHostAdapter,
  AuxPaneApi,
} from './types';

const ARTIFACT_KINDS = [
  'doc',
  'report',
  'plot',
  'dataset',
  'snapshot',
  'decision',
  'runbook',
  'note',
  'artifact',
] as const;

const KIND_FILTERS = ['all', ...ARTIFACT_KINDS] as const;
const SAFE_BLOB_SHA_RE = /^[a-f0-9]{64}$/i;

const storeQuery = (
  host: AuxHostAdapter,
  extra?: Record<string, string | undefined>,
): string => buildStoreQuery(host.getStoreId?.(), extra);

function makeBlobUrl(host: AuxHostAdapter, sha: string): string {
  return `/api/blobs/${sha.toLowerCase()}${storeQuery(host)}`;
}

/** Creates the collapsible right-hand Aux Drawer and `aux-pane` inline renderer. */
export function createAuxController(host: AuxHostAdapter): {
  api: AuxPaneApi;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
} {
  ensureAuxPaneStyles();

  let open = false;
  let items: AuxArtifactHeader[] = [];
  let activeKind = 'all';
  let query = '';
  let listLoading = false;
  let detailLoading = false;
  let activeDetail: AuxArtifactDetail | null = null;
  let activeBlob: {sha: string; label: string} | null = null;
  let composerMode: 'none' | 'create' | 'edit' = 'none';
  const drawerHost = createDrawerHost({
    ariaLabel: 'Aux Artifacts Pane',
    width: 'min(540px, 94vw)',
    className: 'w-aux-backdrop',
    cardClassName: 'w-aux-drawer',
    dataAttr: 'auxDrawer',
    mountInto,
    onClose: () => api.close(),
  });
  let listSeq = 0;
  let detailSeq = 0;
  let drawRaf = 0;
  let warmQueued = false;
  const listeners = new Set<() => void>();
  const MAX_DETAIL_CACHE = 64;
  const detailCache = new Map<string, AuxArtifactDetail>();

  const detailCacheKey = (id: string, version?: number, storeId?: string): string => {
    const sid = storeId ?? (host.getStoreId?.() || '');
    const v = typeof version === 'number' && version > 0 ? `v${version}` : 'latest';
    return `${sid}:${id}:${v}`;
  };

  const invalidateDetailCache = (id?: string, storeId?: string): void => {
    if (!id) {
      detailCache.clear();
      return;
    }
    const sid = storeId ?? (host.getStoreId?.() || '');
    const prefix = `${sid}:${id}:`;
    for (const k of Array.from(detailCache.keys())) {
      if (k.startsWith(prefix)) detailCache.delete(k);
    }
  };

  const setBoundedCache = (key: string, detail: AuxArtifactDetail): void => {
    if (detailCache.has(key)) detailCache.delete(key);
    while (detailCache.size >= MAX_DETAIL_CACHE) {
      const oldest = detailCache.keys().next().value;
      if (oldest === undefined) break;
      detailCache.delete(oldest);
    }
    detailCache.set(key, detail);
  };

  const cacheDetail = (
    detail: AuxArtifactDetail,
    requestedVersion?: number,
    storeId?: string,
  ): void => {
    setBoundedCache(detailCacheKey(detail.id, detail.version, storeId), detail);
    if (!requestedVersion || detail.version === detail.latest_version) {
      setBoundedCache(detailCacheKey(detail.id, undefined, storeId), detail);
    }
  };

  const warmArtifactDetails = (): void => {
    if (warmQueued || typeof window === 'undefined') return;
    warmQueued = true;
    const run = async (): Promise<void> => {
      warmQueued = false;
      const sid = host.getStoreId?.() || '';
      const qs = storeQuery(host);
      const targets = items.slice(0, 6);
      for (const it of targets) {
        if (!open || (host.getStoreId?.() || '') !== sid) return;
        const key = detailCacheKey(it.id, undefined, sid);
        const existing = detailCache.get(key);
        if (existing && existing.version === it.version && existing.updated_ms === it.updated_ms) {
          continue;
        }
        try {
          const d = await host.api<AuxArtifactDetail>(`/api/artifacts/${encodeURIComponent(it.id)}${qs}`);
          if (d?.id) cacheDetail(d, undefined, sid);
        } catch {
          // Best-effort idle pre-warm.
        }
      }
    };
    const win = window as Window & {
      requestIdleCallback?: (cb: () => void, opts?: { timeout?: number }) => number;
    };
    if (typeof win.requestIdleCallback === 'function') {
      win.requestIdleCallback(() => void run(), { timeout: 500 });
    } else {
      window.setTimeout(() => void run(), 40);
    }
  };

  const notify = (): void => {
    for (const fn of listeners) fn();
  };

  const scheduleNotify = (): void => {
    if (typeof requestAnimationFrame !== 'function') {
      notify();
      return;
    }
    if (drawRaf) return;
    drawRaf = requestAnimationFrame(() => {
      drawRaf = 0;
      notify();
    });
  };

  async function fetchList(): Promise<void> {
    const seq = ++listSeq;
    const sid = host.getStoreId?.() || '';
    listLoading = true;
    scheduleNotify();
    try {
      const qs = storeQuery(host, {
        kind: activeKind !== 'all' ? activeKind : undefined,
        q: query.trim() || undefined,
      });
      const data = await host.api<{items?: AuxArtifactHeader[]}>(
        `/api/artifacts${qs}`,
      );
      if (seq !== listSeq || (host.getStoreId?.() || '') !== sid) return;
      items = Array.isArray(data?.items) ? data.items : [];
      for (const it of items) {
        const k = detailCacheKey(it.id, undefined, sid);
        const cached = detailCache.get(k);
        if (cached && (cached.version !== it.version || cached.updated_ms !== it.updated_ms)) {
          detailCache.delete(k);
        }
      }
      warmArtifactDetails();
    } catch (err) {
      if (seq !== listSeq) return;
      host.toast(
        `Failed to load artifacts: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      if (seq === listSeq) {
        listLoading = false;
        scheduleNotify();
      }
    }
  }

  async function fetchDetail(id: string, version?: number): Promise<void> {
    const seq = ++detailSeq;
    const sid = host.getStoreId?.() || '';
    const prevActiveBlob = activeBlob;
    const prevComposerMode = composerMode;
    activeBlob = null;
    composerMode = 'none';
    const key = detailCacheKey(id, version, sid);
    const cached = detailCache.get(key);
    const listMeta = !version ? items.find((x) => x.id === id) : undefined;
    const cacheValid =
      Boolean(cached) &&
      (!listMeta ||
        (cached!.version === listMeta.version && cached!.updated_ms === listMeta.updated_ms));
    let skeletonTimer = 0;
    if (cacheValid && cached) {
      activeDetail = cached;
      detailLoading = false;
      notify();
    } else {
      if (activeDetail && activeDetail.id !== id) {
        activeDetail = null;
      }
      detailLoading = false;
      if (typeof window !== 'undefined') {
        skeletonTimer = window.setTimeout(() => {
          if (seq === detailSeq && !activeDetail) {
            detailLoading = true;
            notify();
          }
        }, 45);
      }
    }
    try {
      const qs = storeQuery(host, {
        version:
          typeof version === 'number' && version > 0
            ? String(version)
            : undefined,
      });
      const detail = await host.api<AuxArtifactDetail>(
        `/api/artifacts/${encodeURIComponent(id)}${qs}`,
      );
      cacheDetail(detail, version, sid);
      if (seq !== detailSeq || (host.getStoreId?.() || '') !== sid) return;
      const changed =
        prevComposerMode !== 'none' ||
        prevActiveBlob !== null ||
        !activeDetail ||
        activeDetail.id !== detail.id ||
        activeDetail.version !== detail.version ||
        activeDetail.updated_ms !== detail.updated_ms ||
        activeDetail.body !== detail.body;
      activeDetail = detail;
      detailLoading = false;
      if (changed) notify();
    } catch (err) {
      if (seq !== detailSeq) return;
      detailLoading = false;
      notify();
      host.toast(
        `Failed to open artifact ${id}: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      if (skeletonTimer) window.clearTimeout(skeletonTimer);
      if (seq === detailSeq && detailLoading) {
        detailLoading = false;
        notify();
      }
    }
  }

  function renderComposer(scroll: HTMLElement): void {
    const isEdit = composerMode === 'edit' && Boolean(activeDetail);
    const form = document.createElement('form');
    form.className = 'w-aux-form';
    form.dataset.auxComposer = isEdit ? 'edit' : 'create';

    const titleField = createField({
      label: 'Title',
      type: 'text',
      placeholder: 'Artifact title',
      required: true,
      value: isEdit && activeDetail ? activeDetail.title : '',
    });

    const summaryField = createField({
      label: 'Summary',
      type: 'text',
      placeholder: 'One-line summary',
      value: isEdit && activeDetail ? activeDetail.summary : '',
    });

    const kindField = createField({
      label: 'Kind',
      type: 'select',
      options: ARTIFACT_KINDS.map((k) => ({value: k, label: k})),
      value:
        isEdit && activeDetail?.kind ? String(activeDetail.kind) : 'doc',
    });
    const fmtField = createField({
      label: 'Format',
      type: 'select',
      options: ['markdown', 'plot-json', 'html', 'json', 'text'].map((f) => ({
        value: f,
        label: f,
      })),
      value:
        isEdit && activeDetail?.format
          ? String(activeDetail.format)
          : 'markdown',
    });
    const row = document.createElement('div');
    row.className = 'w-aux-form-row';
    row.append(kindField, fmtField);

    const bodyField = createField({
      label: 'Body',
      type: 'textarea',
      rows: 6,
      placeholder:
        'Artifact body (Markdown, plot-json, JSON, HTML, or plain text)',
      value: isEdit && activeDetail ? activeDetail.body : '',
    });
    bodyField.classList.add('w-aux-body-field');

    const saveBtn = createButton({
      label: isEdit ? 'Save New Version' : 'Publish Artifact',
      variant: 'filled',
      size: 'sm',
      type: 'submit',
    });
    const cancelBtn = createButton({
      label: 'Cancel',
      variant: 'ghost',
      size: 'sm',
      onClick: () => {
        composerMode = 'none';
        notify();
      },
    });
    const actions = createToolbar([saveBtn, cancelBtn], [], {
      ariaLabel: 'Artifact composer actions',
    });
    actions.classList.add('w-aux-form-actions');

    const card = createCard({
      elevation: 'low',
      title: isEdit ? 'New Artifact Version' : 'Publish Artifact',
      body: [titleField, summaryField, row, bodyField],
      footer: actions,
    });
    form.appendChild(card);

    form.onsubmit = async (e) => {
      e.preventDefault();
      try {
        const sid = host.getStoreId?.() || '';
        const qs = storeQuery(host);
        const payload = {
          title: titleField.value.trim(),
          summary: summaryField.value.trim(),
          kind: kindField.value,
          format: fmtField.value,
          body: bodyField.value,
          ...(isEdit && activeDetail
            ? {
                expected_version:
                  activeDetail.latest_version ?? activeDetail.version,
              }
            : {}),
        };
        const url =
          isEdit && activeDetail
            ? `/api/artifacts/${encodeURIComponent(activeDetail.id)}${qs}`
            : `/api/artifacts${qs}`;
        const saved = await host.api<AuxArtifactDetail>(url, {
          method: isEdit ? 'PATCH' : 'POST',
          body: payload,
        });
        invalidateDetailCache(saved.id, sid);
        cacheDetail(saved, undefined, sid);
        if ((host.getStoreId?.() || '') === sid) {
          activeDetail = saved;
          composerMode = 'none';
        }
        host.toast(
          isEdit
            ? `Saved ${saved.id} v${saved.version}`
            : `Published ${saved.id} v1`,
          'ok',
        );
        await fetchList();
      } catch (err) {
        host.toast(
          `Save failed: ${String((err as Error)?.message || err)}`,
          'err',
        );
      }
    };
    scroll.appendChild(form);
  }

  function renderDetail(scroll: HTMLElement, detail: AuxArtifactDetail): void {
    const versions = detail.versions?.length
      ? detail.versions
      : [
          {
            version: detail.version,
            title: detail.title,
            summary: detail.summary,
            format: detail.format,
            author: detail.author,
            created_ms: detail.updated_ms,
          },
        ];
    const verField = createField({
      label: 'Artifact version',
      type: 'select',
      options: [...versions].reverse().map((v) => ({
        value: String(v.version),
        label: `v${v.version}`,
      })),
      value: String(detail.version),
      onChange: (raw) => {
        const nextVer = Number(raw);
        if (Number.isFinite(nextVer) && nextVer > 0) {
          void fetchDetail(detail.id, nextVer);
        }
      },
    });
    verField.classList.add('w-aux-sr-label');
    if (verField.controlEl) {
      verField.controlEl.classList.add('w-aux-ver-select');
      verField.controlEl.setAttribute('aria-label', 'Artifact version');
      verField.controlEl.dataset.auxVersionSelect = '1';
    }

    const kindBadge = createBadge(String(detail.kind), {
      variant: 'state',
      state: 'idle',
    });
    kindBadge.title = `${detail.kind} · ${detail.id}`;

    const bar = createToolbar(
      [
        createButton({
          label: '← All',
          variant: 'ghost',
          size: 'sm',
          onClick: () => {
            activeDetail = null;
            composerMode = 'none';
            notify();
          },
        }),
        kindBadge,
      ],
      [
        verField,
        createButton({
          label: 'New Version',
          variant: 'ghost',
          size: 'sm',
          onClick: () => {
            composerMode = composerMode === 'edit' ? 'none' : 'edit';
            notify();
          },
        }),
        createButton({
          label: 'Delete',
          variant: 'danger',
          size: 'sm',
          onClick: async () => {
            const ok = await confirmOneWay({
              title: `Delete ${detail.id}?`,
              summary: `Permanently delete "${detail.title}" and all ${versions.length} revision(s).`,
              target: detail.id,
              actionLabel: 'Delete Artifact',
              capabilities: ['store.write:node:artifact'],
            });
            if (!ok) return;
            const sid = host.getStoreId?.() || '';
            try {
              await host.api(
                `/api/artifacts/${encodeURIComponent(detail.id)}${storeQuery(host)}`,
                {
                  method: 'DELETE',
                },
              );
            } catch (err) {
              host.toast(
                `Delete failed: ${String((err as Error)?.message || err)}`,
                'err',
              );
              return;
            }
            invalidateDetailCache(detail.id, sid);
            if ((host.getStoreId?.() || '') === sid) {
              activeDetail = null;
              composerMode = 'none';
            }
            host.toast(`Deleted ${detail.id}`, 'ok');
            await fetchList();
          },
        }),
      ],
      {ariaLabel: 'Artifact detail actions'},
    );
    bar.classList.add('w-aux-detail-bar');
    bar.dataset.artifactId = detail.id;
    scroll.appendChild(bar);

    const metaPairs: Array<[string, string]> = [
      ['Version', `v${detail.version}`],
      ['Format', detail.format],
      ['Author', detail.author],
      ['Updated', fmtRelTime(detail.updated_ms)],
    ];
    if (detail.summary) {
      const cleanSummary = detail.summary
        .replace(/\s*\(<[a-z][a-z0-9-]*>\)/gi, '')
        .replace(/<\/?([a-z][a-z0-9-]*)\b[^>]*>/gi, '$1')
        .trim();
      if (cleanSummary) metaPairs.push(['Summary', cleanSummary]);
    }
    const metaKv = createDetailKV(metaPairs);
    metaKv.classList.add('w-aux-detail-kv');
    scroll.appendChild(
      createCard({
        elevation: 'low',
        className: 'w-aux-detail-meta',
        title: detail.title,
        body: metaKv,
      }),
    );

    if (composerMode === 'edit') {
      renderComposer(scroll);
    }

    scroll.appendChild(
      renderArtifactContent(
        detail,
        (id) => void api.openArtifact(id),
        (sha) => void api.openBlob(sha),
        (sha) => makeBlobUrl(host, sha),
      ),
    );
  }

  function renderBlobView(
    scroll: HTMLElement,
    blob: {sha: string; label: string},
  ): void {
    const bar = createToolbar(
      [
        createButton({
          label: '← All',
          variant: 'ghost',
          size: 'sm',
          onClick: () => {
            activeBlob = null;
            notify();
          },
        }),
        createBadge(`blob ${blob.sha.slice(0, 12)}`, {
          variant: 'state',
          state: 'idle',
        }),
      ],
      [],
      {ariaLabel: 'Blob preview actions'},
    );
    bar.classList.add('w-aux-detail-bar');
    scroll.appendChild(bar);

    const url = makeBlobUrl(host, blob.sha);
    const img = document.createElement('img');
    img.className = 'w-aux-blob-img';
    img.src = url;
    img.alt = blob.label;
    img.onerror = () => img.remove();
    scroll.appendChild(img);

    const dl = document.createElement('a');
    dl.href = url;
    dl.target = '_blank';
    dl.rel = 'noopener noreferrer';
    dl.className = 'w-aux-link-chip';
    dl.textContent = `Open / Download ${blob.label}`;
    scroll.appendChild(dl);
  }

  function mountInto(
    container: HTMLElement,
    mode: 'drawer' | 'inline',
  ): () => void {
    const root = document.createElement('div');
    root.className = 'w-aux-inline';
    root.dataset.auxRoot = mode;

    const titleEl = document.createElement('h2');
    titleEl.className = 'w-aux-title';
    titleEl.textContent = 'Aux Artifacts';
    const countBadge = createBadge('0');

    const newBtn = createButton({
      label: '+ New',
      variant: 'ghost',
      size: 'sm',
      onClick: () => {
        activeDetail = null;
        activeBlob = null;
        composerMode = composerMode === 'create' ? 'none' : 'create';
        notify();
      },
    });
    let closeBtn: HTMLElement | null = null;
    if (mode === 'drawer') {
      closeBtn = createButton({
        label: 'Collapse',
        variant: 'ghost',
        size: 'sm',
        ariaLabel: 'Collapse Aux Pane',
        onClick: () => api.close(),
      });
      closeBtn.dataset.auxClose = '1';
    }
    const hdr = createToolbar(
      [titleEl, countBadge],
      [newBtn, closeBtn],
      {ariaLabel: 'Aux Artifacts header'},
    );
    hdr.classList.add('w-aux-hdr');

    const controls = document.createElement('div');
    controls.className = 'w-aux-controls';
    let searchTimer = 0;
    const searchField = createField({
      label: 'Search artifacts',
      type: 'search',
      placeholder: 'Search artifacts by title, id, or tag…',
      value: query,
      onInput: (val) => {
        query = val;
        window.clearTimeout(searchTimer);
        searchTimer = window.setTimeout(() => void fetchList(), 150);
      },
    });
    searchField.classList.add('w-aux-sr-label');
    if (searchField.controlEl) {
      searchField.controlEl.classList.add('w-aux-search');
    }
    const chips = document.createElement('div');
    chips.className = 'w-aux-chips';
    controls.append(searchField, chips);

    const scroll = document.createElement('div');
    scroll.className = 'w-aux-scroll';
    root.append(hdr, controls, scroll);
    container.replaceChildren(root);

    let lastChipsSig = '';
    let lastScrollSig = '';
    let listRenderGen = 0;
    let chunkRaf = 0;
    const cardCache = new Map<string, HTMLElement>();

    const makeCard = (item: AuxArtifactHeader): HTMLElement => {
      const cacheKey = `${item.id}:${item.version}:${item.updated_ms}`;
      const cached = cardCache.get(cacheKey);
      if (cached) return cached;
      const card = createCard({
        elevation: 'low',
        className: 'w-aux-card',
        interactive: true,
        title: item.title,
        subtitle: `${item.id} · ${item.kind} · ${item.format} · ${fmtRelTime(item.updated_ms)}`,
        actions: [
          createBadge(`v${item.version}`, {variant: 'state', state: 'idle'}),
        ],
        body: item.summary || undefined,
        onClick: () => void fetchDetail(item.id),
      });
      card.dataset.artifactId = item.id;
      cardCache.set(cacheKey, card);
      return card;
    };

    const artifactList = createList<AuxArtifactHeader>({
      items: [],
      gap: 'sm',
      ariaLabel: 'Aux artifacts',
      getKey: (item) => `${item.id}:${item.version}:${item.updated_ms}`,
      renderItem: makeCard,
      empty: {
        state: 'empty',
        title: 'No versioned artifacts yet',
        message: 'Publish one with "+ New" or POST /api/artifacts.',
      },
    });

    const draw = (): void => {
      if (mode === 'drawer' && !open) return;
      const nextCountText = String(items.length);
      if (countBadge.textContent !== nextCountText) countBadge.textContent = nextCountText;
      const nextHideControls = Boolean(activeDetail || activeBlob);
      if (controls.hidden !== nextHideControls) controls.hidden = nextHideControls;
      if (lastChipsSig !== activeKind) {
        lastChipsSig = activeKind;
        chips.replaceChildren();
        for (const k of KIND_FILTERS) {
          const isActive = activeKind === k;
          const b = createChip({
            label: k === 'all' ? 'All' : k,
            pressed: isActive,
            onClick: () => {
              activeKind = k;
              void fetchList();
            },
          });
          b.classList.add('w-aux-chip');
          b.classList.toggle('is-active', isActive);
          chips.appendChild(b);
        }
      }

      const listBodySig =
        items.length === 0
          ? listLoading
            ? 'list-loading'
            : 'empty'
          : items.map((x) => `${x.id}:${x.version}:${x.updated_ms}`).join(',');
      const modeSig = activeBlob
        ? `blob:${activeBlob.sha}:${activeBlob.label}`
        : activeDetail
          ? `detail:${activeDetail.id}:v${activeDetail.version}:${activeDetail.updated_ms}:${composerMode}`
          : detailLoading
            ? `detail-loading:${composerMode}`
            : composerMode === 'create'
              ? `create:${activeKind}|${query}|${listBodySig}`
              : `list:${activeKind}|${query}|${listBodySig}`;
      if (modeSig === lastScrollSig) return;
      lastScrollSig = modeSig;

      listRenderGen += 1;
      const gen = listRenderGen;
      if (chunkRaf && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(chunkRaf);
        chunkRaf = 0;
      }

      scroll.replaceChildren();
      if (activeBlob) {
        renderBlobView(scroll, activeBlob);
        return;
      }
      if (activeDetail) {
        renderDetail(scroll, activeDetail);
        return;
      }
      if (composerMode === 'create') {
        renderComposer(scroll);
      }
      if (detailLoading) {
        scroll.append(
          createSkeleton({variant: 'kv', lines: 4}),
          createStateCard({state: 'loading', title: 'Loading artifact…'}),
        );
        return;
      }
      if (listLoading && items.length === 0) {
        scroll.append(
          createSkeleton({variant: 'list', lines: 4}),
          createStateCard({state: 'loading', title: 'Loading artifacts…'}),
        );
        return;
      }
      if (items.length === 0) {
        cardCache.clear();
        artifactList.items = [];
        scroll.appendChild(artifactList);
        return;
      }
      const liveKeys = new Set(
        items.map((x) => `${x.id}:${x.version}:${x.updated_ms}`),
      );
      for (const k of cardCache.keys()) {
        if (!liveKeys.has(k)) cardCache.delete(k);
      }
      scroll.appendChild(artifactList);
      const CHUNK = 6;
      let shown = 0;
      const appendChunk = (): void => {
        if (gen !== listRenderGen) return;
        shown = Math.min(shown + CHUNK, items.length);
        artifactList.items = items.slice(0, shown);
        if (
          shown < items.length &&
          typeof requestAnimationFrame === 'function'
        ) {
          chunkRaf = requestAnimationFrame(appendChunk);
        } else {
          chunkRaf = 0;
        }
      };
      appendChunk();
    };

    listeners.add(draw);
    draw();
    return () => {
      listeners.delete(draw);
      listRenderGen += 1;
      if (chunkRaf && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(chunkRaf);
        chunkRaf = 0;
      }
      if (listeners.size === 0 && drawRaf && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(drawRaf);
        drawRaf = 0;
      }
    };
  }

  const api: AuxPaneApi = {
    async open(artifactId?: string, version?: number): Promise<void> {
      drawerHost.ensure();
      open = true;
      drawerHost.open();
      scheduleNotify();
      host.onOpenChange?.(true);
      if (artifactId) {
        await Promise.all([fetchList(), fetchDetail(artifactId, version)]);
      } else {
        await fetchList();
      }
    },
    close(): void {
      if (!open) return;
      open = false;
      host.onOpenChange?.(false);
      drawerHost.close();
    },
    toggle(): void {
      if (open) api.close();
      else void api.open();
    },
    isOpen: () => open,
    async openArtifact(artifactId: string, version?: number): Promise<void> {
      await api.open(artifactId, version);
    },
    async openBlob(blobSha256: string, label?: string): Promise<void> {
      const sha =
        typeof blobSha256 === 'string' ? blobSha256.trim().toLowerCase() : '';
      if (!SAFE_BLOB_SHA_RE.test(sha)) {
        host.toast('Invalid artifact blob SHA-256', 'err');
        return;
      }
      detailSeq += 1;
      detailLoading = false;
      activeDetail = null;
      composerMode = 'none';
      activeBlob = {sha, label: label || sha.slice(0, 12)};
      await api.open();
      notify();
    },
    async refresh(): Promise<void> {
      if (activeDetail) {
        await Promise.all([
          fetchList(),
          fetchDetail(activeDetail.id, activeDetail.version),
        ]);
      } else {
        await fetchList();
      }
    },
  };

  return {api, mountInto};
}
