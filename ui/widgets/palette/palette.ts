import {
  createBanner,
  createButton,
  createComposer,
  createPopup,
  getTopOpenPopup,
  type ImpComposer,
  type ImpPopup,
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
  TRANSIENT_POPOVER_SELECTOR,
} from '@imp/components';
import {animateDismiss, animateEnter, cancelMotion} from '@imp/motion';
import {createSourcesPopover, OMNIBOX_SOURCES_CHANGED_EVENT} from './sources';
import type {OmniGroup, PaletteHostAdapter} from './types';

const OMNI_GROUP_ORDER: OmniGroup[] = [
  'Workspaces',
  'Actions',
  'Tags',
  'Nodes',
];

function paletteGroupOf(item: CommandItem): OmniGroup {
  if (item.kind === 'win' || item.kind === 'view') return 'Workspaces';
  if (item.kind === 'tag') return 'Tags';
  if (item.kind === 'cmd' || item.kind === 'llm' || item.kind === 'agent') {
    return 'Actions';
  }
  return 'Nodes';
}

type RichComposerHost = ImpComposer & {
  value: string;
  config: ComposerConfig;
  setTargetConfig?: (cfg: ComposerConfig) => void;
};

type OmniBodyHost = HTMLElement & {
  _syncMobileStageTarget?: () => void;
};

function isPaletteCommandPrefix(raw: string): boolean {
  return /^(\/|>\s*|:\s+)/.test(raw.trimStart());
}

function formatStagePlaceholder(base?: string): string {
  const clean = String(base || 'Message')
    .replace(/\s*\(Enter to send.*?\)\s*$/i, '')
    .replace(/(?:\.\.\.|…)+$/, '')
    .trim();
  if (!clean) return 'Message · / actions';
  return /\/|actions/i.test(clean) ? clean : `${clean} · / actions`;
}

function findActiveStageComposer(): RichComposerHost | null {
  if (typeof document === 'undefined') return null;
  const panes = Array.from(document.querySelectorAll<HTMLElement>('#stage .pane'));
  const ordered = [
    ...panes.filter((p) => p.classList.contains('active')),
    ...panes.filter((p) => !p.classList.contains('active')),
  ];
  for (const p of ordered) {
    if (p.hidden || p.classList.contains('is-collapsed') || p.closest('[hidden]')) {
      continue;
    }
    const pb = p.querySelector<HTMLElement>(':scope > .pane-body');
    if (!pb || pb.hidden || getComputedStyle(pb).display === 'none') continue;
    const pr = p.getBoundingClientRect();
    if (pr.width <= 0 || pr.height <= 0) continue;
    const candidates = Array.from(
      pb.querySelectorAll<RichComposerHost>(
        '.imp-feed-composer-dock imp-composer.is-rich, imp-composer.is-rich',
      ),
    );
    for (const c of candidates) {
      if (!c.isConnected || c.hidden || c.closest('[hidden]')) continue;
      const dock = c.closest<HTMLElement>('.imp-feed-composer-dock');
      if (dock && (dock.hidden || dock.classList.contains('hidden'))) continue;
      if (p.dataset.paneKind !== 'node-detail' && !dock) continue;
      if (!c.config?.rich) continue;
      return c;
    }
  }
  return null;
}

