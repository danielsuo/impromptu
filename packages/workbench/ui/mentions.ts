// workbench.mentions — Pure `@` mention principal, target-space scoping, and candidate normalizer.
export type MentionCandidateKind = 'human' | 'agent' | 'role';
export type MentionQuickFilter = 'all' | 'people' | 'agents';

export interface MentionCandidate {
  readonly id: string;
  readonly kind: MentionCandidateKind;
  readonly displayName?: string;
  readonly role?: string;
  readonly online?: boolean;
  readonly status?: string;
  readonly storeId?: string;
  readonly channels?: readonly string[];
  readonly controller?: string;
  readonly readOnly?: boolean;
}

/** Canonicalized `@` mention principal produced by `normalizeMentionPrincipal`. */
export interface NormalizedMentionPrincipal {
  readonly kind: MentionCandidateKind;
  readonly id: string;
  readonly token: string;
}

export interface MentionChannelAcl {
  readonly channel: string;
  readonly readRoles?: readonly string[];
  readonly writeRoles?: readonly string[];
  readonly allowPrincipals?: readonly string[];
  readonly denyPrincipals?: readonly string[];
}

export interface MentionScopeTarget {
  readonly storeId?: string;
  readonly primaryStoreId?: string;
  readonly isShared?: boolean;
  readonly channel?: string;
  readonly channelAcl?: MentionChannelAcl | null;
  readonly quickFilter?: MentionQuickFilter;
  readonly query?: string;
}

export interface ScopedMentionCandidate {
  readonly candidate: MentionCandidate;
  readonly token: string;
  readonly accessible: boolean;
  readonly hint?: string;
}

const normSpace = (raw?: string): string => {
  const s = (raw ?? '').trim().toLowerCase();
  return !s || s === 'all' ? '' : s;
};

