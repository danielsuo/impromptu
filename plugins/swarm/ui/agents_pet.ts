// swarm.agents_pet — Passive top-right icon-only 4-mood animated 20x20 geometric cat pet (WORKBENCH.md §5.5).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, effect, signal } from '@imp/core/reactive.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { defineIcon } from '@imp/components/icon.js';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list.js';
import { type ImpPopover, resolveAuxOpenKey, resolveAuxPlacement } from '@imp/components/popover.js';
import { type ImpRow, defineRow } from '@imp/components/row.js';
import {
  type AgentState,
  type AgentsMoodResult,
  type ClassifiedAgent,
  type ClassifyMoodOptions,
  DEFAULT_WORKING_HOLD_MS,
  createMoodTracker,
  projectAgents,
  projectStoreGraph,
  resolveViewerHandle,
} from './graph.js';
import { type ProfileResolveContext, collectProfileContext, createAgentLink, setMentionText } from './tokens.js';
import { lazyQueryNodes } from './bus.js';
import {
  acquireSwarmBus,
  attachControlTooltip,
  collectGraphEdges,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryNodes,
} from './message_body.js';

export const SWARM_AGENTS_PET_KIND = 'swarm.agents_pet' as const;
const SVG_NS = 'http://www.w3.org/2000/svg';
const HOVER_OPEN_MS = 220;
const PAT_DURATION_MS = 420;
const QUIET_LABEL_OFF = 'Quiet motion: pause companion animation (does not pause agents)';
const QUIET_LABEL_ON = 'Quiet motion on: resume companion animation (does not pause agents)';

export const SWARM_AGENTS_PET_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    quiet: Object.freeze({ type: 'boolean' }),
    staleAfterMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    offlineTtlMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    workingHoldMs: Object.freeze({ type: 'number', minimum: 0 }),
    now: Object.freeze({ type: 'number', minimum: 0 }),
  }),
});

export const SWARM_AGENTS_PET_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_AGENTS_PET_KIND,
  title: 'Agents',
  description: 'Passive top-right icon-only 4-mood animated cat companion reflecting live agent health.',
  icon: 'cat',
  mode: 'module',
  entry: 'ui/dist/agents_pet.js',
  slot: 'bottom-nav',
  order: 40,
  paramsSchema: SWARM_AGENTS_PET_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>(['ui.read', 'ui.navigate', 'state.read']),
    reads: Object.freeze(['*']),
  }),
});

const STATE_BADGE_TONE: Readonly<Record<AgentState, BadgeTone>> = {
  error: 'danger', throttled: 'danger', blocked: 'warn', stale: 'warn',
  working: 'ok', idle: 'neutral', offline: 'neutral',
};

function svgEl<K extends keyof SVGElementTagNameMap>(
  doc: Document,
  tag: K,
  attrs: Readonly<Record<string, string>>,
): SVGElementTagNameMap[K] {
  const el = doc.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}

function makeCatLayerSvg(doc: Document, cls: string, sizePx: 20 | 28): SVGSVGElement {
  return svgEl(doc, 'svg', {
    class: cls,
    viewBox: '0 0 20 20',
    width: String(sizePx),
    height: String(sizePx),
    fill: 'none',
    'aria-hidden': 'true',
    focusable: 'false',
  });
}

/**
 * Builds the 20x20 (or 28x28 popover) geometric stroke-SVG cat stage with each animated part
 * isolated on its own outer SVG/HTML box so every keyframe runs on the GPU compositor at 120Hz
 * (zero inner SVG `<g>`/`<path>`/`<circle>` main-thread repaint frames).
 */
