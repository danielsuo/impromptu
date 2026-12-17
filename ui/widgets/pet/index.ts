import {ensurePetStyles} from './styles';
import type {PetFeatureHandle, PetHighlight, PetHostAdapter, PetMood, PetPrefs, PetSeverity, SwarmMoodSnapshot} from './types';

export type {PetFeatureHandle, PetHighlight, PetHostAdapter, PetMood, PetMotionApi, PetPrefs, PetPublicApi, PetSeverity, SwarmMoodSnapshot} from './types';

const PREFS_KEY = 'imp.pet.prefs';
const ERR_STATUS = new Set(['error', 'failed', 'crashed', 'dead']);
const THROTTLE_STATUS = new Set(['throttled', 'rate_limited', 'cooldown', 'backoff']);
const TASK_KINDS = new Set(['task', 'feature', 'request', 'goal']);

/**
 * Loads persisted companion preferences from localStorage.
 * @return {!PetPrefs}
 */
function loadPrefs(): PetPrefs {
  try {
    const raw = window.localStorage.getItem(PREFS_KEY);
    if (!raw) return { quiet: false };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const next: PetPrefs = { quiet: Boolean(parsed?.quiet) };
    if (parsed && typeof parsed === 'object' && 'hidden' in parsed) {
      savePrefs(next);
    }
    return next;
  } catch {
    return { quiet: false };
  }
}

/**
 * Saves companion preferences to localStorage.
 * @param {!PetPrefs} next Next preference payload.
 */
function savePrefs(next: PetPrefs): void {
  try {
    window.localStorage.setItem(PREFS_KEY, JSON.stringify(next));
  } catch {
    // Ignore storage failures in restricted contexts.
  }
}

/**
 * Normalizes an agent's raw live/meta status string.
 * @param {!AgentSummary} a Agent summary record.
 * @return {string}
 */
function rawAgentStatus(a: AgentSummary): string {
  return String(a.live_status || a.meta?.status || a.meta?.state || '')
    .trim()
    .toLowerCase();
}

/**
 * Classifies an agent into a companion attention/working/idle/offline bucket.
 * @param {!AgentSummary} a Agent summary record.
 * @param {number} nowMs Reference timestamp in milliseconds.
 * @param {!Array<!SwitchRecommendation>} switchPlan Active quota switch plan.
 * @param {function(number): string} fmtInt Integer formatter.
 * @return {{bucket: string, highlight: (!PetHighlight|undefined)}}
 */
function classifyPetAgent(
  a: AgentSummary,
  nowMs: number,
  switchPlan: SwitchRecommendation[],
  fmtInt: (n: number) => string,
): { bucket: 'attention' | 'working' | 'idle' | 'offline'; highlight?: PetHighlight } {
  const raw = rawAgentStatus(a);
  const lastErr = String(a.meta?.last_error || a.meta?.error || '').trim();
  const cnt429 = Number(a.meta?.recent_429_count || 0);
  const cooldownUntil = Number(a.meta?.cooldown_until || a.meta?.backoff_until_ms || 0);
  const inCooldown = Number.isFinite(cooldownUntil) && cooldownUntil > nowMs;
  const isThrottled = THROTTLE_STATUS.has(raw) || Boolean(a.meta?.throttled) || inCooldown;
  const planHit = switchPlan.find(
    (r) => r.agent_id === a.id && (!r.store_id || !a.store_id || r.store_id === a.store_id),
  );

  if (ERR_STATUS.has(raw) || lastErr) {
    return {
      bucket: 'attention',
      highlight: { id: a.id, bucket: 'attention', statusLabel: 'error', detail: lastErr || 'Agent error' },
    };
  }
  if (isThrottled || (!a.offline && cnt429 > 0)) {
    return {
      bucket: 'attention',
      highlight: {
        id: a.id,
        bucket: 'attention',
        statusLabel: 'throttled',
        detail: cnt429 > 0 ? `${fmtInt(cnt429)}× 429` : 'Cooldown',
      },
    };
  }
  if (a.offline || raw === 'offline' || raw === 'stopped') {
    return { bucket: 'offline' };
  }
  if (a.stale || raw === 'stale') {
    return {
      bucket: 'attention',
      highlight: { id: a.id, bucket: 'attention', statusLabel: 'stale', detail: 'Presence stale' },
    };
  }
  if (planHit) {
    return {
      bucket: 'attention',
      highlight: {
        id: a.id,
        bucket: 'attention',
        statusLabel: planHit.severity === 'P0' ? 'degraded' : 'quota',
        detail: planHit.reason || 'Low bucket headroom',
      },
    };
  }
  if (raw === 'working' || a.working_on || a.meta?.active_turn) {
    return {
      bucket: 'working',
      highlight: {
        id: a.id,
        bucket: 'working',
        statusLabel: 'working',
        detail: String(a.working_on || 'Active turn'),
      },
    };
  }
  return { bucket: 'idle' };
}

