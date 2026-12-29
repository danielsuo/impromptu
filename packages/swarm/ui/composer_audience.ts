// Per-user, per-device, per-scope `People` / `Ask @agent` audience toggle & side-chat helpers (specs/multiplayer-and-durable-turns.md §1).

import { type ImpButton, defineButton } from '@imp/components/button.js';
import { getWebStorage } from '@imp/core/idb.js';
import { type Signal, signal } from '@imp/core/reactive.js';
import type { CommitOp, JsonObject, JsonValue, MutateInput, NodeRecord, OutboxEntry } from '@imp/core/state.js';
import type { AnyUiState } from './bus.js';
import { type GraphMessage, extractMentions, normalizePrincipal } from './graph.js';

export type MessageAudience = 'people' | 'agent';

export const TAG_AUDIENCE_PEOPLE = 'audience:people' as const;
export const TAG_AUDIENCE_AGENT = 'audience:agent' as const;
export const LEGACY_TAG_AUDIENCE_HUMANS = 'audience:humans' as const;
export const LEGACY_TAG_SIDE_CHAT = 'side_chat' as const;
export const PEOPLE_ONLY_BADGE_LABEL = 'People only' as const;

export const AUDIENCE_STORAGE_PREFIX = 'swarm.composer_audience.v1' as const;
export const DEVICE_ID_STORAGE_KEY = 'swarm.device_id.v1' as const;
export const ACTIVE_PRESENCE_WINDOW_MS = 30_000;
export const RECENT_POST_WINDOW_MS = 5 * 60_000;

export function normalizeMessageAudience(raw: unknown): MessageAudience | null {
  if (typeof raw !== 'string') return null;
  const v = raw.trim().toLowerCase();
  if (v === 'people' || v === 'humans' || v === 'side_chat') return 'people';
  if (v === 'agent') return 'agent';
  return null;
}

export function isPeopleOnlyMessage(
  msg: Pick<GraphMessage, 'tags'> & { readonly audience?: unknown },
): boolean {
  if (normalizeMessageAudience(msg.audience) === 'people') return true;
  for (const raw of msg.tags) {
    const t = raw.trim().toLowerCase();
    if (t === TAG_AUDIENCE_PEOPLE || t === LEGACY_TAG_AUDIENCE_HUMANS || t === LEGACY_TAG_SIDE_CHAT) {
      return true;
    }
  }
  return false;
}

export function audienceScopeKey(channel: string, threadId: string): string {
  const tid = threadId.trim();
  if (tid) return `thread:${tid}`;
  const ch = channel.trim().toLowerCase();
  return ch ? `channel:${ch}` : 'channel:main';
}

export function audienceStorageKey(
  humanPrincipal: string,
  deviceId: string,
  scopeId: string,
): string {
  const hp = humanPrincipal.trim() || 'human:owner';
  const dev = deviceId.trim() || 'default';
  const sc = scopeId.trim() || 'channel:main';
  return `${AUDIENCE_STORAGE_PREFIX}:${hp}:${dev}:${sc}`;
}

export function resolveDeviceId(doc: Document | null | undefined): string {
  try {
    const ls = getWebStorage('local', doc?.defaultView ?? null);
    if (!ls) return 'default';
    const existing = ls.getItem(DEVICE_ID_STORAGE_KEY)?.trim();
    if (existing) return existing;
    const generated = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? `dev_${crypto.randomUUID()}`
      : `dev_${Date.now().toString(36)}`;
    ls.setItem(DEVICE_ID_STORAGE_KEY, generated);
    return generated;
  } catch {
    return 'default';
  }
}

export interface ActiveHumanContext {
  readonly activeHumanMembers: number;
  readonly otherHumanActive: boolean;
}

function readPresenceMs(node: NodeRecord): number {
  const b = node.body;
  for (const k of ['here_at_ms', 'heartbeat_ms', 'last_seen_at', 'last_seen_ms']) {
    const v = b[k];
    if (typeof v === 'number' && Number.isFinite(v)) return v;
  }
  return node.updated_at;
}

