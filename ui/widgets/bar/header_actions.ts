import {createButton, createIcon, createIconSvg} from '@imp/components';
import {animateIconAction} from '@imp/motion';
import type {BarDomHelpers} from './shared';
import type {BarHostAdapter} from './types';
import type {BarUpdateController} from './update_dialog';
import type {WindowBarController} from './window_bar';

/** Build a 15px bar SVG icon. */
export function barIconSvg(paths: readonly string[]): SVGSVGElement {
  return createIconSvg(paths, { size: 15 });
}

/** Controller returned by `createHeaderActionsController`. */
export interface HeaderActionsController {
  mountRollup: (
    container: HTMLElement,
    items: ImpBarRollupItem[],
    ctx: TmuxWidgetContext,
    opts?: { preserveDom?: boolean },
  ) => void;
  refreshHeaderActions: () => void;
}

/** Registers topbar action widgets (`tmux-cmd`, `refresh`, `plugin-controls`, `mobile-feedback`, `pet-pill`, `header-actions`). */
export function createHeaderActionsController(
  host: BarHostAdapter,
  helpers: BarDomHelpers,
  updateCtrl: BarUpdateController,
  windowBarCtrl: WindowBarController,
): HeaderActionsController {
  function keepOnlyChild(body: HTMLElement, keep: Element): void {
    if (keep.parentElement !== body || body.childElementCount <= 1) return;
    for (const ch of Array.from(body.children)) {
      if (ch !== keep) ch.remove();
    }
  }

  function mountRollup(
    container: HTMLElement,
    items: ImpBarRollupItem[],
    ctx: TmuxWidgetContext,
    opts?: { preserveDom?: boolean },
  ): void {
    const preserve = opts?.preserveDom !== false;
    const deduped: ImpBarRollupItem[] = [];
    const keep = new Set<string>();
    for (const it of items) {
      if (!it || !it.kind) continue;
      const key = `${it.id || it.kind}:${it.kind}`;
      if (keep.has(key)) continue;
      keep.add(key);
      deduped.push(it);
    }
    const seen = new Set<string>();
    for (const ch of Array.from(container.children) as HTMLElement[]) {
      const key = `${ch.dataset.slotId || ''}:${ch.dataset.widgetKind || ''}`;
      if (!ch.classList.contains('w-rollup-slot') || !keep.has(key) || seen.has(key)) {
        ch.remove();
      } else {
        seen.add(key);
      }
    }

    for (let idx = 0; idx < deduped.length; idx++) {
      const item = deduped[idx];
      const slotId = item.id || item.kind;
      let slot = Array.from(container.children).find(
        (el): el is HTMLElement =>
          el instanceof HTMLElement &&
          el.classList.contains('w-rollup-slot') &&
          el.dataset.slotId === slotId &&
          el.dataset.widgetKind === item.kind,
      );
      if (!slot) {
        slot = host.el('div', {
          class: `w-rollup-slot${item.className ? ` ${item.className}` : ''}`,
          'data-slot-id': slotId,
          'data-widget-kind': item.kind,
        });
      } else {
        slot.className = `w-rollup-slot${item.className ? ` ${item.className}` : ''}`;
      }
      const expectedAt = container.children[idx] || null;
      if (expectedAt !== slot) {
        container.insertBefore(slot, expectedAt);
      }
      const slotEl = slot;

      const pane: TmuxPane = {
        id: slotId,
        title: item.title || item.kind,
        kind: item.kind,
        spec: item.spec || {},
      };
      if (!preserve || slotEl.dataset.preserveDom !== item.kind) {
        slotEl.innerHTML = '';
      }
      host.mountWidget?.(slotEl, pane, ctx, pane);
    }
  }

  helpers.registerBarWidget(
    'tmux-cmd',
    'tmux Command',
    { preserveDom: true },
    (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      const primary = pane.spec?.primary === true;
      const existingForm = body.querySelector('form.w-tmux-cmd') as HTMLFormElement | null;
      if (existingForm) {
        keepOnlyChild(body, existingForm);
        if (primary) {
          existingForm.id = 'cmdForm';
          const existingIn = existingForm.querySelector('input');
          if (existingIn) existingIn.id = 'cmdInput';
        }
        body.dataset.preserveDom = 'tmux-cmd';
        return;
      }

      body.dataset.preserveDom = 'tmux-cmd';
      body.innerHTML = '';
      const form = host.el('form', {
        class: 'cmd-form w-tmux-cmd',
        'data-widget': 'tmux-cmd',
        ...(primary ? { id: 'cmdForm' } : {}),
      });
      const input = host.el('input', {
        type: 'text',
        placeholder: ': split-window -h',
        'aria-label': 'tmux command',
        ...(primary ? { id: 'cmdInput' } : {}),
      });
      const runBtn = createButton({ label: 'Run', type: 'submit', variant: 'tonal', size: 'sm' });
      form.onsubmit = (e: SubmitEvent) => {
        e.preventDefault();
        const val = input.value.trim();
        if (!val) return;
        input.value = '';
        if (typeof ctx.runCmd === 'function') {
          void ctx.runCmd(val);
        } else {
          void host.runCmd?.(val);
        }
      };
      form.append(input, runBtn);
      body.appendChild(form);
    },
  );

  helpers.registerBarWidget('refresh', 'Refresh Button', { preserveDom: true }, (body: HTMLElement, pane: TmuxPane) => {
    const primary = pane.spec?.primary === true;
    let btn = body.querySelector('button.w-refresh-btn') as HTMLButtonElement | null;
    body.dataset.preserveDom = 'refresh';
    if (!btn) {
      body.innerHTML = '';
      const createdBtn = host.el('button', {
        type: 'button',
        class: 'hdr-icon-btn w-refresh-btn',
        'data-widget': 'refresh',
        'data-action': 'hard-refresh',
        'aria-label': 'Hard Refresh',
        title: 'Hard Refresh (clear cache & reload)',
        ...(primary ? { id: 'hardRefreshBtn' } : {}),
      });
      createdBtn.appendChild(createIcon('refresh', 16));
      body.appendChild(createdBtn);
      btn = createdBtn;
    } else {
      keepOnlyChild(body, btn);
      if (primary) btn.id = 'hardRefreshBtn';
    }
    const targetBtn = btn;
    targetBtn.onclick = () => {
      const spinHandle = animateIconAction(targetBtn, 'refresh-spin', {
        mode: 'busy',
        minDurationMs: 320,
      });
      if (host.hardRefresh) {
        void host.hardRefresh().finally(() => {
          spinHandle.stop();
        });
      } else {
        location.reload();
      }
    };
  });

  function renderPluginControlsInto(body: HTMLElement): void {
    const data = host.getPluginBarData?.();
    const pluginLayouts = data?.pluginLayouts || [];
    const openable = data?.openableWidgets || [];
    const hasControls = pluginLayouts.length > 0 || openable.length > 0;
    body.hidden = !hasControls;
    if (!hasControls) {
      body.innerHTML = '';
      return;
    }

    let lSel = body.querySelector('#impPluginLayoutSelect') as HTMLSelectElement | null;
    if (pluginLayouts.length) {
      if (!lSel) {
        const createdLSel = host.el('select', {
          id: 'impPluginLayoutSelect',
          title: 'Switch plugin workspace layout',
          'aria-label': 'Switch plugin workspace layout',
        });
        createdLSel.onchange = async () => {
          const id = createdLSel.value;
          if (id) await host.getPluginBarData?.()?.applyLayout(id);
        };
        body.prepend(createdLSel);
        lSel = createdLSel;
      }
      const prev = lSel.value;
      lSel.innerHTML = '';
      lSel.appendChild(host.el('option', { value: 'default' }, 'Layout: default'));
      for (const l of pluginLayouts) {
        lSel.appendChild(host.el('option', { value: l.id }, `Layout: ${l.plugin}:${l.name}`));
      }
      if (prev && Array.from(lSel.options).some((o) => o.value === prev)) lSel.value = prev;
    } else if (lSel) {
      lSel.remove();
    }

    let wSel = body.querySelector('#impPluginWidgetSelect') as HTMLSelectElement | null;
    if (openable.length) {
      if (!wSel) {
        const createdWSel = host.el('select', {
          id: 'impPluginWidgetSelect',
          title: 'Open plugin widget pane',
          'aria-label': 'Open plugin widget pane',
        });
        createdWSel.onchange = () => {
          const kind = createdWSel.value;
          createdWSel.value = '';
          if (kind) void host.getPluginBarData?.()?.openWidget(kind);
        };
        body.appendChild(createdWSel);
        wSel = createdWSel;
      }
      wSel.innerHTML = '';
      wSel.appendChild(host.el('option', { value: '' }, '+ Plugin Widget'));
      for (const w of openable) {
        wSel.appendChild(host.el('option', { value: w.kind }, `${w.title || w.kind} (${w.plugin})`));
      }
    } else if (wSel) {
      wSel.remove();
    }
  }

  helpers.registerBarWidget(
    'plugin-controls',
    'Plugin Controls',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement) => {
      body.dataset.preserveDom = 'plugin-controls';
      renderPluginControlsInto(body);
    },
  );

  function refreshHeaderActions(): void {
    document
      .querySelectorAll<HTMLElement>('.w-header-actions > .w-rollup-slot[data-widget-kind="plugin-controls"]')
      .forEach((slot) => renderPluginControlsInto(slot));
    document
      .querySelectorAll<HTMLElement>('.w-header-actions > .w-rollup-slot[data-widget-kind="update-pill"]')
      .forEach((slot) => updateCtrl.renderUpdatePillInto(slot));
    document
      .querySelectorAll<HTMLButtonElement>('button.w-info-btn')
      .forEach((btn) => updateCtrl.syncInfoButton(btn));
    updateCtrl.syncFloatingUpdatePill();
  }

  let latestHeaderCtx: TmuxWidgetContext | null = null;

  function resolveActiveWindowRef(explicitWin?: TmuxWindowRef | null): TmuxWindowRef | null {
    if (explicitWin) return explicitWin;
    if (latestHeaderCtx?.win) return latestHeaderCtx.win;
    const tmuxRoot = host.getTmuxState?.()?.state as
      | { active_session?: string; sessions?: TmuxSessionRef[] }
      | undefined;
    const sess =
      latestHeaderCtx?.sess ||
      tmuxRoot?.sessions?.find((s) => s.id === tmuxRoot?.active_session) ||
      tmuxRoot?.sessions?.[0];
    return sess?.windows?.find((w) => w.id === sess?.active_window) || sess?.windows?.[0] || null;
  }

  function isChannelsWindowActive(win?: TmuxWindowRef | null): boolean {
    const w = resolveActiveWindowRef(win);
    if (!w) return false;
    if ((w.name || '').trim().toLowerCase() === 'channels') return true;
    return host
      .extractPanes(w.root)
      .some((p) => p.kind === 'channels' || p.kind === 'channel-feed' || p.kind === 'thread');
  }

  function isUsageWindowActive(win?: TmuxWindowRef | null): boolean {
    const w = resolveActiveWindowRef(win);
    if (!w) return false;
    if (/^usage(?:\s*&\s*quota)?$/i.test((w.name || '').trim())) return true;
    return host.extractPanes(w.root).some((p) => p.kind === 'usage-quota');
  }

  function isQuotaGuardrailsActive(win?: TmuxWindowRef | null): boolean {
    if (!isUsageWindowActive(win)) return false;
    if (typeof window !== 'undefined') {
      const sp = new URLSearchParams(window.location.search || '');
      const mode = (sp.get('mode') || '').trim().toLowerCase();
      if (mode) return mode === 'guardrails' || mode === 'slots';
      const slots = (sp.get('slots') || '').trim().toLowerCase();
      if (slots === '1' || slots === 'true' || Boolean((sp.get('slot') || '').trim())) return true;
    }
    if (typeof document !== 'undefined') {
      const selected = document.querySelector<HTMLElement>(
        '#stage [data-widget="usage-quota"] [data-tab-id][aria-selected="true"]',
      );
      const tabId = (selected?.dataset.tabId || '').trim().toLowerCase();
      if (tabId) return tabId === 'slots' || tabId === 'guardrails';
    }
    return false;
  }

  function findActiveSessionWindow(
    ctx: TmuxWidgetContext | null | undefined,
    nameRe: RegExp,
    paneKinds: readonly string[],
  ): { win: TmuxWindowRef; sessCtx: TmuxWidgetContext | null } | null {
    const tmuxRoot = host.getTmuxState?.()?.state as
      | { active_session?: string; sessions?: TmuxSessionRef[] }
      | undefined;
    const activeSess =
      ctx?.sess ||
      latestHeaderCtx?.sess ||
      tmuxRoot?.sessions?.find((s) => s.id === tmuxRoot?.active_session) ||
      tmuxRoot?.sessions?.[0];
    const wins = activeSess?.windows || [];
    const hit =
      wins.find((w) => nameRe.test((w.name || '').trim())) ||
      wins.find((w) => host.extractPanes(w.root).some((p) => paneKinds.includes(p.kind)));
    if (!hit) return null;
    const sessCtx = ctx || latestHeaderCtx || windowBarCtrl.getLatestWindowTabsCtx();
    return { win: hit, sessCtx };
  }

  function syncNavShortcutButtons(explicitWin?: TmuxWindowRef | null): void {
    if (typeof document === 'undefined') return;
    const win = resolveActiveWindowRef(explicitWin);
    const chatActive = isChannelsWindowActive(win);
    const quotaActive = isQuotaGuardrailsActive(win);
    document.querySelectorAll<HTMLButtonElement>('button.w-chat-nav-btn').forEach((btn) => {
      btn.classList.toggle('active', chatActive);
      btn.setAttribute('aria-pressed', chatActive ? 'true' : 'false');
    });
    document.querySelectorAll<HTMLButtonElement>('button.w-quota-nav-btn').forEach((btn) => {
      btn.classList.toggle('active', quotaActive);
      btn.setAttribute('aria-pressed', quotaActive ? 'true' : 'false');
    });
  }

  if (typeof window !== 'undefined') {
    const onUsageRouteChange = () => syncNavShortcutButtons();
    window.addEventListener('imp:usage-quota-state', onUsageRouteChange);
    window.addEventListener('imp:usage-quota-navigate', onUsageRouteChange);
    window.addEventListener('popstate', onUsageRouteChange);
  }

  async function navigateToChannels(ctx?: TmuxWidgetContext): Promise<void> {
    const curCtx = ctx || latestHeaderCtx || windowBarCtrl.getLatestWindowTabsCtx();
    const hit = findActiveSessionWindow(curCtx, /^channels$/i, ['channels', 'channel-feed', 'thread']);
    if (hit && hit.sessCtx) {
      if (!isChannelsWindowActive(curCtx?.win)) {
        windowBarCtrl.selectWindowOptimistic(hit.win.id, hit.sessCtx);
      }
      return;
    }
    await windowBarCtrl.activateWindowTarget('preset:channels');
  }

  async function navigateToQuotaGuardrails(ctx?: TmuxWidgetContext): Promise<void> {
    if (typeof window !== 'undefined' && window.history?.replaceState) {
      try {
        const url = new URL(window.location.href);
        const sp = url.searchParams;
        sp.set('window', 'Usage');
        for (const key of ['mode', 'slot', 'pool', 'model', 'agent', 'q', 'focus', 'pane', 'slots']) {
          sp.delete(key);
        }
        sp.set('mode', 'guardrails');
        const curHist = window.history.state;
        const nextState =
          curHist && typeof curHist === 'object'
            ? { ...(curHist as Record<string, unknown>), __impDeepLink: true }
            : { __impDeepLink: true };
        window.history.replaceState(curHist, '', `${url.pathname}?${sp.toString()}${url.hash}`);
        window.dispatchEvent(new PopStateEvent('popstate', { state: nextState }));
        window.dispatchEvent(new CustomEvent('imp:usage-quota-navigate'));
      } catch {
        // Ignore history restrictions in non-browser harnesses.
      }
    }
    const curCtx = ctx || latestHeaderCtx || windowBarCtrl.getLatestWindowTabsCtx();
    const hit = findActiveSessionWindow(curCtx, /^usage(?:\s*&\s*quota)?$/i, ['usage-quota']);
    if (hit && hit.sessCtx) {
      if (!isUsageWindowActive(curCtx?.win)) {
        windowBarCtrl.selectWindowOptimistic(hit.win.id, hit.sessCtx);
      }
      syncNavShortcutButtons(hit.win);
      return;
    }
    await windowBarCtrl.activateWindowTarget('preset:usage');
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent('imp:usage-quota-navigate'));
    }
    syncNavShortcutButtons();
  }

  helpers.registerBarWidget(
    'chat-btn',
    'Chat / Channels',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      latestHeaderCtx = ctx;
      const primary = pane.spec?.primary === true;
      let btn = body.querySelector<HTMLButtonElement>('button.w-chat-nav-btn');
      body.dataset.preserveDom = 'chat-btn';
      if (!btn) {
        body.innerHTML = '';
        const createdBtn = host.el('button', {
          type: 'button',
          class: 'hdr-icon-btn w-nav-shortcut-btn w-chat-nav-btn',
          'data-widget': 'chat-btn',
          'data-action': 'open-channels',
          'aria-label': 'Chat / Channels',
          title: 'Chat / Channels',
          ...(primary ? { id: 'chatNavBtn' } : {}),
        });
        createdBtn.appendChild(createIcon('chat', 15));
        body.appendChild(createdBtn);
        btn = createdBtn;
      } else {
        keepOnlyChild(body, btn);
        if (primary) btn.id = 'chatNavBtn';
      }
      btn.onclick = () => {
        void navigateToChannels(latestHeaderCtx || ctx);
      };
      const active = isChannelsWindowActive(ctx.win);
      btn.classList.toggle('active', active);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    },
  );

  helpers.registerBarWidget(
    'quota-btn',
    'Quota Guardrails',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      latestHeaderCtx = ctx;
      const primary = pane.spec?.primary === true;
      let btn = body.querySelector<HTMLButtonElement>('button.w-quota-nav-btn');
      body.dataset.preserveDom = 'quota-btn';
      if (!btn) {
        body.innerHTML = '';
        const createdBtn = host.el('button', {
          type: 'button',
          class: 'hdr-icon-btn w-nav-shortcut-btn w-quota-nav-btn',
          'data-widget': 'quota-btn',
          'data-action': 'open-quota-guardrails',
          'aria-label': 'Quota Guardrails',
          title: 'Usage & Quota → Slot Pool Guardrails',
          ...(primary ? { id: 'quotaNavBtn' } : {}),
        });
        createdBtn.appendChild(createIcon('quota', 15));
        body.appendChild(createdBtn);
        btn = createdBtn;
      } else {
        keepOnlyChild(body, btn);
        if (primary) btn.id = 'quotaNavBtn';
      }
      btn.onclick = () => {
        void navigateToQuotaGuardrails(latestHeaderCtx || ctx);
      };
      const active = isQuotaGuardrailsActive(ctx.win);
      btn.classList.toggle('active', active);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    },
  );

  helpers.registerBarWidget(
    'info-btn',
    'Impromptu Info',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement, pane: TmuxPane) => {
      const primary = pane.spec?.primary === true;
      let btn = body.querySelector<HTMLButtonElement>('button.w-info-btn');
      body.dataset.preserveDom = 'info-btn';
      if (!btn) {
        body.innerHTML = '';
        const createdBtn = host.el('button', {
          type: 'button',
          class: 'hdr-icon-btn w-info-btn',
          'data-widget': 'info-btn',
          'data-action': 'impromptu-info',
          'aria-label': 'Impromptu Info',
          title: 'Impromptu Info',
          ...(primary ? { id: 'infoBtn' } : {}),
        });
        createdBtn.appendChild(createIcon('info', 15));
        createdBtn.appendChild(
          host.el('span', { class: 'w-info-btn-dot', 'aria-hidden': 'true' }),
        );
        body.appendChild(createdBtn);
        btn = createdBtn;
      } else {
        keepOnlyChild(body, btn);
        if (primary) btn.id = 'infoBtn';
      }
      const targetBtn = btn;
      targetBtn.onclick = () => {
        updateCtrl.openUpdateDialog({ mode: 'inspect', view: 'info', anchor: targetBtn });
      };
      updateCtrl.syncInfoButton(targetBtn);
    },
  );

  helpers.registerBarWidget(
    'mobile-feedback',
    'Send Feedback',
    { preserveDom: true },
    (body: HTMLElement) => {
      let btn = body.querySelector<HTMLButtonElement>('button[data-action="mobile-feedback"]');
      if (!btn) {
        body.dataset.preserveDom = 'mobile-feedback';
        body.innerHTML = '';
        const createdBtn = host.el('button', {
          type: 'button',
          class: 'w-mobile-feedback-btn w-feedback-btn',
          'data-widget': 'mobile-feedback',
          'data-action': 'mobile-feedback',
          'data-feedback-btn': '1',
          'aria-label': 'Send Feedback',
          title: 'Send Feedback',
        });
        const iconSpan = host.el('span', { class: 'w-mobile-feedback-btn-icon', 'aria-hidden': 'true' });
        const bugSvg =
          host.createBugIconSvg?.({ size: 14, strokeWidth: 1.75 }) ||
          createIconSvg(
            [
              'M8 2l1.88 1.88',
              'M14.12 3.88L16 2',
              'M9 7.13v-1a3.003 3.003 0 1 1 6 0v1',
              'M12 20c-3.3 0-6-2.7-6-6v-3a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v3c0 3.3-2.7 6-6 6',
              'M12 20v-9',
              'M6.53 9C4.6 8.8 3 7.1 3 5',
              'M6 13H2',
              'M3 21c0-2.1 1.7-3.9 3.8-4',
              'M20.97 5c0 2.1-1.6 3.8-3.5 4',
              'M22 13h-4',
              'M17.2 17c2.1.1 3.8 1.9 3.8 4',
            ],
            { size: 14, strokeWidth: 1.75 },
          );
        iconSpan.appendChild(bugSvg);
        const labelSpan = host.el('span', { class: 'w-mobile-feedback-btn-label' }, 'Feedback');
        createdBtn.append(iconSpan, labelSpan);
        body.appendChild(createdBtn);
        btn = createdBtn;
      } else {
        body.dataset.preserveDom = 'mobile-feedback';
        keepOnlyChild(body, btn);
      }
      btn.onclick = () => {
        host.openFeedback?.();
      };
      const sc = host.getShortcuts?.();
      const chord = sc ? sc.format(sc.get().toggle_feedback) : '';
      const tip = chord ? `Send Feedback (${chord})` : 'Send Feedback';
      if (btn.title !== tip) btn.title = tip;
      if (btn.getAttribute('aria-label') !== tip) btn.setAttribute('aria-label', tip);
    },
  );

  host.registerCommandProvider?.({
    id: 'bar:workspace-actions',
    label: 'Workspace Actions',
    category: 'commands',
    defaultEnabled: true,
    priority: 58,
    provide: (query: string, cmdCtx: CommandContext) => {
      const latestCtx = windowBarCtrl.getLatestWindowTabsCtx();
      const tmuxCtx = cmdCtx.tmuxCtx || latestCtx;
      const q = query.trim().toLowerCase();
      const items: CommandItem[] = [
        {
          id: 'bar:new-window',
          kind: 'cmd',
          title: '+ New window',
          subtitle: 'Layouts · Open a new workspace window',
          aliases: ['new window', '+ new window', 'new-window'],
          keywords: ['new', 'window', 'tab', 'layout', 'layouts', 'create'],
          priority: 58,
          run: (runCtx) => {
            const activeCtx = runCtx.tmuxCtx || windowBarCtrl.getLatestWindowTabsCtx();
            if (!activeCtx) return false;
            windowBarCtrl.triggerNewWindow(activeCtx);
            return true;
          },
        },
        {
          id: 'bar:save-layout',
          kind: 'cmd',
          title: 'Save current layout…',
          subtitle: 'Layouts · Save active window layout',
          aliases: ['save current layout', 'save layout', 'save-window'],
          keywords: ['save', 'current', 'layout', 'layouts', 'window'],
          priority: 57,
          run: (runCtx) => {
            const activeCtx = runCtx.tmuxCtx || windowBarCtrl.getLatestWindowTabsCtx();
            if (!activeCtx) return false;
            windowBarCtrl.openSaveWindowDialog(activeCtx);
            return true;
          },
        },
        {
          id: 'bar:open-feedback',
          kind: 'cmd',
          title: 'Send Feedback',
          subtitle: 'Report a bug or share feedback',
          aliases: ['feedback', 'send feedback', 'bug', 'report'],
          keywords: ['feedback', 'bug', 'report', 'screenshot'],
          priority: 56,
          run: () => {
            host.openFeedback?.();
            return true;
          },
        },
        {
          id: 'bar:impromptu-info',
          kind: 'cmd',
          title: 'Impromptu Info & Version',
          subtitle: 'System · Running CL vs latest CL, UI version, and boot ID',
          aliases: ['info', 'about', 'impromptu info', 'version', 'cl'],
          keywords: ['info', 'about', 'version', 'cl', 'latest', 'boot'],
          priority: 55,
          run: () => {
            updateCtrl.openUpdateDialog({ mode: 'inspect', view: 'info' });
            return true;
          },
        },
        {
          id: 'bar:update-restart',
          kind: 'cmd',
          title: 'Update & Hot Restart…',
          subtitle: 'System · Inspect, upgrade, or hot-restart UI server',
          aliases: ['update', 'upgrade', 'hot restart', 'restart server'],
          keywords: ['update', 'upgrade', 'restart', 'hot-restart', 'version'],
          priority: 55,
          run: () => {
            updateCtrl.openUpdateDialog({ mode: 'inspect' });
            return true;
          },
        },
        {
          id: 'bar:check-updates',
          kind: 'cmd',
          title: 'Check for Updates',
          subtitle: 'System · Poll for newer Impromptu build',
          aliases: ['check updates', 'check for updates'],
          keywords: ['update', 'check', 'version', 'refresh'],
          priority: 54,
          run: () => {
            void updateCtrl.checkForUpdates();
            return true;
          },
        },
        {
          id: 'bar:open-settings',
          kind: 'view',
          title: 'Settings',
          subtitle: 'Configuration & shortcuts',
          aliases: ['settings', 'preferences', 'config'],
          keywords: ['settings', 'config', 'shortcuts', 'developer'],
          priority: 54,
          run: () => {
            void windowBarCtrl.activateWindowTarget('preset:settings').then((ok) => {
              if (!ok) host.toast('Failed to open Settings', 'err');
            });
            return true;
          },
        },
      ];
      if (q.includes('layout')) {
        for (const layoutName of ['tiled', 'even-horizontal', 'even-vertical']) {
          items.push({
            id: `bar:layout-${layoutName}`,
            kind: 'cmd',
            title: `Layout: ${layoutName}`,
            subtitle: 'Layouts · Arrange window panes',
            aliases: [`layout ${layoutName}`, 'layouts'],
            keywords: ['layout', 'layouts', layoutName],
            priority: 53,
            run: (runCtx) => {
              const activeCtx = runCtx.tmuxCtx || windowBarCtrl.getLatestWindowTabsCtx();
              if (typeof activeCtx?.runCmd === 'function') {
                void activeCtx.runCmd({ cmd: 'select-layout', target: layoutName });
                return true;
              }
              if (host.runCmd) {
                void host.runCmd({ cmd: 'select-layout', target: layoutName });
                return true;
              }
              return false;
            },
          });
        }
      }
      const pluginLayouts = host.getPluginBarData?.()?.pluginLayouts || [];
      for (const l of pluginLayouts) {
        items.push({
          id: `bar:plugin-layout:${l.id}`,
          kind: 'view',
          title: `Layout: ${l.plugin}:${l.name}`,
          subtitle: 'Plugin workspace layout',
          aliases: [`layout ${l.name}`, l.id],
          keywords: ['layout', 'layouts', l.plugin, l.name],
          priority: 53,
          run: () => {
            void host.getPluginBarData?.()?.applyLayout(l.id);
            return true;
          },
        });
      }
      const sessionWindows = tmuxCtx?.sess?.windows || [];
      const overflowViews = windowBarCtrl.distinctOverflowViews(
        windowBarCtrl.savedWindowsList(),
        sessionWindows,
      );
      for (const sw of overflowViews) {
        const title = sw.title || sw.name || sw.id;
        const tag =
          sw.source === 'preset' ? 'preset' : sw.source === 'plugin' || sw.source === 'oop' ? 'plugin' : 'saved';
        items.push({
          id: `bar:view:${sw.id}`,
          kind: 'view',
          title,
          subtitle: `View (${tag})`,
          aliases: [title, sw.id],
          keywords: ['view', 'views', 'layout', 'layouts', sw.id, tag],
          priority: 52,
          run: () => {
            void windowBarCtrl.activateWindowTarget(sw.id, sw.store_id).then((ok) => {
              if (ok) host.toast(`Activated view: ${sw.id}`, 'ok');
            });
            return true;
          },
        });
      }
      if (q.includes('view')) {
        for (const sw of windowBarCtrl.savedWindowsList()) {
          const title = sw.title || sw.name || sw.id;
          const tag =
            sw.source === 'preset' ? 'preset' : sw.source === 'plugin' || sw.source === 'oop' ? 'plugin' : 'saved';
          items.push({
            id: `bar:view-all:${sw.id}`,
            kind: 'view',
            title,
            subtitle: `View (${tag})`,
            aliases: [title, sw.id],
            keywords: ['view', 'views', sw.id, tag],
            priority: 51,
            run: () => {
              void windowBarCtrl.activateWindowTarget(sw.id, sw.store_id).then((ok) => {
                if (ok) host.toast(`Activated view: ${sw.id}`, 'ok');
              });
              return true;
            },
          });
        }
      }
      return items;
    },
  });

  helpers.registerBarWidget(
    'pet-pill',
    'Swarm Companion',
    { splitMenu: false, preserveDom: true },
    (body: HTMLElement) => {
      body.dataset.preserveDom = 'pet-pill';
      body.dataset.headerSlot = 'pet-pill';
      host.mountPetSlot?.(body);
    },
  );

  helpers.registerBarWidget(
    'header-actions',
    'Header Actions',
    { preserveDom: true },
    (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
      latestHeaderCtx = ctx;
      const primary = pane.spec?.primary === true;
      const rawItems = Array.from(
        new Set(
          Array.isArray(pane.spec?.items)
            ? (pane.spec.items as unknown[])
                .map((x) => String(x || ''))
                .filter((x) => Boolean(x) && x !== 'update-pill')
            : [
                'plugin-controls',
                'pet-pill',
                'omni-btn',
                'friction-toggle',
                'inbox-toggle',
                'aux-toggle',
                'chat-btn',
                'quota-btn',
                'theme-toggle',
                'refresh',
                'info-btn',
                'settings-btn',
                'mobile-feedback',
              ],
        ),
      );
      body.dataset.preserveDom = 'header-actions';
      let row = body.querySelector(':scope > .w-header-actions') as HTMLElement | null;
      if (!row) {
        body.innerHTML = '';
        const createdRow = host.el('div', {
          class: 'w-header-actions',
          'data-widget': 'header-actions',
        });
        body.appendChild(createdRow);
        row = createdRow;
      } else {
        keepOnlyChild(body, row);
      }
      mountRollup(
        row,
        rawItems.map((kind) => ({
          kind,
          id: `${pane.id || 'hdr'}-${kind}`,
          spec: { primary },
        })),
        ctx,
        { preserveDom: true },
      );
    },
  );

  return {
    mountRollup,
    refreshHeaderActions,
  };
}