/**
 * Counts active/review/todo task nodes in the current store state.
 * @param {!Array<!StoreNode>} nodes Store node list.
 * @return {{tasksInProgress: number, tasksInReview: number, tasksTodo: number}}
 */
function countTaskStatuses(nodes: StoreNode[]): {
  tasksInProgress: number;
  tasksInReview: number;
  tasksTodo: number;
} {
  let tasksInProgress = 0;
  let tasksInReview = 0;
  let tasksTodo = 0;
  for (const n of nodes) {
    if (!n || n.deleted) continue;
    const ntags = Array.isArray(n.tags) ? n.tags : [];
    if (!ntags.some((t) => TASK_KINDS.has(String(t || '').trim().toLowerCase()))) continue;
    const bodyStatus = n.body && typeof n.body === 'object' ? n.body.status : undefined;
    const nst = String(bodyStatus ?? n.status ?? '').trim().toLowerCase();
    if (nst === 'in_progress') tasksInProgress += 1;
    else if (nst === 'in_review') tasksInReview += 1;
    else if (nst === 'todo') tasksTodo += 1;
  }
  return { tasksInProgress, tasksInReview, tasksTodo };
}

/**
 * Derives the Swarm Companion mood snapshot from live store state and connection text.
 * @param {!StoreState|null|undefined} st Current store state snapshot.
 * @param {string} statusText Shell connection status text.
 * @param {string} errorText Shell connection error text.
 * @param {(function(number): string)=} fmtInt Optional integer formatter.
 * @return {!SwarmMoodSnapshot}
 */