export function resolveActiveHumanContext(opts: {
  readonly selfId: string;
  readonly actors: readonly NodeRecord[];
  readonly messages: readonly GraphMessage[];
  readonly scopeChannel: string;
  readonly scopeThreadId: string;
  readonly nowMs: number;
}): ActiveHumanContext {
  const selfNorm = normalizePrincipal(opts.selfId || 'human:owner', opts.selfId).id.toLowerCase();
  const humans = new Set<string>();
  if (selfNorm && selfNorm !== 'human' && selfNorm !== 'owner') humans.add(selfNorm);
  let otherHumanActive = false;

  for (const n of opts.actors) {
    if (n.deleted) continue;
    if (!n.id.startsWith('human:') && !n.tags.includes('human')) continue;
    const raw = (typeof n.body['user_name'] === 'string' && n.body['user_name'])
      || (typeof n.body['name'] === 'string' && n.body['name'])
      || n.id;
    const prefixed = /^human:/i.test(raw) ? raw : `human:${raw.replace(/^@+/, '')}`;
    const norm = normalizePrincipal(prefixed, opts.selfId);
    if (norm.kind !== 'human') continue;
    const key = norm.id.toLowerCase();
    humans.add(key);
    if (key !== selfNorm) {
      const seenMs = readPresenceMs(n);
      if (seenMs > 0 && opts.nowMs - seenMs <= ACTIVE_PRESENCE_WINDOW_MS) {
        otherHumanActive = true;
      }
    }
  }

  const targetTid = opts.scopeThreadId.trim();
  const targetCh = (opts.scopeChannel.trim() || 'main').toLowerCase();
  for (const m of opts.messages) {
    if (m.authorKind !== 'human') continue;
    const key = m.author.trim().toLowerCase();
    if (!key) continue;
    humans.add(key);
    const inScope = targetTid
      ? (m.id === targetTid || m.rootId === targetTid || m.replyTo === targetTid)
      : ((m.channel?.trim().toLowerCase() || 'main') === targetCh);
    if (inScope && key !== selfNorm && opts.nowMs - m.createdAt <= RECENT_POST_WINDOW_MS) {
      otherHumanActive = true;
    }
  }

  return { activeHumanMembers: humans.size, otherHumanActive };
}

export interface AudienceStore {
  get(key: string): MessageAudience | null;
  set(key: string, val: MessageAudience): void;
}

export function createLocalStorageAudienceStore(doc: Document | null | undefined): AudienceStore {
  const mem = new Map<string, MessageAudience>();
  return {
    get(key) {
      const cached = mem.get(key);
      if (cached) return cached;
      try {
        const raw = getWebStorage('local', doc?.defaultView ?? null)?.getItem(key);
        const parsed = normalizeMessageAudience(raw);
        if (parsed) { mem.set(key, parsed); return parsed; }
      } catch { /* ignore storage restrictions */ }
      return null;
    },
    set(key, val) {
      mem.set(key, val);
      try {
        getWebStorage('local', doc?.defaultView ?? null)?.setItem(key, val);
      } catch { /* ignore storage restrictions */ }
    },
  };
}

/**
 * Resolves the effective audience for `(humanPrincipal, deviceId, scopeId)`:
 * - **No rug-pull rule:** once stored/latched for this `(principal, device, scope)`, never flips
 *   an active `'agent'` selection automatically when another human joins mid-session.
 * - **Newcomer rule:** if no stored selection exists yet and `activeHumanMembers >= 2` with
 *   `otherHumanActive`, defaults (and latches) to `'people'`; otherwise `'agent'`.
 */
export function resolveComposerAudienceDefault(opts: {
  readonly store: AudienceStore;
  readonly humanPrincipal: string;
  readonly deviceId: string;
  readonly scopeId: string;
  readonly activeHumanMembers: number;
  readonly otherHumanActive: boolean;
}): MessageAudience {
  const key = audienceStorageKey(opts.humanPrincipal, opts.deviceId, opts.scopeId);
  const existing = opts.store.get(key);
  if (existing) return existing;
  const initial: MessageAudience = opts.activeHumanMembers >= 2 && opts.otherHumanActive ? 'people' : 'agent';
  if (opts.activeHumanMembers >= 2) {
    opts.store.set(key, initial);
  }
  return initial;
}

function isHumanActorHandle(rawHandle: string, actors: readonly NodeRecord[]): boolean {
  const clean = rawHandle.trim().toLowerCase();
  if (!clean) return false;
  if (clean.startsWith('human:')) return true;
  if (clean.startsWith('agent:') || clean.startsWith('role:')) return false;
  for (const n of actors) {
    if (n.deleted) continue;
    if (n.id.startsWith('human:') || n.tags.includes('human')) {
      const bare = n.id.replace(/^human:/i, '').toLowerCase();
      const un = typeof n.body['user_name'] === 'string' ? n.body['user_name'].trim().toLowerCase() : '';
      if (bare === clean || un === clean) return true;
    }
  }
  return false;
}

