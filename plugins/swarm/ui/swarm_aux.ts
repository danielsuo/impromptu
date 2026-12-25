// Lazy auxiliary-view projections and reactive bindings for swarm's `chat` and `agents` pages.
// Excluded from `index.js` static closure so cold root boot pays 0 requests for aux rendering.
import { MISSING_VALUE } from '@imp/core/format.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive.js';
import type { NodeRecord } from '@imp/core/state.js';
import { STATE_BADGE_TONE, getAgentsPetMoodSignal } from './agents_pet.js';
import { type AnyUiState, acquireSwarmBus } from './bus.js';
import { acquireChannelMuteStore } from './channel_mute.js';
import {
  type ChatChannelItem,
  MAIN_CHANNEL,
  buildVisibleChannels,
  mergeChannelNodes,
  projectPluginChannels,
  projectUserChannels,
} from './channels.js';
import type { AgentsMoodResult } from './graph.js';
import { getBusChannelMentions, getBusChannelUnread } from './history.js';

export type SwarmAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface SwarmAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: SwarmAuxTone;
  readonly params?: Readonly<Record<string, string>>;
}

export interface SwarmAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline' | 'error';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: SwarmAuxTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly SwarmAuxViewRow[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface SwarmAuxRenderContext {
  readonly signal: AbortSignal;
  readonly update: (snapshot: SwarmAuxViewSnapshot | null) => void;
}

export interface SwarmChatAuxSource {
  readonly chQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly state: AnyUiState;
  readonly read: () => readonly ChatChannelItem[];
}

export interface ChatAuxInput {
  readonly channels: readonly ChatChannelItem[];
  readonly activeChannel: string;
  readonly unreadTotal: number;
  readonly mentionsTotal: number;
  readonly unreadKnown: boolean;
  readonly offline: boolean;
  readonly getUnread: (channelId: string) => number;
  readonly getMentions: (channelId: string) => number;
  readonly isMuted: (channelId: string) => boolean;
}