export function deriveSwarmMood(
  st: StoreState | null | undefined,
  statusText: string,
  errorText: string,
  fmtInt: (n: number) => string = (n) => String(n),
): SwarmMoodSnapshot {
  const agents = Array.isArray(st?.agents) ? st.agents : [];
  const nodes = Array.isArray(st?.nodes) ? st.nodes : [];
  const nowMs = st?.server_now_ms || Date.now();
  const switchPlan = Array.isArray(st?.switch_plan) ? st.switch_plan : [];

  let attention = 0;
  let working = 0;
  let idle = 0;
  let offline = 0;
  const attnItems: PetHighlight[] = [];
  const workItems: PetHighlight[] = [];

  for (const a of agents) {
    if (!a || !a.id) continue;
    const res = classifyPetAgent(a, nowMs, switchPlan, fmtInt);
    if (res.bucket === 'attention') {
      attention += 1;
      if (res.highlight) attnItems.push(res.highlight);
    } else if (res.bucket === 'working') {
      working += 1;
      if (res.highlight) workItems.push(res.highlight);
    } else if (res.bucket === 'offline') {
      offline += 1;
    } else {
      idle += 1;
    }
  }

  const { tasksInProgress, tasksInReview, tasksTodo } = countTaskStatuses(nodes);
  const total = attention + working + idle + offline;
  const connProblem = Boolean(errorText.trim())
    || (statusText !== '' && statusText !== 'live' && statusText !== 'connecting...');
  let mood: PetMood = 'calm';
  let severity: PetSeverity = 'neutral';
  if (attention > 0 || connProblem) {
    mood = 'attention';
  } else if (working > 0 || tasksInProgress > 0) {
    mood = 'working';
  } else if (total === 0 || (idle === 0 && offline === total)) {
    mood = 'sleeping';
  }

  let pillText = 'calm';
  let pillCount = fmtInt(idle);
  let headline = 'Swarm calm';
  let subline = `${fmtInt(idle)} online idle · ${fmtInt(tasksTodo)} todo`;

  if (mood === 'attention') {
    const nAlerts = attention || 1;
    const staleOnly =
      !connProblem && attention > 0 && attnItems.length > 0 && attnItems.every((it) => it.statusLabel === 'stale');
    severity = staleOnly ? 'warn' : 'bad';
    if (staleOnly) {
      pillText = `${fmtInt(attention)} stale`;
      pillCount = fmtInt(attention);
      headline = `${fmtInt(attention)} ${attention === 1 ? 'agent is' : 'agents are'} stale`;
    } else {
      pillText = attention > 0
        ? `${fmtInt(attention)} ${attention === 1 ? 'alert' : 'alerts'}`
        : statusText || 'error';
      pillCount = `!${fmtInt(nAlerts)}`;
      headline = attention > 0
        ? `${fmtInt(attention)} ${attention === 1 ? 'agent needs' : 'agents need'} attention`
        : errorText.trim() || `Connection ${statusText || 'degraded'}`;
    }
    subline = attnItems[0]
      ? `${attnItems[0].id}: ${attnItems[0].detail}`
      : 'Inspect connection or agent status';
  } else if (mood === 'working') {
    const act = working > 0 ? working : tasksInProgress;
    pillText =
      working > 0
        ? `${fmtInt(working)} working`
        : `${fmtInt(tasksInProgress)} ${tasksInProgress === 1 ? 'task' : 'tasks'} active`;
    pillCount = fmtInt(act);
    headline =
      working > 0
        ? `${fmtInt(working)} working · ${fmtInt(idle)} idle`
        : `${fmtInt(tasksInProgress)} ${tasksInProgress === 1 ? 'task' : 'tasks'} in progress · ${fmtInt(idle)} idle agents`;
    subline = workItems[0]
      ? `${workItems[0].id}: ${workItems[0].detail}`
      : working === 0
        ? `${fmtInt(0)} agents working · ${fmtInt(tasksInReview)} in review`
        : `${fmtInt(tasksInProgress)} ${tasksInProgress === 1 ? 'task' : 'tasks'} in progress · ${fmtInt(tasksInReview)} in review`;
  } else if (mood === 'sleeping') {
    pillText = total === 0 ? 'resting' : 'all offline';
    pillCount = fmtInt(0);
    headline = total === 0 ? 'No agents registered' : 'Swarm resting';
    subline = total === 0 ? 'Waiting for agents to join workspace' : `${fmtInt(offline)} offline`;
  }

  return {
    mood,
    severity,
    pillText,
    pillCount,
    headline,
    subline,
    counts: {
      attention,
      working,
      idle,
      offline,
      total,
      tasksInProgress,
      tasksInReview,
      tasksTodo,
    },
    highlights: [...attnItems, ...workItems].slice(0, 4),
  };
}

/**
 * Builds the companion SVG avatar element for the given mood and motion setting.
 * @param {number} sizePx Width and height in pixels.
 * @param {!PetMood} mood Derived swarm mood.
 * @param {boolean} quiet Whether motion is suppressed.
 * @param {!PetSeverity=} severity Optional attention severity.
 * @return {!SVGSVGElement}
 */
function createPetSvg(sizePx: number, mood: PetMood, quiet: boolean, severity: PetSeverity = 'neutral'): SVGSVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 36 36');
  svg.setAttribute('width', String(sizePx));
  svg.setAttribute('height', String(sizePx));
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class', 'imp-pet-svg');
  svg.dataset.petMood = mood;
  if (severity !== 'neutral') svg.dataset.petSeverity = severity;
  if (quiet) svg.dataset.petQuiet = '1';

  const creature = document.createElementNS(ns, 'g');
  creature.setAttribute('class', 'pet-creature');

  const earL = document.createElementNS(ns, 'path');
  earL.setAttribute('class', 'pet-ear');
  earL.setAttribute('d', 'M10 13L7.5 5.5L14.5 10Z');

  const earR = document.createElementNS(ns, 'path');
  earR.setAttribute('class', 'pet-ear');
  earR.setAttribute('d', 'M26 13L28.5 5.5L21.5 10Z');

  const body = document.createElementNS(ns, 'rect');
  body.setAttribute('class', 'pet-body');
  body.setAttribute('x', '7');
  body.setAttribute('y', '9.5');
  body.setAttribute('width', '22');
  body.setAttribute('height', '20');
  body.setAttribute('rx', '9.5');

  const eyes = document.createElementNS(ns, 'g');
  eyes.setAttribute('class', 'pet-eyes');
  if (mood === 'sleeping') {
    for (const d of ['M12 19.2C13 20.4 14.5 20.4 15.5 19.2', 'M20.5 19.2C21.5 20.4 23 20.4 24 19.2']) {
      const arc = document.createElementNS(ns, 'path');
      arc.setAttribute('class', 'pet-eye-sleep');
      arc.setAttribute('d', d);
      eyes.appendChild(arc);
    }
  } else {
    const r = mood === 'attention' ? '2.2' : '1.9';
    for (const cx of ['13.8', '22.2']) {
      const c = document.createElementNS(ns, 'circle');
      c.setAttribute('class', 'pet-eye');
      c.setAttribute('cx', cx);
      c.setAttribute('cy', '19');
      c.setAttribute('r', r);
      eyes.appendChild(c);
    }
  }

  const spark = document.createElementNS(ns, 'circle');
  spark.setAttribute('class', 'pet-spark');
  spark.setAttribute('cx', '18');
  spark.setAttribute('cy', '5.5');
  spark.setAttribute('r', mood === 'attention' ? '2.4' : '1.8');

  creature.append(earL, earR, body, eyes, spark);
  svg.appendChild(creature);
  return svg;
}