/**
 * Wraps `state` strictly for a single `audience: 'people'` send so `PutNode` carries
 * `body.audience = 'people'` + `audience:people` tag and `EmitEvent` carries `audience: 'people'`,
 * failing closed if any `agent:*` or `role:*` mention is targeted (`INV-MP-01`).
 */
export function wrapStateForPeopleAudience(
  state: AnyUiState,
  text: string,
  actors: readonly NodeRecord[],
): AnyUiState {
  const mentions = extractMentions(text);
  for (const m of mentions) {
    if (!isHumanActorHandle(m, actors)) {
      throw new Error(`People-only side-chat cannot mention @${m}; switch to Ask @agent to wake agents.`);
    }
  }
  const rewriteTx = (tx: MutateInput): MutateInput => {
    const ops: CommitOp[] = tx.ops.map((op): CommitOp => {
      if ('PutNode' in op) {
        const pn = op.PutNode;
        const tags = Array.isArray(pn.tags) ? [...pn.tags] : ['message'];
        if (!tags.includes(TAG_AUDIENCE_PEOPLE)) tags.push(TAG_AUDIENCE_PEOPLE);
        const body: Record<string, JsonValue> = { ...pn.body, audience: 'people' };
        if (Array.isArray(body['to'])) {
          body['to'] = body['to']
            .filter((x): x is string => typeof x === 'string')
            .map((h) => (h.startsWith('human:') ? h : `human:${h}`));
        }
        return { PutNode: { ...pn, tags, body: body as JsonObject } };
      }
      if ('PutEdge' in op) {
        const pe = op.PutEdge;
        if (pe.kind === 'mentions') {
          const dst = pe.dst.replace(/^(?:agent:|role:)/, '');
          if (pe.dst.startsWith('role:') || !isHumanActorHandle(dst, actors)) {
            throw new Error(`People-only side-chat forbids targeting ${pe.dst}`);
          }
          return {
            PutEdge: {
              src: pe.src,
              dst: (`human:${dst}`) as `human:${string}`,
              kind: 'mentions',
            },
          };
        }
      }
      if ('EmitEvent' in op) {
        const ee = op.EmitEvent;
        return {
          EmitEvent: {
            ...ee,
            payload: { ...ee.payload, audience: 'people' },
          },
        };
      }
      return op;
    });
    return { ...tx, ops };
  };

  type FullMutate = {
    enqueue?(tx: MutateInput): Promise<OutboxEntry>;
    mutate?(tx: MutateInput): Promise<OutboxEntry>;
  };
  const base = state as AnyUiState & FullMutate;
  return new Proxy(base, {
    get(target, prop, receiver) {
      if (prop === 'enqueue' && typeof target.enqueue === 'function') {
        return (tx: MutateInput) => target.enqueue!(rewriteTx(tx));
      }
      if (prop === 'mutate' && typeof target.mutate === 'function') {
        return (tx: MutateInput) => target.mutate!(rewriteTx(tx));
      }
      return Reflect.get(target, prop, receiver);
    },
  });
}

export interface ComposerAudienceController {
  readonly el: HTMLElement;
  readonly audienceSig: Signal<MessageAudience>;
  audience(): MessageAudience;
  setAudience(next: MessageAudience): void;
  sync(ctx: {
    readonly selfId: string;
    readonly actors: readonly NodeRecord[];
    readonly messages: readonly GraphMessage[];
    readonly channel: string;
    readonly threadId: string;
    readonly nowMs: number;
  }): void;
}

