import {
  createBadge,
  createBanner,
  createButton,
  createCard,
  createDetailKV,
  createField,
  createIcon,
  createList,
  createStateCard,
  createTabs,
} from '@imp/components';
import type {
  ModelsImpApi,
  ObsEndpointRollup,
  ObsModelsAdvisorApi,
  ObsModelsDataApi,
  ObsModelsUiPrimitives,
  ObsNormalizedSnapshot,
  ObsQuotaBucket,
  ObsQuotaSample,
  ObsStoreState,
  ObsSwitchRec,
  ObsViewKind,
} from './obs_types';

/** Registers the Models & Quota Observatory Switch Advisor and view tabs. */
export function initObsAdvisor(): void {
  const I = (): ModelsImpApi => window.IMP! as ModelsImpApi;
  const D = (): ObsModelsDataApi =>
    (window as unknown as { __IMP_MODELS_DATA: ObsModelsDataApi }).__IMP_MODELS_DATA;
  const U = (): ObsModelsUiPrimitives =>
    (window as unknown as { __IMP_MODELS_UI: ObsModelsUiPrimitives }).__IMP_MODELS_UI;
  const HISTORY_TTL_MS = 15_000;
  const ADVISOR_CSS_ID = 'imp-models-advisor-css';

  function ensureAdvisorStyles(): void {
    if (document.getElementById('imp-models-widget-css') || document.getElementById(ADVISOR_CSS_ID)) return;
    const style = document.createElement('style');
    style.id = ADVISOR_CSS_ID;
    style.textContent = `@layer widgets {
      .mobs-root .mobs-advisor[hidden] {
        display: none;
      }
      .mobs-root .mobs-adv-banner-row {
        display: flex;
        align-items: center;
        flex-wrap: wrap;
        gap: var(--imp-space-2);
        width: 100%;
      }
      .mobs-root .mobs-adv-banner-row imp-banner {
        flex: 1 1 320px;
        min-width: 0;
      }
      .mobs-root .mobs-adv-select-field {
        flex: 0 1 auto;
        min-width: 0;
      }
      .mobs-root .mobs-adv-select-field > .imp-field-label {
        position: absolute;
        width: 1px;
        height: 1px;
        overflow: hidden;
        clip-path: inset(50%);
        white-space: nowrap;
      }
      .mobs-root .mobs-adv-banner-row .imp-field-select {
        width: auto;
        max-width: 240px;
        flex: 0 1 auto;
        min-width: 0;
      }
      .mobs-root .mobs-rollups-tab.active {
        background: var(--imp-accent-container);
        color: var(--imp-on-accent-container);
        border-color: color-mix(in oklab, var(--accent) 45%, transparent);
        font-weight: 600;
      }
      @container mobs (max-width: 520px) {
        .mobs-root {
          gap: var(--imp-space-1);
        }
        .mobs-root .mobs-hdr {
          padding-bottom: 2px;
          gap: 2px 6px;
        }
        .mobs-root .mobs-adv-banner-row {
          gap: var(--imp-space-1);
        }
        .mobs-root .mobs-adv-banner-row imp-banner {
          padding: var(--imp-space-1) var(--imp-space-2);
          gap: var(--imp-space-1) var(--imp-space-2);
          line-height: 1.2;
        }
        .mobs-root .mobs-adv-banner-row .imp-banner-action {
          min-height: 28px;
          padding: 2px var(--imp-space-2);
        }
        .mobs-root .mobs-adv-banner-row .mobs-adv-select-field {
          flex: 1 1 160px;
        }
        .mobs-root .mobs-adv-banner-row .imp-field-select {
          min-height: 28px;
          height: 28px;
          padding: 2px var(--imp-space-6) 2px var(--imp-space-2);
          width: 100%;
          max-width: none;
          min-width: 0;
        }
      }
      @media (pointer: coarse), (max-width: 768px) {
        .mobs-root .mobs-adv-banner-row select,
        .mobs-root .mobs-adv-banner-row button {
          min-height: var(--imp-touch-min);
          box-sizing: border-box;
        }
        .mobs-root .mobs-adv-banner-row select {
          font-size: var(--imp-fs-xs);
        }
      }
    }`;
    document.head.appendChild(style);
  }

  async function fetchQuotaHistory(force = false): Promise<void> {
    const { uiState, asStr, asNum, normalizeSnapshot, rerenderCurrent } = D();
    if (uiState.historyInFlight) return;
    const raw = (uiState.paused && uiState.cachedRaw) || (I().state() as unknown as ObsStoreState);
    const snap = normalizeSnapshot(raw);
    if (!force && uiState.historyStoreKey === snap.storeKey && Date.now() - uiState.historyFetchedAtMs < HISTORY_TTL_MS) {
      return;
    }
    uiState.historyInFlight = true;
    try {
      const q = snap.activeStoreId ? `&store_id=${encodeURIComponent(snap.activeStoreId)}` : '';
      const res = await I().api<{ samples?: Array<Record<string, unknown>> }>(`/api/quota/history?window=24h${q}`);
      if (res.ok && res.data && Array.isArray(res.data.samples)) {
        const grouped = new Map<string, ObsQuotaSample[]>();
        for (const s of res.data.samples) {
          const bkey = asStr(s.bucket_key);
          const tsMs = asNum(s.ts_ms);
          if (!bkey || tsMs == null) continue;
          const remFrac = asNum(s.remaining_fraction);
          const remPct = asNum(s.remaining_pct) ?? (remFrac != null ? Math.round(remFrac * 1000) / 10 : null);
          const arr = grouped.get(bkey) || [];
          arr.push({ bucketKey: bkey, tsMs, remainingPct: remPct });
          grouped.set(bkey, arr);
        }
        const prevHistory = uiState.historyByBucket;
        let historyChanged = grouped.size !== prevHistory.size;
        if (!historyChanged) {
          for (const [bkey, arr] of grouped) {
            const oldArr = prevHistory.get(bkey);
            if (!oldArr || oldArr.length !== arr.length) {
              historyChanged = true;
              break;
            }
            const lastNew = arr[arr.length - 1];
            const lastOld = oldArr[oldArr.length - 1];
            if (lastNew?.tsMs !== lastOld?.tsMs || lastNew?.remainingPct !== lastOld?.remainingPct) {
              historyChanged = true;
              break;
            }
          }
        }
        uiState.historyByBucket = grouped;
        uiState.historyStoreKey = snap.storeKey;
        uiState.historyFetchedAtMs = Date.now();
        const sparklinesVisible =
          uiState.activeView === 'models' &&
          (uiState.groupBy.length !== 1 || uiState.groupBy[0] !== 'flat' || uiState.rowOpen.size > 0);
        if (historyChanged && sparklinesVisible) {
          uiState.historyRev += 1;
          rerenderCurrent();
        }
      }
    } catch {
      // Non-fatal: sparklines fall back cleanly when history endpoint is unavailable.
    } finally {
      uiState.historyInFlight = false;
    }
  }

  async function triggerRefresh(): Promise<void> {
    const { uiState, rerenderCurrent } = D();
    if (uiState.refreshing) return;
    uiState.refreshing = true;
    rerenderCurrent();
    try {
      const res = await I().api<{ ok?: boolean; error?: string }>('/api/models/refresh', {
        body: {},
        timeoutMs: 30_000,
      });
      I().toast(res.ok ? 'Refreshed models' : res.data?.error || 'Refresh failed', res.ok ? 'ok' : 'err');
      if (res.ok) await fetchQuotaHistory(true);
    } finally {
      uiState.refreshing = false;
      rerenderCurrent();
    }
  }

  const plural = (n: number, singular: string, pluralForm = `${singular}s`): string =>
    `${n} ${n === 1 ? singular : pluralForm}`;

  async function applyBulkSwitch(
    actionKey: string,
    model: string,
    targets: Array<{ store_id?: string; agent_id: string }>,
  ): Promise<void> {
    const { uiState, rerenderCurrent } = D();
    if (!model || !targets.length || uiState.switchingKeys.has(actionKey)) return;
    uiState.switchingKeys.add(actionKey);
    rerenderCurrent();
    try {
      const res = await I().api<{ ok?: boolean; succeeded?: number; failed?: number; error?: string }>(
        '/api/agents/bulk',
        { body: { action: 'set_model', model, targets } },
      );
      if (res.ok) {
        const okCnt = res.data?.succeeded ?? targets.length;
        const failCnt = res.data?.failed ?? 0;
        I().toast(
          failCnt === 0 ? `Switched ${plural(okCnt, 'agent')} to ${model}` : `Switched ${okCnt}/${targets.length} agents to ${model} (${failCnt} failed)`,
          failCnt === 0 ? 'ok' : 'warn',
        );
      } else {
        I().toast(res.data?.error || 'Model switch failed', 'err');
      }
    } finally {
      uiState.switchingKeys.delete(actionKey);
      rerenderCurrent();
    }
  }

  interface TargetWindow {
    id: string;
    store_id?: string;
    live: boolean;
  }

  function getActiveSessionWindows(ctx?: TmuxWidgetContext): TmuxWindowRef[] {
    if (ctx?.sess?.windows?.length) return ctx.sess.windows;
    const st = window.IMP_TMUX_STATE?.()?.state as
      | { active_session?: string; sessions?: TmuxSessionRef[] }
      | undefined;
    if (!st?.sessions?.length) return [];
    const sess = st.sessions.find((s) => s.id === st.active_session) || st.sessions[0];
    return sess?.windows || [];
  }

  function findTargetWindow(
    names: string[],
    paneKinds: string[],
    ctx?: TmuxWidgetContext,
    preferredPresetId?: string,
  ): TargetWindow | null {
    for (const w of getActiveSessionWindows(ctx)) {
      if (w.name && names.includes(w.name.toLowerCase())) return { id: w.id, live: true };
      if (I().extractPanes(w.root).some((p) => paneKinds.includes(p.kind))) return { id: w.id, live: true };
    }
    const cached = window.IMP_WINDOWS_CACHE || [];
    if (preferredPresetId) {
      const exactPreset = cached.find((w) => w.id === preferredPresetId);
      if (exactPreset) return { id: exactPreset.id, store_id: exactPreset.store_id, live: false };
    }
    for (const w of cached) {
      const nm = (w.name || w.title || '').toLowerCase();
      const idSlug = w.id.replace(/^preset:/, '').toLowerCase();
      if (names.includes(nm) || names.includes(idSlug)) {
        return { id: w.id, store_id: w.store_id, live: false };
      }
    }
    for (const w of cached) {
      if (w.id === 'preset:default') continue;
      if ((w.panes || []).some((p) => paneKinds.includes(p.kind))) {
        return { id: w.id, store_id: w.store_id, live: false };
      }
    }
    if (preferredPresetId) {
      return { id: preferredPresetId, live: false };
    }
    for (const w of cached) {
      if ((w.panes || []).some((p) => paneKinds.includes(p.kind))) {
        return { id: w.id, store_id: w.store_id, live: false };
      }
    }
    return null;
  }

  function activateWindowTarget(win: TargetWindow | null, fallbackMsg: string, ctx?: TmuxWidgetContext): void {
    if (!win) {
      I().toast(fallbackMsg, 'info');
      return;
    }
    if (win.live) {
      if (ctx && typeof ctx.runCmd === 'function') {
        void ctx.runCmd({ cmd: 'select-window', target: win.id });
      } else {
        void I().runCmd({ cmd: 'select-window', target: win.id });
      }
      return;
    }
    if (window.IMP_BAR?.activateWindow) {
      void window.IMP_BAR.activateWindow(win.id, win.store_id);
      return;
    }
    void I()
      .api<{ state?: unknown; events?: unknown; error?: string }>('/api/windows/activate', {
        body: { id: win.id, store_id: win.store_id || undefined },
        skipStateRefresh: true,
      })
      .then((r) => {
        if (!r.ok) {
          I().toast(r.data?.error || fallbackMsg, 'err');
        } else if (typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
          window.TMUX_APPLY_SNAPSHOT(r.data, true);
        }
      });
  }

  function jumpToAgents(ctx?: TmuxWidgetContext): void {
    activateWindowTarget(
      findTargetWindow(['agents'], ['agent-manager', 'agents'], ctx, 'preset:agents'),
      'Open the Agents window from the window bar to manage agents',
      ctx,
    );
  }

  function parseCompositeLaneKey(
    rawKey: string,
  ): { prov: string; parts: string[]; suffix: string } | null {
    const low = rawKey.trim().toLowerCase();
    if (!low) return null;
    const segs = low.split(':');
    const laneSeg = segs.length >= 2 ? segs[1] : low;
    if (!laneSeg.includes('+')) return null;
    const parts = laneSeg.split('+').map((s) => s.trim()).filter(Boolean);
    if (parts.length < 2) return null;
    return {
      prov: segs.length >= 2 ? segs[0] : '',
      parts,
      suffix: segs.length >= 3 ? `:${segs.slice(2).join(':')}` : '',
    };
  }

  function hasSeparateLaneParts(
    keys: Set<string>,
    prov: string,
    parts: readonly string[],
    suffix: string,
  ): boolean {
    if (!prov) return false;
    if (parts.every((p) => keys.has(`${prov}:${p}${suffix}`))) return true;
    if (!suffix) {
      return parts.every((p) => {
        const prefix = `${prov}:${p}`;
        for (const k of keys) {
          if (k === prefix || k.startsWith(`${prefix}:`)) return true;
        }
        return false;
      });
    }
    return false;
  }

  function dedupePoolBuckets(buckets: ObsQuotaBucket[]): ObsQuotaBucket[] {
    const keys = new Set(buckets.map((b) => b.bucketKey.toLowerCase()));
    return buckets.filter((b) => {
      const comp = parseCompositeLaneKey(b.bucketKey) || parseCompositeLaneKey(b.surface);
      if (comp) {
        const prov = (b.provider || comp.prov).toLowerCase();
        if (hasSeparateLaneParts(keys, prov, comp.parts, comp.suffix)) return false;
      }
      return true;
    });
  }

  function buildHeader(snap: ObsNormalizedSnapshot): HTMLElement {
    ensureAdvisorStyles();
    const { uiState, fmtAgeMs, rerenderCurrent } = D();
    const { mkBtn, mkStatus } = U();
    const cold = (window as unknown as { __IMP_MODELS_COLD?: { ensureColdFetch?: () => void } }).__IMP_MODELS_COLD;
    cold?.ensureColdFetch?.();
    const hdr = I().el('div', { class: 'mobs-hdr', 'data-rkey': 'hdr' });
    const statusLabel = uiState.paused ? 'PAUSED' : uiState.refreshing ? 'REFRESHING' : 'LIVE';
    const statusCls = uiState.paused ? 'mobs-status is-warn' : 'mobs-status is-live';
    const cfgLabel = snap.configSource ? ` (${snap.configSource})` : '';
    const ageLabel = `updated ${fmtAgeMs(uiState.lastLiveAtMs || snap.nowMs)} · default: ${snap.defaultModel}${cfgLabel}`;
    const viewTabsEl = buildViewTabs(snap);
    const tabsSig = viewTabsEl.getAttribute('data-sec-sig') || '';
    hdr.setAttribute('data-sec-sig', `${statusLabel}|${ageLabel}|${uiState.refreshing ? 1 : 0}|${uiState.paused ? 1 : 0}|${tabsSig}`);
    const left = I().el(
      'div',
      { class: 'mobs-hdr-left' },
      I().el('h1', { class: 'mobs-title' }, 'Models'),
      mkStatus(statusLabel, statusCls),
      I().el('span', { class: 'mobs-muted imp-num mobs-hdr-meta', title: ageLabel }, ageLabel),
    );
    const refBtn = mkBtn('', () => { void triggerRefresh(); }, 'mobs-btn mobs-btn-xs mobs-btn-icon', uiState.refreshing);
    const refTarget = (refBtn.querySelector('button') || refBtn) as HTMLElement;
    refTarget.setAttribute('data-mobs-refresh', '1');
    refTarget.setAttribute('aria-label', uiState.refreshing ? 'Refreshing models' : 'Refresh models');
    refTarget.setAttribute('title', uiState.refreshing ? 'Refreshing models…' : 'Refresh models');
    const refIcon = createIcon('refresh', 14);
    if (refIcon) {
      refIcon.style.flexShrink = '0';
      refTarget.prepend(refIcon);
    } else {
      refTarget.textContent = '↻';
    }
    if (uiState.refreshing) {
      refTarget.dataset.impIconAnim = 'refresh-spin';
      refTarget.setAttribute('aria-busy', 'true');
    } else {
      delete refTarget.dataset.impIconAnim;
      refTarget.removeAttribute('aria-busy');
    }
    const pauseBtn = mkBtn(uiState.paused ? 'Resume' : 'Pause', () => {
      uiState.paused = !uiState.paused;
      if (!uiState.paused) {
        uiState.cachedRaw = I().state() as unknown as ObsStoreState;
        uiState.lastLiveAtMs = Date.now();
        void fetchQuotaHistory(true);
      }
      rerenderCurrent();
    }, 'mobs-btn mobs-btn-xs');
    const usageBtn = mkBtn('Usage & Quota →', () => {
      void D().openUsageQuota({ mode: 'explore' }, uiState.lastMount?.ctx);
    }, 'mobs-btn mobs-btn-xs');
    (usageBtn.querySelector('button') || usageBtn).setAttribute('data-mobs-open-usage', '1');
    hdr.append(left, I().el('div', { class: 'mobs-hdr-right' }, viewTabsEl, usageBtn, refBtn, pauseBtn));
    return hdr;
  }

  function buildSwitchAdvisor(snap: ObsNormalizedSnapshot, ctx?: TmuxWidgetContext): HTMLElement {
    const { uiState, isIssueStatus } = D();
    const { mkBtn } = U();
    const panel = I().el('div', {
      class: 'mobs-advisor',
      'data-rkey': 'advisor',
      'data-mobile-expanded': uiState.mobileAdvisorExpanded ? '1' : '0',
      ...(snap.switchPlan.length ? {} : { hidden: '' }),
    });
    const advSig = [
      snap.switchPlan.map((r) => `${r.severity}:${r.agentId}:${r.recommendedModel}:${r.reason}`).join(','),
      Array.from(uiState.advisorOverrides.entries()).map(([k, v]) => `${k}=${v}`).join(','),
      Array.from(uiState.switchingKeys).sort().join(','),
      uiState.mobileAdvisorExpanded ? '1' : '0',
      snap.models.filter((m) => m.available && !isIssueStatus(m, snap.nowMs) && m.status.toLowerCase() !== 'low').map((m) => m.slug || m.id).join(','),
    ].join('#');
    panel.setAttribute('data-sec-sig', advSig);
    if (!snap.switchPlan.length) return panel;

    const hasP0 = snap.switchPlan.some((r) => r.severity === 'P0');
    const sevTag = hasP0 ? 'P0' : (snap.switchPlan[0]?.severity || 'Alert');
    const mobileSummaryTxt = `${sevTag} · ${plural(snap.switchPlan.length, 'agent')} degraded`;
    const toggleBtn = createButton({
      label: uiState.mobileAdvisorExpanded ? 'Hide ▴' : 'Actions ▾',
      variant: 'outlined',
      size: 'sm',
      className: 'mobs-btn mobs-adv-toggle-btn',
      onClick: () => {
        uiState.mobileAdvisorExpanded = !uiState.mobileAdvisorExpanded;
        D().rerenderCurrent();
      },
    });
    const toggleInner = toggleBtn.querySelector('button') || toggleBtn;
    toggleInner.setAttribute('data-mobs-advisor-toggle', '1');
    toggleInner.setAttribute('aria-expanded', uiState.mobileAdvisorExpanded ? 'true' : 'false');
    const mobileBar = I().el(
      'div',
      { class: `mobs-adv-mobile-bar ${hasP0 ? 'is-bad' : 'is-warn'}` },
      I().el('span', { class: 'mobs-adv-mobile-summary imp-num' }, mobileSummaryTxt),
      toggleBtn,
    );
    const bodyWrap = I().el('div', { class: 'mobs-adv-body' });
    panel.append(mobileBar, bodyWrap);

    const mkOpenAgentsBtn = () => mkBtn('Open Agents', () => jumpToAgents(ctx), 'mobs-btn mobs-btn-xs');
    const healthyChoices = snap.models
      .filter((m) => m.available && !isIssueStatus(m, snap.nowMs) && m.status.toLowerCase() !== 'low')
      .map((m) => m.slug || m.id);
    const groups = new Map<string, { severity: string; recModel: string; items: ObsSwitchRec[] }>();
    for (const r of snap.switchPlan) {
      if (!r.recommendedModel) continue;
      const gkey = `${r.severity}|${r.recommendedModel}`;
      const g = groups.get(gkey) || { severity: r.severity, recModel: r.recommendedModel, items: [] };
      g.items.push(r);
      groups.set(gkey, g);
    }

    if (groups.size === 0) {
      bodyWrap.appendChild(
        createBanner({
          tone: 'bad',
          title: 'Switch Advisor',
          message: `${plural(snap.switchPlan.length, 'agent')} degraded (no healthy alternative in catalog).`,
          actionLabel: 'Open Agents',
          onAction: () => jumpToAgents(ctx),
        }),
      );
      return panel;
    }

    for (const [gkey, g] of groups.entries()) {
      const targets = g.items.map((it) => ({ ...(it.storeId ? { store_id: it.storeId } : {}), agent_id: it.agentId }));
      const chosen = uiState.advisorOverrides.get(gkey) || g.recModel || healthyChoices[0] || '';
      const busy = uiState.switchingKeys.has(`grp:${gkey}`);
      const opts = Array.from(new Set([g.recModel, ...healthyChoices].filter(Boolean)));
      const selField = createField({
        label: `Bulk switch target model for ${g.severity} group`,
        type: 'select',
        options: opts.map((optId) => ({
          value: optId,
          label: optId === g.recModel ? `${optId} (recommended)` : optId,
        })),
        value: chosen,
        onChange: (val) => {
          uiState.advisorOverrides.set(gkey, val);
          D().rerenderCurrent();
        },
      });
      selField.classList.add('mobs-adv-select-field');
      selField.controlEl?.setAttribute('aria-label', `Bulk switch target model for ${g.severity} group`);
      const reasons = Array.from(new Set(g.items.map((it) => it.reason).filter(Boolean))).slice(0, 2).join('; ');
      const message = reasons ? `Recommended: ${g.recModel} · ${reasons}` : `Recommended: ${g.recModel}`;
      const actionLabel = busy ? 'Switching…' : `Switch ${plural(g.items.length, 'agent')} to ${chosen}`;
      const row = I().el(
        'div',
        { class: 'mobs-adv-banner-row' },
        createBanner({
          tone: g.severity === 'P0' ? 'bad' : 'warn',
          title: `${g.severity} · ${plural(g.items.length, 'agent')} degraded`,
          message,
          actionLabel,
          onAction: () => {
            void applyBulkSwitch(`grp:${gkey}`, selField.value || chosen, targets);
          },
        }),
        selField,
        mkOpenAgentsBtn(),
      );
      bodyWrap.appendChild(row);
    }
    return panel;
  }

  function inspectModelFromRollup(
    modelId: string,
    ctx?: TmuxWidgetContext,
    preferUsage = false,
    slotId?: string,
  ): void {
    if (preferUsage) {
      void D().openUsageQuota(slotId ? { mode: 'slots', slot: slotId } : { model: modelId }, ctx);
    } else {
      D().expandAndScrollModel(modelId);
    }
    window.dispatchEvent(new CustomEvent('imp:inspect-model', { detail: { modelId } }));
  }

  function filterSurfaceRollups(snap: ObsNormalizedSnapshot): ObsEndpointRollup[] {
    const bucketKeys = new Set(snap.buckets.map((b) => b.bucketKey.toLowerCase()));
    const epKeys = new Set(snap.endpointRollups.map((e) => e.endpoint.toLowerCase()));
    return snap.endpointRollups.filter((e) => {
      const comp = parseCompositeLaneKey(e.endpoint);
      if (comp) {
        const prov = (e.provider || comp.prov).toLowerCase();
        if (
          hasSeparateLaneParts(bucketKeys, prov, comp.parts, comp.suffix) ||
          hasSeparateLaneParts(epKeys, prov, comp.parts, comp.suffix)
        ) {
          return false;
        }
      }
      return true;
    });
  }

  function buildViewTabs(snap: ObsNormalizedSnapshot): HTMLElement {
    const { uiState, syncModelsUrlParams, rerenderCurrent } = D();
    const slots = snap.slotRollups || [];
    const eps = filterSurfaceRollups(snap);
    const dedupedPools = dedupePoolBuckets(snap.buckets);
    const surfaceCount = eps.length > 0 ? eps.length : dedupedPools.length;
    const defs: Array<{ id: ObsViewKind; label: string }> = [
      { id: 'models', label: `Catalog (${snap.models.length})` },
      { id: 'slots', label: `Slots (${slots.length})` },
      { id: 'surfaces', label: `Surfaces (${surfaceCount})` },
    ];
    const tabsEl = createTabs({
      variant: 'pills',
      items: defs,
      activeId: uiState.activeView,
      ariaLabel: 'Models workspace views',
      onSelect: (id: string) => {
        const next = id as ObsViewKind;
        if (uiState.activeView === next) return;
        uiState.activeView = next;
        syncModelsUrlParams();
        rerenderCurrent();
      },
    });
    tabsEl.classList.add('mobs-view-tabs');
    tabsEl.setAttribute('data-rkey', 'view-tabs');
    tabsEl.setAttribute('data-mobs-view-tabs', '1');
    tabsEl.setAttribute('data-sec-sig', `${uiState.activeView}|${snap.models.length}|${slots.length}|${surfaceCount}`);
    for (const tabBtn of Array.from(tabsEl.querySelectorAll<HTMLButtonElement>('[role="tab"]'))) {
      const tid = tabBtn.dataset.tabId || '';
      tabBtn.setAttribute('data-mobs-view', tid);
      tabBtn.classList.add('mobs-view-tab');
      if (tid === uiState.activeView) tabBtn.classList.add('active');
    }
    return tabsEl;
  }

  function buildSlotsView(snap: ObsNormalizedSnapshot, ctx?: TmuxWidgetContext): HTMLElement {
    const { mkBtn } = U();
    const slots = snap.slotRollups || [];
    const wrap = I().el('div', { class: 'mobs-view-panel', 'data-rkey': 'slots-view', 'data-mobs-slots-view': '1' });

    if (slots.length === 0) {
      wrap.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No Cmd-Slot telemetry available yet',
          message: 'Run Refresh to collect Cmd-Slot metrics.',
        }),
      );
      return wrap;
    }

    let sumMine1h = 0;
    let sumMine24h = 0;
    let sumTok24h = 0;
    let sumAll1h = 0;
    for (const s of slots) {
      sumMine1h += s.mine1h.requests;
      sumMine24h += s.mine24h.requests;
      sumTok24h += s.mine24h.totalTokens;
      if (s.allUsers1h) sumAll1h += s.allUsers1h.reqs1h;
    }

    const { formatUsageSubtotal, fmtCompact } = D();
    const scopeHdr = I().el(
      'div',
      { class: 'mobs-scope-banner imp-num', 'data-mobs-slots-scope-hdr': '1' },
      I().el('strong', {}, `Slots (${slots.length})`),
      I().el(
        'span',
        { class: 'mobs-muted' },
        `Σ(slots) — ${formatUsageSubtotal({ mine1hReqs: sumMine1h, mine24hReqs: sumMine24h, mine24hTok: sumTok24h, all1hReqs: sumAll1h })}`,
      ),
    );
    wrap.appendChild(scopeHdr);

    const grid = I().el('div', { class: 'mobs-slot-grid' });
    const mkMetricBadge = (text: string): HTMLElement => {
      const b = createBadge(text, { variant: 'pill' });
      b.classList.add('mobs-slot-metric-chip');
      return b;
    };
    for (const s of slots) {
      const cardBody: HTMLElement[] = [];
      if (s.guardrailBounds) {
        const gb = s.guardrailBounds;
        const gStrip = I().el('div', { class: 'mobs-slot-guard', 'data-slot-guard': s.slotId });
        if (gb.status === 'unavailable' || !gb.bounds) {
          gStrip.appendChild(
            createBadge(`Guardrails unavailable: ${gb.statusDetail || 'offline'}`, { variant: 'state', state: 'idle' }),
          );
        } else {
          const b = gb.bounds;
          const lt = gb.latest;
          const pk = gb.peak24h;
          const winSec = gb.windowSeconds > 0 ? gb.windowSeconds : b.windowSeconds;
          const winLbl = winSec > 0 ? (winSec % 60 === 0 ? `${Math.round(winSec / 60)}m` : `${Math.round(winSec)}s`) : '5m';
          const series = Array.isArray(gb.series24h) ? gb.series24h : [];
          let peakQpsProx = 0;
          let peakItpsProx = 0;
          let peakOtpsProx = 0;
          if (series.length > 0) {
            const qpsFloor = Math.max(b.maxQps, b.minUserRequestsInWindow / Math.max(1, winSec));
            for (const pt of series) {
              const qpsCeil = Math.max(qpsFloor, b.maxQpsShare * Math.max(0, pt.endpointQps));
              const itpsCeil = Math.max(b.maxInputTps, b.maxInputTpsShare * Math.max(0, pt.endpointInputTps));
              const otpsCeil = Math.max(b.maxOutputTps, b.maxOutputTpsShare * Math.max(0, pt.endpointOutputTps));
              if (qpsCeil > 0) peakQpsProx = Math.max(peakQpsProx, Math.round((pt.mineQps / qpsCeil) * 100));
              if (itpsCeil > 0) peakItpsProx = Math.max(peakItpsProx, Math.round((pt.mineInputTps / itpsCeil) * 100));
              if (otpsCeil > 0) peakOtpsProx = Math.max(peakOtpsProx, Math.round((pt.mineOutputTps / otpsCeil) * 100));
            }
          }
          const gateTxt = lt?.endpointOverloaded
            ? `Gate OPEN (${(lt.overloadErrorRate * 100).toFixed(1)}% err)`
            : `Gate closed (${lt ? `${lt.endpointQps.toFixed(1)} QPS · ${(lt.overloadErrorRate * 100).toFixed(2)}% err` : '0 QPS'})`;
          const peakTxt = series.length > 0
            ? `24h max ceil QPS ${peakQpsProx}% · ITPS ${peakItpsProx}% · OTPS ${peakOtpsProx}%`
            : `24h peak QPS ${(pk?.maxMineQps ?? 0).toFixed(2)} · ITPS ${Math.round(pk?.maxMineInputTps ?? 0)} · OTPS ${Math.round(pk?.maxMineOutputTps ?? 0)}`;
          const gateBadge = createBadge(gateTxt, {
            variant: 'state',
            state: lt?.endpointOverloaded ? 'warn' : 'ok',
          });
          gateBadge.classList.add(lt?.endpointOverloaded ? 'mobs-guard-warn' : 'mobs-guard-ok');
          gStrip.append(
            gateBadge,
            I().el(
              'span',
              { class: 'mobs-muted imp-num' },
              `${winLbl} floor ${lt?.mineRequests ?? 0}/${b.minUserRequestsInWindow} · ${peakTxt}`,
            ),
          );
        }
        const inspectTarget = s.variantBreakdown[0]?.model || s.variants[0] || '';
        if (inspectTarget) {
          gStrip.append(
            mkBtn('Guardrail Chart →', () => inspectModelFromRollup(inspectTarget, ctx, true, s.slotId), 'mobs-btn mobs-btn-xs'),
            mkBtn('Switch Agents…', () => { void D().openModelAgents(inspectTarget, ctx); }, 'mobs-btn mobs-btn-xs'),
          );
        }
        cardBody.push(gStrip);
      }
      const { fmtCompact: fmtC } = D();
      const lt = s.guardrailBounds?.latest;
      if (lt) {
        const fmtRatePair = (mine: number, total: number, unit: string): string =>
          `${mine < 10 && mine > 0 ? mine.toFixed(2) : fmtC(Math.round(mine))} / ${total < 10 && total > 0 ? total.toFixed(2) : fmtC(Math.round(total))} ${unit}`;
        cardBody.push(
          I().el(
            'div',
            { class: 'mobs-slot-metrics imp-num', 'data-slot-metrics': s.slotId },
            mkMetricBadge(`Mine / Total · QPS ${fmtRatePair(lt.mineQps, lt.endpointQps, '')}`.trim()),
            mkMetricBadge(`ITPS ${fmtRatePair(lt.mineInputTps, lt.endpointInputTps, '')}`.trim()),
            mkMetricBadge(`OTPS ${fmtRatePair(lt.mineOutputTps, lt.endpointOutputTps, '')}`.trim()),
          ),
        );
      }
      const gbFallback = D().deriveGuardrail24hTotals(s.guardrailBounds);
      const slotAll = s.allUsers1h && gbFallback
        ? {
            ...s.allUsers1h,
            reqs24h: s.allUsers1h.reqs24h ?? gbFallback.reqs24h,
            tokens24h: s.allUsers1h.tokens24h ?? gbFallback.tokens24h,
            nonCachedTokens24h: s.allUsers1h.nonCachedTokens24h ?? gbFallback.nonCachedTokens24h,
          }
        : s.allUsers1h;
      cardBody.push(
        D().buildMineVsAllTable({
          mine1h: s.mine1h,
          mine24h: s.mine24h,
          mineAll: s.mineAll,
          allUsers1h: slotAll,
          compact: true,
        }),
      );

      if (s.byEndpoint.length > 0) {
        const epPairs: Array<[string, string]> = [];
        for (const er of s.byEndpoint) {
          if (er.mine24h.requests === 0 && (!er.allUsers1h || er.allUsers1h.reqs1h === 0)) continue;
          const m1 = fmtCompact(er.mine1h.requests);
          const a1 = er.allUsers1h ? fmtCompact(er.allUsers1h.reqs1h) : '—';
          const m24 = fmtCompact(er.mine24h.requests);
          const a24 = er.allUsers1h?.reqs24h != null ? fmtCompact(er.allUsers1h.reqs24h) : '—';
          epPairs.push([er.endpoint, `1h: ${m1} / ${a1} reqs · 24h: ${m24} / ${a24} reqs`]);
        }
        if (epPairs.length > 0) {
          const epKv = createDetailKV(epPairs);
          epKv.classList.add('mobs-slot-ep-list');
          cardBody.push(epKv);
        }
      }

      if (s.variantBreakdown.length > 0) {
        const { uiState } = D();
        const det = I().el('details', { class: 'mobs-slot-variants' }) as HTMLDetailsElement;
        if (uiState.slotOpenKeys.has(s.slotId)) det.open = true;
        det.ontoggle = () => {
          if (!det.isConnected) return;
          if (det.open) uiState.slotOpenKeys.add(s.slotId);
          else uiState.slotOpenKeys.delete(s.slotId);
        };
        det.appendChild(I().el('summary', { class: 'imp-num' }, `${s.variantBreakdown.length} active variants (expand model row)`));
        const vList = createList<(typeof s.variantBreakdown)[number]>({
          items: s.variantBreakdown,
          gap: 'sm',
          ariaLabel: `${s.label || s.slotId} active variants`,
          getKey: (vr) => vr.model,
          renderItem: (vr) => {
            const btn = mkBtn(vr.model, () => inspectModelFromRollup(vr.model, ctx), 'mobs-btn mobs-btn-xs mobs-mono');
            const v5xx = vr.allUsers1h?.errors5xxPct ?? 0;
            const vMine1h = fmtCompact(vr.mine1h.requests);
            const vAll1h = vr.allUsers1h ? fmtCompact(vr.allUsers1h.reqs1h) : '—';
            const vMine24h = fmtCompact(vr.mine24h.requests);
            const vAll24h = vr.allUsers1h?.reqs24h != null ? fmtCompact(vr.allUsers1h.reqs24h) : '—';
            return I().el(
              'div',
              { class: 'mobs-slot-ep-row' },
              btn,
              I().el(
                'span',
                { class: 'mobs-muted imp-num' },
                [
                  `1h: ${vMine1h} / ${vAll1h} reqs`,
                  `24h: ${vMine24h} / ${vAll24h} reqs`,
                  ...(v5xx >= 1 ? [`${Math.round(v5xx)}% 5xx`] : []),
                ].join(' · '),
              ),
            );
          },
        });
        vList.classList.add('mobs-slot-ep-list');
        det.appendChild(vList);
        cardBody.push(det);
      }
      const card = createCard({
        elevation: 'low',
        className: 'mobs-slot-card',
        title: s.label || s.slotId,
        actions: s.servingPath ? [createBadge(s.servingPath, { variant: 'pill' })] : undefined,
        body: cardBody,
      });
      card.dataset.slotId = s.slotId;
      grid.appendChild(card);
    }
    wrap.appendChild(grid);
    return wrap;
  }

  function buildSurfacesView(snap: ObsNormalizedSnapshot): HTMLElement {
    const { fmtCompact, fmtPct, fmtRpm, effectiveProvider, isIssueStatus, resolveModelForBucket } = D();
    const { mkStatus } = U();
    const wrap = I().el('div', { class: 'mobs-view-panel', 'data-rkey': 'surfaces-view', 'data-mobs-surfaces-view': '1' });

    const dedupedPools = dedupePoolBuckets(snap.buckets);
    const eps = filterSurfaceRollups(snap);

    const byProv = new Map<string, {
      pools: ObsQuotaBucket[];
      uniqueModelIds: Set<string>;
      minRem: number | null;
      degradedIds: Set<string>;
      scopes: Set<string>;
    }>();
    const ensureProv = (prov: string) => {
      const colon = prov.indexOf(':');
      const k = colon > 0 ? prov.slice(0, colon).toLowerCase() : (prov || 'unknown');
      let cur = byProv.get(k);
      if (!cur) {
        cur = { pools: [], uniqueModelIds: new Set(), minRem: null, degradedIds: new Set(), scopes: new Set() };
        byProv.set(k, cur);
      }
      return cur;
    };

    for (const b of dedupedPools) {
      const entry = ensureProv(effectiveProvider(undefined, b));
      entry.pools.push(b);
      entry.scopes.add(b.sharingScope);
      if (!b.noLimit && b.remainingPct != null) {
        entry.minRem = entry.minRem == null ? b.remainingPct : Math.min(entry.minRem, b.remainingPct);
        if (b.remainingPct <= 15) entry.degradedIds.add(`pool:${b.bucketKey}`);
      }
    }
    const poolByKey = new Map(dedupedPools.map((b) => [b.bucketKey, b]));
    for (const m of snap.models) {
      let matched = false;
      for (const bk of m.buckets) {
        const kb = poolByKey.get(bk);
        if (!kb) continue;
        matched = true;
        const entry = ensureProv(effectiveProvider(m, kb));
        entry.uniqueModelIds.add(m.id);
        const effM = resolveModelForBucket(m, kb, snap.nowMs);
        if (isIssueStatus(effM, snap.nowMs)) entry.degradedIds.add(m.id);
      }
      if (!matched) {
        const entry = ensureProv(effectiveProvider(m));
        entry.uniqueModelIds.add(m.id);
        if (isIssueStatus(m, snap.nowMs)) entry.degradedIds.add(m.id);
      }
    }

    const provNames = Array.from(byProv.keys()).sort();
    const activeProvs: string[] = [];
    const idleProvs: string[] = [];
    for (const prov of provNames) {
      const info = byProv.get(prov)!;
      if (info.uniqueModelIds.size > 0 || info.minRem != null || info.degradedIds.size > 0) {
        activeProvs.push(prov);
      } else {
        idleProvs.push(prov);
      }
    }
    const buildProvCard = (prov: string): HTMLElement => {
      const info = byProv.get(prov)!;
      const subLabels = info.pools.map((p) => p.surface || p.bucketId).filter((v, i, arr) => v && arr.indexOf(v) === i);
      const hasUnmeteredPool = info.pools.some((p) => p.noLimit);
      const minStr = info.minRem != null
        ? `Tightest pool: ${fmtPct(info.minRem, 0)} left`
        : hasUnmeteredPool
          ? 'Unmetered / no active cap'
          : 'Quota telemetry unmeasured';
      const provKv = createDetailKV([
        ['Capacity', minStr],
        [
          subLabels.length ? 'Surfaces' : 'Scope',
          subLabels.length ? subLabels.join(', ') : Array.from(info.scopes).join(', ') || 'configured',
        ],
      ]);
      const provCard = createCard({
        elevation: 'low',
        className: 'mobs-backend-card',
        title: prov,
        subtitle: `${plural(info.pools.length, 'pool')} · ${plural(info.uniqueModelIds.size, 'unique model')}`,
        actions: [
          mkStatus(
            info.degradedIds.size > 0 ? `${info.degradedIds.size} degraded` : 'healthy',
            info.degradedIds.size > 0 ? 'mobs-status is-warn' : 'mobs-status is-live',
          ),
        ],
        body: provKv,
      });
      provCard.dataset.providerCard = prov;
      return provCard;
    };
    const shownProvs = activeProvs.length > 0 ? activeProvs : provNames;
    if (shownProvs.length > 0) {
      const poolGrid = I().el('div', { class: 'mobs-backends-grid', 'data-surface-pool-grid': '1' });
      for (const prov of shownProvs) poolGrid.appendChild(buildProvCard(prov));
      wrap.appendChild(poolGrid);
    }
    if (activeProvs.length > 0 && idleProvs.length > 0) {
      const det = document.createElement('details');
      det.className = 'mobs-empty-prov-details';
      det.dataset.emptyProvidersToggle = '1';
      const sum = document.createElement('summary');
      sum.textContent = `▸ ${idleProvs.length} unconfigured / 0-model providers (${idleProvs.join(', ')})`;
      det.appendChild(sum);
      const idleGrid = I().el('div', { class: 'mobs-backends-grid' });
      for (const prov of idleProvs) idleGrid.appendChild(buildProvCard(prov));
      det.appendChild(idleGrid);
      wrap.appendChild(det);
    }

    if (eps.length > 0) {
      let sumEpMine1h = 0;
      let sumEpMine24h = 0;
      let sumEpTok24h = 0;
      for (const e of eps) {
        sumEpMine1h += e.mine1h.requests;
        sumEpMine24h += e.mine24h.requests;
        sumEpTok24h += e.mine24h.totalTokens;
      }
      wrap.appendChild(
        I().el(
          'div',
          { class: 'mobs-scope-banner imp-num', 'data-mobs-surfaces-scope-hdr': '1' },
          I().el('strong', {}, `Surfaces & Endpoints (${eps.length})`),
          I().el('span', { class: 'mobs-muted' }, D().formatUsageSubtotal({ mine1hReqs: sumEpMine1h, mine24hReqs: sumEpMine24h, mine24hTok: sumEpTok24h })),
        ),
      );
      const tblWrap = I().el('div', { class: 'mobs-ep-table-wrap' });
      const tbl = document.createElement('table');
      tbl.className = 'mobs-ep-table';
      const thead = document.createElement('thead');
      thead.innerHTML = '<tr><th>Surface</th><th class="num">Mine (1h/24h)</th><th class="num">Tok (24h)</th><th class="num">Mine 429%</th><th class="num">Matched (1h)</th><th class="num">Total (1h)</th><th class="num">Cap429 / 5xx</th><th>Status</th></tr>';
      const tbody = document.createElement('tbody');
      for (const e of eps) {
        const tr = document.createElement('tr');
        tr.setAttribute('data-surface-row', e.endpoint);
        const m1Tracked = e.mine1h.errors429Tracked !== false;
        const m1Shed = e.mine1h.throttlePct != null
          ? e.mine1h.throttlePct
          : (e.mine1h.requests > 0 ? (e.mine1h.errors429 / e.mine1h.requests) * 100 : 0);
        const mShedTxt = m1Tracked ? `${m1Shed.toFixed(2)}%` : '— (untracked)';
        const allMatchedTxt = e.allUsers1h ? `${fmtCompact(e.allUsers1h.reqs1h)} (${fmtRpm(e.allUsers1h.rpm)}/m)` : '—';
        const matchingPool = dedupedPools.find((b) =>
          b.bucketKey.toLowerCase() === e.endpoint.toLowerCase() ||
          (b.provider.toLowerCase() === e.provider.toLowerCase() && `${b.provider}:${b.surface}`.toLowerCase() === e.endpoint.toLowerCase()) ||
          Boolean(D().resolveBucketSurfaceTotals(b, e.endpoint)),
        );
        const surfTotal = e.surfaceTotals ?? (matchingPool ? D().resolveBucketSurfaceTotals(matchingPool, e.endpoint) : null);
        const surfTotalTxt = surfTotal ? `${fmtCompact(surfTotal.reqs1h)} (${fmtRpm(surfTotal.rpm)}/m)` : '—';
        const cap429 = e.allUsers1h
          ? (e.allUsers1h.capacity429Pct ?? e.allUsers1h.throttlePct)
          : (surfTotal ? (surfTotal.capacity429Pct ?? surfTotal.throttlePct) : null);
        const err5xx = e.allUsers1h
          ? (e.allUsers1h.errors5xxPct ?? 0)
          : (surfTotal ? (surfTotal.errors5xxPct ?? 0) : null);
        const stBadge = err5xx != null && err5xx >= 1.0
          ? mkStatus(`${Math.round(err5xx)}% 5xx`, 'mobs-status is-bad')
          : e.telemetryStatus === 'live'
            ? mkStatus('Live', 'mobs-status is-live')
            : mkStatus('Local only', 'mobs-status');
        const epCell = I().el('td', {}, I().el('code', { class: 'mobs-mono' }, e.endpointLabel || e.endpoint));
        if (e.provider && !(e.endpointLabel || e.endpoint).toLowerCase().startsWith(`${e.provider.toLowerCase()}:`)) {
          const provChip = createBadge(e.provider, { variant: 'pill' });
          provChip.classList.add('mobs-chip', 'mobs-prov-chip');
          epCell.append(' ', provChip);
        }
        if (e.endpointInferred) {
          const infChip = createBadge('inferred', {
            variant: 'pill',
            title: 'Inferred from surface/config when log endpoint was omitted',
          });
          infChip.classList.add('mobs-chip', 'mobs-inferred-chip');
          epCell.append(' ', infChip);
        }
        const errPairTxt = `${cap429 != null ? `${cap429.toFixed(2)}%` : '—'} / ${err5xx != null ? `${err5xx.toFixed(2)}%` : '—'}`;
        tr.append(
          epCell,
          I().el('td', { class: 'num mobs-cmp-mine', 'data-label': 'Mine (1h/24h)' }, `${fmtCompact(e.mine1h.requests)} / ${fmtCompact(e.mine24h.requests)}`),
          I().el('td', { class: 'num mobs-cmp-mine', 'data-label': 'Tok (24h)' }, fmtCompact(e.mine24h.totalTokens)),
          I().el('td', { class: 'num mobs-muted mobs-cmp-mine', 'data-label': 'Mine 429%' }, mShedTxt),
          I().el('td', { class: 'num mobs-cmp-all', 'data-label': 'Matched (1h)' }, allMatchedTxt),
          I().el('td', { class: 'num mobs-cmp-all', 'data-label': 'Total (1h)' }, surfTotalTxt),
          I().el('td', { class: `num mobs-cmp-all${err5xx != null && err5xx >= 1.0 ? ' mobs-bad' : ''}`, 'data-label': 'Cap429 / 5xx' }, errPairTxt),
          I().el('td', { 'data-label': 'Status' }, stBadge),
        );
        tbody.appendChild(tr);
      }
      tbl.append(thead, tbody);
      tblWrap.appendChild(tbl);
      wrap.appendChild(tblWrap);
    } else if (provNames.length === 0) {
      wrap.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No providers or surfaces discovered yet',
          message: 'Run Refresh to collect provider and surface telemetry.',
        }),
      );
    }
    return wrap;
  }

  const g = window as unknown as { __IMP_MODELS_ADVISOR?: ObsModelsAdvisorApi };
  g.__IMP_MODELS_ADVISOR = {
    fetchQuotaHistory,
    buildHeader,
    buildSwitchAdvisor,
    buildViewTabs,
    buildSlotsView,
    buildSurfacesView,
  };

}
