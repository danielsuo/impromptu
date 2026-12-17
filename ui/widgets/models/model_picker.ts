import {
  createChip,
  createItemRow,
  createPopup,
  createStateCard,
  fmtCompact,
  fmtDurationMs,
  fmtPct,
  getTopOpenPopup,
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
  setPopoverOrigin,
  triggerFeedbackFromBackdropEvent,
} from '@imp/components';

export function createModelPickerFeature(): ImpModelPickerApi {
  const I = (): ImpApi => window.IMP!;

  if (!document.getElementById('imp-model-picker-css')) {
    const css = document.createElement('style');
    css.id = 'imp-model-picker-css';
    css.textContent = `
      .row-model-sel {
        display: inline-flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2);
        min-width: min(190px, 100%); max-width: 100%; min-height: 28px; padding: var(--imp-space-1) var(--imp-space-2); font-size: var(--imp-fs-xs);
        font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
        background: var(--surface); border: 1px solid var(--bd); border-radius: var(--imp-radius-sm);
        color: var(--fg); cursor: pointer; text-align: left;
        transition: border-color var(--imp-dur-fast) var(--imp-ease-out), background-color var(--imp-dur-fast) var(--imp-ease-out), box-shadow var(--imp-dur-fast) var(--imp-ease-out);
      }
      .row-model-sel:focus-visible { border-color: var(--accent); outline: none; box-shadow: 0 0 0 2px var(--imp-accent-container, var(--soft)); }
      .row-model-sel.btn-busy { opacity: 0.7; cursor: wait; border-color: var(--accent); }
      [data-widget="agent-manager"] .am-agent-row .row-model-sel { min-width: 0; max-width: 265px; }
      @media (max-width: 640px) {
        [data-widget="agent-manager"] .am-agent-row .row-model-sel { min-width: 0; max-width: 155px; padding: 2px 6px; font-size: 11px; }
        [data-widget="agent-manager"] .am-agent-row .row-model-sel .mp-btn-meta .mp-pill { display: none; }
      }
      .mp-btn-text { flex: 1 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; }
      .mp-btn-meta { display: inline-flex; align-items: center; gap: var(--imp-space-1); flex-shrink: 0; }
      .mp-chev { display: inline-block; flex: 0 0 auto; width: 12px; height: 12px; background: var(--select-chev) no-repeat center / 12px 12px; }
      .mp-pill {
        display: inline-flex; align-items: center; padding: 1px var(--imp-space-2); border-radius: var(--imp-radius-pill);
        font-size: var(--imp-fs-xs); font-weight: 700; font-family: ui-sans-serif, system-ui, sans-serif;
        border: 1px solid var(--bd); background: var(--soft); color: var(--muted);
        white-space: nowrap; line-height: 1.35; font-variant-numeric: tabular-nums;
      }
      .mp-pill.ok {
        color: var(--imp-on-ok-container, var(--working));
        border-color: var(--imp-hairline-strong, var(--bd));
        background: var(--imp-ok-container, var(--surface));
      }
      .mp-pill.warn {
        color: var(--imp-on-warn-container, var(--waiting));
        border-color: transparent;
        background: var(--imp-warn-container, var(--surface));
      }
      .mp-pill.bad {
        color: var(--imp-on-bad-container, var(--bad));
        border-color: transparent;
        background: var(--imp-bad-container, var(--surface));
      }
      .mp-pill.best {
        color: var(--imp-on-accent-container, var(--accent));
        border-color: transparent;
        background: var(--imp-accent-container, var(--surface));
      }
      .mp-pill.nolimit {
        color: var(--imp-on-ok-container, var(--working));
        border-color: transparent;
        background: var(--imp-ok-container, var(--surface));
      }
      .mp-backdrop.imp-popup-backdrop { z-index: 92; background: oklch(0.12 0.015 252 / 0.36); padding: 0; }
      .mp-popover.imp-popup-card {
        position: fixed; z-index: 93;
        width: min(600px, calc(100vw - 16px)); max-height: min(540px, 78vh);
        border-radius: var(--imp-radius-lg); box-shadow: var(--shadow-float);
      }
      .mp-popover.imp-popup-card > .imp-popup-body {
        padding: 0; gap: 0; overflow: hidden; flex: 1 1 auto; min-height: 0;
      }
      .mp-head {
        padding: var(--imp-space-2) var(--imp-space-3); background: var(--imp-surface-low, var(--soft)); border-bottom: 1px solid var(--imp-hairline, var(--bd));
        display: flex; flex-direction: column; gap: var(--imp-space-2); flex: 0 0 auto;
      }
      .mp-title-row { display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2); font-size: var(--imp-fs-sm); font-weight: 700; }
      .mp-search {
        width: 100%; padding: var(--imp-space-1) var(--imp-space-2); font-size: var(--imp-fs-sm); border-radius: var(--imp-radius-sm);
        border: 1px solid var(--imp-hairline-strong, var(--bd)); background: var(--imp-surface-base, var(--surface)); color: var(--fg);
      }
      .mp-search:focus { outline: 1px solid var(--accent); border-color: var(--accent); }
      .mp-chips { display: flex; flex-wrap: wrap; gap: var(--imp-space-1); }
      .mp-chip.active {
        background: var(--imp-accent-container);
        border: 1px solid color-mix(in oklab, var(--accent) 44%, transparent);
        color: var(--imp-on-accent-container);
        font-weight: 600;
      }
      .mp-list { overflow-y: auto; overscroll-behavior: contain; flex: 1 1 auto; padding: 0 0 var(--imp-space-1); -webkit-overflow-scrolling: touch; }
      .mp-group {
        padding: var(--imp-space-1) var(--imp-space-3); font-size: var(--imp-fs-xs); font-weight: 700; text-transform: uppercase;
        letter-spacing: 0.04em; color: var(--muted);
        background: var(--imp-surface-high, var(--soft));
        border-top: 1px solid var(--imp-hairline, var(--bd)); border-bottom: 1px solid var(--imp-hairline, var(--bd));
        position: sticky; top: 0; z-index: 1;
      }
      .mp-item-wrap {
        padding: var(--imp-space-1) var(--imp-space-2);
        content-visibility: auto;
        contain-intrinsic-size: auto 64px;
      }
      .mp-item-row { transition: background-color var(--imp-dur-fast) var(--imp-ease-out), border-color var(--imp-dur-fast) var(--imp-ease-out); }
      .mp-item-row.is-selected { background: var(--imp-ok-container, color-mix(in oklch, var(--working) 12%, var(--surface))); border-color: transparent; }
      .mp-item-row .imp-row-tags { font-variant-numeric: tabular-nums; }
      .mp-item-row .imp-row-sub { font-variant-numeric: tabular-nums; }
      .mp-info-btn {
        flex: 0 0 auto; align-self: center; width: 32px; height: 32px;
        display: inline-flex; align-items: center; justify-content: center; border-radius: var(--imp-radius-pill);
        border: 1px solid transparent; background: var(--imp-surface-high, var(--soft)); color: var(--muted);
        font-size: 14px; font-weight: 700; cursor: pointer; line-height: 1; padding: 0;
        transition: color var(--imp-dur-fast) var(--imp-ease-out), border-color var(--imp-dur-fast) var(--imp-ease-out), background-color var(--imp-dur-fast) var(--imp-ease-out);
      }
      @media (pointer: coarse), (max-width: 640px) {
        .mp-info-btn { width: 44px; height: 44px; }
      }
      @media (max-width: 640px) {
        .mp-item-row .imp-row-top { position: relative; padding-right: 48px; min-height: 44px; }
        .mp-item-row .mp-info-btn { position: absolute; right: 0; top: 50%; transform: translateY(-50%); }
      }
      .mp-info-btn[aria-expanded="true"] {
        color: var(--imp-on-accent-container, var(--accent)); border-color: var(--accent);
        background: var(--imp-accent-container, color-mix(in oklch, var(--accent) 14%, var(--surface)));
      }
      .mp-info-popover {
        position: fixed; z-index: 96; display: none; flex-direction: column; gap: var(--imp-space-1);
        width: min(420px, calc(100vw - 24px)); padding: var(--imp-space-2) var(--imp-space-3); border-radius: var(--imp-radius-lg);
        border: 1px solid color-mix(in oklch, var(--accent) 45%, var(--bd));
        background: var(--surface); color: var(--fg);
        box-shadow: var(--shadow-float); font-size: var(--imp-fs-xs); line-height: 1.45;
        transform-origin: var(--transform-origin, top left);
        opacity: 0; transform: scale(0.96);
        transition:
          opacity var(--imp-dur-fast) var(--imp-ease-out),
          transform var(--imp-dur-fast) var(--imp-ease-out),
          display var(--imp-dur-fast) allow-discrete;
      }
      .mp-info-popover.is-open {
        display: flex; opacity: 1; transform: none;
        transition-duration: var(--imp-dur-normal);
        @starting-style { opacity: 0; transform: scale(0.96); }
      }
      .mp-ip-head {
        display: flex; align-items: center; justify-content: space-between; gap: var(--imp-space-2);
        padding-bottom: var(--imp-space-1); border-bottom: 1px solid var(--bd);
        font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--imp-fs-xs); font-weight: 700;
      }
      .mp-ip-close, .mp-head-close { padding: 2px var(--imp-space-2); font-size: var(--imp-fs-xs); }
      .mp-ic-row { display: flex; gap: var(--imp-space-2); align-items: baseline; }
      .mp-ic-lbl {
        color: var(--muted); font-weight: 700; font-size: var(--imp-fs-xs); text-transform: uppercase;
        letter-spacing: 0.03em; min-width: 72px; flex-shrink: 0;
      }
      .mp-ic-val { word-break: break-word; min-width: 0; }
      @media (hover: hover) {
        .row-model-sel:hover:not(:disabled) { border-color: var(--accent); background: var(--imp-state-hover, var(--surface)); }
        .mp-item-row:hover { background: var(--imp-state-hover, var(--surface)); }
        .mp-info-btn:hover {
          color: var(--imp-on-accent-container, var(--accent)); border-color: var(--accent);
          background: var(--imp-accent-container, var(--surface));
        }
      }
      @media (max-width: 640px) {
        .mp-backdrop.imp-popup-backdrop.is-open { background: oklch(0.12 0.015 252 / 0.56); }
        .mp-popover.imp-popup-card {
          left: 8px; right: 8px; top: auto; bottom: 8px;
          width: auto; max-height: 78vh; border-radius: var(--imp-radius-xl);
        }
        .mp-info-popover {
          left: 12px; right: 12px; top: auto; bottom: 16px;
          width: auto;
        }
      }
      @media (prefers-reduced-motion: reduce) {
        .mp-info-popover, .mp-item-row, .mp-info-btn, .row-model-sel { transition: none; animation: none; }
      }
    `;
    document.head.appendChild(css);
  }

  interface NormalizedChoice {
    slug: string;
    displayName: string;
    provider: string;
    surface: string;
    bucketKey: string;
    bucketDisplayName: string;
    noLimit: boolean;
    quotaPct: number | null;
    status: string;
    available: boolean;
    isBest: boolean;
    aliases: string[];
    costSummary: string;
    quotaFormula: string;
    costWeights: Record<string, number> | string | null;
    maxTokens: number | null;
    maxOutputTokens: number | null;
    capacity: number | null;
    capacityUnit: string;
    window: string;
    resetInMs: number | null;
    burnPctPerHr: number | null;
    sharingScope: string;
    lastError: string;
    searchText: string;
  }

  interface PickerState {
    open: boolean;
    mode: 'row' | 'bulk';
    title: string;
    agentId: string;
    current: string;
    query: string;
    filterKey: string;
    anchor: HTMLElement | null;
    onSelect: ((slug: string) => void | Promise<void>) | null;
    infoSlug: string;
    infoPinned: boolean;
    infoAnchor: HTMLElement | null;
    infoTimer: number | null;
    infoOpenTimer: number | null;
  }

  const state: PickerState = {
    open: false,
    mode: 'row',
    title: '',
    agentId: '',
    current: '',
    query: '',
    filterKey: 'all',
    anchor: null,
    onSelect: null,
    infoSlug: '',
    infoPinned: false,
    infoAnchor: null,
    infoTimer: null,
    infoOpenTimer: null,
  };

  let backdropEl: ImpPopupElement | null = null;
  let popoverEl: HTMLElement | null = null;
  let infoEl: HTMLElement | null = null;
  let keyDismissBound = false;

  interface CachedRowEntry {
    sig: string;
    wrap: HTMLElement;
    row: HTMLElement;
    topEl: HTMLElement | null;
    firstTagEl: HTMLElement | null;
    currentPill: HTMLElement;
    infoBtn: HTMLButtonElement;
  }
  const rowCache = new Map<string, CachedRowEntry>();
  let shellRefs: {
    contentHost: HTMLElement;
    titleTextEl: HTMLElement;
    subtitleEl: HTMLElement;
    subtitleCodeEl: HTMLElement;
    searchInEl: HTMLInputElement;
    chipsHostEl: HTMLElement;
    listEl: HTMLElement;
    facetsSig: string;
    listSig: string;
    lastChoicesRef: NormalizedChoice[] | null;
    lastCurrent: string;
  } | null = null;

  function humanizeCostLabel(raw: string): string {
    const clean = String(raw || '').trim();
    if (!clean) return '';
    if (clean.toUpperCase() === 'NO_LIMIT') return 'Unmetered';
    return clean;
  }

  function humanizeBucketSlug(raw: string): string {
    const clean = String(raw || '').trim();
    if (!clean) return '';
    const colonIdx = clean.indexOf(':');
    const prefix = colonIdx > 0 ? clean.slice(0, colonIdx) : '';
    const rest = colonIdx > 0 ? clean.slice(colonIdx + 1) : clean;
    if (!rest.includes('_')) return clean;
    const words = rest
      .split('_')
      .filter(Boolean)
      .filter((w, i, arr) => !(prefix && i === arr.length - 1 && w.toLowerCase() === prefix.toLowerCase()))
      .map((w) => (/^\d+$/.test(w) ? w : w.charAt(0).toUpperCase() + w.slice(1)));
    const label = words.join(' ');
    return prefix ? `${label} (${prefix})` : label;
  }

  function ensureHosts(): { bd: ImpPopupElement; pop: HTMLElement; info: HTMLElement } {
    if (!backdropEl || !backdropEl.isConnected) {
      backdropEl = createPopup({
        id: 'modelPickerBackdrop',
        className: 'mp-backdrop',
        cardId: 'modelPickerPopover',
        cardClassName: 'mp-popover',
        hideHeader: true,
        ariaLabel: 'Select model',
        open: false,
        onBeforeEsc: () => {
          if (state.infoPinned && state.infoSlug) {
            closeInfo();
            return true;
          }
          return false;
        },
        onClose: () => close(),
      });
      backdropEl.addEventListener('pointerdown', (e: PointerEvent) => {
        const target = e.target as Node | null;
        if (!target) return;
        const inPop = Boolean(popoverEl && popoverEl.contains(target));
        const inInfo = Boolean(infoEl && infoEl.contains(target));
        if (!inPop && !inInfo) triggerFeedbackFromBackdropEvent(e);
      });
      backdropEl.addEventListener('mousedown', (e: MouseEvent) => {
        const target = e.target as Node | null;
        if (!target) return;
        const inPop = Boolean(popoverEl && popoverEl.contains(target));
        const inInfo = Boolean(infoEl && infoEl.contains(target));
        if (!inPop && !inInfo) triggerFeedbackFromBackdropEvent(e);
      });
      backdropEl.addEventListener('click', (e: MouseEvent) => {
        const target = e.target as Node | null;
        if (!target) return;
        const inPop = Boolean(popoverEl && popoverEl.contains(target));
        const inInfo = Boolean(infoEl && infoEl.contains(target));
        if (!inPop && !inInfo) {
          if (triggerFeedbackFromBackdropEvent(e)) return;
          close();
        }
      });
      document.body.appendChild(backdropEl);
      backdropEl.dataset.motionPreset = 'pop';
      popoverEl = backdropEl.cardEl || backdropEl.bodyEl;
    }
    if (!popoverEl || !popoverEl.isConnected) {
      popoverEl = backdropEl.cardEl || backdropEl;
    }
    if (!infoEl || !infoEl.isConnected) {
      infoEl = I().el('div', {
        class: 'mp-info-popover',
        id: 'modelInfoPopover',
        role: 'dialog',
        'aria-label': 'Model quota and routing details',
      });
      infoEl.addEventListener('mouseenter', () => {
        if (state.infoTimer !== null) {
          window.clearTimeout(state.infoTimer);
          state.infoTimer = null;
        }
      });
      infoEl.addEventListener('mouseleave', () => scheduleCloseInfo());
      backdropEl.appendChild(infoEl);
    } else if (infoEl.parentElement !== backdropEl) {
      backdropEl.appendChild(infoEl);
    }
    if (!keyDismissBound) {
      keyDismissBound = true;
      window.addEventListener(
        'keydown',
        (e: KeyboardEvent) => {
          if (
            e.key !== 'Escape' ||
            !state.open ||
            isFeedbackOverlayActive()
          ) {
            return;
          }
          const topPopup = getTopOpenPopup();
          if (topPopup && topPopup !== backdropEl) {
            return;
          }
          e.preventDefault();
          e.stopPropagation();
          if (state.infoPinned && state.infoSlug) {
            closeInfo();
          } else {
            close();
          }
        },
        true,
      );
    }
    return { bd: backdropEl, pop: popoverEl, info: infoEl };
  }



  let cachedChoicesMeta: {
    modelsRef: unknown;
    modelsLen: number;
    bucketsRef: unknown;
    bucketsLen: number;
    switchRef: unknown;
    switchLen: number;
    defaultModel: unknown;
    now: number;
    choices: NormalizedChoice[];
    byKey: Map<string, NormalizedChoice>;
  } | null = null;

  function buildChoicesWithIndex(st: StoreState): {
    choices: NormalizedChoice[];
    byKey: Map<string, NormalizedChoice>;
  } {
    const rawModels = Array.isArray(st.models) ? st.models : [];
    const buckets = Array.isArray(st.quota_buckets) ? st.quota_buckets : [];
    const switchPlan = Array.isArray(st.switch_plan) ? st.switch_plan : [];
    const now = Number(st.server_now_ms || Date.now());

    if (
      cachedChoicesMeta &&
      cachedChoicesMeta.modelsRef === rawModels &&
      cachedChoicesMeta.modelsLen === rawModels.length &&
      cachedChoicesMeta.bucketsRef === buckets &&
      cachedChoicesMeta.bucketsLen === buckets.length &&
      cachedChoicesMeta.switchRef === switchPlan &&
      cachedChoicesMeta.switchLen === switchPlan.length &&
      cachedChoicesMeta.defaultModel === st.default_model &&
      Math.abs(now - cachedChoicesMeta.now) < 2000
    ) {
      return cachedChoicesMeta;
    }

    const bucketMap = new Map<string, QuotaBucketSummary>();
    for (const b of buckets) {
      if (b.bucket_key) bucketMap.set(b.bucket_key, b);
      if (b.bucket_id && !bucketMap.has(b.bucket_id)) bucketMap.set(b.bucket_id, b);
    }

    const recommendedSet = new Set<string>();
    for (const rec of switchPlan) {
      if (rec.recommended_model) recommendedSet.add(rec.recommended_model);
    }

    const choices: NormalizedChoice[] = [];
    const seen = new Set<string>();

    const pushModel = (m: ModelCatalogItem | string): void => {
      if (typeof m === 'string') {
        const slug = m.trim();
        if (!slug || seen.has(slug)) return;
        seen.add(slug);
        choices.push({
          slug,
          displayName: slug,
          provider: 'configured',
          surface: '',
          bucketKey: '',
          bucketDisplayName: '',
          noLimit: false,
          quotaPct: null,
          status: 'live',
          available: true,
          isBest: recommendedSet.has(slug),
          aliases: [],
          costSummary: '',
          quotaFormula: '',
          costWeights: null,
          maxTokens: null,
          maxOutputTokens: null,
          capacity: null,
          capacityUnit: '',
          window: '',
          resetInMs: null,
          burnPctPerHr: null,
          sharingScope: '',
          lastError: '',
          searchText: slug.toLowerCase(),
        });
        return;
      }

      const slug = String(m.slug || m.id || m.name || '').trim();
      if (!slug || seen.has(slug)) return;
      seen.add(slug);

      const meta = (m.meta && typeof m.meta === 'object' ? m.meta : {}) as Record<string, unknown>;
      const bucketKey = String(m.bucket_key || meta.bucket_key || m.bucket_id || '').trim();
      const bucket = bucketKey ? bucketMap.get(bucketKey) : undefined;
      const noLimit = Boolean(
        m.no_limit || bucket?.no_limit || String(m.metering || '').toUpperCase() === 'NO_LIMIT',
      );
      const rawPct = bucket?.remaining_pct ?? m.quota_pct ?? null;
      const quotaPct = noLimit
        ? 100
        : rawPct !== null && Number.isFinite(Number(rawPct))
          ? Math.round(Number(rawPct) * 10) / 10
          : null;
      const cooldown = m.cooldown_until ? Number(m.cooldown_until) : 0;
      const inCooldown = cooldown > now;
      const status = String(m.status || (m.available === false ? 'error' : 'live'));
      const lowStatus = status.toLowerCase();
      const available =
        m.available !== false &&
        !inCooldown &&
        ![
          'dead',
          'error',
          '429_exhausted',
          'exhausted',
          'unavailable',
          'no_access',
          'non_agent',
          'excluded',
          'deprecated',
          'unsupported',
        ].includes(lowStatus);

      const aliasesRaw = Array.isArray(m.aliases)
        ? m.aliases
        : Array.isArray(meta.aliases)
          ? (meta.aliases as unknown[])
          : [];
      const aliases = aliasesRaw.map((x) => String(x)).filter(Boolean);

      const explicitBest = Boolean(m.is_best_choice || meta.is_best_choice || recommendedSet.has(slug));
      const weightsRaw = (m.cost_weights ?? meta.cost_weights ?? null) as
        | Record<string, number>
        | string
        | null;

      const displayName = String(m.display_name || slug);
      const provider = String(m.provider || m.backend || bucket?.provider || 'configured');
      const surface = String(m.surface || bucket?.surface || '');
      const bucketDisplayName = String(m.bucket_display_name || bucket?.display_name || '');
      const costSummary = String(m.cost_summary || m.cost_shorthand || meta.cost_summary || meta.cost_shorthand || '');
      const quotaFormula = String(m.quota_formula || meta.quota_formula || '');
      const resolvedStatus =
        inCooldown &&
        !['dead', 'error', 'non_agent', 'excluded', 'deprecated', 'unsupported'].includes(lowStatus)
          ? '429_exhausted'
          : status;

      choices.push({
        slug,
        displayName,
        provider,
        surface,
        bucketKey,
        bucketDisplayName,
        noLimit,
        quotaPct,
        status: resolvedStatus,
        available,
        isBest: explicitBest,
        aliases,
        costSummary,
        quotaFormula,
        costWeights: weightsRaw,
        maxTokens: m.max_tokens != null ? Number(m.max_tokens) : null,
        maxOutputTokens: m.max_output_tokens != null ? Number(m.max_output_tokens) : null,
        capacity: bucket?.capacity ?? (m.capacity != null ? Number(m.capacity) : null),
        capacityUnit: String(bucket?.capacity_unit || m.capacity_unit || ''),
        window: String(bucket?.window || m.window || ''),
        resetInMs: bucket?.reset_in_ms != null ? Number(bucket.reset_in_ms) : null,
        burnPctPerHr: bucket?.burn_pct_per_hr != null ? Number(bucket.burn_pct_per_hr) : null,
        sharingScope: String(m.sharing_scope || bucket?.sharing_scope || ''),
        lastError: String(m.last_error || ''),
        searchText: [
          slug,
          displayName,
          provider,
          surface,
          bucketKey,
          bucketDisplayName,
          aliases.join(' '),
          costSummary,
          quotaFormula,
          resolvedStatus,
        ]
          .join(' ')
          .toLowerCase(),
      });
    };

    for (const m of rawModels) pushModel(m);
    if (st.default_model) pushModel(st.default_model);

    // If catalog has no explicit best flags, promote top healthy high-headroom models as Best.
    if (choices.length > 0 && !choices.some((c) => c.isBest)) {
      const healthy = choices
        .filter((c) => c.available && (c.noLimit || (c.quotaPct !== null && c.quotaPct >= 50)))
        .sort((a, b) => {
          const scoreA = a.noLimit ? 101 : (a.quotaPct ?? -1);
          const scoreB = b.noLimit ? 101 : (b.quotaPct ?? -1);
          if (scoreB !== scoreA) return scoreB - scoreA;
          return a.slug.localeCompare(b.slug);
        });
      for (const top of healthy.slice(0, 2)) top.isBest = true;
    }

    const byKey = new Map<string, NormalizedChoice>();
    for (const c of choices) {
      if (!byKey.has(c.slug)) byKey.set(c.slug, c);
      for (const a of c.aliases) {
        if (a && !byKey.has(a)) byKey.set(a, c);
      }
    }
    cachedChoicesMeta = {
      modelsRef: rawModels,
      modelsLen: rawModels.length,
      bucketsRef: buckets,
      bucketsLen: buckets.length,
      switchRef: switchPlan,
      switchLen: switchPlan.length,
      defaultModel: st.default_model,
      now,
      choices,
      byKey,
    };
    return cachedChoicesMeta;
  }

  function buildChoices(st: StoreState): NormalizedChoice[] {
    return buildChoicesWithIndex(st).choices;
  }

  function headroomClass(c: { noLimit: boolean; quotaPct: number | null; available: boolean }): string {
    if (!c.available) return 'bad';
    if (c.noLimit) return 'nolimit';
    if (c.quotaPct === null) return '';
    if (c.quotaPct <= 10) return 'bad';
    if (c.quotaPct <= 35) return 'warn';
    return 'ok';
  }

  function headroomLabel(c: { noLimit: boolean; quotaPct: number | null }): string {
    if (c.noLimit) return 'Unmetered';
    if (c.quotaPct !== null) return fmtPct(c.quotaPct, 1);
    return '—';
  }

  function positionPopover(pop: HTMLElement, anchor: HTMLElement | null): void {
    if (window.innerWidth <= 640) {
      pop.style.left = '';
      pop.style.top = '';
      setPopoverOrigin(pop, null);
      return;
    }
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const popW = Math.min(600, vw - 16);
    if (!anchor || !anchor.isConnected) {
      pop.style.left = `${Math.max(8, Math.round((vw - popW) / 2))}px`;
      pop.style.top = `${Math.max(12, Math.round(vh * 0.12))}px`;
      setPopoverOrigin(pop, null);
      return;
    }
    const r = anchor.getBoundingClientRect();
    let left = Math.round(r.left);
    if (left + popW > vw - 8) left = Math.max(8, vw - popW - 8);
    if (left < 8) left = 8;
    const estH = Math.min(520, Math.round(vh * 0.74));
    let top = Math.round(r.bottom + 6);
    if (top + estH > vh - 8 && r.top > estH + 16) {
      top = Math.max(8, Math.round(r.top - estH - 6));
    } else if (top + 240 > vh) {
      top = Math.max(8, vh - estH - 8);
    }
    pop.style.left = `${left}px`;
    pop.style.top = `${top}px`;
    setPopoverOrigin(pop, anchor);
  }

  function cancelOpenInfo(): void {
    if (state.infoOpenTimer !== null) {
      window.clearTimeout(state.infoOpenTimer);
      state.infoOpenTimer = null;
    }
  }

  function closeInfo(): void {
    cancelOpenInfo();
    if (state.infoTimer !== null) {
      window.clearTimeout(state.infoTimer);
      state.infoTimer = null;
    }
    state.infoSlug = '';
    state.infoPinned = false;
    state.infoAnchor = null;
    if (infoEl) {
      infoEl.classList.remove('is-open');
      infoEl.innerHTML = '';
    }
    syncInfoBtnExpanded();
  }

  function scheduleOpenInfo(slug: string, anchor: HTMLElement): void {
    if (state.infoTimer !== null) {
      window.clearTimeout(state.infoTimer);
      state.infoTimer = null;
    }
    cancelOpenInfo();
    if (state.infoPinned && state.infoSlug && state.infoSlug !== slug) return;
    state.infoOpenTimer = window.setTimeout(() => {
      state.infoOpenTimer = null;
      if (!state.open) return;
      const liveAnchor = anchor.isConnected
        ? anchor
        : popoverEl?.querySelector<HTMLElement>(`.mp-info-btn[data-mp-info-slug="${CSS.escape(slug)}"]`) ?? null;
      if (!liveAnchor || !liveAnchor.isConnected) return;
      if (state.infoPinned && state.infoSlug && state.infoSlug !== slug) return;
      showInfo(slug, liveAnchor, false);
    }, 140);
  }

  function scheduleCloseInfo(): void {
    cancelOpenInfo();
    if (
      state.infoPinned ||
      isFeedbackOverlayActive() ||
      isFeedbackInteractionTarget(document.activeElement)
    ) {
      return;
    }
    if (state.infoTimer !== null) window.clearTimeout(state.infoTimer);
    state.infoTimer = window.setTimeout(() => {
      if (
        !state.infoPinned &&
        !isFeedbackOverlayActive() &&
        !isFeedbackInteractionTarget(document.activeElement)
      ) {
        closeInfo();
      }
    }, 150);
  }

  function syncInfoBtnExpanded(): void {
    if (!popoverEl) return;
    const btns = popoverEl.querySelectorAll<HTMLButtonElement>('.mp-info-btn');
    for (const b of btns) {
      b.setAttribute('aria-expanded', b.dataset.mpInfoSlug === state.infoSlug ? 'true' : 'false');
    }
  }

  function formatCostWeights(w: Record<string, number> | string | null): string {
    if (!w) return '';
    if (typeof w === 'string') return w;
    return Object.entries(w)
      .map(([k, v]) => `${k}: ${v}`)
      .join(' · ');
  }

  function showInfo(slug: string, anchor: HTMLElement | null, pin: boolean): void {
    cancelOpenInfo();
    if (state.infoTimer !== null) {
      window.clearTimeout(state.infoTimer);
      state.infoTimer = null;
    }
    const { info } = ensureHosts();
    const choices = buildChoices(I().state());
    const c = choices.find((x) => x.slug === slug);
    if (!c) return;

    state.infoSlug = slug;
    state.infoPinned = pin || state.infoPinned;
    state.infoAnchor = anchor;
    info.innerHTML = '';

    const head = I().el('div', { class: 'mp-ip-head' }, I().el('span', {}, c.slug));
    const closeBtn = I().el(
      'button',
      { type: 'button', class: 'mp-ip-close', 'aria-label': 'Close model info' },
      '×',
    );
    closeBtn.onclick = (e: MouseEvent) => {
      e.stopPropagation();
      closeInfo();
    };
    head.appendChild(closeBtn);
    info.appendChild(head);

    const addRow = (lbl: string, val: string, title?: string): void => {
      if (!val) return;
      info.appendChild(
        I().el(
          'div',
          { class: 'mp-ic-row' },
          I().el('span', { class: 'mp-ic-lbl' }, lbl),
          I().el('span', { class: 'mp-ic-val', ...(title ? { title } : {}) }, val),
        ),
      );
    };

    const hLbl = headroomLabel(c);
    const costLbl = humanizeCostLabel(c.costSummary);
    const weightText = formatCostWeights(c.costWeights) || (costLbl && costLbl !== hLbl ? costLbl : '') || c.quotaFormula;
    const bucketText = c.bucketDisplayName || humanizeBucketSlug(c.bucketKey);

    addRow('Backend', [c.provider, c.surface].filter(Boolean).join(' · ') || 'configured');
    addRow('Status', `${c.status}${c.available ? ' (healthy)' : ' (degraded)'}`);
    const bucketParts = [
      bucketText,
      c.capacity !== null ? `${fmtCompact(c.capacity)} ${c.capacityUnit || 'units'}` : '',
      c.window ? `/ ${c.window}` : '',
      c.sharingScope ? `(${c.sharingScope})` : '',
    ].filter(Boolean);
    addRow('Bucket', bucketParts.join(' '), c.bucketKey || undefined);
    const headroomParts = [
      hLbl,
      c.burnPctPerHr !== null ? `burn ${c.burnPctPerHr.toFixed(1)}%/hr` : '',
      c.resetInMs !== null && c.resetInMs > 0 ? `resets in ${fmtDurationMs(c.resetInMs)}` : '',
    ].filter(Boolean);
    addRow('Remaining', headroomParts.join(' · '));
    const limitParts = [
      c.maxTokens !== null ? `ctx ${fmtCompact(c.maxTokens)}` : '',
      c.maxOutputTokens !== null ? `out ${fmtCompact(c.maxOutputTokens)}` : '',
    ].filter(Boolean);
    addRow('Limits', limitParts.join(' · '));
    addRow('Aliases', c.aliases.join(', '));
    addRow('Cost', weightText);
    if (c.lastError) addRow('Last error', c.lastError);

    info.classList.add('is-open');
    if (window.innerWidth > 640 && anchor && anchor.isConnected) {
      const r = anchor.getBoundingClientRect();
      const iw = Math.min(420, window.innerWidth - 24);
      let left = Math.round(r.right + 8);
      if (left + iw > window.innerWidth - 8) left = Math.max(8, Math.round(r.left - iw - 8));
      let top = Math.round(r.top - 10);
      const ih = info.offsetHeight || 180;
      if (top + ih > window.innerHeight - 8) top = Math.max(8, window.innerHeight - ih - 8);
      if (top < 8) top = 8;
      info.style.left = `${left}px`;
      info.style.top = `${top}px`;
      setPopoverOrigin(info, anchor);
    } else {
      info.style.left = '';
      info.style.top = '';
      setPopoverOrigin(info, null);
    }
    syncInfoBtnExpanded();
  }

  function renderChoiceRow(c: NormalizedChoice): HTMLElement {
    const isCur = c.slug === state.current;
    const cleanSurface = String(c.surface || '')
      .trim()
      .replace(/\s*[,/|]+\s*/g, '+')
      .replace(/\s+/g, '+');
    const provLabel = [c.provider, cleanSurface].filter(Boolean).join(' · ');
    const hCls = headroomClass(c);
    const hLbl = headroomLabel(c);
    const subParts = [
      c.displayName !== c.slug ? c.displayName : '',
      c.bucketKey ? `bucket: ${c.bucketKey}` : '',
      c.aliases.length ? `aliases: ${c.aliases.slice(0, 3).join(', ')}` : '',
      c.costSummary || c.quotaFormula || formatCostWeights(c.costWeights),
    ].filter(Boolean);
    const subText = subParts.join(' · ') || c.status;
    const sig = `${c.isBest ? 1 : 0}|${c.available ? 1 : 0}|${c.status}|${provLabel}|${hCls}|${hLbl}|${subText}`;

    const cached = rowCache.get(c.slug);
    if (cached && cached.sig === sig) {
      cached.row.classList.toggle('is-selected', isCur);
      if (cached.topEl && cached.firstTagEl) {
        const hasPill = cached.currentPill.parentNode === cached.topEl;
        if (isCur && !hasPill) {
          cached.topEl.insertBefore(cached.currentPill, cached.firstTagEl);
        } else if (!isCur && hasPill) {
          cached.currentPill.remove();
        }
      }
      const exp = state.infoSlug === c.slug ? 'true' : 'false';
      if (cached.infoBtn.getAttribute('aria-expanded') !== exp) {
        cached.infoBtn.setAttribute('aria-expanded', exp);
      }
      return cached.wrap;
    }

    const wrap = I().el('div', { class: 'mp-item-wrap' });
    const currentPill = I().el('span', { class: 'mp-pill ok' }, 'CURRENT');
    const tags: HTMLElement[] = [];
    if (isCur) tags.push(currentPill);
    if (c.isBest) tags.push(I().el('span', { class: 'mp-pill best' }, '★ Best'));
    if (!c.available) {
      const stLbl = c.status.toUpperCase().includes('429') ? '429' : c.status.toUpperCase();
      tags.push(I().el('span', { class: 'mp-pill bad' }, stLbl));
    }
    if (provLabel) tags.push(I().el('span', { class: 'mp-pill' }, provLabel));
    const headroomPill = I().el('span', { class: `mp-pill${hCls ? ` ${hCls}` : ''}` }, hLbl);
    tags.push(headroomPill);
    const firstTagEl = tags[isCur ? 1 : 0] || headroomPill;

    const infoBtn = I().el(
      'button',
      {
        type: 'button',
        class: 'mp-info-btn',
        'data-mp-info-slug': c.slug,
        'aria-label': `Details for ${c.slug}`,
        'aria-expanded': state.infoSlug === c.slug ? 'true' : 'false',
      },
      'ⓘ',
    );

    const row = createItemRow({
      title: c.slug,
      monoTitle: true,
      subtitle: subText,
      tags,
      trailing: infoBtn,
      onClick: async () => {
        const fn = state.onSelect;
        close();
        if (fn) await fn(c.slug);
      },
    });
    row.classList.add('mp-item-row');
    if (isCur) row.classList.add('is-selected');
    const itemBtn = row.querySelector<HTMLButtonElement>('.imp-row-trigger');
    if (itemBtn) {
      itemBtn.classList.add('mp-item');
      itemBtn.dataset.mpSlug = c.slug;
    }
    const topEl = row.querySelector<HTMLElement>('.imp-row-top');

    wrap.appendChild(row);
    rowCache.set(c.slug, {
      sig,
      wrap,
      row,
      topEl,
      firstTagEl,
      currentPill,
      infoBtn,
    });
    return wrap;
  }

  function updateRowSelectedState(slug: string, selected: boolean): void {
    const cached = rowCache.get(slug);
    if (!cached) return;
    cached.row.classList.toggle('is-selected', selected);
    if (cached.topEl && cached.firstTagEl) {
      const hasPill = cached.currentPill.parentNode === cached.topEl;
      if (selected && !hasPill) {
        cached.topEl.insertBefore(cached.currentPill, cached.firstTagEl);
      } else if (!selected && hasPill) {
        cached.currentPill.remove();
      }
    }
    const exp = state.infoSlug === slug ? 'true' : 'false';
    if (cached.infoBtn.getAttribute('aria-expanded') !== exp) {
      cached.infoBtn.setAttribute('aria-expanded', exp);
    }
  }

  function renderList(precomputedChoices?: NormalizedChoice[]): void {
    const listEl = shellRefs?.listEl || popoverEl?.querySelector<HTMLElement>('#modelPickerList');
    if (!listEl) return;
    const prevScroll = listEl.scrollTop;
    const choices = precomputedChoices || buildChoices(I().state());
    const q = state.query.trim().toLowerCase();
    const fk = state.filterKey.toLowerCase();
    const listSig = `${q}|${fk}`;

    if (
      shellRefs &&
      shellRefs.listEl === listEl &&
      shellRefs.lastChoicesRef === choices &&
      shellRefs.listSig === listSig &&
      listEl.childElementCount > 0
    ) {
      if (shellRefs.lastCurrent !== state.current) {
        if (shellRefs.lastCurrent) updateRowSelectedState(shellRefs.lastCurrent, false);
        if (state.current) updateRowSelectedState(state.current, true);
        shellRefs.lastCurrent = state.current;
      }
      return;
    }

    const filtered = choices.filter((c) => {
      if (fk !== 'all') {
        const matchesFilter =
          c.provider.toLowerCase() === fk || c.surface.toLowerCase() === fk;
        if (!matchesFilter) return false;
      }
      if (!q) return true;
      return c.searchText.includes(q);
    });

    const sortByHeadroom = (a: NormalizedChoice, b: NormalizedChoice): number => {
      const sa = a.noLimit ? 101 : (a.quotaPct ?? -1);
      const sb = b.noLimit ? 101 : (b.quotaPct ?? -1);
      if (sb !== sa) return sb - sa;
      return a.slug.localeCompare(b.slug);
    };

    const groups: Array<{ label: string; items: NormalizedChoice[] }> = [
      {
        label: '★ Best Choices',
        items: filtered.filter((c) => c.available && c.isBest).sort(sortByHeadroom),
      },
      {
        label: 'Available Models (by Headroom)',
        items: filtered.filter((c) => c.available && !c.isBest).sort(sortByHeadroom),
      },
      {
        label: 'Degraded / Cooldown / Unavailable',
        items: filtered.filter((c) => !c.available).sort((a, b) => a.slug.localeCompare(b.slug)),
      },
    ];

    const frag = document.createDocumentFragment();
    let renderedCount = 0;

    for (const g of groups) {
      if (!g.items.length) continue;
      renderedCount += g.items.length;
      frag.appendChild(I().el('div', { class: 'mp-group' }, `${g.label} (${g.items.length})`));
      for (const c of g.items) {
        frag.appendChild(renderChoiceRow(c));
      }
    }

    if (renderedCount === 0) {
      const wrap = I().el('div', { class: 'mp-item-wrap' });
      wrap.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No models match this filter',
          message: 'Clear search or switch provider filter chips to view all models.',
          actionLabel: 'Reset Filter',
          onAction: () => {
            state.query = '';
            state.filterKey = 'all';
            if (shellRefs) shellRefs.searchInEl.value = '';
            if (shellRefs) renderChips(shellRefs.chipsHostEl);
            renderList();
          },
        }),
      );
      frag.appendChild(wrap);
    }
    listEl.replaceChildren(frag);
    listEl.scrollTop = prevScroll;
    if (shellRefs && shellRefs.listEl === listEl) {
      shellRefs.lastChoicesRef = choices;
      shellRefs.listSig = listSig;
      shellRefs.lastCurrent = state.current;
    }
  }

  function renderChips(chipsHost: HTMLElement, precomputedChoices?: NormalizedChoice[]): void {
    const choices = precomputedChoices || buildChoices(I().state());
    const facets: Array<{ key: string; label: string }> = [{ key: 'all', label: 'All' }];
    const seenKeys = new Set<string>(['all']);
    for (const c of choices) {
      for (const val of [c.provider, c.surface]) {
        const trimmed = val.trim();
        const k = trimmed.toLowerCase();
        if (!trimmed || seenKeys.has(k)) continue;
        seenKeys.add(k);
        facets.push({ key: k, label: trimmed });
      }
    }
    if (!seenKeys.has(state.filterKey.toLowerCase())) state.filterKey = 'all';

    const topFacets = facets.slice(0, 12);
    const nextSig = topFacets.map((f) => `${f.key}:${f.label}`).join('|');
    if (shellRefs && shellRefs.chipsHostEl === chipsHost && shellRefs.facetsSig === nextSig && chipsHost.childElementCount > 0) {
      for (const ch of Array.from(chipsHost.querySelectorAll<HTMLElement>('.mp-chip'))) {
        const isAct = ch.dataset.mpChip === state.filterKey.toLowerCase();
        ch.classList.toggle('active', isAct);
        ch.setAttribute('aria-pressed', isAct ? 'true' : 'false');
      }
      return;
    }
    if (shellRefs && shellRefs.chipsHostEl === chipsHost) {
      shellRefs.facetsSig = nextSig;
    }

    const frag = document.createDocumentFragment();
    for (const f of topFacets) {
      const active = state.filterKey.toLowerCase() === f.key;
      const btn = createChip({
        label: f.label,
        pressed: active,
        onClick: () => {
          state.filterKey = f.key;
          for (const ch of Array.from(chipsHost.querySelectorAll<HTMLElement>('.mp-chip'))) {
            const isAct = ch.dataset.mpChip === f.key;
            ch.classList.toggle('active', isAct);
            ch.setAttribute('aria-pressed', isAct ? 'true' : 'false');
          }
          renderList();
        },
      });
      btn.classList.add('mp-chip');
      if (active) btn.classList.add('active');
      btn.dataset.mpChip = f.key;
      frag.appendChild(btn);
    }
    chipsHost.replaceChildren(frag);
  }

  function ensureShell(contentHost: HTMLElement): NonNullable<typeof shellRefs> {
    if (shellRefs && shellRefs.contentHost === contentHost && shellRefs.listEl.isConnected) {
      return shellRefs;
    }
    contentHost.innerHTML = '';

    const head = I().el('div', { class: 'mp-head' });
    const titleTextEl = I().el('span', {}, '');
    const subtitleCodeEl = I().el('code', {}, '');
    const subtitleEl = I().el('div', { class: 'mp-subtitle' }, 'Current: ');
    subtitleEl.hidden = true;
    subtitleEl.appendChild(subtitleCodeEl);
    const titleStack = I().el('div', { class: 'mp-title-stack' }, titleTextEl, subtitleEl);
    const titleRow = I().el('div', { class: 'mp-title-row' }, titleStack);
    const closeBtn = I().el(
      'button',
      { type: 'button', class: 'imp-btn mp-head-close', 'aria-label': 'Close model picker' },
      '✕',
    );
    closeBtn.onclick = () => close();
    titleRow.appendChild(closeBtn);

    const searchInEl = I().el('input', {
      id: 'modelPickerSearch',
      class: 'mp-search',
      type: 'search',
      value: state.query,
      placeholder: 'Search model, alias, bucket, provider, or surface...',
      'aria-label': 'Search models',
    }) as HTMLInputElement;
    searchInEl.oninput = () => {
      state.query = searchInEl.value;
      renderList();
    };

    const chipsHostEl = I().el('div', { class: 'mp-chips', id: 'modelPickerChips' });
    head.append(titleRow, searchInEl, chipsHostEl);

    const listEl = I().el('div', { class: 'mp-list', id: 'modelPickerList' });
    listEl.addEventListener('scroll', () => {
      if (!state.infoPinned) closeInfo();
    });
    listEl.addEventListener(
      'mouseenter',
      (e: MouseEvent) => {
        const target = e.target as Element | null;
        const btn = target?.classList?.contains('mp-info-btn') ? (target as HTMLButtonElement) : null;
        if (!btn) return;
        const slug = btn.dataset.mpInfoSlug;
        if (slug) scheduleOpenInfo(slug, btn);
      },
      { capture: true },
    );
    listEl.addEventListener(
      'mouseleave',
      (e: MouseEvent) => {
        const target = e.target as Element | null;
        const btn = target?.classList?.contains('mp-info-btn') ? (target as HTMLButtonElement) : null;
        if (!btn) return;
        scheduleCloseInfo();
      },
      { capture: true },
    );
    listEl.addEventListener('focusin', (e: FocusEvent) => {
      const btn = (e.target as Element | null)?.closest<HTMLButtonElement>('.mp-info-btn');
      if (!btn) return;
      const slug = btn.dataset.mpInfoSlug;
      if (!slug) return;
      cancelOpenInfo();
      if (state.infoPinned && state.infoSlug && state.infoSlug !== slug) return;
      showInfo(slug, btn, false);
    });
    listEl.addEventListener('focusout', (e: FocusEvent) => {
      const btn = (e.target as Element | null)?.closest<HTMLButtonElement>('.mp-info-btn');
      if (!btn) return;
      scheduleCloseInfo();
    });
    listEl.addEventListener('click', (e: MouseEvent) => {
      const btn = (e.target as Element | null)?.closest<HTMLButtonElement>('.mp-info-btn');
      if (!btn) return;
      const slug = btn.dataset.mpInfoSlug;
      if (!slug) return;
      e.preventDefault();
      e.stopPropagation();
      cancelOpenInfo();
      if (state.infoSlug === slug && state.infoPinned) closeInfo();
      else showInfo(slug, btn, true);
    });

    contentHost.append(head, listEl);
    shellRefs = {
      contentHost,
      titleTextEl,
      subtitleEl,
      subtitleCodeEl,
      searchInEl,
      chipsHostEl,
      listEl,
      facetsSig: '',
      listSig: '',
      lastChoicesRef: null,
      lastCurrent: '',
    };
    return shellRefs;
  }

  function renderContents(focusSearch: boolean): void {
    const { bd, pop } = ensureHosts();
    const contentHost = bd.bodyEl || pop;
    const shell = ensureShell(contentHost);

    const title =
      state.title ||
      (state.mode === 'row' && state.agentId
        ? `Switch model for @${state.agentId}`
        : 'Select target model (bulk)');
    shell.titleTextEl.textContent = title;
    if (state.current) {
      shell.subtitleEl.hidden = false;
      shell.subtitleCodeEl.textContent = state.current;
    } else {
      shell.subtitleEl.hidden = true;
      shell.subtitleCodeEl.textContent = '';
    }
    shell.searchInEl.value = state.query;
    shell.searchInEl.autofocus = window.innerWidth > 640;

    const choices = buildChoices(I().state());
    renderChips(shell.chipsHostEl, choices);
    renderList(choices);

    if (focusSearch && window.innerWidth > 640) {
      shell.searchInEl.focus();
    }
  }

  function open(opts: ModelPickerOpenOpts): void {
    closeInfo();
    const { bd, pop } = ensureHosts();
    state.open = true;
    state.mode = opts.mode || 'row';
    state.title = opts.title || '';
    state.agentId = opts.agentId || '';
    state.current = opts.current || '';
    state.anchor = opts.anchor || null;
    state.onSelect = opts.onSelect;
    state.query = '';
    state.filterKey = 'all';

    renderContents(false);
    if (shellRefs) shellRefs.listEl.scrollTop = 0;
    bd.open(state.anchor);
    pop.classList.add('is-open');
    positionPopover(pop, state.anchor);
    if (window.innerWidth > 640) {
      shellRefs?.searchInEl.focus();
    }
  }

  function close(): void {
    if (!state.open && !backdropEl?.isOpen()) return;
    state.open = false;
    state.onSelect = null;
    state.anchor = null;
    closeInfo();
    if (popoverEl) popoverEl.classList.remove('is-open');
    if (backdropEl?.isOpen()) backdropEl.close();
  }

  function refresh(): void {
    if (!state.open || !popoverEl) return;
    const choices = buildChoices(I().state());
    const chipsHost = shellRefs?.chipsHostEl || popoverEl.querySelector<HTMLElement>('#modelPickerChips');
    if (chipsHost) renderChips(chipsHost, choices);
    renderList(choices);
    if (state.infoSlug) {
      const freshAnchor = popoverEl.querySelector<HTMLElement>(
        `.mp-info-btn[data-mp-info-slug="${CSS.escape(state.infoSlug)}"]`,
      );
      if (freshAnchor && freshAnchor.isConnected) {
        state.infoAnchor = freshAnchor;
        showInfo(state.infoSlug, freshAnchor, state.infoPinned);
      } else {
        closeInfo();
      }
    }
  }

  function resolveModel(slug: string): ReturnType<ImpModelPickerApi['resolveModel']> {
    const clean = String(slug || '').trim();
    if (!clean) return null;
    const hit = buildChoicesWithIndex(I().state()).byKey.get(clean);
    if (!hit) return null;
    return {
      slug: hit.slug,
      provider: hit.provider,
      surface: hit.surface,
      bucketKey: hit.bucketKey,
      noLimit: hit.noLimit,
      quotaPct: hit.quotaPct,
      status: hit.status,
      available: hit.available,
      isBest: hit.isBest,
    };
  }

  function formatTrigger(
    btn: HTMLButtonElement,
    modelSlug: string,
    opts?: { busy?: boolean; placeholder?: string },
  ): void {
    const busy = Boolean(opts?.busy);
    btn.classList.toggle('btn-busy', busy);
    btn.innerHTML = '';
    if (busy) {
      btn.append(
        I().el('span', { class: 'mp-btn-text w-muted' }, 'Switching...'),
        I().el('span', { class: 'mp-chev', 'aria-hidden': 'true' }),
      );
      return;
    }
    const clean = String(modelSlug || '').trim();
    const resolved = clean ? resolveModel(clean) : null;
    btn.appendChild(
      I().el(
        'span',
        { class: 'mp-btn-text' },
        clean || opts?.placeholder || 'Select model',
      ),
    );
    const meta = I().el('span', { class: 'mp-btn-meta' });
    if (resolved) {
      if (resolved.provider && resolved.provider !== 'configured') {
        meta.appendChild(I().el('span', { class: 'mp-pill' }, resolved.provider));
      }
      if (resolved.noLimit || resolved.quotaPct !== null) {
        const cls = headroomClass(resolved);
        meta.appendChild(
          I().el(
            'span',
            { class: `mp-pill${cls ? ` ${cls}` : ''}`, ...(resolved.noLimit ? { title: 'Unmetered' } : {}) },
            headroomLabel(resolved),
          ),
        );
      }
    }
    meta.appendChild(I().el('span', { class: 'mp-chev', 'aria-hidden': 'true' }));
    btn.appendChild(meta);
  }

  window.addEventListener('resize', () => {
    if (state.open && popoverEl) positionPopover(popoverEl, state.anchor);
  });

  return {
    open,
    close,
    isOpen: () => state.open,
    refresh,
    formatTrigger,
    resolveModel,
  };
}