export function createComposerAudienceController(
  doc: Document,
  sig: AbortSignal,
  opts?: { readonly store?: AudienceStore; readonly deviceId?: string },
): ComposerAudienceController {
  defineButton();
  const store = opts?.store ?? createLocalStorageAudienceStore(doc);
  const deviceId = opts?.deviceId ?? resolveDeviceId(doc);
  const audienceSig = signal<MessageAudience>('agent');

  let curPrincipal = 'human:owner';
  let curScope = 'channel:main';
  let curMultiHuman = false;

  const strip = doc.createElement('div');
  strip.className = 'swarm-feed-strip swarm-audience-strip';
  strip.dataset['part'] = 'audience-strip';
  strip.hidden = true;

  const group = doc.createElement('div');
  group.className = 'swarm-audience-toggle';
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', 'Message audience');
  group.style.display = 'inline-flex';
  group.style.alignItems = 'center';
  group.style.gap = 'var(--imp-space-1)';

  const lbl = doc.createElement('span');
  lbl.className = 'swarm-audience-label';
  lbl.textContent = 'To';
  lbl.style.fontSize = 'var(--imp-fs-xs)';
  lbl.style.color = 'var(--imp-fg-muted)';
  lbl.style.marginInlineEnd = 'var(--imp-space-1)';

  const mkBtn = (mode: MessageAudience, text: string, title: string): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = 'secondary';
    b.dataset['audience'] = mode;
    b.textContent = text;
    b.title = title;
    b.addEventListener('click', () => setAudience(mode), { signal: sig });
    return b;
  };

  const peopleBtn = mkBtn(
    'people',
    'People',
    'Side-chat with people only — agents stay silent until asked',
  );
  const agentBtn = mkBtn(
    'agent',
    'Ask @agent',
    'Normal message — wakes routed agents',
  );

  group.append(lbl, peopleBtn, agentBtn);
  strip.appendChild(group);

  const renderState = (): void => {
    const mode = audienceSig.peek();
    strip.dataset['audience'] = mode;
    strip.hidden = !curMultiHuman;
    peopleBtn.setAttribute('aria-pressed', mode === 'people' ? 'true' : 'false');
    agentBtn.setAttribute('aria-pressed', mode === 'agent' ? 'true' : 'false');
    peopleBtn.variant = mode === 'people' ? 'primary' : 'secondary';
    agentBtn.variant = mode === 'agent' ? 'primary' : 'secondary';
  };

  const setAudience = (next: MessageAudience): void => {
    store.set(audienceStorageKey(curPrincipal, deviceId, curScope), next);
    if (audienceSig.peek() !== next) audienceSig.value = next;
    renderState();
  };

  const sync: ComposerAudienceController['sync'] = (ctx) => {
    curPrincipal = ctx.selfId.trim() || 'human:owner';
    curScope = audienceScopeKey(ctx.channel, ctx.threadId);
    const active = resolveActiveHumanContext({
      selfId: curPrincipal,
      actors: ctx.actors,
      messages: ctx.messages,
      scopeChannel: ctx.channel,
      scopeThreadId: ctx.threadId,
      nowMs: ctx.nowMs,
    });
    curMultiHuman = active.activeHumanMembers >= 2;
    const next = curMultiHuman
      ? resolveComposerAudienceDefault({
          store,
          humanPrincipal: curPrincipal,
          deviceId,
          scopeId: curScope,
          activeHumanMembers: active.activeHumanMembers,
          otherHumanActive: active.otherHumanActive,
        })
      : (store.get(audienceStorageKey(curPrincipal, deviceId, curScope)) ?? 'agent');
    if (audienceSig.peek() !== next) audienceSig.value = next;
    renderState();
  };

  renderState();
  return {
    el: strip,
    audienceSig,
    audience: () => (curMultiHuman ? audienceSig.peek() : 'agent'),
    setAudience,
    sync,
  };
}

export type ComposerAudienceSyncContext = Parameters<ComposerAudienceController['sync']>[0];

/** Mounts (once) and syncs the composer audience controller inside `host`. */
export function syncAudience(
  existing: ComposerAudienceController | null,
  host: HTMLElement,
  sig: AbortSignal,
  ctx: ComposerAudienceSyncContext,
): ComposerAudienceController {
  const ctrl = existing ?? createComposerAudienceController(host.ownerDocument, sig);
  if (!existing) host.appendChild(ctrl.el);
  ctrl.sync(ctx);
  return ctrl;
}

/** Resolves effective send audience via `normalizeMessageAudience` and wraps `state` when `'people'`. */
export function peopleSendState(
  state: AnyUiState,
  rawAudience: unknown,
  ctrl: ComposerAudienceController | null,
  text: string,
  actors: readonly NodeRecord[],
): AnyUiState | null {
  return (normalizeMessageAudience(rawAudience) ?? ctrl?.audience() ?? 'agent') === 'people'
    ? wrapStateForPeopleAudience(state, text, actors)
    : null;
}
