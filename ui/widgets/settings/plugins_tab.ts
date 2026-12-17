import {
  createBadge,
  createBanner,
  createCard,
  createField,
  createList,
  createToolbar,
  type ImpList,
} from '@imp/components';
import {
  formatUptime,
  humanizeSettingsError,
  mkSettingsBtn,
  pluralSettings,
  shortenHomePath,
  syncBtnStyle,
} from './toml';
import type {
  EditorMode,
  SettingsBannerState,
  SettingsHostAdapter,
} from './types';

function pluginBadgeState(rtState: string): string {
  if (rtState === 'running' || rtState === 'active') return 'ok';
  if (rtState === 'starting' || rtState === 'stopping') return 'working';
  if (rtState === 'error' || rtState === 'denied') return 'bad';
  return 'idle';
}

interface PluginRowRefs {
  name: string;
  chk: HTMLInputElement;
  sourcePill: HTMLElement;
  statePill: HTMLElement;
  verSpan: HTMLElement;
  countsSpan: HTMLElement;
  pathEl: HTMLElement;
  metaRow: HTMLElement;
  pidPill: HTMLElement;
  uptimePill: HTMLElement;
  restartsPill: HTMLElement;
  errBanner: ImpBannerElement;
  lastErrText: string;
  inspectBtn: HTMLElement;
  restartBtn: HTMLElement;
  removeBtn: HTMLElement;
  enabled: boolean;
}

export interface PluginsTabContext {
  host: SettingsHostAdapter;
  getPlugins: () => PluginRecordRow[];
  getSkillPaths: () => SkillPathRow[];
  getLockHeld: () => boolean;
  getSelectedGraphNodeId: () => string | null;
  setSelectedGraphNodeId: (id: string | null) => void;
  getPendingPlugins: () => Set<string>;
  getPluginDraft: () => string;
  setPluginDraft: (s: string) => void;
  onSwitchMode: (mode: EditorMode) => Promise<void>;
  onRefreshMeta: (force: boolean) => Promise<void>;
  onBanner: (b: SettingsBannerState) => void;
  onRenderView: () => void;
  onMarkMetaStale: () => void;
  onTogglePlugin: (name: string, enabled: boolean) => void;
  onRestartPlugin: (name: string) => void;
  onRemovePlugin: (name: string) => void;
}

