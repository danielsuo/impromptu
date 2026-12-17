import {
  createBanner,
  createButton,
  createDetailKV,
  createIcon,
  createPopup,
  createStateCard,
  createStreamLog,
  type ImpPopup,
} from '@imp/components';
import {
  OneWay,
  TwoWay,
  propose,
  type OneWayActionDescriptor,
  type TwoWayActionDescriptor,
} from '@imp/doors';
import { animateDismiss, animateEnter, cancelMotion } from '@imp/motion';
import type { BarDomHelpers } from './shared';
import type { BarHostAdapter, UpdateDialogMode, UpdateDialogView } from './types';

/** Controller returned by `createBarUpdateController`. */
export interface BarUpdateController {
  openUpdateDialog: (opts?: { mode?: UpdateDialogMode; view?: UpdateDialogView; anchor?: HTMLElement }) => void;
  openUpdateMenu: (anchor: HTMLElement) => void;
  renderUpdatePillInto: (body: HTMLElement) => void;
  syncFloatingUpdatePill: () => void;
  syncInfoButton: (btn: HTMLButtonElement) => void;
  checkForUpdates: () => Promise<void>;
  doors: {
    updateAndRestart: OneWayActionDescriptor<void, { ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
    hotRestart: OneWayActionDescriptor<void, { ok: boolean; restarting?: boolean; error?: string; logs?: string[] }>;
    hotReloadFrontend: TwoWayActionDescriptor<void, void>;
    checkUpdates: TwoWayActionDescriptor<void, void>;
  };
}

/** Registers the `update-pill` widget and Update & Hot-Restart `@imp/doors` gate. */
export function createBarUpdateController(
  host: BarHostAdapter,
  helpers: BarDomHelpers,
  openAnchoredBarMenu: (anchor: HTMLElement, ariaLabel: string, items: MenuItemConfig[]) => void,
): BarUpdateController {
  let activeUpdatePopup: ImpPopup | null = null;

  const updateAndRestartDoor = OneWay<
    void,
    { ok: boolean; restarting?: boolean; error?: string; logs?: string[] }
  >({
    id: 'bar.update_restart',
    label: 'Update & Hot Restart',
    capabilities: ['shell'],
    confirm: () => {
      const u = host.getPluginBarData?.()?.updateStatus;
      return {
        title: 'Confirm One-Way Action: Update & Hot Restart',
        summary: `Runs [upgrade].apply_cmd for ${u?.latest || 'latest'} and restarts the UI server, interrupting active HTTP/SSE connections.`,
        actionLabel: 'Confirm Update & Restart',
        tone: 'warn',
        capabilities: ['shell'],
      };
    },
    run: async () => {
      const data = host.getPluginBarData?.();
      if (!data) return { ok: false, error: 'Plugin bar data unavailable' };
      return data.applyUpgrade();
    },
  });

  const hotRestartDoor = OneWay<
    void,
    { ok: boolean; restarting?: boolean; error?: string; logs?: string[] }
  >({
    id: 'bar.hot_restart',
    label: 'Hot Restart UI Server',
    capabilities: ['shell'],
    confirm: {
      title: 'Confirm One-Way Action: Hot Restart UI Server',
      summary:
        'Restarts the UI server on the current/updated binary and reloads connected browsers (preserving supervised swarm agents).',
      actionLabel: 'Confirm Hot Restart',
      tone: 'warn',
      capabilities: ['shell'],
    },
    run: async () => {
      const data = host.getPluginBarData?.();
      if (!data) return { ok: false, error: 'Plugin bar data unavailable' };
      return data.restartServer();
    },
  });

  const hotReloadFrontendDoor = TwoWay<void, void>({
    id: 'bar.hot_reload_frontend',
    label: 'Hot Reload Frontend',
    run: async () => {
      await host.getPluginBarData?.()?.hotReloadFrontend();
    },
  });

  const DISMISSED_KEYS_STORAGE = 'imp.dismissedUpdateKeys';
  const dismissedKeys = new Set<string>();
  try {
    const raw = window.sessionStorage?.getItem(DISMISSED_KEYS_STORAGE);
    if (raw) {
      const parsed = JSON.parse(raw) as unknown;
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          if (typeof item === 'string' && item) dismissedKeys.add(item);
        }
      }
    }
  } catch {
    // Ignore sessionStorage errors in restricted frames.
  }

  function persistDismissedKeys(): void {
    try {
      window.sessionStorage?.setItem(
        DISMISSED_KEYS_STORAGE,
        JSON.stringify(Array.from(dismissedKeys).slice(-16)),
      );
    } catch {
      // Ignore sessionStorage errors.
    }
  }

  function dismissPillKey(key: string): void {
    if (!key) return;
    dismissedKeys.add(key);
    persistDismissedKeys();
  }

  function clearDismissedKeys(): void {
    dismissedKeys.clear();
    try {
      window.sessionStorage?.removeItem(DISMISSED_KEYS_STORAGE);
    } catch {
      // Ignore sessionStorage errors.
    }
  }

  const checkUpdatesDoor = TwoWay<void, void>({
    id: 'bar.check_updates',
    label: 'Check for Updates',
    run: async () => {
      clearDismissedKeys();
      await host.getPluginBarData?.()?.checkForUpdates();
      syncFloatingUpdatePill();
    },
  });

  async function checkForUpdates(): Promise<void> {
    await propose(checkUpdatesDoor, undefined);
  }

  function closeActiveUpdatePopup(): void {
    const popup = activeUpdatePopup;
    activeUpdatePopup = null;
    if (popup && popup.isConnected) {
      popup.close();
      if (popup.isConnected) popup.remove();
    }
  }

  function openUpdateDialog(
    opts: { mode?: UpdateDialogMode; view?: UpdateDialogView; anchor?: HTMLElement } = {},
  ): void {
    closeActiveUpdatePopup();

    let mode: UpdateDialogMode = opts.mode || 'inspect';
    const view: UpdateDialogView = opts.view || 'update';
    const anchor =
      opts.anchor ||
      document.getElementById(view === 'info' ? 'infoBtn' : 'impUpdatePill') ||
      undefined;
    const body = host.el('div', {
      class: 'w-update-dialog',
      'data-update-dialog': '1',
      ...(view === 'info' ? { 'data-info-dialog': '1' } : {}),
    });
    const kvHost = host.el('div', {});
    const bannerHost = host.el('div', {});
    const logHost = host.el('div', {});
    const actionsHost = host.el('div', { class: 'w-update-actions' });
    body.append(kvHost, bannerHost, logHost, actionsHost);

    const streamEl = createStreamLog<string>({
      mono: true,
      emptyText: '',
      entries: [],
    });
    streamEl.style.maxHeight = '160px';
    streamEl.setAttribute('data-update-stream', '1');
    logHost.className = 'w-update-log-box';
    logHost.hidden = true;
    logHost.appendChild(streamEl);

    let lastError = '';
    let localBusyStartedAtMs: number | null = null;
    let elapsedTimerId: number | null = null;

    const UPGRADE_STAGES: Array<{ id: string; label: string }> = [
      { id: 'syncing', label: 'Sync' },
      { id: 'building', label: 'Build' },
      { id: 'staging', label: 'Stage' },
      { id: 'restarting', label: 'Restart' },
    ];

    const formatElapsed = (startedAtMs: number): string => {
      const secs = Math.max(0, Math.floor((Date.now() - startedAtMs) / 1000));
      if (secs < 60) return `${secs}s`;
      const m = Math.floor(secs / 60);
      const s = secs % 60;
      return `${m}m ${String(s).padStart(2, '0')}s`;
    };

    const stopElapsedTimer = (): void => {
      if (elapsedTimerId !== null) {
        window.clearInterval(elapsedTimerId);
        elapsedTimerId = null;
      }
    };

    const refreshElapsedNodes = (startedAtMs: number): void => {
      const txt = formatElapsed(startedAtMs);
      body.querySelectorAll<HTMLElement>('[data-update-elapsed]').forEach((el) => {
        if (el.textContent !== txt) el.textContent = txt;
      });
    };

    const syncElapsedTimer = (busy: boolean, startedAtMs: number | null): void => {
      if (!busy) {
        localBusyStartedAtMs = null;
        stopElapsedTimer();
        return;
      }
      const anchorMs =
        startedAtMs && startedAtMs > 0
          ? startedAtMs
          : (localBusyStartedAtMs = localBusyStartedAtMs || Date.now());
      refreshElapsedNodes(anchorMs);
      if (elapsedTimerId === null) {
        elapsedTimerId = window.setInterval(() => {
          if (!activeUpdatePopup || !activeUpdatePopup.isConnected) {
            stopElapsedTimer();
            return;
          }
          const curData = host.getPluginBarData?.();
          const curStart = curData?.updateStatus?.started_at_ms || localBusyStartedAtMs || Date.now();
          refreshElapsedNodes(curStart);
        }, 1000);
      }
    };

    const openConfigSection = (section: string): void => {
      closeActiveUpdatePopup();
      if (host.openSettingsSection) {
        void host.openSettingsSection(section);
      } else {
        void host.openSettings?.();
      }
    };

    const mkDialogBtn = (
      label: string,
      btnOpts: {
        variant?: ButtonVariant;
        action?: string;
        title?: string;
        disabled?: boolean;
        autofocus?: boolean;
        onClick: () => void;
      },
    ): HTMLElement => {
      const b = createButton({
        label,
        variant: btnOpts.variant || 'outlined',
        size: 'sm',
        disabled: Boolean(btnOpts.disabled),
        onClick: () => btnOpts.onClick(),
      });
      const targetBtn = b.buttonElement || b;
      if (btnOpts.action) targetBtn.setAttribute('data-action', btnOpts.action);
      if (btnOpts.title) targetBtn.setAttribute('title', btnOpts.title);
      if (btnOpts.autofocus) targetBtn.setAttribute('autofocus', 'autofocus');
      return b;
    };

    const syncStreamLog = (): void => {
      const liveData = host.getPluginBarData?.();
      const localLogs = liveData?.upgradeLogs || [];
      const serverLogs = liveData?.updateStatus?.logs || [];
      const logs = localLogs.length > 0 ? localLogs : serverLogs;
      logHost.hidden = logs.length === 0;
      if (!logHost.hidden) {
        streamEl.config = { mono: true, emptyText: '', entries: logs };
        streamEl.scrollTop = streamEl.scrollHeight;
      }
    };

    const renderDialog = (): void => {
      const liveData = host.getPluginBarData?.();
      const u = liveData?.updateStatus;
      const upgradeEnabled = Boolean(liveData?.upgradeEnabled);
      const allowRestart = liveData?.allowRestart ?? upgradeEnabled;
      const blockedReason = u?.disabled_reason || '';
      const canApply = Boolean(upgradeEnabled && u?.can_apply && !blockedReason);
      const canRestart = Boolean(allowRestart && !blockedReason);
      const busy = Boolean(
        liveData?.upgradeBusy || u?.status === 'updating' || u?.status === 'restarting',
      );
      body.dataset.mode = mode;
      body.dataset.busy = busy ? '1' : '0';

      kvHost.innerHTML = '';
      const capText = canApply
        ? 'Ready ([upgrade] enabled)'
        : !upgradeEnabled
          ? 'Disabled ([upgrade].enabled = false)'
          : blockedReason
            ? blockedReason
            : `Unavailable for "${u?.channel || 'default'}" (no [upgrade].apply_cmd)`;
      const statusLabel = busy
        ? u?.status === 'restarting' || u?.stage === 'restarting'
          ? 'Restarting…'
          : u?.stage === 'building'
            ? 'Building…'
            : u?.stage === 'staging'
              ? 'Staging…'
              : 'Updating…'
        : u?.available
          ? 'Update available'
          : u?.status === 'up_to_date'
            ? 'Up to date'
            : u?.status === 'unknown' || !u?.status
              ? 'Unknown'
              : u.status;
      const channelLabel = u?.channel || 'default';
      const primaryKv: Array<{ label: string; value: string }> = [
        { label: 'Running Version', value: u?.current || 'unstamped (local)' },
        {
          label: 'Latest Version',
          value:
            u?.latest ||
            (u?.available
              ? 'New version'
              : u?.status === 'unknown' || !u?.status
                ? 'Not checked'
                : 'Up to date'),
        },
        { label: 'Status', value: `${statusLabel} (${channelLabel})` },
      ];
      if (u?.summary) {
        primaryKv.push({ label: 'Summary', value: u.summary });
      }
      kvHost.appendChild(createDetailKV(primaryKv));

      const detailKv: Array<{ label: string; value: string }> = [
        { label: 'UI Version', value: liveData?.uiVersion || 'unknown' },
        { label: 'Boot ID', value: liveData?.bootId || 'unknown' },
      ];
      if (!busy && (!canApply || !canRestart)) {
        detailKv.push({ label: 'Server Control', value: capText });
      }
      const detailsWrap = host.el('details', {
        class: 'w-update-details',
        'data-update-details': '1',
      });
      const detailsSummary = host.el(
        'summary',
        { class: 'w-update-details-summary' },
        'Technical details',
      );
      const detailsBody = host.el('div', { class: 'w-update-details-body' });
      detailsBody.appendChild(createDetailKV(detailKv));
      detailsWrap.append(detailsSummary, detailsBody);
      kvHost.appendChild(detailsWrap);

      const upgradeConfirm =
        typeof updateAndRestartDoor.confirm === 'function'
          ? updateAndRestartDoor.confirm()
          : updateAndRestartDoor.confirm;
      const restartConfirm =
        typeof hotRestartDoor.confirm === 'function'
          ? hotRestartDoor.confirm()
          : hotRestartDoor.confirm;

      bannerHost.innerHTML = '';
      bannerHost.hidden = false;
      if (lastError) {
        bannerHost.appendChild(
          createBanner({
            tone: 'bad',
            title: 'Action failed',
            message: lastError,
          }),
        );
      } else if (busy) {
        const activeStage = u?.stage || (u?.status === 'restarting' ? 'restarting' : 'syncing');
        const isUpdateFlow =
          u?.status === 'updating' ||
          mode === 'upgrade' ||
          activeStage === 'syncing' ||
          activeStage === 'building' ||
          activeStage === 'staging';
        const stageTitle =
          u?.status === 'restarting' || activeStage === 'restarting'
            ? 'Hot-restarting UI server…'
            : activeStage === 'building'
              ? 'Rebuilding UI binaries…'
              : activeStage === 'staging'
                ? 'Staging update…'
                : activeStage === 'syncing'
                  ? 'Syncing workspace & checking update…'
                  : 'Applying update…';
        const localLogs = liveData?.upgradeLogs || [];
        const serverLogs = u?.logs || [];
        const hasLogs = localLogs.length > 0 || serverLogs.length > 0;
        const stageMsg = hasLogs
          ? 'Streaming output below — browser reloads when ready.'
          : 'Working in background — browser reloads automatically when ready.';

        const progressWrap = host.el('div', {
          class: 'w-update-progress',
          'data-update-progress': '1',
        });
        const loadingCard = createStateCard({
          state: 'loading',
          title: stageTitle,
          message: stageMsg,
        });
        const elapsedBadge = host.el(
          'span',
          {
            class: 'w-update-elapsed imp-num',
            'data-update-elapsed': '1',
          },
          '0s',
        );
        loadingCard.appendChild(elapsedBadge);
        progressWrap.appendChild(loadingCard);

        if (isUpdateFlow) {
          const activeIdx = Math.max(
            0,
            UPGRADE_STAGES.findIndex((s) => s.id === activeStage),
          );
          const stepsRow = host.el('div', {
            class: 'w-update-stages',
            role: 'list',
            'aria-label': 'Update progress stages',
          });
          UPGRADE_STAGES.forEach((step, idx) => {
            const stateCls = idx < activeIdx ? 'is-done' : idx === activeIdx ? 'is-active' : 'is-pending';
            const chip = host.el(
              'span',
              {
                class: `w-update-stage ${stateCls}`,
                role: 'listitem',
                'data-stage': step.id,
              },
              step.label,
            );
            stepsRow.appendChild(chip);
          });
          progressWrap.appendChild(stepsRow);
        }
        bannerHost.appendChild(progressWrap);
      } else if (mode === 'upgrade' && canApply) {
        bannerHost.appendChild(
          createBanner({
            tone: upgradeConfirm.tone || 'warn',
            title: upgradeConfirm.title,
            message: upgradeConfirm.summary,
          }),
        );
      } else if (mode === 'restart' && canRestart) {
        bannerHost.appendChild(
          createBanner({
            tone: restartConfirm.tone || 'warn',
            title: restartConfirm.title,
            message: restartConfirm.summary,
          }),
        );
      } else if (mode === 'upgrade' || mode === 'restart') {
        const reason = blockedReason
          ? blockedReason
          : mode === 'restart'
            ? 'In-UI server hot restart is disabled ([ui].allow_restart = false in config).'
            : !upgradeEnabled
              ? 'In-UI server update is disabled ([upgrade].enabled = false in config).'
              : `No [upgrade].apply_cmd is configured for "${u?.channel || 'default'}" builds. Configure [upgrade] in Settings or use Hot Reload for client assets.`;
        const targetSec = blockedReason ? 'upgrade' : mode === 'restart' ? 'ui' : 'upgrade';
        bannerHost.appendChild(
          createBanner({
            tone: 'info',
            title: blockedReason
              ? 'Remote Server Control Disabled'
              : mode === 'upgrade'
                ? 'In-UI Update Not Configured'
                : 'Server Hot Restart Disabled',
            message: reason,
            actionLabel: `Open [${targetSec}] in Settings`,
            onAction: () => openConfigSection(targetSec),
          }),
        );
      } else if (blockedReason) {
        bannerHost.appendChild(
          createBanner({
            tone: 'info',
            title: 'Remote Server Control Disabled',
            message: blockedReason,
            actionLabel: 'Open [upgrade] in Settings',
            onAction: () => openConfigSection('upgrade'),
          }),
        );
      } else if (u?.status === 'unknown' || !u?.status) {
        bannerHost.appendChild(
          createBanner({
            tone: 'info',
            title: 'Version status not checked',
            message: 'Click Check Again to query the latest CL or build metadata.',
          }),
        );
      } else {
        bannerHost.hidden = true;
      }

      syncElapsedTimer(busy, u?.started_at_ms ?? null);
      syncStreamLog();
      actionsHost.innerHTML = '';

      if (mode === 'upgrade' && canApply) {
        actionsHost.className = 'w-update-actions is-confirm';
        actionsHost.append(
          mkDialogBtn('Back', {
            action: 'update-back',
            disabled: busy,
            onClick: () => {
              mode = 'inspect';
              lastError = '';
              renderDialog();
            },
          }),
          mkDialogBtn(busy ? 'Updating…' : upgradeConfirm.actionLabel || 'Confirm Update & Restart', {
            variant: 'danger',
            action: 'confirm-update-restart',
            disabled: busy,
            autofocus: true,
            onClick: () => {
              // `[data-update-dialog="1"]` is the inline OneWay confirmation view derived
              // from `updateAndRestartDoor.confirm` (avoiding a stacked `<imp-confirm-gate>`).
              lastError = '';
              const p = Promise.resolve(updateAndRestartDoor.run());
              renderDialog();
              void p.then((res) => {
                if (!res?.ok && res?.error) lastError = res.error;
                if (activeUpdatePopup === popup && popup.isConnected) renderDialog();
              });
            },
          }),
        );
        return;
      }

      if (mode === 'restart' && canRestart) {
        actionsHost.className = 'w-update-actions is-confirm';
        actionsHost.append(
          mkDialogBtn('Back', {
            action: 'update-back',
            disabled: busy,
            onClick: () => {
              mode = 'inspect';
              lastError = '';
              renderDialog();
            },
          }),
          mkDialogBtn(busy ? 'Restarting…' : restartConfirm.actionLabel || 'Confirm Hot Restart', {
            variant: 'danger',
            action: 'confirm-hot-restart',
            disabled: busy,
            autofocus: true,
            onClick: () => {
              // `[data-update-dialog="1"]` is the inline OneWay confirmation view derived
              // from `hotRestartDoor.confirm` (avoiding a stacked `<imp-confirm-gate>`).
              lastError = '';
              const p = Promise.resolve(hotRestartDoor.run());
              renderDialog();
              void p.then((res) => {
                if (!res?.ok && res?.error) lastError = res.error;
                if (activeUpdatePopup === popup && popup.isConnected) renderDialog();
              });
            },
          }),
        );
        return;
      }

      if (busy) {
        actionsHost.className = 'w-update-actions is-confirm';
        actionsHost.append(
          mkDialogBtn('Close', {
            action: 'update-close',
            onClick: () => closeActiveUpdatePopup(),
          }),
        );
        return;
      }

      actionsHost.className = 'w-update-actions';
      const advDetails = host.el('details', {
        class: 'w-update-advanced',
        'data-update-advanced': '1',
      });
      const advSummary = host.el('summary', { class: 'w-update-adv-toggle' }, 'Advanced');
      const advPanel = host.el('div', { class: 'w-update-adv-panel' });

      const addAdvItem = (
        label: string,
        itemOpts: { action: string; onClick: () => void },
      ): void => {
        const item = host.el(
          'button',
          {
            type: 'button',
            class: 'w-update-adv-item',
            'data-action': itemOpts.action,
          },
          label,
        );
        item.addEventListener('click', () => itemOpts.onClick());
        advPanel.appendChild(item);
      };

      const checkHandler = (): void => {
        lastError = '';
        void propose(checkUpdatesDoor, undefined).finally(() => {
          if (activeUpdatePopup === popup && popup.isConnected) renderDialog();
        });
      };

      if (canApply) {
        addAdvItem('Check for Updates', { action: 'update-check', onClick: checkHandler });
      } else if (mode !== 'upgrade') {
        addAdvItem('Update & Hot Restart (setup)…', {
          action: 'update-apply',
          onClick: () => {
            mode = 'upgrade';
            lastError = '';
            renderDialog();
          },
        });
      }
      addAdvItem('Hot Reload Frontend', {
        action: 'update-hot-reload',
        onClick: () => {
          closeActiveUpdatePopup();
          void propose(hotReloadFrontendDoor, undefined);
        },
      });
      addAdvItem('Hot Restart UI Server…', {
        action: 'update-hot-restart',
        onClick: () => {
          mode = 'restart';
          lastError = '';
          renderDialog();
        },
      });
      const bannerShowsSettingsCta =
        !lastError &&
        ((mode === 'upgrade' && !canApply) ||
          (mode === 'restart' && !canRestart) ||
          Boolean(blockedReason));
      if (!bannerShowsSettingsCta && (!canApply || !upgradeEnabled || !canRestart)) {
        const targetSec = !allowRestart && upgradeEnabled ? 'ui' : 'upgrade';
        addAdvItem(`Open [${targetSec}] Settings`, {
          action: 'open-upgrade-settings',
          onClick: () => openConfigSection(targetSec),
        });
      }
      if (view === 'info') {
        addAdvItem('Getting Started', {
          action: 'open-onboarding',
          onClick: () => {
            closeActiveUpdatePopup();
            window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: {} }));
          },
        });
      }
      advDetails.append(advSummary, advPanel);

      const primaryWrap = host.el('div', { class: 'w-update-actions-primary' });
      if (canApply) {
        primaryWrap.append(
          mkDialogBtn('Update & Restart…', {
            variant: 'filled',
            action: 'update-apply',
            onClick: () => {
              mode = 'upgrade';
              lastError = '';
              renderDialog();
            },
          }),
        );
      } else {
        primaryWrap.append(
          mkDialogBtn('Check for Updates', {
            variant: 'filled',
            action: 'update-check',
            onClick: checkHandler,
          }),
        );
      }
      actionsHost.append(advDetails, primaryWrap);
    };

    const onUpdateEv = (): void => {
      if (!activeUpdatePopup || !activeUpdatePopup.isConnected) {
        cleanupListeners();
        return;
      }
      renderDialog();
    };
    const onLogEv = (): void => {
      if (!activeUpdatePopup || !activeUpdatePopup.isConnected) {
        cleanupListeners();
        return;
      }
      syncStreamLog();
    };
    const onFailedEv = (ev: Event): void => {
      if (!activeUpdatePopup || !activeUpdatePopup.isConnected) {
        cleanupListeners();
        return;
      }
      const err = (ev as CustomEvent<{ error?: string }>).detail?.error;
      if (err) lastError = err;
      renderDialog();
    };
    const cleanupListeners = (): void => {
      stopElapsedTimer();
      window.removeEventListener('imp-update-status', onUpdateEv);
      window.removeEventListener('imp-upgrade-log', onLogEv);
      window.removeEventListener('imp-upgrade-done', onUpdateEv);
      window.removeEventListener('imp-upgrade-failed', onFailedEv);
    };

    window.addEventListener('imp-update-status', onUpdateEv);
    window.addEventListener('imp-upgrade-log', onLogEv);
    window.addEventListener('imp-upgrade-done', onUpdateEv);
    window.addEventListener('imp-upgrade-failed', onFailedEv);

    const popup = createPopup({
      title: view === 'info' ? 'Impromptu Info' : 'Update & Hot Restart',
      anchor,
      className: 'w-update-popup',
      restoreFocus: true,
      content: body,
      onClose: () => {
        cleanupListeners();
        if (activeUpdatePopup === popup) activeUpdatePopup = null;
        if (popup.isConnected) popup.remove();
      },
    });
    activeUpdatePopup = popup;
    renderDialog();
    document.body.appendChild(popup);
    popup.open();
  }

  function openUpdateMenu(anchor: HTMLElement): void {
    const data = host.getPluginBarData?.();
    const u = data?.updateStatus;
    const upgradeEnabled = Boolean(data?.upgradeEnabled);
    const allowRestart = data?.allowRestart ?? upgradeEnabled;
    const blockedReason = u?.disabled_reason || '';
    const canApply = Boolean(upgradeEnabled && u?.can_apply && !blockedReason);
    const canRestart = Boolean(allowRestart && !blockedReason);
    const verSummary = u?.latest
      ? `${u.current || 'Current'} → ${u.latest}`
      : 'Update & Restart Details…';

    const items: MenuItemConfig[] = [
      {
        id: 'update-details',
        label: verSummary,
        icon: 'info',
        onSelect: () => openUpdateDialog({ mode: 'inspect', anchor }),
      },
      {
        id: 'update-and-restart',
        label: canApply ? 'Update & Hot Restart…' : 'Update & Hot Restart (setup)…',
        icon: 'update',
        attrs: { 'data-section-top': '1', 'data-action': 'menu-update-restart' },
        onSelect: () => openUpdateDialog({ mode: 'upgrade', anchor }),
      },
      {
        id: 'hot-restart-server',
        label: canRestart ? 'Hot Restart UI Server…' : 'Hot Restart Server (setup)…',
        icon: 'refresh',
        attrs: { 'data-action': 'menu-hot-restart' },
        onSelect: () => openUpdateDialog({ mode: 'restart', anchor }),
      },
      {
        id: 'hot-reload-frontend',
        label: 'Hot Reload Frontend',
        icon: 'refresh',
        attrs: { 'data-action': 'menu-hot-reload' },
        onSelect: () => {
          void propose(hotReloadFrontendDoor, undefined);
        },
      },
      {
        id: 'check-updates',
        label: 'Check for Updates',
        icon: 'search',
        attrs: { 'data-section-top': '1', 'data-action': 'menu-check-updates' },
        onSelect: () => {
          void propose(checkUpdatesDoor, undefined);
        },
      },
    ];
    openAnchoredBarMenu(anchor, 'Update and hot-restart options', items);
  }

  function syncFloatBottomOffset(hostEl: HTMLElement): void {
    if (hostEl.hidden) {
      hostEl.style.removeProperty('--imp-update-float-bottom');
      return;
    }
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const hdr = document.querySelector('header');
    const hdrBottom = hdr ? hdr.getBoundingClientRect().bottom : 48;
    const pillRect = hostEl.querySelector('.w-update-pill-float')?.getBoundingClientRect();
    const pillHeight = pillRect && pillRect.height > 0 ? pillRect.height : 34;
    const pillWidth = pillRect && pillRect.width > 0 ? pillRect.width : Math.min(360, Math.max(120, vw - 24));
    const bandLeft = (vw - pillWidth) / 2 - 8;
    const bandRight = (vw + pillWidth) / 2 + 8;

    const vv = window.visualViewport;
    const kbInset = vv ? Math.max(0, Math.round(vh - (vv.offsetTop + vv.height))) : 0;
    let minBottom = kbInset > 40 ? kbInset + 10 : 16;

    const obstacles = document.querySelectorAll<HTMLElement>(
      '.app > footer, .w-onboarding-dock, .w-onboarding-nudge, #stage .imp-feed-composer-dock, #stage .w-conv-composer-wrap, #stage .imp-composer, #stage .w-slack-live-strip, #floatingLayer [data-mobile-omni="1"] .w-omni',
    );
    obstacles.forEach((el) => {
      if (el.hidden || getComputedStyle(el).display === 'none') return;
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return;
      if (r.right > bandLeft && r.left < bandRight && r.top < vh && r.bottom > vh - 160) {
        minBottom = Math.max(minBottom, Math.ceil(vh - r.top) + 10);
      }
    });

    const maxBottom = Math.max(16, Math.floor(vh - hdrBottom - pillHeight - 8));
    const finalBottom = Math.min(minBottom, maxBottom);
    if (finalBottom > 16) {
      hostEl.style.setProperty('--imp-update-float-bottom', `${finalBottom}px`);
    } else {
      hostEl.style.removeProperty('--imp-update-float-bottom');
    }
  }

  function resolveUpdatePillState(): {
    u: NonNullable<ReturnType<NonNullable<BarHostAdapter['getPluginBarData']>>>['updateStatus'];
    upgradeEnabled: boolean;
    busy: boolean;
    pendingReloadKey: string | null;
    pendingReloadSummary: string | null;
    hasUpdate: boolean;
    pillKey: string;
  } {
    const data = host.getPluginBarData?.();
    const u = data?.updateStatus || null;
    const upgradeEnabled = Boolean(data?.upgradeEnabled);
    const busy = Boolean(data?.upgradeBusy || u?.status === 'updating' || u?.status === 'restarting');
    const pendingReloadKey = data?.pendingReloadKey || null;
    const pendingReloadSummary = data?.pendingReloadSummary || null;
    const hasUpdate = Boolean(pendingReloadKey || busy || u?.available);
    const pillKey = pendingReloadKey
      ? `reload:${pendingReloadKey}`
      : u?.available
        ? `upd:${u.latest || ''}|${u.channel || ''}`
        : '';
    return {
      u,
      upgradeEnabled,
      busy,
      pendingReloadKey,
      pendingReloadSummary,
      hasUpdate,
      pillKey,
    };
  }

  function renderPillDomInto(container: HTMLElement, opts: { floating: boolean }): void {
    const st = resolveUpdatePillState();
    const isDismissed = Boolean(!st.busy && st.pillKey && dismissedKeys.has(st.pillKey));
    if (!st.hasUpdate || isDismissed) {
      const existingWrap = container.querySelector('.w-update-pill-float') as HTMLElement | null;
      if (opts.floating && existingWrap && !container.hidden) {
        if (existingWrap.dataset.motionLeaving !== '1') {
          void animateDismiss(existingWrap, 'toast', () => {
            container.hidden = true;
            syncFloatBottomOffset(container);
          });
        }
      } else {
        container.hidden = true;
        if (opts.floating) syncFloatBottomOffset(container);
        if (!opts.floating) container.innerHTML = '';
      }
      return;
    }

    const wasHidden = container.hidden || !container.isConnected;
    if (opts.floating && !container.isConnected && document.body) {
      (document.getElementById('floatingLayer') || document.body).appendChild(container);
    }
    container.hidden = false;
    if (opts.floating) {
      syncFloatBottomOffset(container);
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => syncFloatBottomOffset(container));
      }
    }

    let wrap = container.querySelector('.w-update-pill-float') as HTMLElement | null;
    if (!wrap) {
      wrap = host.el('div', {
        class: 'w-update-pill-float',
        role: 'status',
        'aria-live': 'polite',
      });
      const createdPill = host.el('button', {
        id: 'impUpdatePill',
        type: 'button',
        class: 'w-update-pill',
      });
      const iconSpan = host.el('span', { class: 'w-update-pill-icon', 'aria-hidden': 'true' });
      iconSpan.appendChild(createIcon('update', 15));
      const labelSpan = host.el('span', { class: 'w-update-pill-label' }, '');
      const verSpan = host.el('span', { class: 'w-update-pill-ver' }, '');
      const dotSpan = host.el('span', { class: 'w-update-pill-dot', 'aria-hidden': 'true' });
      createdPill.append(iconSpan, labelSpan, verSpan, dotSpan);

      const dismissBtn = host.el(
        'button',
        {
          type: 'button',
          class: 'w-update-pill-dismiss',
          'data-action': 'dismiss-update-pill',
          'aria-label': 'Dismiss update notification',
          title: 'Dismiss',
        },
        '×',
      );
      wrap.append(createdPill, dismissBtn);
      container.innerHTML = '';
      container.appendChild(wrap);
    } else if (wrap.dataset.motionLeaving === '1') {
      cancelMotion(wrap);
    }

    const pillBtn = wrap.querySelector('#impUpdatePill') as HTMLButtonElement | null;
    const dismissBtn = wrap.querySelector('.w-update-pill-dismiss') as HTMLButtonElement | null;
    if (!pillBtn) return;

    const iconSpan = pillBtn.querySelector('.w-update-pill-icon') as HTMLElement | null;
    const labelSpan = pillBtn.querySelector('.w-update-pill-label') as HTMLElement | null;
    const verSpan = pillBtn.querySelector('.w-update-pill-ver') as HTMLElement | null;
    const shortVer = st.u?.latest || '';
    const canApplyUpgrade = Boolean(st.upgradeEnabled && st.u?.can_apply && !st.pendingReloadKey);
    const wantIcon = st.busy ? 'loading' : 'update';
    if (iconSpan && iconSpan.dataset.icon !== wantIcon) {
      iconSpan.dataset.icon = wantIcon;
      iconSpan.replaceChildren(createIcon(wantIcon, 15));
    }

    if (st.busy) {
      pillBtn.disabled = false;
      pillBtn.setAttribute('aria-busy', 'true');
      pillBtn.dataset.busy = '1';
      const busyTxt =
        st.u?.status === 'restarting' || st.u?.stage === 'restarting'
          ? 'Restarting…'
          : st.u?.stage === 'building'
            ? 'Building…'
            : st.u?.stage === 'staging'
              ? 'Staging…'
              : 'Updating…';
      if (labelSpan) labelSpan.textContent = busyTxt;
      if (verSpan) {
        verSpan.textContent = shortVer;
        verSpan.hidden = !shortVer;
      }
      if (dismissBtn) dismissBtn.hidden = true;
      pillBtn.title = `${busyTxt} Tap to view progress`;
      pillBtn.setAttribute('aria-label', `${busyTxt} Tap to view progress`);
      pillBtn.onclick = () => {
        openUpdateDialog({ mode: 'inspect', anchor: pillBtn });
      };
      if (wasHidden && opts.floating) animateEnter(wrap, 'toast');
      return;
    }

    pillBtn.removeAttribute('aria-busy');
    delete pillBtn.dataset.busy;

    pillBtn.disabled = false;
    if (dismissBtn) {
      dismissBtn.hidden = false;
      dismissBtn.onmousedown = (ev: MouseEvent) => {
        ev.preventDefault();
      };
      dismissBtn.onclick = (ev: MouseEvent) => {
        ev.stopPropagation();
        dismissPillKey(st.pillKey);
        if (wrap && wrap.dataset.motionLeaving !== '1') {
          void animateDismiss(wrap, 'toast', () => {
            container.hidden = true;
            if (opts.floating) syncFloatBottomOffset(container);
          });
        } else {
          container.hidden = true;
          if (opts.floating) syncFloatBottomOffset(container);
        }
      };
    }

    if (st.pendingReloadKey) {
      if (labelSpan) labelSpan.textContent = 'Update ready';
      if (verSpan) {
        verSpan.textContent = 'Tap to refresh';
        verSpan.hidden = false;
      }
      const tip = st.pendingReloadSummary || 'Frontend updated — tap to refresh now';
      pillBtn.title = tip;
      pillBtn.setAttribute('aria-label', tip);
    } else {
      if (labelSpan) labelSpan.textContent = 'Update available';
      if (verSpan) {
        verSpan.textContent = shortVer;
        verSpan.hidden = !shortVer;
      }
      const summary = st.u?.summary ? ` — ${st.u.summary}` : '';
      const actionHint = canApplyUpgrade ? 'Tap to update & restart.' : 'Tap to refresh.';
      const tip = `Update available${shortVer ? `: ${shortVer}` : ''} (${st.u?.channel || 'default'})${summary}. ${actionHint}`;
      pillBtn.title = tip;
      pillBtn.setAttribute('aria-label', tip);
    }

    pillBtn.onclick = () => {
      if (!canApplyUpgrade) {
        dismissPillKey(st.pillKey);
        pillBtn.disabled = true;
        if (labelSpan) labelSpan.textContent = 'Refreshing…';
        if (host.hardRefresh) {
          void host.hardRefresh().finally(() => {
            if (pillBtn.isConnected) syncFloatingUpdatePill();
          });
        } else {
          location.reload();
        }
        return;
      }
      openUpdateDialog({ mode: 'upgrade', anchor: pillBtn });
    };

    if (wasHidden && opts.floating) {
      animateEnter(wrap, 'toast');
    }
  }

  let floatingHostEl: HTMLElement | null = null;

  function syncInfoButton(btn: HTMLButtonElement): void {
    const st = resolveUpdatePillState();
    btn.dataset.updateAvailable = st.hasUpdate ? '1' : '0';
    const cur = st.u?.current;
    const lat = st.u?.latest;
    const tip =
      cur || lat
        ? `Impromptu Info · Running: ${cur || 'local'}${lat ? ` · Latest: ${lat}` : ''}`
        : 'Impromptu Info';
    if (btn.title !== tip) btn.title = tip;
  }

  function syncAllInfoButtons(): void {
    if (typeof document === 'undefined') return;
    document.querySelectorAll<HTMLButtonElement>('button.w-info-btn').forEach(syncInfoButton);
  }

  function syncFloatingUpdatePill(): void {
    syncAllInfoButtons();
    if (typeof document === 'undefined' || !document.body) return;
    const layerSlot = document.querySelector<HTMLElement>('#floatingLayer [data-widget-kind="update-pill"]');
    if (layerSlot) {
      if (floatingHostEl && floatingHostEl !== layerSlot && floatingHostEl.isConnected) {
        floatingHostEl.remove();
      }
      layerSlot.id = 'impFloatingUpdateHost';
      layerSlot.classList.add('w-update-pill-float-host');
      floatingHostEl = layerSlot;
    } else if (!floatingHostEl || !floatingHostEl.isConnected) {
      const existing = document.getElementById('impFloatingUpdateHost');
      const created = host.el('div', {
        id: 'impFloatingUpdateHost',
        class: 'tmux-floating-widget w-update-pill-float-host',
        'data-widget-kind': 'update-pill',
        'data-floating-id': 'update-pill',
        'data-dock': 'bottom',
        'data-preserve-dom': 'update-pill',
      });
      created.hidden = true;
      floatingHostEl = existing || created;
    }
    const st = resolveUpdatePillState();
    const isDismissed = Boolean(!st.busy && st.pillKey && dismissedKeys.has(st.pillKey));
    if (!floatingHostEl.isConnected && (!st.hasUpdate || isDismissed)) {
      return;
    }
    renderPillDomInto(floatingHostEl, { floating: true });
  }

  function renderUpdatePillInto(body: HTMLElement): void {
    if (body.closest('header')) {
      body.hidden = true;
      body.innerHTML = '';
      return;
    }
    if (body.closest('#floatingLayer')) {
      body.id = 'impFloatingUpdateHost';
      body.classList.add('w-update-pill-float-host');
      floatingHostEl = body;
      renderPillDomInto(body, { floating: true });
      return;
    }
    renderPillDomInto(body, { floating: false });
  }

  if (typeof window !== 'undefined') {
    const onStateOrResize = (): void => {
      syncFloatingUpdatePill();
    };
    window.addEventListener('imp-update-status', onStateOrResize);
    window.addEventListener('imp-store-state', onStateOrResize);
    window.addEventListener('imp-upgrade-done', onStateOrResize);
    window.addEventListener('imp-upgrade-failed', onStateOrResize);
    const syncOffsetIfVisible = (): void => {
      if (floatingHostEl && !floatingHostEl.hidden) {
        syncFloatBottomOffset(floatingHostEl);
      }
    };
    window.addEventListener('resize', syncOffsetIfVisible);
    window.visualViewport?.addEventListener('resize', syncOffsetIfVisible);
  }

  helpers.registerBarWidget(
    'update-pill',
    'Update Pill',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement) => {
      body.dataset.preserveDom = 'update-pill';
      renderUpdatePillInto(body);
    },
  );

  return {
    openUpdateDialog,
    openUpdateMenu,
    renderUpdatePillInto,
    syncFloatingUpdatePill,
    syncInfoButton,
    checkForUpdates,
    doors: {
      updateAndRestart: updateAndRestartDoor,
      hotRestart: hotRestartDoor,
      hotReloadFrontend: hotReloadFrontendDoor,
      checkUpdates: checkUpdatesDoor,
    },
  };
}