function cleanPaletteText(raw: string): string {
  return String(raw || '')
    .replace(/\bnode-\d{8,}(?:-\d+)?\b/g, '')
    .replace(/#…[\w-]+/g, '')
    .replace(/#\.\.\.[\w-]+/g, '')
    .replace(/\s*·\s*·\s*/g, ' · ')
    .replace(/^\s*·\s*|\s*·\s*$/g, '')
    .trim();
}

function normalizeWorkspaceKey(title: string): string {
  return title
    .replace(/^(?:switch window|view|open)\s*:\s*/i, '')
    .replace(/\s*\(preset\)\s*$/i, '')
    .trim()
    .toLowerCase();
}

function makePaletteIcon(group: OmniGroup, kind: string): SVGSVGElement {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('width', '16');
  svg.setAttribute('height', '16');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.5');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  const paths =
    group === 'Workspaces'
      ? ['M2.5 3h11v10h-11z', 'M6.5 3v10']
      : group === 'Tags'
        ? ['M6 2.5L4.5 13.5', 'M11.5 2.5L10 13.5', 'M3 6h10', 'M2.5 10h10']
        : group === 'Actions'
          ? kind === 'llm'
            ? ['M8 2l1.4 3.6L13 7l-3.6 1.4L8 12l-1.4-3.6L3 7l3.6-1.4z']
            : kind === 'agent'
              ? [
                  'M8 7a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z',
                  'M3 13.5a5 5 0 0 1 10 0',
                ]
              : ['M3 4l4 4-4 4', 'M8.5 12H13']
          : ['M3.5 2.5h6l3 3v8h-9z', 'M6 8.5h4', 'M6 11h2.5'];
  for (const d of paths) {
    const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

function deduplicateAndGroupItems(
  items: CommandItem[],
  ctx: TmuxWidgetContext,
  keepFirst: boolean,
): CommandItem[] {
  const openWinNames = new Set<string>(
    (ctx?.sess?.windows || [])
      .map((w) =>
        String(w.name || '')
          .trim()
          .toLowerCase(),
      )
      .filter(Boolean),
  );
  for (const it of items) {
    if (it.kind === 'win') openWinNames.add(normalizeWorkspaceKey(it.title));
  }
  const seen = new Set<string>();
  const deduped: CommandItem[] = [];
  for (const it of items) {
    const group = paletteGroupOf(it);
    const normTitle = normalizeWorkspaceKey(it.title);
    const isPresetDup =
      (it.id?.startsWith('view:preset:') ||
        /^view:\s*.*\bpreset\b/i.test(it.title)) &&
      openWinNames.has(normTitle);
    if (isPresetDup) continue;
    const dedupeKey = `${group}:${normTitle}`;
    if (group === 'Workspaces' && it.badge !== 'pane' && seen.has(dedupeKey)) {
      continue;
    }
    if (group === 'Workspaces' && it.badge !== 'pane') seen.add(dedupeKey);
    deduped.push(it);
  }
  if (keepFirst && deduped.length > 1) {
    const [first, ...rest] = deduped;
    const groupedRest = OMNI_GROUP_ORDER.flatMap((g) =>
      rest.filter((it) => paletteGroupOf(it) === g),
    );
    return [first, ...groupedRest];
  }
  return OMNI_GROUP_ORDER.flatMap((g) =>
    deduped.filter((it) => paletteGroupOf(it) === g),
  );
}

function isStrongCommandMatch(item: CommandItem, queryLower: string): boolean {
  if (item.kind === 'cmd' || item.kind === 'win' || item.kind === 'view') {
    return true;
  }
  const idLower = (item.id || '').toLowerCase();
  const titleLower = item.title.toLowerCase();
  const aliasesLower = (item.aliases || []).map((a) => a.toLowerCase());
  return (
    idLower === queryLower ||
    titleLower === queryLower ||
    aliasesLower.includes(queryLower)
  );
}

function capPerSource(items: CommandItem[], perSourceCap: number): CommandItem[] {
  const counts = new Map<string, number>();
  const out: CommandItem[] = [];
  for (const it of items) {
    const key = it.sourceId || it.plugin || it.kind || 'default';
    const n = counts.get(key) ?? 0;
    if (n >= perSourceCap) continue;
    counts.set(key, n + 1);
    out.push(it);
  }
  return out;
}

function finalizePaletteItems(
  core: ImpCommandPaletteCore,
  rawQuery: string,
  ctx: TmuxWidgetContext,
  matches: CommandItem[],
): {items: CommandItem[]; prefixed: boolean; hasFallbackPrimary: boolean} {
  const trimmed = rawQuery.trim();
  const prefixed = /^[:/>@#]/.test(trimmed);
  const deduped = deduplicateAndGroupItems(matches, ctx, false);
  const capped = (prefixed ? deduped : capPerSource(deduped, 3)).slice(0, prefixed ? 12 : 8);

  if (!trimmed) {
    return {
      items: deduplicateAndGroupItems(capped, ctx, false).slice(0, 6),
      prefixed,
      hasFallbackPrimary: false,
    };
  }

  const cmdCtx = core.api.buildContext(trimmed, ctx);
  const fbItem = core.buildFallbackItem(trimmed, cmdCtx);

  if (prefixed) {
    if (capped.length > 0) {
      return {items: capped, prefixed: true, hasFallbackPrimary: false};
    }
    return {items: [fbItem], prefixed: true, hasFallbackPrimary: true};
  }

  const qLower = trimmed.toLowerCase();
  const strongMatches = capped.filter((it) => isStrongCommandMatch(it, qLower));
  if (strongMatches.length > 0) {
    const rest = capped.filter((it) => !isStrongCommandMatch(it, qLower));
    return {
      items: deduplicateAndGroupItems(
        [...strongMatches, ...rest, fbItem].slice(0, 8),
        ctx,
        false,
      ),
      prefixed: false,
      hasFallbackPrimary: false,
    };
  }

  return {
    items: deduplicateAndGroupItems(
      [fbItem, ...capped].slice(0, 8),
      ctx,
      true,
    ),
    prefixed: false,
    hasFallbackPrimary: true,
  };
}

/** Registers the `omni` Command Palette widget. */
export function registerOmniWidget(
  host: PaletteHostAdapter,
  core: ImpCommandPaletteCore,
  getShortcuts: () => ImpShortcutsApi | null,
): void {
  let lastNonOmniFocusEl: HTMLElement | null = null;
  let lastNonOmniFocusSel = '';

  const buildFocusSelector = (targetEl: HTMLElement | null): string => {
    if (!targetEl) return '';
    if (targetEl.id) return `#${CSS.escape(targetEl.id)}`;
    const wk =
      targetEl.closest<HTMLElement>('[data-widget-kind]')?.dataset.widgetKind;
    if (wk) {
      return targetEl.tagName === 'BUTTON'
        ? `[data-widget-kind="${CSS.escape(wk)}"] button`
        : `[data-widget-kind="${CSS.escape(wk)}"]`;
    }
    const pid = targetEl.closest<HTMLElement>('[data-pane-id]')?.dataset.paneId;
    if (pid) return `[data-pane-id="${CSS.escape(pid)}"] textarea`;
    return '';
  };

  if (typeof document !== 'undefined') {
    document.addEventListener(
      'focusin',
      (ev: FocusEvent) => {
        const t = ev.target;
        if (
          t instanceof HTMLElement &&
          !t.closest('.w-omni, [data-omni-backdrop]')
        ) {
          lastNonOmniFocusEl = t;
          lastNonOmniFocusSel = buildFocusSelector(t);
        }
      },
      true,
    );
  }

  host.registerWidget({
    kind: 'omni',
    title: 'Command Palette',
    splitMenu: true,
    preserveDom: true,
    render: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      core.setLatestCtx(ctx);
      const spec = (pane && pane.spec) || {};
      const isMobilePersistent = Boolean(
        spec.mobilePersistent || body.dataset.mobileOmni === '1',
      );
      const specKey = JSON.stringify({
        ...spec,
        mobilePersistent: isMobilePersistent,
      });
      if (
        body.dataset.omniMounted === '1' &&
        body.dataset.omniSpec === specKey &&
        body.querySelector('imp-composer')
      ) {
        (body as OmniBodyHost)._syncMobileStageTarget?.();
        return;
      }
      body.dataset.omniSpec = specKey;
      body.innerHTML = '';
      body.dataset.omniMounted = '1';
      body.dataset.preserveDom = pane.kind || 'omni';

      const placeholder =
        typeof spec.placeholder === 'string' && spec.placeholder.trim()
          ? spec.placeholder.trim()
          : 'Open a view, /cmd, or ask agent…';
      const submitLabel =
        typeof spec.submit_label === 'string' && spec.submit_label.trim()
          ? spec.submit_label.trim()
          : 'Go';

      const el = host.el;
      const card = el('div', {class: 'w-omni', 'data-widget': 'omni'});
      const agentWarnHost = el('div', {hidden: ''});
      const isFloating = Boolean(pane && pane.floating) && !isMobilePersistent;
      const menu = el('div', {
        class: 'w-omni-menu',
        role: 'listbox',
        'aria-label': 'Command palette suggestions',
        hidden: '',
      });

      let currentItems: CommandItem[] = [];
      let selectedIdx = -1;
      let isPrefixed = false;
      let hasFallbackPrimary = false;
      let userNavigated = false;
      let renderSeq = 0;
      let omniPopup: ImpPopup | null = null;
      let closing = false;
      const curActive =
        isFloating &&
        document.activeElement instanceof HTMLElement &&
        document.activeElement !== document.body &&
        !document.activeElement.closest('.w-omni, [data-omni-backdrop]')
          ? document.activeElement
          : null;
      const triggerFocusEl = isFloating
        ? curActive || lastNonOmniFocusEl
        : null;
      const triggerFocusSelector = isFloating
        ? buildFocusSelector(curActive) || lastNonOmniFocusSel
        : '';

      const restoreTriggerFocus = (onlyIfBody = false): void => {
        if (
          onlyIfBody &&
          document.activeElement &&
          document.activeElement !== document.body
        ) {
          return;
        }
        const target =
          (triggerFocusEl && triggerFocusEl.isConnected
            ? triggerFocusEl
            : null) ||
          (triggerFocusSelector
            ? document.querySelector<HTMLElement>(triggerFocusSelector)
            : null);
        if (target && target.isConnected) {
          target.focus({preventScroll: true});
        }
      };

      const scheduleRestoreTriggerFocus = (): void => {
        restoreTriggerFocus(false);
        queueMicrotask(() => restoreTriggerFocus(true));
        requestAnimationFrame(() => restoreTriggerFocus(true));
        const hdrRoot = document.querySelector('header') || document.body;
        if (
          hdrRoot &&
          triggerFocusSelector &&
          typeof MutationObserver === 'function'
        ) {
          const hdrObs = new MutationObserver(() => {
            restoreTriggerFocus(true);
          });
          hdrObs.observe(hdrRoot, {childList: true, subtree: true});
          const stopObs = (): void => {
            hdrObs.disconnect();
            document.removeEventListener('pointerdown', stopObs, true);
            document.removeEventListener('keydown', stopObs, true);
          };
          document.addEventListener('pointerdown', stopObs, {
            capture: true,
            once: true,
          });
          document.addEventListener('keydown', stopObs, {
            capture: true,
            once: true,
          });
          setTimeout(stopObs, 250);
        }
      };

      const closeMenu = (): void => {
        renderSeq++;
        currentItems = [];
        selectedIdx = -1;
        userNavigated = false;
        paletteMenuSession = false;
        forceMenuOnce = false;
        if (menu.hidden) {
          menu.innerHTML = '';
          return;
        }
        if (menu.isConnected) {
          void animateDismiss(
            menu,
            'pop',
            () => {
              if (!currentItems.length) {
                menu.hidden = true;
                menu.innerHTML = '';
              }
            },
            {durationMs: 110},
          );
        } else {
          menu.hidden = true;
          menu.innerHTML = '';
        }
      };

      const syncAgentBanner = (visible: boolean): void => {
        const agents = host.getState().agents;
        const missing = !Array.isArray(agents) || agents.length === 0;
        if (!visible || !missing) {
          agentWarnHost.hidden = true;
          agentWarnHost.innerHTML = '';
          return;
        }
        if (!agentWarnHost.firstElementChild) {
          agentWarnHost.appendChild(
            createBanner({
              tone: 'warn',
              message:
                'No active agent in this workspace — open Agents to start one.',
              actionLabel: 'Open Agent Manager',
              onAction: () => {
                const activeCtx = core.getLatestCtx() || ctx;
                void core.api.runCommand('open Agents', activeCtx);
                closeFloatingOmni();
              },
            }),
          );
        }
        agentWarnHost.hidden = false;
      };

      const closeFloatingOmni = (): void => {
        if (!isFloating) {
          sourcesPopover?.close();
          closeMenu();
          syncAgentBanner(false);
          return;
        }
        if (closing) return;
        closing = true;
        sourcesPopover?.close();
        closeMenu();
        syncAgentBanner(false);
        const waitClose =
          omniPopup && typeof omniPopup.waitForClose === 'function'
            ? () => omniPopup!.waitForClose()
            : () => Promise.resolve();
        if (omniPopup?.isOpen()) omniPopup.close();
        void waitClose().then(() => {
          const sc = getShortcuts();
          if (sc) {
            void sc.closeOmni().then(() => restoreTriggerFocus());
          } else {
            void host
              .runCmd?.({cmd: 'close-floating', target: pane.id || 'omni'})
              .then(() => restoreTriggerFocus());
          }
        });
      };

      const clearComposer = (): void => {
        composer.value = '';
        closeMenu();
        syncAgentBanner(false);
      };

      const hasActiveAgents = (): boolean => {
        const agents = host.getState().agents;
        return Array.isArray(agents) && agents.length > 0;
      };

      const isIncompletePrefixItem = (
        item: CommandItem,
        trimmed: string,
      ): boolean =>
        item.id === 'cmd:split-prefix' ||
        (item.id === 'cmd:task' && !/^\/?task\s+\S/i.test(trimmed));

      const runItem = async (
        item: CommandItem,
        rawInput?: string,
      ): Promise<boolean> => {
        const activeCtx = core.getLatestCtx() || ctx;
        const cmdCtx = core.api.buildContext(
          rawInput ?? (composer.value || ''),
          activeCtx,
        );
        if (item.kind === 'llm' && !hasActiveAgents()) {
          syncAgentBanner(true);
          return false;
        }
        const res = await item.run(cmdCtx);
        return res !== false;
      };

      let boundStageComposer: RichComposerHost | null = null;
      let boundStageSig = '';
      let forceMenuOnce = false;
      let paletteMenuSession = false;
      let dismissingPopups = false;

      const getInputEl = (): HTMLElement | null =>
        composer.querySelector<HTMLElement>('[data-cmp-editor="1"], textarea');

      const getRawValue = (): string => {
        const inp = getInputEl();
        if (inp instanceof HTMLTextAreaElement) return inp.value;
        return composer.value || '';
      };

      const hasExplicitPrefixMatch = (trimmed: string): boolean => {
        if (!trimmed) return false;
        if (/^[:/>@#]/.test(trimmed)) return true;
        const srcs = core.api.sources?.listSources();
        if (!Array.isArray(srcs)) return false;
        return srcs.some(
          (s) =>
            s.enabled &&
            Boolean(s.explicitPrefix) &&
            trimmed.startsWith(s.explicitPrefix!),
        );
      };

      const shouldAutoShowMenu = (raw: string): boolean => {
        const trimmed = raw.trim();
        if (!trimmed) return false;
        if (composer.querySelector('[data-cmp-ac="1"]:not(.hidden)')) {
          return false;
        }
        if (isMobilePersistent && boundStageComposer) {
          if (!hasExplicitPrefixMatch(trimmed)) return false;
          if (trimmed[0] === '@' || trimmed[0] === '#') {
            const activeCtx = core.getLatestCtx() || ctx;
            return core
              .collectCommands(raw, activeCtx)
              .syncItems.some((it) => it.kind !== 'llm');
          }
          return true;
        }
        return true;
      };

      const setRawValue = (next: string): void => {
        composer.value = next;
        const inp = getInputEl();
        if (inp) {
          inp.dispatchEvent(new Event('input', {bubbles: true}));
          if (inp instanceof HTMLTextAreaElement) {
            try {
              inp.setSelectionRange(next.length, next.length);
            } catch {
              // Ignore detached selection errors.
            }
          }
        }
      };

      const submitPalette = async (
        rawOverride?: string,
        attachments?: ComposerPendingAttachment[],
      ): Promise<boolean> => {
        if (closing) return false;
        const raw = rawOverride ?? getRawValue();
        const trimmed = raw.trim();
        const activeCtx = core.getLatestCtx() || ctx;
        const pick =
          currentItems.length > 0 && (trimmed.length > 0 || userNavigated)
            ? currentItems[
                selectedIdx >= 0 && selectedIdx < currentItems.length
                  ? selectedIdx
                  : 0
              ]
            : null;

        if (!trimmed && !pick && !(attachments && attachments.length > 0)) {
          closeFloatingOmni();
          clearComposer();
          return true;
        }

        if (pick) {
          if (isIncompletePrefixItem(pick, trimmed)) {
            if (pick.autocomplete && raw.trim() !== pick.autocomplete.trim()) {
              setRawValue(pick.autocomplete);
            }
            return false;
          }
          if (pick.kind === 'llm' && !hasActiveAgents()) {
            syncAgentBanner(true);
            return false;
          }
          let finalRaw = raw;
          if (
            pick.kind === 'llm' &&
            attachments &&
            attachments.length > 0 &&
            host.uploadBlob
          ) {
            const links: string[] = [];
            for (const att of attachments) {
              const up = await host.uploadBlob(att);
              if (up?.url) {
                const lbl = up.filename || att.name || 'attachment';
                links.push(att.isImage ? `![${lbl}](${up.url})` : `[${lbl}](${up.url})`);
              }
            }
            if (links.length) {
              finalRaw = finalRaw ? `${finalRaw}\n${links.join('\n')}` : links.join('\n');
            }
          }
          closeFloatingOmni();
          clearComposer();
          return runItem(pick, finalRaw);
        }

        const cmdItems = core
          .collectCommands(raw, activeCtx)
          .syncItems.filter((it) => it.kind !== 'llm');
        if (cmdItems.length === 0 && !hasActiveAgents()) {
          syncAgentBanner(true);
          return false;
        }

        let finalFallback = trimmed;
        if (attachments && attachments.length > 0 && host.uploadBlob) {
          const links: string[] = [];
          for (const att of attachments) {
            const up = await host.uploadBlob(att);
            if (up?.url) {
              const lbl = up.filename || att.name || 'attachment';
              links.push(att.isImage ? `![${lbl}](${up.url})` : `[${lbl}](${up.url})`);
            }
          }
          if (links.length) {
            finalFallback = finalFallback
              ? `${finalFallback}\n${links.join('\n')}`
              : links.join('\n');
          }
        }

        closeFloatingOmni();
        clearComposer();
        const ranCmd = await core.api.runCommand(trimmed, activeCtx);
        if (ranCmd) return true;
        return core.api.runFallback(finalFallback, activeCtx);
      };

      const paintMenu = (): void => {
        if (closing || sourcesPopover?.isOpen()) {
          closeMenu();
          return;
        }
        const rawTrimmed = getRawValue().trim();
        const allowEmptyInlineMenu =
          !isFloating &&
          sourcesBtn &&
          (paletteMenuSession || forceMenuOnce || Boolean(rawTrimmed));
        if (!currentItems.length && !allowEmptyInlineMenu) {
          closeMenu();
          return;
        }
        if (selectedIdx >= currentItems.length) {
          selectedIdx = currentItems.length > 0 ? 0 : -1;
        }
        const hasQuery = Boolean(rawTrimmed);
        const isTouchMobile =
          typeof window !== 'undefined' &&
          typeof window.matchMedia === 'function' &&
          window.matchMedia('(pointer: coarse), (max-width: 768px)').matches;
        menu.innerHTML = '';
        const hiddenCount = core.api.sources
          ? core.api.sources.listSources().filter((s) => !s.enabled).length
          : 0;
        const hintEl = el(
          'div',
          {class: 'w-omni-hint'},
          !currentItems.length
            ? hiddenCount > 0
              ? `No matching items (${hiddenCount} source${hiddenCount === 1 ? '' : 's'} off)`
              : 'No matching items'
            : !hasQuery
              ? isTouchMobile
                ? 'Quick actions · tap to run'
                : 'Quick actions · ↑/↓ select · type command or question'
              : isTouchMobile
                ? 'Tap to run · / commands · @ agents · # tags'
                : isPrefixed
                  ? '↑/↓ select · Tab complete · Enter run · Esc close'
                  : hasFallbackPrimary
                    ? 'Enter asks agent · ↑/↓ select · / commands · Esc close'
                    : 'Enter runs command · ↑/↓ select · Tab complete · Esc close',
        );
        if (!isFloating && sourcesWrap) {
          syncSourcesBtnLabel();
          menu.appendChild(el('div', {class: 'w-omni-menu-hdr'}, hintEl, sourcesWrap));
        } else {
          menu.appendChild(hintEl);
        }
        let lastGroup: OmniGroup | null = null;
        currentItems.forEach((item, idx) => {
          const group = paletteGroupOf(item);
          if (group !== lastGroup) {
            lastGroup = group;
            menu.appendChild(
              el('div', {class: 'w-omni-group', role: 'presentation'}, group),
            );
          }
          const badgeText = item.badge || item.kind;
          const rawTitle = cleanPaletteText(item.title) || item.title;
          const cleanSub = cleanPaletteText(item.subtitle || '');
          const subText = item.shortcut
            ? cleanSub
              ? `${item.shortcut} · ${cleanSub}`
              : item.shortcut
            : cleanSub;
          const icoWrap = el('span', {
            class: 'w-omni-ico',
            'aria-hidden': 'true',
          });
          icoWrap.appendChild(makePaletteIcon(group, item.kind));
          const btn = el(
            'button',
            {
              type: 'button',
              role: 'option',
              class: `w-omni-item${idx === selectedIdx ? ' active' : ''}`,
              'data-omni-id': item.id || `item-${idx}`,
              'aria-selected': idx === selectedIdx ? 'true' : 'false',
            },
            icoWrap,
            el(
              'span',
              {class: 'w-omni-kind', 'data-kind': item.kind},
              badgeText,
            ),
            el('span', {class: 'w-omni-title'}, rawTitle),
            el('span', {class: 'w-omni-sub'}, subText),
          );
          btn.onmousedown = (ev: MouseEvent) => {
            ev.preventDefault();
          };
          btn.onclick = async () => {
            if (closing) return;
            if (isIncompletePrefixItem(item, getRawValue().trim())) {
              if (item.autocomplete) {
                setRawValue(item.autocomplete);
              }
              return;
            }
            if (item.kind === 'llm' && !hasActiveAgents()) {
              syncAgentBanner(true);
              return;
            }
            const raw = getRawValue();
            closeFloatingOmni();
            clearComposer();
            await runItem(item, raw);
          };
          menu.appendChild(btn);
        });
        const wasHidden = menu.hidden || menu.dataset.motionLeaving === '1';
        cancelMotion(menu);
        menu.hidden = false;
        if (wasHidden) {
          animateEnter(menu, 'pop', {distancePx: 4, durationMs: 160});
        }
      };

      const composer = createComposer({
        rich: isMobilePersistent,
        toolbarOpen: false,
        disableLeadingQuoteTrigger: isMobilePersistent,
        placeholder,
        submitLabel,
        draftKey: isMobilePersistent
          ? 'mobile:omni:nav'
          : `floating:${pane.id || 'omni'}`,
        onSubmit: async (
          text: string,
          _raw?: string,
          attachments?: ComposerPendingAttachment[],
        ) => submitPalette(text, attachments),
      }) as RichComposerHost;

      const sendBtn = composer.querySelector<HTMLButtonElement>(
        '[data-composer-send]',
      );
      if (sendBtn) {
        sendBtn.addEventListener(
          'click',
          (e: MouseEvent) => {
            const hasText = Boolean(getRawValue().trim());
            const hasAttachments = Boolean(
              composer.querySelector('[data-cmp-attach-chip]'),
            );
            if (!hasText && !hasAttachments) {
              if (isMobilePersistent) {
                if (!menu.hidden) {
                  e.preventDefault();
                  e.stopPropagation();
                  if (currentItems.length > 0 && userNavigated) {
                    void submitPalette('');
                  } else {
                    closeMenu();
                  }
                  return;
                }
                e.preventDefault();
                e.stopPropagation();
                return;
              }
              e.preventDefault();
              e.stopPropagation();
              void submitPalette('');
            }
          },
          {capture: true},
        );
      }

      const renderMenu = (): void => {
        if (closing) return;
        const seq = ++renderSeq;
        const raw = getRawValue();
        const trimmed = raw.trim();
        const activeCtx = core.getLatestCtx() || ctx;
        const applyMatches = (matches: CommandItem[]): void => {
          const res = finalizePaletteItems(core, raw, activeCtx, matches);
          currentItems = res.items;
          isPrefixed = res.prefixed;
          hasFallbackPrimary = res.hasFallbackPrimary;
          selectedIdx = currentItems.length > 0 ? 0 : -1;
          userNavigated = trimmed.length > 0;
          syncAgentBanner(trimmed.length > 0 && res.hasFallbackPrimary);
          paintMenu();
        };
        if (!trimmed) {
          const seen = new Set<string>();
          const defaults: CommandItem[] = [];
          const winItems = core.collectCommands('>', activeCtx).syncItems;
          const cmdItems = core.collectCommands('/', activeCtx).syncItems;
          for (const item of winItems) {
            const key = item.id || item.title;
            if (!seen.has(key)) {
              seen.add(key);
              defaults.push(item);
              if (defaults.length >= 3) break;
            }
          }
          const actionCandidates = [
            ...cmdItems.filter((it) => it.id?.startsWith('bar:')),
            ...cmdItems,
          ];
          for (const item of actionCandidates) {
            const key = item.id || item.title;
            if (!seen.has(key)) {
              seen.add(key);
              defaults.push(item);
              if (defaults.length >= 5) break;
            }
          }
          applyMatches(defaults);
          return;
        }
        const {syncItems, asyncBatch} = core.collectCommands(raw, activeCtx);
        applyMatches(syncItems);
        if (asyncBatch) {
          void asyncBatch.then((merged) => {
            if (
              seq === renderSeq &&
              !closing &&
              (isFloating ||
                paletteMenuSession ||
                forceMenuOnce ||
                shouldAutoShowMenu(getRawValue()))
            ) {
              applyMatches(merged);
            }
          });
        }
      };

      const syncMobileStageTarget = (): void => {
        if (!isMobilePersistent || !composer.setTargetConfig) return;
        const target = findActiveStageComposer();
        const sig = target
          ? [
              target.config?.draftKey || '',
              target.config?.placeholder || '',
              target.config?.submitLabel || '',
            ].join('\x1f')
          : 'nav';
        if (target === boundStageComposer && sig === boundStageSig) return;
        boundStageComposer = target;
        boundStageSig = sig;
        if (target) {
          const tCfg = target.config || {};
          composer.setTargetConfig({
            rich: true,
            toolbarOpen: false,
            disableLeadingQuoteTrigger: true,
            placeholder: formatStagePlaceholder(tCfg.placeholder),
            submitLabel: tCfg.submitLabel || 'Send',
            draftKey: tCfg.draftKey ?? null,
            getMentions: tCfg.getMentions,
            getTags: tCfg.getTags,
            onSubmit: async (trimmed, raw, attachments) => {
              if (
                paletteMenuSession ||
                !menu.hidden ||
                isPaletteCommandPrefix(trimmed)
              ) {
                return submitPalette(trimmed, attachments);
              }
              const fn = target.config?.onSubmit;
              if (typeof fn === 'function') {
                return fn(trimmed, raw, attachments);
              }
              return false;
            },
          });
          if (
            !paletteMenuSession &&
            !forceMenuOnce &&
            !isPaletteCommandPrefix(getRawValue())
          ) {
            closeMenu();
          }
        } else {
          composer.setTargetConfig({
            rich: true,
            toolbarOpen: false,
            disableLeadingQuoteTrigger: true,
            placeholder,
            submitLabel,
            draftKey: 'mobile:omni:nav',
            onSubmit: async (text, _raw, attachments) =>
              submitPalette(text, attachments),
          });
        }
      };
      if (isMobilePersistent) {
        (body as OmniBodyHost)._syncMobileStageTarget = syncMobileStageTarget;
        syncMobileStageTarget();
      }

      const inp = getInputEl();
      let menuPaintedForMount = false;
      if (inp) {
        inp.addEventListener('focus', () => {
          if (!host.getWindowsCache?.()?.length) {
            void host.refreshWindows?.();
          }
          if (menuPaintedForMount) {
            menuPaintedForMount = false;
            return;
          }
          if (isFloating) {
            forceMenuOnce = false;
            renderMenu();
            return;
          }
          if (forceMenuOnce || paletteMenuSession) {
            forceMenuOnce = false;
            renderMenu();
            return;
          }
          if (shouldAutoShowMenu(getRawValue())) {
            renderMenu();
          }
        });
        inp.addEventListener('input', () => {
          if (isFloating) {
            renderMenu();
            return;
          }
          if (paletteMenuSession || shouldAutoShowMenu(getRawValue())) {
            renderMenu();
          } else {
            closeMenu();
            syncAgentBanner(false);
          }
        });
        composer.addEventListener(
          'keydown',
          (e: KeyboardEvent) => {
            if (e.isComposing || e.keyCode === 229) return;
            if (composer.querySelector('[data-cmp-ac="1"]:not(.hidden)')) {
              return;
            }
            if (e.key === 'Escape' && isFloating && !sourcesPopover?.isOpen()) {
              if (card.querySelector(TRANSIENT_POPOVER_SELECTOR)) return;
              const top = getTopOpenPopup();
              if (omniPopup && top && top !== omniPopup) return;
              e.preventDefault();
              e.stopPropagation();
              closeFloatingOmni();
              return;
            }
            const shouldEnterSubmit =
              !isMobilePersistent ||
              paletteMenuSession ||
              (!menu.hidden && !e.shiftKey) ||
              (isPaletteCommandPrefix(getRawValue()) && !e.shiftKey) ||
              (!boundStageComposer && !e.shiftKey);
            if (
              e.key === 'Enter' &&
              (!e.shiftKey || e.metaKey || e.ctrlKey) &&
              shouldEnterSubmit
            ) {
              e.preventDefault();
              e.stopPropagation();
              void submitPalette();
              return;
            }
            if (menu.hidden) return;
            if (e.key === 'Escape' && !sourcesPopover?.isOpen()) {
              e.preventDefault();
              e.stopPropagation();
              closeMenu();
              return;
            }
            if (!currentItems.length) return;
            if (e.key === 'ArrowDown') {
              e.preventDefault();
              e.stopPropagation();
              userNavigated = true;
              selectedIdx =
                selectedIdx < currentItems.length - 1 ? selectedIdx + 1 : 0;
              paintMenu();
            } else if (e.key === 'ArrowUp') {
              e.preventDefault();
              e.stopPropagation();
              userNavigated = true;
              selectedIdx =
                selectedIdx > 0 ? selectedIdx - 1 : currentItems.length - 1;
              paintMenu();
            } else if (e.key === 'Tab' && currentItems.length > 0) {
              e.preventDefault();
              e.stopPropagation();
              const pick = currentItems[selectedIdx >= 0 ? selectedIdx : 0];
              const completion = pick.autocomplete || pick.title;
              if (completion && getRawValue().trim() !== completion.trim()) {
                setRawValue(completion);
                return;
              }
              void submitPalette();
            }
          },
          {capture: true},
        );
      }

      const sourcesWrap = core.api.sources
        ? createButton({
            label: 'Sources',
            variant: 'ghost',
            size: 'sm',
            title: 'Toggle omnibox sources',
            className: 'w-omni-sources-btn',
            onClick: () => sourcesPopover?.toggle(),
          })
        : null;
      const sourcesBtn = sourcesWrap
        ? (sourcesWrap.querySelector('button') as HTMLButtonElement | null)
        : null;
      if (sourcesBtn) {
        sourcesBtn.setAttribute('data-action', 'omni-sources');
        sourcesBtn.setAttribute('aria-expanded', 'false');
      }
      const syncSourcesBtnLabel = (): void => {
        if (!sourcesBtn || !core.api.sources) return;
        const hidden = core.api.sources.listSources().filter((s) => !s.enabled).length;
        const lbl = sourcesBtn.querySelector('.imp-btn-label');
        const nextText = hidden > 0 ? `Sources (${hidden} off)` : 'Sources';
        if (lbl) lbl.textContent = nextText;
        else sourcesBtn.textContent = nextText;
        sourcesBtn.setAttribute('aria-expanded', sourcesPopover?.isOpen() ? 'true' : 'false');
        sourcesBtn.classList.toggle('is-active', Boolean(sourcesPopover?.isOpen()));
      };
      const sourcesPopover = core.api.sources
        ? createSourcesPopover(
            core.api.sources,
            el,
            () => {
              syncSourcesBtnLabel();
              renderMenu();
            },
            (open) => {
              syncSourcesBtnLabel();
              if (open) {
                menu.hidden = true;
                syncAgentBanner(false);
              } else if (
                !closing &&
                !dismissingPopups &&
                (isFloating ||
                  paletteMenuSession ||
                  shouldAutoShowMenu(getRawValue()))
              ) {
                renderMenu();
              }
            },
          )
        : null;
      if (sourcesBtn && sourcesPopover) {
        sourcesBtn.onmousedown = (ev: MouseEvent) => ev.preventDefault();
        syncSourcesBtnLabel();
        card.addEventListener(
          'keydown',
          (e: KeyboardEvent) => {
            if (e.key === 'Escape' && sourcesPopover.isOpen()) {
              e.preventDefault();
              e.stopPropagation();
              sourcesPopover.close();
              getInputEl()?.focus();
            }
          },
          {capture: true},
        );
      }

      const dismissCompletionPopups = (): void => {
        if (dismissingPopups) return;
        dismissingPopups = true;
        try {
          forceMenuOnce = false;
          paletteMenuSession = false;
          sourcesPopover?.close();
          closeMenu();
          syncAgentBanner(false);
          composer.dismissPopovers?.();
        } finally {
          dismissingPopups = false;
        }
      };

      let pointerInCard = false;
      let pointerClearTimer = 0;
      let blurDismissTimer = 0;
      if (!isFloating) {
        card.addEventListener(
          'pointerdown',
          () => {
            pointerInCard = true;
            if (pointerClearTimer) window.clearTimeout(pointerClearTimer);
            pointerClearTimer = window.setTimeout(() => {
              pointerInCard = false;
              pointerClearTimer = 0;
            }, 400);
          },
          {capture: true},
        );
        const releasePointerInCard = (): void => {
          if (pointerClearTimer) window.clearTimeout(pointerClearTimer);
          pointerClearTimer = window.setTimeout(() => {
            pointerInCard = false;
            pointerClearTimer = 0;
          }, 120);
        };
        card.addEventListener('pointerup', releasePointerInCard, {capture: true});
        card.addEventListener('pointercancel', releasePointerInCard, {
          capture: true,
        });

        const scheduleBlurDismiss = (related: EventTarget | null): void => {
          if (blurDismissTimer) {
            window.clearTimeout(blurDismissTimer);
            blurDismissTimer = 0;
          }
          if (
            isFeedbackOverlayActive() ||
            isFeedbackInteractionTarget(document.activeElement) ||
            isFeedbackInteractionTarget(related)
          ) {
            return;
          }
          if (related instanceof Node && card.contains(related)) return;
          const delayMs = pointerInCard ? 140 : 0;
          blurDismissTimer = window.setTimeout(() => {
            blurDismissTimer = 0;
            if (
              isFeedbackOverlayActive() ||
              isFeedbackInteractionTarget(document.activeElement)
            ) {
              return;
            }
            if (!card.contains(document.activeElement)) {
              dismissCompletionPopups();
            }
          }, delayMs);
        };
        if (inp) {
          inp.addEventListener('blur', (ev: FocusEvent) =>
            scheduleBlurDismiss(ev.relatedTarget),
          );
        }
        card.addEventListener('focusout', (ev: FocusEvent) =>
          scheduleBlurDismiss(ev.relatedTarget),
        );
      }

      if (typeof window !== 'undefined') {
        const onSourcesChanged = (): void => {
          syncSourcesBtnLabel();
          if (sourcesPopover?.isOpen()) sourcesPopover.render();
          else if (!closing && !menu.hidden) renderMenu();
        };
        window.addEventListener(OMNIBOX_SOURCES_CHANGED_EVENT, onSourcesChanged);
        const mountSig = (ctx as Partial<WidgetMountContext>).signal;
        if (mountSig) {
          mountSig.addEventListener(
            'abort',
            () => window.removeEventListener(OMNIBOX_SOURCES_CHANGED_EVENT, onSourcesChanged),
            {once: true},
          );
        }
      }

      if (isFloating) {
        const sc = getShortcuts();
        const kbdText = sc
          ? sc.format(sc.get().toggle_omni) || sc.format('Mod+Shift+p')
          : 'Mod+Shift+p';
        const bar = el(
          'div',
          {class: 'w-omni-bar'},
          el('span', {class: 'w-omni-bar-title'}, 'Command Palette'),
          el(
            'span',
            {class: 'w-omni-bar-actions'},
            ...(sourcesWrap ? [sourcesWrap] : []),
            el('kbd', {class: 'w-shortcut-kbd', 'data-omni-kbd': '1'}, kbdText),
            el('span', {}, 'Esc to close'),
          ),
        );
        const closeBtn = el(
          'button',
          {
            type: 'button',
            class: 'w-omni-close',
            'data-action': 'omni-close',
            'aria-label': 'Close command palette',
            title: 'Close (Esc)',
          },
          '×',
        );
        closeBtn.onclick = () => closeFloatingOmni();
        bar.querySelector('.w-omni-bar-actions')?.appendChild(closeBtn);
        card.append(
          bar,
          ...(sourcesPopover ? [sourcesPopover.el] : []),
          agentWarnHost,
          composer,
          menu,
        );

        omniPopup = createPopup({
          className: 'w-omni-backdrop',
          cardClassName: 'w-omni-dock',
          ariaLabel: 'Command Palette',
          hideHeader: true,
          mobileSheet: false,
          open: false,
          onClose: () => closeFloatingOmni(),
        });
        omniPopup.setAttribute('role', 'dialog');
        omniPopup.setAttribute('aria-modal', 'true');
        omniPopup.setAttribute('aria-label', 'Command Palette');
        omniPopup.dataset.omniBackdrop = '1';
        omniPopup.bodyEl!.appendChild(card);
        if (inp) {
          inp.setAttribute('autofocus', '');
          const prefill = host.getOmniPrefill?.();
          if (typeof prefill === 'string' && prefill.length > 0) {
            host.setOmniPrefill?.(undefined);
            setRawValue(prefill);
            renderMenu();
            menuPaintedForMount = true;
          } else {
            renderMenu();
            menuPaintedForMount = true;
          }
        }
        body.appendChild(omniPopup);
        omniPopup.open(undefined, triggerFocusEl);
        if (inp && document.activeElement !== inp) {
          inp.focus({preventScroll: true});
        }
        const parentLayer =
          body.closest('#floatingLayer') || body.parentElement;
        if (parentLayer && typeof MutationObserver === 'function') {
          const obs = new MutationObserver(() => {
            if (!omniPopup?.isConnected) {
              obs.disconnect();
              if (!closing) {
                closing = true;
                if (omniPopup?.isOpen()) omniPopup.close();
                scheduleRestoreTriggerFocus();
              }
            }
          });
          obs.observe(parentLayer, {childList: true});
        }
        const mountSig = (ctx as Partial<WidgetMountContext>).signal;
        if (mountSig) {
          const cleanupOnAbort = (): void => {
            if (!closing) {
              closing = true;
              if (omniPopup?.isOpen()) omniPopup.close();
              scheduleRestoreTriggerFocus();
            }
          };
          if (mountSig.aborted) cleanupOnAbort();
          else mountSig.addEventListener('abort', cleanupOnAbort, {once: true});
        }
      } else {
        card.classList.add('w-omni-inline');
        card.append(menu, ...(sourcesPopover ? [sourcesPopover.el] : []), agentWarnHost, composer);
        body.appendChild(card);
        if (isMobilePersistent) {
          const syncMobileOmniHeight = (): void => {
            if (!card.isConnected) return;
            const h = Math.ceil(card.getBoundingClientRect().height);
            if (h > 0) {
              document.documentElement.style.setProperty(
                '--imp-mobile-omni-h',
                `${h}px`,
              );
            }
          };
          syncMobileOmniHeight();
          requestAnimationFrame(syncMobileOmniHeight);
          const ro =
            typeof ResizeObserver === 'function'
              ? new ResizeObserver(syncMobileOmniHeight)
              : null;
          ro?.observe(card);
          const stageEl = document.getElementById('stage');
          let stageRaf = 0;
          const scheduleStageSync = (): void => {
            if (stageRaf) return;
            stageRaf = requestAnimationFrame(() => {
              stageRaf = 0;
              if (!card.isConnected) return;
              syncMobileStageTarget();
            });
          };
          const stageObs =
            stageEl && typeof MutationObserver === 'function'
              ? new MutationObserver(scheduleStageSync)
              : null;
          stageObs?.observe(stageEl!, {
            childList: true,
            subtree: true,
            attributes: true,
            attributeFilter: [
              'hidden',
              'class',
              'data-channel-tag',
              'data-thread-root-id',
            ],
          });
          const onOpenMenu = (ev: Event): void => {
            const detail = (ev as CustomEvent<{prefill?: string}>).detail;
            forceMenuOnce = true;
            paletteMenuSession = true;
            if (typeof detail?.prefill === 'string') {
              setRawValue(detail.prefill);
            }
            renderMenu();
            menuPaintedForMount = true;
          };
          const onCloseMenu = (): void => {
            dismissCompletionPopups();
          };
          const onDocPointerDown = (ev: PointerEvent): void => {
            const t = ev.target;
            if (!(t instanceof Node) || card.contains(t)) return;
            if (t instanceof Element && t.closest('[data-widget="omni-btn"]')) {
              return;
            }
            if (isFeedbackOverlayActive() || isFeedbackInteractionTarget(t)) {
              return;
            }
            const hasAnyOpen =
              !menu.hidden ||
              Boolean(sourcesPopover?.isOpen()) ||
              Boolean(composer.querySelector('[data-cmp-ac="1"]:not(.hidden)'));
            if (hasAnyOpen) {
              dismissCompletionPopups();
            }
          };
          const initVv =
            typeof window !== 'undefined' ? window.visualViewport : null;
          let lastVvW = initVv ? Math.round(initVv.width) : window.innerWidth;
          let lastVvH = initVv ? Math.round(initVv.height) : window.innerHeight;
          let minKbVvH: number | null =
            initVv && window.innerHeight - initVv.height >= 100
              ? Math.round(initVv.height)
              : null;
          const onVvResize = (): void => {
            const vv =
              typeof window !== 'undefined' ? window.visualViewport : null;
            if (!vv || !card.isConnected) return;
            const curW = Math.round(vv.width);
            const curH = Math.round(vv.height);
            if (curW !== lastVvW) {
              lastVvW = curW;
              lastVvH = curH;
              minKbVvH = window.innerHeight - curH >= 100 ? curH : null;
              return;
            }
            if (curH < lastVvH) {
              minKbVvH = minKbVvH === null ? curH : Math.min(minKbVvH, curH);
            } else if (minKbVvH !== null && curH - minKbVvH >= 100) {
              minKbVvH = null;
              const hasAnyOpen =
                !menu.hidden ||
                Boolean(sourcesPopover?.isOpen()) ||
                Boolean(
                  composer.querySelector('[data-cmp-ac="1"]:not(.hidden)'),
                );
              if (hasAnyOpen) {
                dismissCompletionPopups();
              }
            }
            lastVvH = curH;
          };
          body.addEventListener('imp:omni-open', onOpenMenu);
          body.addEventListener('imp:omni-close', onCloseMenu);
          document.addEventListener('pointerdown', onDocPointerDown, {
            capture: true,
          });
          window.visualViewport?.addEventListener('resize', onVvResize);
          window.addEventListener('resize', onVvResize);
          const cleanupObs = (): void => {
            ro?.disconnect();
            stageObs?.disconnect();
            if (stageRaf) cancelAnimationFrame(stageRaf);
            if (blurDismissTimer) window.clearTimeout(blurDismissTimer);
            if (pointerClearTimer) window.clearTimeout(pointerClearTimer);
            body.removeEventListener('imp:omni-open', onOpenMenu);
            body.removeEventListener('imp:omni-close', onCloseMenu);
            document.removeEventListener('pointerdown', onDocPointerDown, {
              capture: true,
            });
            window.visualViewport?.removeEventListener('resize', onVvResize);
            window.removeEventListener('resize', onVvResize);
          };
          const mountSig = (ctx as Partial<WidgetMountContext>).signal;
          if (mountSig) {
            if (mountSig.aborted) cleanupObs();
            else mountSig.addEventListener('abort', cleanupObs, {once: true});
          }
        }
      }
    },
  });
}
