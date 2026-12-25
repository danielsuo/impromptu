// workbench.mentions — Pure `@` mention principal and candidate normalizer.
export interface MentionCandidate {
  readonly id: string;
  readonly kind: 'agent' | 'role';
  readonly role?: string;
  readonly online?: boolean;
  readonly status?: string;
}

/** Canonicalized `@` mention principal produced by `normalizeMentionPrincipal`. */
export interface NormalizedMentionPrincipal {
  readonly kind: 'agent' | 'role';
  readonly id: string;
  readonly token: string;
}

/** Normalizes `foo`, `@foo`, `@@foo`, `agent:foo`, `@agent:foo`, `role:r`, `@role:r` into one canonical target. */
export function normalizeMentionPrincipal(
  rawId: string,
  kindHint?: 'agent' | 'role',
): NormalizedMentionPrincipal | null {
  let s = rawId.trim().replace(/^(?:@+|mention:)+/i, '').trim();
  if (s && kindHint !== 'role' && !/^role:/i.test(s)) s = s.replace(/^(?:@+|agent:)+/i, '').trim();
  if (!s) return null;
  if (kindHint === 'role' || /^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  return { kind: 'agent', id: s, token: s };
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

/** Collapses duplicate/unnormalized mention candidates by canonical principal, merging best live metadata. */
export function normalizeMentionCandidates(
  candidates: readonly MentionCandidate[],
): readonly MentionCandidate[] {
  const byKey = new Map<string, MentionCandidate>();
  for (const raw of candidates) {
    if (!raw || typeof raw.id !== 'string') continue;
    const norm = normalizeMentionPrincipal(raw.id, raw.kind === 'role' ? 'role' : 'agent');
    if (!norm) continue;
    const mk = (id: string, role?: string, online?: boolean, status?: string): MentionCandidate => ({
      id,
      kind: norm.kind,
      ...(role ? { role } : {}),
      ...(online !== undefined ? { online } : {}),
      ...(status ? { status } : {}),
    });
    const next = mk(
      norm.token,
      norm.kind === 'role' ? norm.id : raw.role?.trim(),
      typeof raw.online === 'boolean' ? raw.online : undefined,
      raw.status?.trim(),
    );
    const key = norm.token.toLowerCase();
    const prev = byKey.get(key);
    if (!prev) { byKey.set(key, next); continue; }
    const [win, lose] = preferMentionCandidate(next, prev) ? [next, prev] : [prev, next];
    byKey.set(key, mk(prev.id, win.role || lose.role, win.online ?? lose.online, win.status || lose.status));
  }
  return Object.freeze([...byKey.values()]);
}