export function createPluginsTabController(ctx: PluginsTabContext): {
  patch: (panel: HTMLElement) => void;
} {
  const pluginRowMap = new Map<string, { card: HTMLElement; refs: PluginRowRefs }>();
  let refs: {
    pCount: HTMLElement;
    lockPill: HTMLElement;
    pField: ImpFieldElement;
    pList: ImpList<PluginRecordRow>;
    skillPathsCtrl: { card: HTMLElement; update: (rows: SkillPathRow[]) => void } | null;
  } | null = null;

  function createPluginRow(p: PluginRecordRow): { card: HTMLElement; refs: PluginRowRefs } {
    const chkField = createField({
      label: p.name,
      type: 'checkbox',
      checked: Boolean(p.enabled),
    });
    chkField.classList.add('w-plugin-toggle');
    const chk = chkField.controlEl as HTMLInputElement;
    chk.setAttribute('role', 'switch');
    chk.setAttribute('aria-label', `Enable plugin ${p.name}`);
    chk.dataset.action = 'plugin-toggle';
    chk.dataset.pluginName = p.name;

    const sourcePill = createBadge('');
    const statePill = createBadge('', { variant: 'state', state: 'idle' });
    statePill.classList.add('w-plugin-state');
    statePill.dataset.pluginState = p.name;
    const verSpan = createBadge('');
    const countsSpan = ctx.host.el('span', { class: 'w-muted imp-num' }, '');
    const top = createToolbar(
      [chkField, sourcePill, statePill, verSpan],
      [countsSpan],
      { ariaLabel: `Plugin ${p.name}` },
    );
    top.classList.add('w-plugin-row-bar');

    const pathEl = ctx.host.el('div', { class: 'w-settings-path' }, '');
    const metaRow = ctx.host.el('div', { class: 'w-plugin-meta', 'data-plugin-runtime-meta': p.name });
    const pidPill = createBadge('');
    pidPill.dataset.pluginPid = p.name;
    const uptimePill = createBadge('');
    uptimePill.dataset.pluginUptime = p.name;
    const restartsPill = createBadge('');
    restartsPill.dataset.pluginRestarts = p.name;
    metaRow.append(pidPill, uptimePill, restartsPill);
    const errBanner = createBanner({ tone: 'bad', message: '' });
    errBanner.dataset.pluginError = p.name;
    errBanner.hidden = true;

    const inspectBtn = mkSettingsBtn(ctx.host, 'Inspect', { 'data-action': 'plugin-inspect', 'data-plugin-name': p.name }, () => {
      ctx.setSelectedGraphNodeId(`plugin:${rowRefs.name}`);
      void ctx.onSwitchMode('graph');
    });
    const restartBtn = mkSettingsBtn(ctx.host, 'Restart', { 'data-action': 'plugin-restart', 'data-plugin-name': p.name }, () => {
      ctx.onRestartPlugin(rowRefs.name);
    });
    const removeBtn = mkSettingsBtn(
      ctx.host,
      'Remove',
      { class: 'w-settings-remove-btn', 'data-action': 'plugin-remove', 'data-plugin-name': p.name },
      () => ctx.onRemovePlugin(rowRefs.name),
    );
    const rowRefs: PluginRowRefs = {
      name: p.name,
      chk,
      sourcePill,
      statePill,
      verSpan,
      countsSpan,
      pathEl,
      metaRow,
      pidPill,
      uptimePill,
      restartsPill,
      errBanner,
      lastErrText: '',
      inspectBtn,
      restartBtn,
      removeBtn,
      enabled: Boolean(p.enabled),
    };
    chk.onchange = () => ctx.onTogglePlugin(rowRefs.name, chk.checked);

    const actions = createToolbar([], [inspectBtn, restartBtn, removeBtn], {
      ariaLabel: `Actions for plugin ${p.name}`,
    });
    actions.classList.add('w-card-actions');
    const card = createCard({
      elevation: 'low',
      className: 'w-plugin-row-card',
      body: [top, pathEl, metaRow, errBanner],
      footer: actions,
    });
    card.dataset.pluginRow = p.name;
    return { card, refs: rowRefs };
  }

  function patchPluginRow(entry: { card: HTMLElement; refs: PluginRowRefs }, p: PluginRecordRow): void {
    const row = entry.card;
    const rowRefs = entry.refs;
    const pendingPlugins = ctx.getPendingPlugins();
    rowRefs.name = p.name;
    rowRefs.enabled = Boolean(p.enabled);
    const rt = p.runtime || null;
    const isConfigDisabled = Boolean(p.config_disabled);
    const rtState = isConfigDisabled ? 'disabled' : rt?.state || (p.enabled ? 'stopped' : 'disabled');
    const isBuiltin = p.source === 'builtin';
    const busy = pendingPlugins.has(p.name) || rtState === 'starting' || rtState === 'stopping';
    const stateLabel = isConfigDisabled
      ? 'disabled (config)'
      : rt?.lock_held
        ? 'Active on another host'
        : rtState;
    const isSelected = ctx.getSelectedGraphNodeId() === `plugin:${p.name}`;

    row.classList.toggle('is-selected', isSelected);
    row.setAttribute('data-plugin-enabled', p.enabled ? '1' : '0');
    row.setAttribute('data-plugin-config-disabled', isConfigDisabled ? '1' : '0');
    row.setAttribute('data-plugin-runtime', rtState);
    if (rowRefs.chk.checked !== Boolean(p.enabled)) rowRefs.chk.checked = Boolean(p.enabled);
    rowRefs.chk.disabled = busy || isBuiltin || isConfigDisabled;
    rowRefs.chk.title = isBuiltin
      ? 'Built-in core plugin (managed by host runtime)'
      : isConfigDisabled
        ? `Disabled in config.toml ([plugins.${p.name}].enabled = false); edit config.toml to re-enable`
        : '';

    const srcText = p.source || 'ui';
    if (rowRefs.sourcePill.textContent !== srcText) rowRefs.sourcePill.textContent = srcText;
    const prevRtState = rowRefs.statePill.dataset.rtState;
    if (prevRtState && prevRtState !== rtState) rowRefs.statePill.classList.remove(prevRtState);
    rowRefs.statePill.classList.add('w-plugin-state', rtState);
    rowRefs.statePill.dataset.rtState = rtState;
    const nextBadgeState = pluginBadgeState(rtState);
    if (rowRefs.statePill.getAttribute('state') !== nextBadgeState) {
      rowRefs.statePill.setAttribute('state', nextBadgeState);
    }
    const nextStateText = pendingPlugins.has(p.name) ? 'updating…' : stateLabel;
    if (rowRefs.statePill.textContent !== nextStateText) rowRefs.statePill.textContent = nextStateText;
    if (rt?.lock_held) rowRefs.statePill.setAttribute('title', 'Lock held by another running Impromptu instance');
    else rowRefs.statePill.removeAttribute('title');

    if (p.plugin_version) {
      rowRefs.verSpan.hidden = false;
      const vt = `v${p.plugin_version}`;
      if (rowRefs.verSpan.textContent !== vt) rowRefs.verSpan.textContent = vt;
    } else {
      rowRefs.verSpan.hidden = true;
    }

    const countsText = `${pluralSettings(p.widgets_count ?? 0, 'widget')} · ${pluralSettings(p.layouts_count ?? 0, 'layout')} · ${pluralSettings(p.tools_count ?? 0, 'tool')} · ${pluralSettings(p.skills_count ?? 0, 'skill')}`;
    if (rowRefs.countsSpan.textContent !== countsText) rowRefs.countsSpan.textContent = countsText;
    const shortPluginPath = shortenHomePath(p.path);
    if (rowRefs.pathEl.textContent !== shortPluginPath) rowRefs.pathEl.textContent = shortPluginPath;

    const hasPid = rt?.pid != null;
    rowRefs.pidPill.hidden = !hasPid;
    if (hasPid) {
      const pt = `PID ${rt!.pid}`;
      if (rowRefs.pidPill.textContent !== pt) rowRefs.pidPill.textContent = pt;
    }
    const hasUp = rtState === 'running' && Boolean(rt?.started_at_ms);
    rowRefs.uptimePill.hidden = !hasUp;
    if (hasUp) {
      rowRefs.uptimePill.dataset.startedAtMs = String(rt!.started_at_ms);
      rowRefs.uptimePill.textContent = `up ${formatUptime(rt!.started_at_ms)}`;
    } else {
      delete rowRefs.uptimePill.dataset.startedAtMs;
    }
    const hasRestarts = Boolean(rt && rt.restarts > 0);
    rowRefs.restartsPill.hidden = !hasRestarts;
    if (hasRestarts) {
      const rtxt = `restarts: ${rt!.restarts}`;
      if (rowRefs.restartsPill.textContent !== rtxt) rowRefs.restartsPill.textContent = rtxt;
    }
    rowRefs.metaRow.hidden = !hasPid && !hasUp && !hasRestarts;

    const errText = rt?.last_error || p.manifest_error || '';
    rowRefs.errBanner.hidden = !errText;
    if (errText && errText !== rowRefs.lastErrText) {
      rowRefs.lastErrText = errText;
      rowRefs.errBanner.config = { tone: 'bad', message: errText };
    } else if (!errText && rowRefs.lastErrText) {
      rowRefs.lastErrText = '';
      rowRefs.errBanner.config = { tone: 'bad', message: '' };
    }

    syncBtnStyle(rowRefs.inspectBtn, isSelected ? 'Inspect in Graph' : 'Inspect', isSelected, false);
    const rBtnInner = (rowRefs.restartBtn.querySelector('button') || rowRefs.restartBtn) as HTMLButtonElement;
    rBtnInner.disabled = isBuiltin || isConfigDisabled || !p.enabled || pendingPlugins.has(p.name);
    rBtnInner.title = isBuiltin
      ? 'Built-in core plugin (managed by host runtime)'
      : isConfigDisabled
        ? `Disabled in config.toml ([plugins.${p.name}].enabled = false)`
        : '';
    const rmBtnInner = (rowRefs.removeBtn.querySelector('button') || rowRefs.removeBtn) as HTMLButtonElement;
    rowRefs.removeBtn.hidden = isBuiltin;
    rmBtnInner.hidden = isBuiltin;
    rmBtnInner.disabled = isBuiltin;
  }

  return {
    patch(panel: HTMLElement): void {
      if (!refs) {
        const pCount = createBadge('0');
        pCount.dataset.pluginsCount = '1';
        const lockPill = createBadge('host lock held elsewhere', { variant: 'state', state: 'warn' });
        lockPill.classList.add('w-plugin-state', 'starting');
        lockPill.hidden = true;

        const pField = createField({
          label: 'Plugin directory or manifest path',
          type: 'text',
          value: ctx.getPluginDraft(),
          placeholder: 'Path to plugin directory or plugin.toml',
          onInput: (val) => ctx.setPluginDraft(val),
        });
        pField.classList.add('w-settings-sr-label', 'w-plugin-path-field');
        const pIn = pField.controlEl as HTMLInputElement;
        pIn.setAttribute('aria-label', 'Plugin directory or manifest path');
        pIn.dataset.pluginPathInput = '1';

        const addPluginFn = async (): Promise<void> => {
          const path = pField.value.trim();
          if (!path) {
            ctx.onBanner({ kind: 'err', text: 'Enter a plugin directory or plugin.toml path.' });
            ctx.onRenderView();
            return;
          }
          const res = await ctx.host.api<{ ok?: boolean; plugin?: PluginRecordRow; error?: string }>('/api/plugins', {
            body: { path },
          });
          if (!res.ok || !res.data?.ok) {
            ctx.onBanner({ kind: 'err', text: humanizeSettingsError(res.status, res.data?.error, 'Add plugin') });
            ctx.onRenderView();
            return;
          }
          ctx.setPluginDraft('');
          pField.value = '';
          ctx.onBanner({ kind: 'ok', text: `Added plugin '${res.data.plugin?.name || path}'.` });
          ctx.onMarkMetaStale();
          await ctx.onRefreshMeta(true);
          void ctx.host.refresh();
        };
        const pForm = createToolbar(
          [pField],
          [
            mkSettingsBtn(ctx.host, 'Add plugin', { class: 'active', 'data-action': 'plugin-add' }, () => {
              void addPluginFn();
            }),
          ],
          { ariaLabel: 'Register plugin' },
        );
        pForm.classList.add('w-inline-form');
        pForm.dataset.pluginAddForm = '1';

        const pList = createList<PluginRecordRow>({
          items: [],
          gap: 'sm',
          ariaLabel: 'Registered plugins',
          getKey: (p) => p.name,
          renderItem: (p) => {
            let entry = pluginRowMap.get(p.name);
            if (!entry) {
              entry = createPluginRow(p);
              pluginRowMap.set(p.name, entry);
            }
            patchPluginRow(entry, p);
            return entry.card;
          },
          empty: {
            state: 'empty',
            title: 'No plugins registered yet',
            message:
              'Add a folder containing plugin.toml above (or configure [plugins].paths in Raw config) to bundle custom widgets, tools, layouts, and skills.',
            actionLabel: '+ Register plugin',
            onAction: () => {
              pIn.focus();
              pIn.scrollIntoView({ block: 'nearest' });
            },
          },
        });
        pList.dataset.pluginsList = '1';

        const pluginsCard = createCard({
          elevation: 'low',
          title: 'Plugins',
          actions: [
            pCount,
            lockPill,
            mkSettingsBtn(ctx.host, 'Dependency graph →', { 'data-action': 'plugins-open-graph' }, () => {
              void ctx.onSwitchMode('graph');
            }),
            mkSettingsBtn(ctx.host, 'Reload', { 'data-action': 'plugins-reload' }, () => {
              void ctx.onRefreshMeta(true);
            }),
          ],
          body: [pForm, pList],
        });
        pluginsCard.dataset.pluginsCard = '1';

        const skillPathsAdapter = ctx.host.skillsPaths();
        const skillPathsCtrl = skillPathsAdapter
          ? skillPathsAdapter.mount({
              shortenPath: shortenHomePath,
              formatError: humanizeSettingsError,
              onBanner: (b) => {
                ctx.onBanner(b);
                ctx.onRenderView();
              },
              onMutated: async () => {
                ctx.onMarkMetaStale();
                await ctx.onRefreshMeta(true);
              },
            })
          : null;
        if (skillPathsCtrl) panel.append(pluginsCard, skillPathsCtrl.card);
        else panel.append(pluginsCard);

        refs = { pCount, lockPill, pField, pList, skillPathsCtrl };
      }

      const plugins = ctx.getPlugins();
      const skillPaths = ctx.getSkillPaths();
      const pCountTxt = `${plugins.length}`;
      if (refs.pCount.textContent !== pCountTxt) refs.pCount.textContent = pCountTxt;
      refs.lockPill.hidden = !ctx.getLockHeld();
      if (document.activeElement !== refs.pField.controlEl && refs.pField.value !== ctx.getPluginDraft()) {
        refs.pField.value = ctx.getPluginDraft();
      }
      const liveNames = new Set(plugins.map((p) => p.name));
      for (const name of pluginRowMap.keys()) {
        if (!liveNames.has(name)) pluginRowMap.delete(name);
      }
      for (const p of plugins) {
        const existing = pluginRowMap.get(p.name);
        if (existing) patchPluginRow(existing, p);
      }
      refs.pList.items = plugins;
      refs.skillPathsCtrl?.update(skillPaths);
    },
  };
}