const normChan = (raw?: string): string => (raw ?? '').trim().replace(/^#+/, '').toLowerCase();

/** Normalizes `foo`, `@foo`, `@@foo`, `human:foo`, `agent:foo`, `role:r` into one canonical target. */
export function normalizeMentionPrincipal(
  rawId: string,
  kindHint?: MentionCandidateKind,
): NormalizedMentionPrincipal | null {
  let s = rawId.trim().replace(/^(?:@+|mention:)+/i, '').trim();
  if (s && kindHint !== 'role' && kindHint !== 'human' && !/^(?:role|human):/i.test(s)) {
    s = s.replace(/^(?:@+|agent:)+/i, '').trim();
  }
  if (!s) return null;
  if (kindHint === 'role' || /^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  if (kindHint === 'human' || /^human:/i.test(s)) {
    const human = s.replace(/^(?:@+|human:)+/i, '').trim();
    return human ? { kind: 'human', id: human, token: human } : null;
  }
  const agent = s.replace(/^(?:@+|agent:)+/i, '').trim();
  return agent ? { kind: 'agent', id: agent, token: agent } : null;
}

function hasSpecificMentionStatus(c: MentionCandidate): boolean {
  const st = c.status?.trim().toLowerCase() ?? '';
  return st.length > 0 && st !== 'online';
}

function preferMentionCandidate(a: MentionCandidate, b: MentionCandidate): boolean {
  const aSpec = hasSpecificMentionStatus(a);
  if (aSpec !== hasSpecificMentionStatus(b)) return aSpec;
  const aHas = a.online !== undefined;
  if (aHas !== (b.online !== undefined)) return aHas;
  if (a.online !== b.online) return a.online === true;
  return Boolean(a.status?.trim()) && !b.status?.trim();
}

function mergeList(a?: readonly string[], b?: readonly string[]): readonly string[] | undefined {
  const merged = new Set<string>();
  for (const v of a ?? []) { const t = normChan(v); if (t) merged.add(t); }
  for (const v of b ?? []) { const t = normChan(v); if (t) merged.add(t); }
  return merged.size > 0 ? Object.freeze([...merged]) : undefined;
}

/** Collapses duplicate/unnormalized mention candidates by canonical `(kind, storeId, principal)`, merging best live metadata. */
export function normalizeMentionCandidates(
  candidates: readonly MentionCandidate[],
): readonly MentionCandidate[] {
  const byKey = new Map<string, MentionCandidate>();
  for (const raw of candidates) {
    if (!raw || typeof raw.id !== 'string') continue;
    const hint: MentionCandidateKind = raw.kind === 'role' ? 'role' : raw.kind === 'human' ? 'human' : 'agent';
    const norm = normalizeMentionPrincipal(raw.id, hint);
    if (!norm) continue;
    const storeId = normSpace(raw.storeId) || undefined;
    const displayName = raw.displayName?.trim() || undefined;
    const controller = raw.controller?.trim() || undefined;
    const readOnly = raw.readOnly === true ? true : undefined;
    const channels = mergeList(raw.channels);
    const mk = (
      id: string,
      role?: string,
      online?: boolean,
      status?: string,
      dn?: string,
      sid?: string,
      chs?: readonly string[],
      ctrl?: string,
      ro?: boolean,
    ): MentionCandidate => ({
      id,
      kind: norm.kind,
      ...(dn ? { displayName: dn } : {}),
      ...(role ? { role } : {}),
      ...(online !== undefined ? { online } : {}),
      ...(status ? { status } : {}),
      ...(sid ? { storeId: sid } : {}),
      ...(chs ? { channels: chs } : {}),
      ...(ctrl ? { controller: ctrl } : {}),
      ...(ro ? { readOnly: true } : {}),
    });
    const next = mk(
      norm.token,
      norm.kind === 'role' ? norm.id : raw.role?.trim(),
      typeof raw.online === 'boolean' ? raw.online : undefined,
      raw.status?.trim(),
      displayName,
      storeId,
      channels,
      controller,
      readOnly,
    );
    const key = `${norm.kind}:${storeId ?? ''}:${norm.token.toLowerCase()}`;
    const prev = byKey.get(key);
    if (!prev) { byKey.set(key, next); continue; }
    const [win, lose] = preferMentionCandidate(next, prev) ? [next, prev] : [prev, next];
    byKey.set(
      key,
      mk(
        prev.id,
        win.role || lose.role,
        win.online ?? lose.online,
        win.status || lose.status,
        win.displayName || lose.displayName,
        win.storeId || lose.storeId,
        mergeList(win.channels, lose.channels),
        win.controller || lose.controller,
        win.readOnly || lose.readOnly,
      ),
    );
  }
  return Object.freeze([...byKey.values()]);
}

function matchesPrincipalEntry(entry: string, c: MentionCandidate): boolean {
  const e = entry.trim().toLowerCase();
  if (!e) return false;
  const bare = c.id.toLowerCase();
  if (e === bare) return true;
  if (c.kind === 'human') return e === `human:${bare}`;
  if (c.kind === 'agent') return e === `agent:${bare}`;
  return e === `role:${bare.replace(/^role:/, '')}`;
}

/** Evaluates whether `candidate` can read `channel` under `acl` (fail-closed for denied/unlisted guests). */
export function canCandidateReadChannel(
  candidate: MentionCandidate,
  channel?: string,
  acl?: MentionChannelAcl | null,
): boolean {
  const ch = normChan(channel);
  if (ch && candidate.channels && candidate.channels.length > 0 && !candidate.channels.includes(ch)) {
    return false;
  }
  const roleLower = (candidate.role ?? '').trim().toLowerCase();
  if (!acl) {
    // Guest default-deny on unlisted channels unless explicitly permitted via channel_acls.
    if (candidate.kind === 'human' && roleLower === 'guest') return false;
    return true;
  }
  if (ch && normChan(acl.channel) && normChan(acl.channel) !== ch) return true;
  const denied = acl.denyPrincipals ?? [];
  if (denied.some((p) => matchesPrincipalEntry(p, candidate))) return false;
  if (candidate.controller) {
    const ctrlBare = candidate.controller.trim().replace(/^@+/, '').replace(/^human:/i, '').toLowerCase();
    if (ctrlBare && denied.some((p) => {
      const dp = p.trim().toLowerCase();
      return dp === ctrlBare || dp === `human:${ctrlBare}`;
    })) {
      return false;
    }
  }
  if (candidate.kind === 'human' && roleLower === 'owner') return true;
  const allowed = acl.allowPrincipals ?? [];
  if (allowed.some((p) => matchesPrincipalEntry(p, candidate))) return true;
  const readRoles = (acl.readRoles ?? []).map((r) => r.trim().toLowerCase()).filter(Boolean);
  if (candidate.kind === 'role') {
    const rn = candidate.id.replace(/^role:/i, '').toLowerCase();
    return readRoles.includes('agent') || readRoles.includes(rn);
  }
  if (candidate.kind === 'human') {
    const effRole = roleLower || 'member';
    return readRoles.includes(effRole);
  }
  return readRoles.includes('agent');
}

/** Returns bare lowercase IDs that collide between `human` and `agent` inside the scoped roster. */
export function findMentionIdCollisions(candidates: readonly MentionCandidate[]): ReadonlySet<string> {
  const humans = new Set<string>();
  const agents = new Set<string>();
  for (const c of candidates) {
    const k = c.id.toLowerCase();
    if (c.kind === 'human') humans.add(k);
    else if (c.kind === 'agent') agents.add(k);
  }
  const both = new Set<string>();
  for (const k of humans) if (agents.has(k)) both.add(k);
  return both;
}

/** Filters `candidates` strictly to the composer's target `(storeId, channel)` + `channel_acls` + `quickFilter`. */
export function scopeMentionCandidates(
  candidates: readonly MentionCandidate[],
  target: MentionScopeTarget,
): readonly ScopedMentionCandidate[] {
  const normalized = normalizeMentionCandidates(candidates);
  const primaryId = normSpace(target.primaryStoreId) || 'default';
  const targetStore = normSpace(target.storeId) || primaryId;
  const isSharedTarget = target.isShared === true || targetStore !== primaryId;
  const filter: MentionQuickFilter = target.quickFilter ?? 'all';
  const q = (target.query ?? '').trim().replace(/^@+/, '').toLowerCase();
  const ch = normChan(target.channel);

  const sameStore: MentionCandidate[] = [];
  for (const c of normalized) {
    const cs = normSpace(c.storeId);
    if (isSharedTarget) {
      if (cs !== targetStore) continue;
    } else if (cs && cs !== targetStore && cs !== primaryId) {
      continue;
    }
    sameStore.push(c);
  }

  const collisions = findMentionIdCollisions(sameStore);
  const out: ScopedMentionCandidate[] = [];
  for (const c of sameStore) {
    if (filter === 'people' && c.kind !== 'human') continue;
    if (filter === 'agents' && c.kind === 'human') continue;
    const accessible = canCandidateReadChannel(c, ch, target.channelAcl);
    const bare = c.id.toLowerCase();
    const explicit = (c.kind === 'human' || c.kind === 'agent') && collisions.has(bare);
    const token = explicit ? `${c.kind}:${c.id}` : c.id;
    if (!accessible) {
      // Only surface a muted non-selectable `not in #channel` hint when the user explicitly types that member's handle.
      const typedMatch = q.length > 0 && (
        bare.startsWith(q)
        || (c.displayName?.toLowerCase().includes(q) ?? false)
        || `${c.kind}:${bare}`.startsWith(q)
      );
      if (!typedMatch) continue;
      out.push({
        candidate: c,
        token,
        accessible: false,
        hint: ch ? `not in #${ch}` : 'no channel access',
      });
      continue;
    }
    out.push({ candidate: c, token, accessible: true });
  }
  return Object.freeze(out);
}