/**
 * Registers the Swarm Companion UI feature (`pet` pane + topbar `pet-pill` + popover).
 * @param {!PetHostAdapter} host Typed shell host adapter.
 * @return {!PetFeatureHandle}
 */
export function registerPetFeature(host: PetHostAdapter): PetFeatureHandle {
  ensurePetStyles();

  let prefs: PetPrefs = loadPrefs();
  let popoverOpen = false;
  let pillBtn: HTMLButtonElement | null = null;
  let popoverEl: HTMLElement | null = null;
  let syncScheduled = false;
  let patTimer: number | null = null;

  const fmtInt = (n: number): string => host.fmtNumber(n);

  function findAgentsTarget(
    rawPayload: Record<string, unknown> | undefined,
  ): { winId: string; paneId: string } | null {
    const stateObj =
      rawPayload?.state && typeof rawPayload.state === 'object'
        ? (rawPayload.state as Record<string, unknown>)
        : rawPayload;
    const sessions = Array.isArray(stateObj?.sessions)
      ? (stateObj.sessions as TmuxSessionRef[])
      : [];
    const activeId = typeof stateObj?.active_session === 'string' ? stateObj.active_session : '';
    const sess = sessions.find((s) => s.id === activeId) || sessions[0];
    const wins = Array.isArray(sess?.windows) ? sess.windows : [];
    for (const w of wins) {
      const panes = host.extractPanes(w.root);
      const hit = panes.find((p) => ['agent-manager', 'agent-detail', 'agents'].includes(p.kind));
      if (hit) return { winId: w.id, paneId: hit.id };
    }
    const byName = wins.find((w) => String(w.name || '').toLowerCase() === 'agents');
    if (byName) {
      const panes = host.extractPanes(byName.root);
      return { winId: byName.id, paneId: panes[0]?.id || byName.active_pane || 'p12' };
    }
    return null;
  }

  async function jumpToAgent(agentId: string): Promise<void> {
    const stateObj = await host.getTmuxState();
    const target = stateObj ? findAgentsTarget(stateObj) : null;
    if (target?.winId) {
      await host.runCmd({ cmd: 'select-window', target: target.winId });
    }
    await host.emit(
      'pane.select',
      { ...(target ? { window: target.winId, pane: target.paneId } : {}), agent_id: agentId },
      10,
    );
    if (target?.winId) {
      host.pushNav({ label: `@${agentId}`, windowId: target.winId, focusAgentId: agentId });
    }
    closePopover(false);
  }

  async function pinPetPane(): Promise<void> {
    await host.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'horizontal',
      ratio: 0.34,
      pane_kind: 'pet',
      pane_title: 'Companion',
    });
    closePopover(false);
  }

  function triggerPat(): void {
    document.querySelectorAll<SVGSVGElement>('.imp-pet-svg').forEach((s) => {
      s.classList.remove('is-pat');
      void s.getBoundingClientRect();
      s.classList.add('is-pat');
    });
    if (patTimer !== null) window.clearTimeout(patTimer);
    patTimer = window.setTimeout(() => {
      document.querySelectorAll<SVGSVGElement>('.imp-pet-svg.is-pat').forEach((s) => {
        s.classList.remove('is-pat');
      });
      patTimer = null;
    }, 320);
    void host.refresh();
  }

  function currentSnapshot(): SwarmMoodSnapshot {
    const st = host.state();
    const statusText = (document.getElementById('statusText')?.textContent || '').trim();
    const errorText = (document.getElementById('errorText')?.textContent || '').trim();
    return deriveSwarmMood(st, statusText, errorText, fmtInt);
  }

  function buildPetHeader(snap: SwarmMoodSnapshot, isPopover: boolean): HTMLElement {
    const avatarBtn = host.el(
      'button',
      {
        type: 'button',
        class: 'imp-pet-stage-btn',
        title: 'Refresh swarm state',
        'aria-label': 'Refresh swarm state',
      },
      createPetSvg(36, snap.mood, prefs.quiet, snap.severity),
    );
    avatarBtn.onclick = () => triggerPat();

    const titleEl = host.el(
      'h3',
      { class: 'imp-pet-title', ...(isPopover ? { id: 'impPetPopTitle' } : {}) },
      'Swarm Companion',
    );
    const moodLabel =
      snap.severity === 'warn'
        ? 'stale'
        : snap.mood === 'working' && snap.counts.working === 0
          ? 'tasks active'
          : snap.mood;
    const moodTag = host.el(
      'span',
      {
        class: 'imp-pet-mood-tag',
        'data-pet-mood': snap.mood,
        ...(snap.severity !== 'neutral' ? { 'data-pet-severity': snap.severity } : {}),
      },
      moodLabel,
    );
    const hdrMeta = host.el(
      'div',
      { class: 'imp-pet-hdr-meta' },
      host.el('div', { class: 'imp-pet-title-row' }, titleEl, moodTag),
      host.el('div', { class: 'imp-pet-sub' }, snap.headline),
      host.el('div', { class: 'imp-pet-sub' }, snap.subline),
    );
    const hdr = host.el('div', { class: 'imp-pet-hdr' }, avatarBtn, hdrMeta);
    if (isPopover) {
      const closeBtn = host.el(
        'button',
        { type: 'button', class: 'imp-pet-close', 'aria-label': 'Close companion', title: 'Close (Esc)' },
        '×',
      );
      closeBtn.onclick = () => closePopover(true);
      hdr.appendChild(closeBtn);
    }
    return hdr;
  }

  function buildPetKpis(snap: SwarmMoodSnapshot): HTMLElement {
    const kpiItems: Array<{ label: string; val: number; cls: string }> = [
      { label: 'Working', val: snap.counts.working, cls: snap.counts.working > 0 ? 'is-ok' : '' },
      { label: 'Attention', val: snap.counts.attention, cls: snap.counts.attention > 0 ? 'is-warn' : '' },
      { label: 'Idle', val: snap.counts.idle, cls: 'is-accent' },
      { label: 'Offline', val: snap.counts.offline, cls: 'is-muted' },
    ];
    const kpis = host.el('div', { class: 'imp-pet-kpis' });
    for (const item of kpiItems) {
      kpis.appendChild(
        host.el(
          'div',
          { class: 'imp-pet-kpi' },
          host.el('span', { class: `imp-pet-kpi-val imp-num ${item.cls}`.trim() }, fmtInt(item.val)),
          host.el('span', { class: 'imp-pet-kpi-lbl' }, item.label),
        ),
      );
    }
    const label = host.el(
      'div',
      { class: 'imp-pet-section-lbl imp-num' },
      `Agents (${fmtInt(snap.counts.total)})`,
    );
    return host.el('div', { class: 'imp-pet-kpi-group' }, label, kpis);
  }

  function buildPetFocusList(highlights: PetHighlight[]): HTMLElement | null {
    if (!highlights.length) return null;
    const list = host.el('div', { class: 'imp-pet-focus-list' });
    for (const h of highlights) {
      const rowBtn = host.el(
        'button',
        { type: 'button', class: 'imp-pet-focus-row', 'data-pet-agent': h.id },
        host.el('span', { class: `imp-dot ${h.bucket === 'attention' ? 'stale' : 'working'}` }),
        host.el(
          'div',
          { class: 'imp-pet-focus-main' },
          host.el('div', { class: 'imp-pet-focus-id' }, `${h.id} · ${h.statusLabel}`),
          host.el('div', { class: 'imp-pet-focus-detail' }, h.detail),
        ),
      );
      rowBtn.onclick = () => void jumpToAgent(h.id);
      list.appendChild(rowBtn);
    }
    return list;
  }

  function buildPetActions(isPopover: boolean, snap: SwarmMoodSnapshot): HTMLElement {
    const actions = host.el('div', { class: 'imp-pet-actions' });
    if (snap.highlights.length > 0 || snap.counts.attention > 0) {
      const agentsBtn = host.el(
        'button',
        { type: 'button', 'data-pet-action': 'open-agents' },
        snap.counts.attention > 0 ? 'Inspect Agents →' : 'Agents →',
      );
      agentsBtn.onclick = () => void jumpToAgent(snap.highlights[0]?.id || '');
      actions.appendChild(agentsBtn);
    }
    const quietBtn = host.el(
      'button',
      {
        type: 'button',
        'aria-pressed': prefs.quiet ? 'true' : 'false',
        class: prefs.quiet ? 'active' : '',
        'data-pet-action': 'quiet',
      },
      prefs.quiet ? 'Motion: Quiet' : 'Motion: Live',
    );
    quietBtn.onclick = () => setQuiet(!prefs.quiet);
    actions.appendChild(quietBtn);

    if (isPopover) {
      const pinBtn = host.el('button', { type: 'button', 'data-pet-action': 'pin-pane' }, 'Pin Pane');
      pinBtn.onclick = () => void pinPetPane();
      actions.appendChild(pinBtn);
    }
    return actions;
  }

  function captureFocusSelector(targetHost: HTMLElement): string | null {
    const active = document.activeElement;
    if (!(active instanceof HTMLElement) || !targetHost.contains(active)) return null;
    if (active.classList.contains('imp-pet-stage-btn')) return '.imp-pet-stage-btn';
    if (active.classList.contains('imp-pet-close')) return '.imp-pet-close';
    const act = active.dataset.petAction;
    if (act) return `[data-pet-action="${act}"]`;
    const ag = active.dataset.petAgent;
    if (ag) return `[data-pet-agent="${ag}"]`;
    return null;
  }

  function renderKeyFor(snap: SwarmMoodSnapshot, surface: string): string {
    return JSON.stringify({ surface, snap, quiet: prefs.quiet });
  }

  function renderCompanionSurface(targetHost: HTMLElement, snap: SwarmMoodSnapshot, isPopover: boolean): void {
    const key = renderKeyFor(snap, isPopover ? 'popover' : 'pane');
    if (targetHost.dataset.impPetKey === key) return;

    const focusSel = captureFocusSelector(targetHost);
    targetHost.dataset.impPetKey = key;
    targetHost.innerHTML = '';

    const tasksBar = host.el(
      'div',
      { class: 'imp-pet-tasks-bar' },
      host.el(
        'span',
        { class: 'imp-num' },
        `Tasks: ${fmtInt(snap.counts.tasksInProgress)} active · ${fmtInt(snap.counts.tasksInReview)} review · ${fmtInt(snap.counts.tasksTodo)} todo`,
      ),
    );
    const card = host.el('div', { class: 'imp-pet-card' }, buildPetHeader(snap, isPopover), buildPetKpis(snap), tasksBar);
    const focusList = buildPetFocusList(snap.highlights);
    if (focusList) card.appendChild(focusList);
    card.appendChild(buildPetActions(isPopover, snap));
    targetHost.appendChild(card);

    if (focusSel) {
      targetHost.querySelector<HTMLElement>(focusSel)?.focus({ preventScroll: true });
    }
  }

  function resolveHeaderPetHost(): HTMLElement | null {
    return (
      document.querySelector<HTMLElement>('[data-header-slot="pet-pill"]') ||
      document.querySelector<HTMLElement>('.app > header .w-header-actions') ||
      document.querySelector<HTMLElement>('.app > header .hdr-right') ||
      document.querySelector<HTMLElement>('.app > header')
    );
  }

  function ensureHeaderPill(explicitHost?: HTMLElement | null): HTMLButtonElement | null {
    const slotHost = explicitHost || document.querySelector<HTMLElement>('[data-header-slot="pet-pill"]');
    const targetHost = slotHost || resolveHeaderPetHost();
    if (!targetHost) return null;
    if (!pillBtn || !pillBtn.isConnected) {
      const existing = document.getElementById('impPetBtn') as HTMLButtonElement | null;
      if (existing) {
        pillBtn = existing;
      } else {
        pillBtn = host.el('button', {
          type: 'button',
          id: 'impPetBtn',
          class: 'imp-pet-pill',
          'aria-haspopup': 'dialog',
          'aria-expanded': 'false',
          'aria-controls': 'impPetPopover',
        });
        pillBtn.onclick = () => togglePopover();
      }
    }
    if (slotHost && pillBtn.parentElement !== slotHost) {
      slotHost.replaceChildren(pillBtn);
    } else if (!pillBtn.isConnected || pillBtn.parentElement?.tagName === 'FOOTER') {
      targetHost.prepend(pillBtn);
    }
    return pillBtn;
  }

  function ensurePopover(): HTMLElement | null {
    if (popoverEl && popoverEl.isConnected) return popoverEl;
    const existing = document.getElementById('impPetPopover');
    if (existing) {
      popoverEl = existing;
      return existing;
    }
    if (!document.body) return null;
    popoverEl = host.el('section', {
      id: 'impPetPopover',
      class: 'imp-pet-popover',
      role: 'dialog',
      'aria-modal': 'false',
      'aria-labelledby': 'impPetPopTitle',
      hidden: 'true',
    });
    popoverEl.hidden = true;
    document.body.appendChild(popoverEl);
    return popoverEl;
  }

  function syncFooterConnectionAttr(): void {
    const footer = document.querySelector<HTMLElement>('.app > footer');
    const stText = (document.getElementById('statusText')?.textContent || '').trim();
    const errText = (document.getElementById('errorText')?.textContent || '').trim();
    if (footer) {
      const nextConn = stText === 'live' ? 'live' : stText === 'connecting...' ? 'connecting' : 'reconnecting';
      if (footer.dataset.impConn !== nextConn) footer.dataset.impConn = nextConn;
      if (errText) {
        if (footer.dataset.impHasError !== '1') footer.dataset.impHasError = '1';
      } else if ('impHasError' in footer.dataset) {
        delete footer.dataset.impHasError;
      }
    }
  }

  function syncPetUi(): void {
    syncScheduled = false;
    syncFooterConnectionAttr();
    const snap = currentSnapshot();
    const syncText = (document.getElementById('lastEventText')?.textContent || '').trim();

    const btn = ensureHeaderPill();
    if (btn) {
      if (btn.hidden) btn.hidden = false;
      const exp = popoverOpen ? 'true' : 'false';
      if (btn.getAttribute('aria-expanded') !== exp) btn.setAttribute('aria-expanded', exp);
      const pillKey = JSON.stringify({
        mood: snap.mood,
        severity: snap.severity,
        pillText: snap.pillText,
        pillCount: snap.pillCount,
        headline: snap.headline,
        syncText,
        quiet: prefs.quiet,
      });
      if (btn.dataset.impPetKey !== pillKey) {
        btn.dataset.impPetKey = pillKey;
        btn.dataset.petMood = snap.mood;
        if (snap.severity !== 'neutral') btn.dataset.petSeverity = snap.severity;
        else delete btn.dataset.petSeverity;
        const tipSuffix = syncText ? ` · ${syncText}` : '';
        btn.setAttribute('aria-label', `Swarm Companion: ${snap.headline}`);
        btn.title = `${snap.headline}${tipSuffix} — click to inspect`;
        btn.replaceChildren(
          host.el('span', { class: 'imp-pet-avatar' }, createPetSvg(18, snap.mood, prefs.quiet, snap.severity)),
          host.el('span', { class: 'imp-pet-label' }, snap.pillText),
          host.el('span', { class: 'imp-pet-count imp-num' }, snap.pillCount),
        );
      }
    }

    if (popoverOpen) {
      const pop = ensurePopover();
      if (pop) {
        if (btn && btn.isConnected) {
          const r = btn.getBoundingClientRect();
          const popW = Math.min(336, window.innerWidth - 24);
          pop.style.top = `${Math.round(Math.min(Math.max(44, r.bottom + 6), Math.max(44, window.innerHeight - 160)))}px`;
          pop.style.bottom = 'auto';
          pop.style.left = `${Math.round(Math.max(10, Math.min(r.right - popW, window.innerWidth - popW - 10)))}px`;
          pop.style.right = 'auto';
        }
        pop.hidden = false;
        renderCompanionSurface(pop, snap, true);
      }
    }

    document.querySelectorAll<HTMLElement>('[data-imp-pet-pane="1"]').forEach((paneBody) => {
      renderCompanionSurface(paneBody, snap, false);
    });
  }

  function scheduleSync(): void {
    if (syncScheduled) return;
    syncScheduled = true;
    queueMicrotask(syncPetUi);
  }

  function openPopover(): void {
    const pop = ensurePopover();
    if (!pop) return;
    popoverOpen = true;
    syncPetUi();
    const motion = host.motion();
    if (motion?.animateEnter) {
      void motion.animateEnter(pop, 'pop', { durationMs: 180 });
    }
    pop.querySelector<HTMLElement>('.imp-pet-close')?.focus();
  }

  function closePopover(restoreFocus: boolean, instant = false): void {
    if (!popoverOpen && (!popoverEl || popoverEl.hidden)) return;
    popoverOpen = false;
    if (pillBtn) pillBtn.setAttribute('aria-expanded', 'false');
    if (restoreFocus && pillBtn && !pillBtn.hidden) pillBtn.focus();
    const pop = popoverEl;
    if (!pop) return;
    const motion = host.motion();
    if (!instant && motion?.animateDismiss && !pop.hidden) {
      void motion.animateDismiss(pop, 'pop', () => {
        if (!popoverOpen && popoverEl === pop) pop.hidden = true;
      }, { durationMs: 25 });
    } else {
      motion?.cancelMotion?.(pop);
      pop.hidden = true;
    }
  }

  function togglePopover(): void {
    if (popoverOpen) closePopover(true);
    else openPopover();
  }

  function setQuiet(quiet: boolean): void {
    prefs = { ...prefs, quiet: Boolean(quiet) };
    savePrefs(prefs);
    syncPetUi();
  }

  function renderPetPane(body: HTMLElement): void {
    if (body.dataset.impPetPane !== '1') body.dataset.impPetPane = '1';
    renderCompanionSurface(body, currentSnapshot(), false);
  }

  function mountHost(hostEl: HTMLElement): void {
    const btn = ensureHeaderPill(hostEl);
    if (btn && btn.parentElement !== hostEl) hostEl.replaceChildren(btn);
    scheduleSync();
  }

  host.registerWidget({
    kind: 'pet',
    title: 'Companion',
    splitMenu: true,
    preserveDom: true,
    ariaLabel: 'Swarm Companion',
    render: (body: HTMLElement) => renderPetPane(body),
  });

  window.addEventListener('imp-store-event', scheduleSync);
  window.addEventListener('imp-store-state', scheduleSync);
  window.addEventListener('imp-sync-status', scheduleSync);
  document.addEventListener('keydown', (e: KeyboardEvent) => {
    if (
      e.key === 'Escape' &&
      !e.defaultPrevented &&
      popoverOpen &&
      !host.isFeedbackOverlayActive() &&
      !document.querySelector('imp-popup.is-open')
    ) {
      e.preventDefault();
      e.stopPropagation();
      closePopover(true, true);
    }
  });
  document.addEventListener('pointerdown', (e: PointerEvent) => {
    if (!popoverOpen || !popoverEl) return;
    const t = e.target;
    if (!(t instanceof Node)) return;
    if (host.isFeedbackInteractionTarget(t) || host.isFeedbackOverlayActive()) return;
    if (popoverEl.contains(t) || pillBtn?.contains(t)) return;
    closePopover(false);
  });

  const statusNode = document.getElementById('statusText');
  const errNode = document.getElementById('errorText');
  if (typeof MutationObserver === 'function') {
    if (statusNode) {
      new MutationObserver(scheduleSync).observe(statusNode, { childList: true, characterData: true, subtree: true });
    }
    if (errNode) {
      new MutationObserver(scheduleSync).observe(errNode, { childList: true, characterData: true, subtree: true });
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', scheduleSync, { once: true });
  } else {
    scheduleSync();
  }

  return {
    api: {
      open: openPopover,
      close: () => closePopover(false),
      toggle: togglePopover,
      setQuiet,
      pat: triggerPat,
      state: currentSnapshot,
      prefs: () => ({ ...prefs }),
    },
    mountHost,
    renderPane: renderPetPane,
    scheduleSync,
  };
}