/** Projects unread/mention counts and up to 5 active channels into a dense Chat auxiliary snapshot. */
export function buildChatAuxSnapshot(i: ChatAuxInput): SwarmAuxViewSnapshot {
  const kn = i.unreadKnown, off = i.offline, cs = i.channels, n = cs.length;
  const nn = (v: number) => Math.max(0, Math.trunc(v));
  const pl = (k: number, w: string) => `${k} ${w}${k === 1 ? '' : 's'}`;
  const rows: SwarmAuxViewRow[] = cs
    .map((c, x) => ({ c, x, u: kn ? nn(i.getUnread(c.id)) : 0, m: kn ? nn(i.getMentions(c.id)) : 0, mu: i.isMuted(c.id), ac: c.id === i.activeChannel }))
    .sort((a, b) => +(b.m > 0 && !b.mu) - +(a.m > 0 && !a.mu) || +(b.u > 0 && !b.mu) - +(a.u > 0 && !a.mu) || +b.ac - +a.ac || b.u - a.u || a.x - b.x)
    .slice(0, 5)
    .map(({ c, u, m, mu, ac }) => {
      const s = ac ? 'Active' : mu ? 'Muted' : c.source === 'plugin' ? 'Plugin' : '';
      const b = { key: c.id, label: c.label || c.id, ...(s ? { subtitle: s } : {}), params: { channel: c.id } };
      return !kn ? { ...b, value: MISSING_VALUE }
        : m > 0 ? { ...b, badge: `@${m}`, tone: mu ? 'neutral' : 'warn' }
        : u > 0 ? { ...b, badge: String(u), tone: mu ? 'neutral' : 'accent' }
        : { ...b, value: '0' };
    });
  const ut = kn ? nn(i.unreadTotal) : 0, mt = kn ? nn(i.mentionsTotal) : 0, cl = pl(n, 'channel');
  const sub = mt > 0 ? `${pl(mt, 'mention')} · ${cl}` : n > 0 ? cl : '';
  return {
    state: rows.length ? 'ready' : off ? 'offline' : 'empty',
    title: 'Chat',
    ...(mt > 0 ? { badge: `@${mt}`, badgeTone: 'warn' as const } : ut > 0 ? { badge: `${ut} unread`, badgeTone: 'accent' as const } : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    kpi: !kn ? MISSING_VALUE : ut > 0 ? `${ut} unread` : 'All caught up',
    ...(sub ? { sub } : {}),
    rows,
    totalRows: n,
    emptyText: off ? 'Chat unavailable offline.' : 'No active channels.',
    actionLabel: 'Open Chat',
  };
}

/** Projects `AgentsMoodResult` into a `<= 5`-row auxiliary view aligned with `swarm.agents_pet`. */
export function buildAgentsAuxSnapshot(
  m: AgentsMoodResult | null,
  opts?: { readonly offline?: boolean },
): SwarmAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Agents', actionLabel: 'Open Agents' };
  if (!m) return { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Agents unavailable offline.' : 'Loading agents…' };
  const c = m.counts;
  const rows: SwarmAuxViewRow[] = m.priorityAgents.slice(0, 5).map((a) => {
    const rt = STATE_BADGE_TONE[a.state], d = a.attentionReason || a.activeForm || a.activitySummary || a.role || a.stateLabel;
    return {
      key: a.id,
      label: a.id,
      ...(d ? { subtitle: d } : {}),
      badge: a.stateLabel,
      tone: rt === 'info' || (off && rt === 'ok') ? 'neutral' : rt,
      params: { agent: a.id, human: '', focus: '' },
    };
  });
  return {
    ...base,
    state: rows.length ? 'ready' : 'empty',
    ...(c.attention > 0
      ? { badge: `${c.attention} attn`, badgeTone: (c.error > 0 || c.throttled > 0 ? 'danger' : 'warn') as 'danger' | 'warn' }
      : off ? { badge: 'Offline', badgeTone: 'neutral' as const }
      : c.working > 0 ? { badge: `${c.working} working`, badgeTone: 'ok' as const } : {}),
    kpi: m.headline,
    rows,
    totalRows: c.online,
    emptyText: 'No active agents.',
  };
}

type SyncSig = ReadonlySignal<{ readonly phase?: string }> | undefined;

/** Lazily binds the `chat` page's auxiliary view (`unreadRev > 0` signals a known unread count). */
export function bindChatAux(
  doc: Document | null,
  unread: ReadonlySignal<{ readonly count: number; readonly mentions?: number }>,
  unreadRev: ReadonlySignal<number>,
  srcSig: ReadonlySignal<SwarmChatAuxSource | null> | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const bus = doc ? acquireSwarmBus(doc, ctx.signal) : null;
  const mutes = bus ? acquireChannelMuteStore(bus) : null;
  effect(() => {
    const rev = unreadRev.value;
    const u = unread.value;
    const src = srcSig ? srcSig.value : null;
    const overlay = bus ? bus.channelOverlay.value : undefined;
    const chItems = src && overlay ? mergeChannelNodes(src.chQuery.value.items, overlay) : (src ? src.chQuery.value.items : []);
    const channels = buildVisibleChannels(projectPluginChannels(chItems), projectUserChannels(chItems));
    const muted = mutes ? mutes.muted.value : null;
    const offline = (sync?.value.phase ?? src?.state.sync?.value.phase) === 'offline';
    const snap = buildChatAuxSnapshot({
      channels,
      activeChannel: bus ? bus.activeChannel.value : MAIN_CHANNEL,
      unreadTotal: u.count,
      mentionsTotal: u.mentions ?? 0,
      unreadKnown: rev > 0,
      offline,
      getUnread: (id) => (bus ? getBusChannelUnread(bus, id, true) : 0),
      getMentions: (id) => (bus ? getBusChannelMentions(bus, id) : 0),
      isMuted: (id) => Boolean(muted?.has(id)),
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}

/** Lazily binds the `agents` page's auxiliary view to the live `swarm.agents_pet` mood signal. */
export function bindAgentsAux(
  doc: Document | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const moodSig = doc ? getAgentsPetMoodSignal(doc) : null;
  effect(() => {
    const snap = buildAgentsAuxSnapshot(moodSig ? moodSig.value : null, {
      offline: sync?.value.phase === 'offline',
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}