function buildCatPetStage(doc: Document, sizePx: 20 | 28 = 20): HTMLSpanElement {
  const stage = doc.createElement('span');
  stage.className = sizePx === 28 ? 'swarm-cat-stage swarm-cat-stage-lg' : 'swarm-cat-stage';
  stage.setAttribute('aria-hidden', 'true');

  const bob = doc.createElement('span');
  bob.className = 'swarm-cat-bob';

  const tailSvg = makeCatLayerSvg(doc, 'swarm-cat-layer swarm-cat-tail-layer', sizePx);
  tailSvg.appendChild(svgEl(doc, 'path', {
    class: 'swarm-cat-tail',
    d: 'M14.9 15.6 C17.5 15.5 18.4 13.2 17.2 11.5',
    stroke: 'currentColor',
    'stroke-width': '1.4',
    'stroke-linecap': 'round',
  }));

  const faceSvg = makeCatLayerSvg(
    doc,
    sizePx === 28 ? 'swarm-cat-svg swarm-cat-svg-lg swarm-cat-layer' : 'swarm-cat-svg swarm-cat-layer',
    sizePx,
  );
  const whiskers = svgEl(doc, 'g', { class: 'swarm-cat-whiskers' });
  whiskers.append(
    svgEl(doc, 'path', { d: 'M1.9 11.9 L3.8 12.2', stroke: 'currentColor', 'stroke-width': '1.2', 'stroke-linecap': 'round' }),
    svgEl(doc, 'path', { d: 'M18.1 11.9 L16.2 12.2', stroke: 'currentColor', 'stroke-width': '1.2', 'stroke-linecap': 'round' }),
  );
  const sleep = svgEl(doc, 'g', { class: 'swarm-cat-pose swarm-cat-pose-sleeping' });
  sleep.append(
    svgEl(doc, 'path', { d: 'M6.6 11.4 Q7.6 12.4 8.6 11.4', stroke: 'currentColor', 'stroke-width': '1.3', 'stroke-linecap': 'round' }),
    svgEl(doc, 'path', { d: 'M11.4 11.4 Q12.4 12.4 13.4 11.4', stroke: 'currentColor', 'stroke-width': '1.3', 'stroke-linecap': 'round' }),
    svgEl(doc, 'path', { class: 'swarm-cat-zzz', d: 'M15.4 1.9 H17.9 L15.4 4.4 H17.9', stroke: 'currentColor', 'stroke-width': '1.15', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' }),
  );
  const work = svgEl(doc, 'g', { class: 'swarm-cat-pose swarm-cat-pose-working' });
  work.append(
    svgEl(doc, 'circle', { cx: '7.6', cy: '11.1', r: '1.15', fill: 'currentColor' }),
    svgEl(doc, 'circle', { cx: '12.4', cy: '11.1', r: '1.15', fill: 'currentColor' }),
    svgEl(doc, 'circle', { class: 'swarm-cat-work-spark', cx: '10', cy: '3.0', r: '1.0', fill: 'currentColor' }),
  );
  const attn = svgEl(doc, 'g', { class: 'swarm-cat-pose swarm-cat-pose-attention' });
  attn.append(
    svgEl(doc, 'circle', { cx: '7.5', cy: '11.0', r: '1.35', fill: 'currentColor' }),
    svgEl(doc, 'circle', { cx: '12.5', cy: '11.0', r: '1.35', fill: 'currentColor' }),
  );
  faceSvg.append(
    svgEl(doc, 'path', {
      class: 'swarm-cat-head',
      d: 'M4.7 8.5 L4.1 3.9 L8.0 6.3 Q10 5.8 12.0 6.3 L15.9 3.9 L15.3 8.5 C16.3 10.0 16.4 12.7 15.3 14.6 C14.2 16.2 12.3 17.0 10.0 17.0 C7.7 17.0 5.8 16.2 4.7 14.6 C3.6 12.7 3.7 10.0 4.7 8.5 Z',
      stroke: 'currentColor',
      'stroke-width': '1.4',
      'stroke-linejoin': 'round',
    }),
    whiskers,
    svgEl(doc, 'path', { class: 'swarm-cat-muzzle', d: 'M9.2 13.5 Q10 14.2 10.8 13.5', stroke: 'currentColor', 'stroke-width': '1.2', 'stroke-linecap': 'round' }),
    sleep,
    work,
    attn,
  );

  const idleEyesSvg = makeCatLayerSvg(doc, 'swarm-cat-layer swarm-cat-eyes-layer', sizePx);
  idleEyesSvg.append(
    svgEl(doc, 'circle', { class: 'swarm-cat-eye', cx: '7.6', cy: '11.3', r: '1.0', fill: 'currentColor' }),
    svgEl(doc, 'circle', { class: 'swarm-cat-eye', cx: '12.4', cy: '11.3', r: '1.0', fill: 'currentColor' }),
  );

  const sparkSvg = makeCatLayerSvg(doc, 'swarm-cat-layer swarm-cat-spark-layer', sizePx);
  sparkSvg.appendChild(svgEl(doc, 'path', {
    class: 'swarm-cat-pat-spark',
    d: 'M10 1.4 V3.8 M8.8 2.6 H11.2',
    stroke: 'currentColor',
    'stroke-width': '1.2',
    'stroke-linecap': 'round',
  }));

  bob.append(tailSvg, faceSvg, idleEyesSvg, sparkSvg);

  const cueSvg = makeCatLayerSvg(doc, 'swarm-cat-layer swarm-cat-cue-layer', sizePx);
  cueSvg.append(
    svgEl(doc, 'circle', { class: 'swarm-cat-cue swarm-cat-cue-dot', cx: '3.1', cy: '3.4', r: '2.2' }),
    svgEl(doc, 'path', { class: 'swarm-cat-cue swarm-cat-cue-triangle', d: 'M3.1 1.2 L5.5 5.4 H0.7 Z', 'stroke-linejoin': 'round' }),
  );

  stage.append(bob, cueSvg);
  return stage;
}


export interface SwarmAgentsPetMountOptions extends ClassifyMoodOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly getEdges?: () => readonly import('@imp/core/state.js').EdgeRecord[];
  readonly getViewerUserName?: () => string;
}

export function createSwarmAgentsPetFactory(mountOpts: SwarmAgentsPetMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineButton(); defineBadge(); defineIcon(); defineList(); defineRow();
    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);

    const readNow = (): number => {
      const p = paramsSig.peek()['now'];
      return typeof p === 'number' && Number.isFinite(p) ? p : (mountOpts.now ?? Date.now)();
    };
    const nowSig = signal<number>(readNow());

    // Lightweight timer strictly for stale-heartbeat aging and 1,500ms working->idle hysteresis release (zero rAF loops).
    const tickMs = mountOpts.tickMs ?? 15_000;
    if (tickMs > 0 && win) {
      const iv = win.setInterval(() => { nowSig.value = readNow(); }, tickMs);
      sig.addEventListener('abort', () => win.clearInterval(iv), { once: true });
    }
    let holdTimer: ReturnType<typeof setTimeout> | null = null;
    let patTimer: ReturnType<typeof setTimeout> | null = null;
    const clearAllTimers = (): void => {
      if (holdTimer !== null) { clearTimeout(holdTimer); holdTimer = null; }
      if (patTimer !== null) { clearTimeout(patTimer); patTimer = null; }
    };
    sig.addEventListener('abort', clearAllTimers, { once: true });

    const quietPersisted = ctx.state.local<boolean>('persisted', 'swarm.pet.quiet', false);
    const reducedMotion = signal<boolean>(false);
    const syncReducedMotion = (): void => {
      const mq = win?.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
      const dm = doc.documentElement.dataset['motion'];
      const attr = dm === 'reduce' || dm === 'reduced';
      reducedMotion.value = attr || (dm !== 'full' && mq);
    };
    syncReducedMotion();
    if (win?.matchMedia) {
      const mql = win.matchMedia('(prefers-reduced-motion: reduce)');
      mql.addEventListener('change', syncReducedMotion, { signal: sig });
    }
    if (typeof MutationObserver !== 'undefined') {
      const mo = new MutationObserver(syncReducedMotion);
      mo.observe(doc.documentElement, { attributes: true, attributeFilter: ['data-motion'] });
      sig.addEventListener('abort', () => mo.disconnect(), { once: true });
    }

    // Host wrapper + passive top-right icon-only button (0 visible label text).
    const host = doc.createElement('div');
    host.className = 'swarm-agents-pet';
    host.dataset['surface'] = SWARM_AGENTS_PET_KIND;

    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'swarm-agents-pet-btn';
    btn.dataset['mood'] = 'sleeping';
    btn.dataset['tone'] = 'neutral';
    btn.dataset['quiet'] = 'false';
    btn.setAttribute('aria-label', 'Agents: none active');
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    const stageWrap = doc.createElement('span');
    stageWrap.className = 'swarm-agents-pet-wrap';
    stageWrap.appendChild(buildCatPetStage(doc, 20));
    const countBadge = doc.createElement('imp-badge') as ImpBadge;
    countBadge.className = 'swarm-agents-pet-badge';
    countBadge.variant = 'solid';
    countBadge.tone = 'accent';
    countBadge.size = 'sm';
    countBadge.dataset['corner'] = 'top-end';
    countBadge.dataset['part'] = 'count';
    countBadge.setAttribute('aria-hidden', 'true');
    countBadge.hidden = true;
    stageWrap.appendChild(countBadge);
    btn.appendChild(stageWrap);
    host.appendChild(btn);

    const tip = attachControlTooltip(doc, host, btn, 'Agents: none active');

    // Hover-intent / aux-arrow compact breakdown <imp-popover> on shared [data-imp-aux="hover"] surface.
    const popover = doc.createElement('imp-popover') as ImpPopover;
    popover.className = 'swarm-agents-pet-popover';
    popover.dataset['impAux'] = 'hover';
    popover.dataset['hoverDelay'] = String(HOVER_OPEN_MS);
    popover.trigger = 'hover';
    popover.placement = resolveAuxPlacement(root);
    popover.setAttribute('role', 'dialog');
    popover.setAttribute('aria-label', 'Agents summary');
    popover.anchor = btn;

    const popCard = doc.createElement('div');
    popCard.className = 'swarm-pet-pop';
    popCard.dataset['impAux'] = '';

    const popHead = doc.createElement('div');
    popHead.className = 'swarm-pet-pop-head';
    popHead.dataset['aux'] = 'header';

    const spriteBtn = doc.createElement('button');
    spriteBtn.type = 'button';
    spriteBtn.className = 'swarm-pet-pop-sprite';
    spriteBtn.dataset['action'] = 'pat-pet';
    spriteBtn.setAttribute('aria-label', 'Pat companion');
    spriteBtn.appendChild(buildCatPetStage(doc, 28));

    const headlineEl = Object.assign(doc.createElement('span'), {
      className: 'swarm-pet-pop-headline',
      textContent: 'All quiet',
    });
    headlineEl.dataset['aux'] = 'title';

    const quietBtn = doc.createElement('imp-button') as ImpButton;
    quietBtn.className = 'swarm-pet-quiet-btn';
    quietBtn.variant = 'ghost';
    quietBtn.size = 'sm';
    quietBtn.iconOnly = true;
    quietBtn.dataset['action'] = 'toggle-quiet';
    quietBtn.setAttribute('aria-label', QUIET_LABEL_OFF);
    quietBtn.setAttribute('aria-pressed', 'false');
    quietBtn.appendChild(makeIconEl(doc, 'moon'));

    popHead.append(spriteBtn, headlineEl, quietBtn);

    const emptyEl = Object.assign(doc.createElement('p'), {
      className: 'swarm-pet-pop-empty',
      textContent: 'No active agents.',
    });
    emptyEl.dataset['aux'] = 'empty';
    emptyEl.hidden = true;

    const openAgent = (handle: string): void => {
      setPopoverOpen(false);
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: handle, human: '', focus: '' });
    };
    const openHuman = (human: string): void => {
      setPopoverOpen(false);
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human, focus: '' });
    };
    const rowCache = new Map<string, { row: ImpRow; badge: ImpBadge; sub: HTMLSpanElement; detail: string }>();
    sig.addEventListener('abort', () => rowCache.clear(), { once: true });

    const priorityList = doc.createElement('imp-list') as ImpList<ClassifiedAgent>;
    priorityList.className = 'swarm-pet-pop-list';
    priorityList.dataset['aux'] = 'list';
    priorityList.selection = 'none';
    priorityList.estimateSize = 38;
    priorityList.setAttribute('aria-label', 'Priority agents');
    priorityList.itemKey = (a) => a.id;
    priorityList.renderItem = (a) => {
      let entry = rowCache.get(a.id);
      if (!entry) {
        const row = doc.createElement('imp-row') as ImpRow;
        row.className = 'swarm-pet-pop-row';
        row.dataset['agentId'] = a.id;
        row.interactive = true;

        const body = doc.createElement('div');
        body.className = 'swarm-pet-pop-row-main';
        body.dataset['aux'] = 'main';
        const idEl = createAgentLink(doc, a.id, {
          className: 'swarm-pet-pop-id',
          onOpenAgent: openAgent,
          signal: sig,
        });
        idEl.dataset['aux'] = 'title';
        const sub = Object.assign(doc.createElement('span'), { className: 'swarm-pet-pop-detail' });
        sub.dataset['aux'] = 'sub';
        body.append(idEl, sub);

        const badge = doc.createElement('imp-badge') as ImpBadge;
        badge.dataset['slot'] = 'trailing';
        badge.variant = 'dot';
        badge.size = 'sm';

        row.append(body, badge);
        entry = { row, badge, sub, detail: '' };
        rowCache.set(a.id, entry);
      }
      if (entry.row.dataset['state'] !== a.state) entry.row.dataset['state'] = a.state;
      const tone = STATE_BADGE_TONE[a.state];
      if (entry.badge.tone !== tone) entry.badge.tone = tone;
      if (entry.badge.textContent !== a.stateLabel) entry.badge.textContent = a.stateLabel;
      const detail = a.attentionReason || a.activeForm || a.activitySummary || a.role || a.stateLabel;
      if (entry.detail !== detail) {
        entry.detail = detail;
        entry.sub.title = detail;
        setMentionText(entry.sub, detail, { onOpenAgent: openAgent, onOpenHuman: openHuman, getProfileContext: () => latestProfileCtx, signal: sig });
      }
      return entry.row;
    };

    const popFoot = doc.createElement('div');
    popFoot.className = 'swarm-pet-pop-foot';
    popFoot.dataset['aux'] = 'footer';
    const metaEl = doc.createElement('span');
    metaEl.className = 'swarm-pet-pop-meta';
    metaEl.dataset['aux'] = 'meta';
    metaEl.hidden = true;
    const openAllBtn = doc.createElement('imp-button') as ImpButton;
    openAllBtn.variant = 'ghost';
    openAllBtn.size = 'sm';
    openAllBtn.dataset['action'] = 'open-agents';
    openAllBtn.setAttribute('aria-label', 'View all agents');
    const openAllArrow = makeIconEl(doc, 'arrow-right');
    openAllArrow.setAttribute('size', 'sm');
    openAllBtn.append(Object.assign(doc.createElement('span'), { textContent: 'View all' }), openAllArrow);
    popFoot.append(metaEl, openAllBtn);

    popCard.append(popHead, emptyEl, priorityList, popFoot);
    popover.appendChild(popCard);
    // Keep inside <imp-popover> (outside the header row) so expanded-rail tooltip suppression
    // skips it, hovering the tooltip stays inside the popover, and header geometry stays fixed.
    const quietTip = attachControlTooltip(doc, popover, quietBtn, QUIET_LABEL_OFF);
    quietTip.placement = 'top-end';
    host.appendChild(popover);
    root.replaceChildren(host);

    const patCount = signal<number>(0);
    const pat = (): void => {
      patCount.value = patCount.peek() + 1;
      if (btn.dataset['quiet'] === 'true') return;
      spriteBtn.dataset['patted'] = 'true';
      if (patTimer !== null) clearTimeout(patTimer);
      patTimer = setTimeout(() => {
        patTimer = null;
        delete spriteBtn.dataset['patted'];
      }, PAT_DURATION_MS);
    };

    let latestMood: AgentsMoodResult | null = null;
    let renderedPriority: readonly ClassifiedAgent[] | null = null;
    const syncPriorityList = (): void => {
      const items = latestMood?.priorityAgents ?? [];
      const empty = items.length === 0;
      if (priorityList.hidden !== empty) priorityList.hidden = empty;
      if (emptyEl.hidden !== !empty) emptyEl.hidden = !empty;
      const online = latestMood?.counts.online ?? items.length;
      const showMeta = !empty && online > items.length;
      if (metaEl.hidden !== !showMeta) metaEl.hidden = !showMeta;
      const metaText = showMeta ? `${items.length} of ${online}` : '';
      if (metaEl.textContent !== metaText) metaEl.textContent = metaText;
      if (empty) {
        if (renderedPriority !== null) {
          renderedPriority = null;
          rowCache.clear();
          priorityList.items = [];
        }
        return;
      }
      if (!popover.open || renderedPriority === items) return;
      renderedPriority = items;
      const keep = new Set(items.map((a) => a.id));
      for (const k of rowCache.keys()) if (!keep.has(k)) rowCache.delete(k);
      priorityList.items = items;
    };

    const setPopoverOpen = (open: boolean): void => {
      if (open) {
        popover.placement = resolveAuxPlacement(btn);
        if (!popover.open) popover.show(btn);
        syncPriorityList();
        btn.setAttribute('aria-expanded', 'true');
      } else {
        quietTip.hide();
        popover.hide();
        btn.setAttribute('aria-expanded', 'false');
      }
    };

    let ensurePopoverMessages: () => void = () => {};
    popover.addEventListener('imp-open-change', (e: Event) => {
      if (e.target !== popover) return;
      const isOpen = popover.open;
      btn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
      tip.disabled = isOpen || btn.disabled;
      if (isOpen) {
        ensurePopoverMessages();
        popover.placement = resolveAuxPlacement(btn);
        syncPriorityList();
        popover.updatePosition?.();
      } else {
        quietTip.hide();
      }
    }, { signal: sig });
    popover.addEventListener('imp-close', (e: Event) => {
      if (e.target !== popover) return;
      quietTip.hide();
      btn.setAttribute('aria-expanded', 'false');
    }, { signal: sig });

    // Click navigates to ?view=agents; aux arrow (ArrowDown or rail inline arrow) opens popover; Escape closes & restores focus.
    const goToAgents = (attentionOnly = false): void => {
      setPopoverOpen(false);
      navigateSwarm(doc, bus, ctx, {
        view: 'agents',
        agent: '',
        focus: '',
        ...(attentionOnly ? { status: 'attention' } : {}),
      });
    };

    btn.addEventListener('click', () => { goToAgents(false); }, { signal: sig });
    btn.addEventListener('keydown', (e: KeyboardEvent) => {
      if (!btn.disabled && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && e.key === resolveAuxOpenKey(btn)) {
        e.preventDefault();
        e.stopPropagation();
        setPopoverOpen(true);
        spriteBtn.focus({ preventScroll: true });
      } else if (e.key === 'Escape' && !e.defaultPrevented && popover.open) {
        e.preventDefault();
        e.stopPropagation();
        if (quietTip.open) {
          quietTip.hide();
        } else {
          setPopoverOpen(false);
        }
      }
    }, { signal: sig });
    popover.addEventListener('keydown', (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.defaultPrevented) {
        e.preventDefault();
        e.stopPropagation();
        if (quietTip.open) {
          quietTip.hide();
        } else {
          setPopoverOpen(false);
          btn.focus({ preventScroll: true });
        }
      }
    }, { signal: sig });

    spriteBtn.addEventListener('click', pat, { signal: sig });
    openAllBtn.addEventListener('click', () => {
      goToAgents(latestMood?.mood === 'attention');
    }, { signal: sig });
    quietBtn.addEventListener('imp-action', () => {
      void ctx.dispatch('swarm.agents_pet.quiet');
    }, { signal: sig });
    priorityList.addEventListener('imp-activate', (e: Event) => {
      const a = (e as CustomEvent<ListActivateDetail<ClassifiedAgent>>).detail.item;
      setPopoverOpen(false);
      if (a.activeThreadId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', thread: a.activeThreadId });
      } else if (a.activeMessageId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', focus: a.activeMessageId });
      } else {
        navigateSwarm(doc, bus, ctx, { view: 'agents', agent: a.id, human: '', focus: '' });
      }
    }, { signal: sig });

    let latestProfileCtx: ProfileResolveContext | undefined;
    const tracker = createMoodTracker({
      ...(mountOpts.staleAfterMs !== undefined ? { staleAfterMs: mountOpts.staleAfterMs } : {}),
      ...(mountOpts.offlineTtlMs !== undefined ? { offlineTtlMs: mountOpts.offlineTtlMs } : {}),
      ...(mountOpts.workingHoldMs !== undefined ? { workingHoldMs: mountOpts.workingHoldMs } : {}),
    });

    const actorsQuery = queryNodes(ctx.state, undefined, sig, ['actor', 'agent']);
    // Derive pet mood directly from `actorsQuery` + live stream deltas (zero boot message/edge dump);
    // lazily fetch a bounded recent-message slice only when the summary popover is opened.
    const msgLazy = lazyQueryNodes(ctx.state, undefined, sig, ['message', 'post'], {
      limit: 50,
      orderBy: { field: 'updated_at', dir: 'desc' },
      fallback: bus.liveMessages,
    });
    ensurePopoverMessages = () => { msgLazy.ensure(); };
    // Track only the offline snapshot clock so unrelated live `lastSeq` bumps do not re-project.
    const offlineSyncedAtSig = computed<number | null>(() => {
      const s = ctx.state.sync?.value;
      return s?.phase === 'offline' && typeof s.lastSyncedAt === 'number' && Number.isFinite(s.lastSyncedAt)
        ? s.lastSyncedAt
        : null;
    });
    const selfIdSig = computed(() => {
      void nowSig.value;
      const raw = paramsSig.value['selfId'];
      return typeof raw === 'string' && raw.trim()
        ? resolveViewerHandle(raw)
        : resolveViewerHandle(mountOpts.getViewerUserName?.());
    });
    // `collectGraphEdges` reads only actor IDs; keep message-graph projection off actor heartbeats.
    const actorIdsSig = computed(
      () => actorsQuery.value.items,
      { equals: (a, b) => a.length === b.length && a.every((n, i) => n.id === b[i]!.id) },
    );
    const graphSig = computed(() => {
      const mq = msgLazy.query.value;
      const liveEdges = bus.liveStreamActive.value ? bus.liveEdges.value : undefined;
      const edges = collectGraphEdges(ctx.state, mq.items, actorIdsSig.value, undefined, mountOpts.getEdges, liveEdges);
      const graph = mq.items.length > 0 ? projectStoreGraph(mq.items, edges, { selfId: selfIdSig.value }) : null;
      return { edges, graph };
    });

    const viewModel = computed(() => {
      const aq = actorsQuery.value;
      const params = paramsSig.value;
      const pNow = typeof params['now'] === 'number' && Number.isFinite(params['now']) ? params['now'] : null;
      const syncedNow = offlineSyncedAtSig.value;
      void nowSig.value;
      const nowMs = pNow ?? syncedNow ?? (mountOpts.now ?? Date.now)();
      const pQuiet = typeof params['quiet'] === 'boolean' ? params['quiet'] : null;
      const quietSetting = pQuiet ?? quietPersisted.value;
      const staticPose = quietSetting || reducedMotion.value;
      const staleAfterMs = typeof params['staleAfterMs'] === 'number' ? params['staleAfterMs'] : mountOpts.staleAfterMs;
      const offlineTtlMs = typeof params['offlineTtlMs'] === 'number' ? params['offlineTtlMs'] : mountOpts.offlineTtlMs;
      const holdMs = typeof params['workingHoldMs'] === 'number'
        ? params['workingHoldMs']
        : (mountOpts.workingHoldMs ?? DEFAULT_WORKING_HOLD_MS);

      const { edges, graph } = graphSig.value;
      latestProfileCtx = collectProfileContext(aq.items, graph?.messagesById.values(), selfIdSig.value);
      const agents = projectAgents(aq.items, edges, nowMs, {
        ...(staleAfterMs !== undefined ? { staleAfterMs } : {}),
        ...(offlineTtlMs !== undefined ? { offlineTtlMs } : {}),
        ...(graph ? { activityById: graph.agentActivityById } : {}),
      });
      const result = tracker.evaluate(agents, nowMs);
      return { result, quietSetting, staticPose, holdMs, nowMs };
    });

    const drv = attachDrivable(host, {
      kind: SWARM_AGENTS_PET_KIND,
      key: SWARM_AGENTS_PET_KIND,
      label: 'Agents',
      state: () => {
        const vm = viewModel.peek();
        return {
          mood: vm.result.mood,
          tone: vm.result.tone,
          glyph: vm.result.glyph,
          held: vm.result.held,
          ariaLabel: vm.result.ariaLabel,
          headline: vm.result.headline,
          quiet: vm.quietSetting,
          staticPose: vm.staticPose,
          popoverOpen: popover.open,
          patCount: patCount.peek(),
          total: vm.result.counts.total,
          working: vm.result.counts.working,
          idle: vm.result.counts.idle,
          attention: vm.result.counts.attention,
        };
      },
    }, { signal: sig });

    effect(() => {
      const vm = viewModel.value;
      const r = vm.result;
      latestMood = r;

      btn.dataset['mood'] = r.mood;
      btn.dataset['tone'] = r.tone;
      btn.dataset['quiet'] = vm.staticPose ? 'true' : 'false';
      if (r.glyph) btn.dataset['glyph'] = r.glyph; else delete btn.dataset['glyph'];
      const online = r.counts.online;
      const aria = online > 0 ? `${r.ariaLabel} (${online} online)` : r.ariaLabel;
      const countText = online > 99 ? '99+' : online > 0 ? String(online) : '';
      if (countBadge.hidden !== (online <= 0)) countBadge.hidden = online <= 0;
      if (countBadge.textContent !== countText) countBadge.textContent = countText;
      if (btn.getAttribute('aria-label') !== aria) btn.setAttribute('aria-label', aria);
      if (tip.text !== r.tooltip) tip.text = r.tooltip;

      spriteBtn.dataset['mood'] = r.mood;
      spriteBtn.dataset['tone'] = r.tone;
      spriteBtn.dataset['quiet'] = vm.staticPose ? 'true' : 'false';
      if (r.glyph) spriteBtn.dataset['glyph'] = r.glyph; else delete spriteBtn.dataset['glyph'];

      if (headlineEl.textContent !== r.headline) headlineEl.textContent = r.headline;
      const quietPressed = vm.quietSetting ? 'true' : 'false';
      const quietLabel = vm.quietSetting ? QUIET_LABEL_ON : QUIET_LABEL_OFF;
      if (quietBtn.getAttribute('aria-pressed') !== quietPressed) quietBtn.setAttribute('aria-pressed', quietPressed);
      if (quietBtn.getAttribute('aria-label') !== quietLabel) quietBtn.setAttribute('aria-label', quietLabel);
      if (quietTip.text !== quietLabel) quietTip.text = quietLabel;
      syncPriorityList();

      // Schedule a single exact timer to expire the 1,500ms working->idle hysteresis hold (zero polling).
      if (holdTimer !== null) { clearTimeout(holdTimer); holdTimer = null; }
      if (r.held && r.hysteresis.lastWorkingMs !== null && paramsSig.peek()['now'] === undefined) {
        const remaining = Math.max(16, vm.holdMs - (vm.nowMs - r.hysteresis.lastWorkingMs) + 8);
        holdTimer = setTimeout(() => {
          holdTimer = null;
          nowSig.value = readNow();
        }, remaining);
      }

      drv.bumpEpoch();
    }, { signal: sig, owner: ctx.owner });

    const openAgentsCmd: CommandSpec = {
      id: 'swarm.agents.open',
      title: 'Open Agents',
      description: 'Navigates to the live Agents roster view.',
      category: 'Agents',
      icon: 'cat',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: { status: { type: 'string', enum: ['all', 'attention', 'working', 'idle', 'offline'] } },
      },
      run: (args) => {
        const status = typeof args['status'] === 'string' ? args['status'] : undefined;
        setPopoverOpen(false);
        navigateSwarm(doc, bus, ctx, { view: 'agents', ...(status ? { status } : {}) });
        return { view: 'agents', status: status ?? 'all' };
      },
    };

    const quietCmd: CommandSpec = {
      id: 'swarm.agents_pet.quiet',
      title: 'Toggle quiet pet motion',
      description: 'Toggles static quiet motion on the topbar cat companion without reload.',
      category: 'View',
      icon: 'moon',
      door: 'two-way',
      capabilities: ['ui.read'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: { quiet: { type: 'boolean' } },
      },
      run: (args) => {
        const prev = quietPersisted.peek();
        const next = typeof args['quiet'] === 'boolean' ? args['quiet'] : !prev;
        quietPersisted.value = next;
        return {
          value: { quiet: next },
          undo: () => { quietPersisted.value = prev; },
          redo: () => { quietPersisted.value = next; },
        };
      },
    };

    const popoverCmd: CommandSpec = {
      id: 'swarm.agents_pet.popover',
      title: 'Show agents summary popover',
      description: 'Opens or closes the compact live agents summary popover.',
      category: 'Agents',
      icon: 'cat',
      door: 'read',
      capabilities: ['ui.read'],
      expose: { omnibox: false, webmcp: 'direct' },
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: { open: { type: 'boolean' } },
      },
      run: (args) => {
        const next = typeof args['open'] === 'boolean' ? args['open'] : !popover.open;
        setPopoverOpen(next);
        return { open: popover.open };
      },
    };

    ctx.registerCommand(openAgentsCmd);
    ctx.registerCommand(quietCmd);
    ctx.registerCommand(popoverCmd);
  };
}

export const mountSwarmAgentsPet: WidgetFactory = createSwarmAgentsPetFactory();
