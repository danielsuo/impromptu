// workbench.mentions — Pure markdown-aware `@` mention scanner and principal normalizer.
export interface MentionCandidate {
  readonly id: string;
  readonly kind: 'agent' | 'role';
  readonly role?: string;
  readonly online?: boolean;
  readonly status?: string;
}

const HTML_MASK_TAGS = ['code', 'pre', 'script', 'html-inline', 'html-widget'] as const;
const HTML_WS_RE = /^[\t\n\f\r ]$/;
const LINE_BLANK_RE = /^[\t\r ]*$/;
const URL_DELIM_RE = /^[\t\n\v\f\r "'<>`]$/;
const MENTION_SCAN_RE = /(^|[^a-zA-Z0-9._%+/=:&?#@\\-])@((?:role:[a-zA-Z0-9][a-zA-Z0-9._-]*|[a-zA-Z0-9][a-zA-Z0-9._-]*))(?![a-zA-Z0-9._@-])/gi;
const MAX_MENTION_LEN = 96;

function skipBq(src: string, from: number, end: number, max: number): readonly [number, number] {
  let p = from;
  let d = 0;
  while (d < max) {
    let s = p;
    while (s < end && s - p < 3 && src[s] === ' ') s++;
    if (s >= end || src[s] !== '>') break;
    d++;
    p = s + 1;
    if (p < end && (src[p] === ' ' || src[p] === '\t')) p++;
  }
  return [p, d];
}

function matchFenceOpen(src: string, ls: number, le: number): readonly [string, number, number, number, number] | null {
  const [p, bq] = skipBq(src, ls, le, le - ls + 1);
  let s = p;
  while (s < le && s - p < 3 && src[s] === ' ') s++;
  let listIndent = 0;
  const first = src[s];
  if (first !== undefined) {
    let me = -1;
    if (first === '-' || first === '*' || first === '+') {
      me = s + 1;
    } else if (first >= '0' && first <= '9') {
      let d = s + 1;
      while (d < le && d - s < 9 && src[d]! >= '0' && src[d]! <= '9') d++;
      if (src[d] === '.' || src[d] === ')') me = d + 1;
    }
    if (me >= 0) {
      let after = me;
      while (after < le && after - me < 4 && src[after] === ' ') after++;
      if (after > me) {
        s = after;
        listIndent = after - p;
      }
    }
  }
  const ch = src[s];
  if (ch !== '`' && ch !== '~') return null;
  let e = s + 1;
  while (e < le && src[e] === ch) e++;
  if (e - s < 3 || (ch === '`' && src.slice(e, le).includes('`'))) return null;
  const brk = listIndent === 0 && LINE_BLANK_RE.test(src.slice(e, le)) ? s : ls - 1;
  return [ch, e - s, bq, brk, listIndent];
}

function maskMarkdownCode(src: string): string {
  if (!src.includes('`') && !src.includes('~')) return src;
  const n = src.length;
  const runs: Array<readonly [number, number, boolean]> = [];
  const byLen = new Map<number, number[]>();
  const runAt = new Map<number, number>();
  const breaks: number[] = [];
  let prevBq = 0;
  let nextTick = src.indexOf('`');
  for (let ls = 0; ls < n; ) {
    const idx = src.indexOf('\n', ls);
    const le = idx < 0 ? n : idx;
    const [p, bq] = skipBq(src, ls, le, le - ls + 1);
    if (LINE_BLANK_RE.test(src.slice(p, le))) {
      breaks.push(ls);
      prevBq = 0;
    } else {
      if (bq > prevBq) {
        breaks.push(ls);
      } else {
        const fo = matchFenceOpen(src, ls, le);
        if (fo) breaks.push(fo[3]);
      }
      prevBq = bq;
      if (nextTick >= 0 && nextTick < p) nextTick = src.indexOf('`', p);
      while (nextTick >= 0 && nextTick < le) {
        const k = nextTick;
        let bs = k;
        while (bs > p && src[bs - 1] === '\\') bs--;
        let te = k + 1;
        while (te < le && src[te] === '`') te++;
        const ri = runs.length;
        const rl = te - k;
        runs.push([k, rl, (k - bs) % 2 === 1]);
        runAt.set(k, ri);
        let bucket = byLen.get(rl);
        if (!bucket) { bucket = []; byLen.set(rl, bucket); }
        bucket.push(ri);
        nextTick = src.indexOf('`', te);
      }
    }
    ls = idx < 0 ? n : idx + 1;
  }

  const out: string[] = [];
  const cursors = new Map<number, number>();
  let cur = 0;
  let i = 0;
  let bol = true;
  let bi = 0;
  const maskTo = (from: number, to: number): void => {
    if (from > cur) out.push(src.slice(cur, from));
    out.push(src.slice(from, to).replace(/[^\n]/g, ' '));
    cur = to;
  };
  while (i < n) {
    if (bol) {
      const idx = src.indexOf('\n', i);
      const le = idx < 0 ? n : idx;
      const fo = matchFenceOpen(src, i, le);
      if (fo) {
        const [ch, flen, bq, , listIndent] = fo;
        let sc = idx < 0 ? n : idx + 1;
        let end = n;
        while (sc < n) {
          const ci = src.indexOf('\n', sc);
          const ce0 = ci < 0 ? n : ci;
          const [cp, gbq] = skipBq(src, sc, ce0, bq);
          if (gbq < bq) { end = sc; break; }
          let cs = cp;
          let col = 0;
          while (cs < ce0 && col < listIndent + 3) {
            if (src[cs] === ' ') { col++; cs++; }
            else if (listIndent > 0 && src[cs] === '\t') { col += 4 - (col % 4); cs++; }
            else break;
          }
          if (listIndent > 0 && col < listIndent && !LINE_BLANK_RE.test(src.slice(cs, ce0))) {
            end = sc;
            break;
          }
          let ce = cs;
          while (ce < ce0 && src[ce] === ch) ce++;
          if (col <= listIndent + 3 && ce - cs >= flen && LINE_BLANK_RE.test(src.slice(ce, ce0))) {
            end = ci < 0 ? n : ci + 1;
            break;
          }
          sc = ci < 0 ? n : ci + 1;
        }
        maskTo(i, end);
        i = end;
        continue;
      }
    }
    if (src[i] === '`') {
      const ri = runAt.get(i);
      if (ri !== undefined) {
        const [st, rl, esc] = runs[ri]!;
        const os = esc ? st + 1 : st;
        const ol = esc ? rl - 1 : rl;
        if (ol > 0) {
          const list = byLen.get(ol);
          if (list) {
            let c = cursors.get(ol) ?? 0;
            while (c < list.length && list[c]! <= ri) c++;
            cursors.set(ol, c);
            const ci = list[c];
            if (ci !== undefined) {
              const cs = runs[ci]![0];
              while (bi < breaks.length && breaks[bi]! <= os) bi++;
              if (bi >= breaks.length || breaks[bi]! >= cs) {
                cursors.set(ol, c + 1);
                maskTo(os, cs + ol);
                i = cs + ol;
                bol = false;
                continue;
              }
            }
          }
        }
        i = st + rl;
        bol = false;
        continue;
      }
    }
    bol = src[i] === '\n';
    i++;
  }
  return cur === 0 ? src : (out.push(src.slice(cur)), out.join(''));
}

function maskSuppressedHtml(src: string): string {
  if (!src.includes('<')) return src;
  const n = src.length;
  // `memo = [noGtFrom, noDquoteFrom, noSquoteFrom]` + `failed` quote-open offsets bound every failed
  // attribute scan (including overlapping alternating-quote chains) to strictly O(n) total.
  const openTag = (pos: number, memo: number[], failed: Set<number>): readonly [number, number, boolean] | null => {
    for (let k = 0; k < HTML_MASK_TAGS.length; k++) {
      const t = HTML_MASK_TAGS[k]!;
      const a = pos + 1 + t.length;
      if (a >= n || src.slice(pos + 1, a).toLowerCase() !== t) continue;
      const b = src[a]!;
      if (b === '>') return [k, a + 1, false];
      if (b === '/') return src[a + 1] === '>' ? [k, a + 2, true] : null;
      if (!HTML_WS_RE.test(b)) continue;
      let j = a + 1;
      let uq = j;
      let st = 0; // 0=space, 1=name, 2=afterName, 3=beforeVal, 4=unquotedVal, 5=selfCloseSlash
      if (j >= memo[0]!) return null;
      let seen: number[] | undefined;
      const fail = (): null => {
        if (seen) {
          for (const qp of seen) failed.add(qp);
        }
        return null;
      };
      while (j < n) {
        const c = src[j]!;
        if (st === 5) return c === '>' ? [k, j + 1, true] : fail();
        if (c === '>') return [k, j + 1, false];
        if (c === '<') return fail();
        if ((st === 0 || st === 3) && (c === '"' || c === "'")) {
          const qi = c === '"' ? 1 : 2;
          if (failed.has(j) || j + 1 >= memo[qi]!) return fail();
          (seen ??= []).push(j);
          const q = src.indexOf(c, j + 1);
          if (q < 0) { memo[qi] = j + 1; return fail(); }
          j = uq = q + 1;
          st = 0;
          if (j >= memo[0]!) return fail();
        } else if (c === '/' && st < 3) { st = 5; j++; }
        else if (c === '=' && (st === 1 || st === 2)) { st = 3; j++; }
        else if (HTML_WS_RE.test(c)) { if (st === 1) st = 2; else if (st === 4) st = 0; j++; }
        else { if (st === 0 || st === 2) st = 1; else if (st === 3) st = 4; j++; }
      }
      if (uq < memo[0]!) memo[0] = uq;
      return fail();
    }
    return null;
  };
  const closeTag = (pos: number, t: string): number => {
    if (src[pos + 1] !== '/') return -1;
    let j = pos + 2;
    while (j < n && HTML_WS_RE.test(src[j]!)) j++;
    if (j + t.length >= n || src.slice(j, j + t.length).toLowerCase() !== t) return -1;
    j += t.length;
    while (j < n && HTML_WS_RE.test(src[j]!)) j++;
    return src[j] === '>' ? j + 1 : -1;
  };
  const findScript = (from: number, sc: number[]): number => {
    if (sc[0]) return -1;
    if (sc[1]! >= from) return sc[2]!;
    for (let p = Math.max(from, sc[2]!); (p = src.indexOf('<', p)) >= 0; p++) {
      const ce = closeTag(p, 'script');
      if (ce >= 0) { sc[1] = p; sc[2] = ce; return ce; }
    }
    sc[0] = 1;
    return -1;
  };
  const maps: Array<Map<number, number> | undefined> = [];
  const buildMap = (kind: number, start: number): Map<number, number> => {
    const t = HTML_MASK_TAGS[kind]!;
    const map = new Map<number, number>();
    const stk: number[] = [];
    const m = [n + 1, n + 1, n + 1];
    const failed = new Set<number>();
    const sc = [0, -1, -1];
    for (let p = start; (p = src.indexOf('<', p)) >= 0; ) {
      const ce = closeTag(p, t);
      if (ce >= 0) {
        const openAt = stk.pop();
        if (openAt !== undefined) map.set(openAt, ce);
        p = ce;
        continue;
      }
      const op = openTag(p, m, failed);
      if (op) {
        if (op[0] === kind && !op[2]) stk.push(p);
        else if (op[0] === 2 && !op[2]) {
          const end = findScript(op[1], sc);
          if (end >= 0) { p = end; continue; }
        }
        p = op[1];
        continue;
      }
      p++;
    }
    return map;
  };
  const memo = [n + 1, n + 1, n + 1];
  const failed = new Set<number>();
  const sc = [0, -1, -1];
  const out: string[] = [];
  let cur = 0;
  for (let i = 0; (i = src.indexOf('<', i)) >= 0; ) {
    const op = openTag(i, memo, failed);
    if (!op) { i++; continue; }
    const end = op[2]
      ? op[1]
      : op[0] === 2
        ? findScript(op[1], sc)
        : ((maps[op[0]] ??= buildMap(op[0], i)).get(i) ?? -1);
    if (end >= 0) {
      out.push(src.slice(cur, i), src.slice(i, end).replace(/[^\n]/g, ' '));
      cur = i = end;
    } else {
      i = op[1];
    }
  }
  return cur === 0 ? src : (out.push(src.slice(cur)), out.join(''));
}

/** Two-phase Markdown-then-HTML O(n) masker for code spans/fences, `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>` before mention parsing (HTML comments are not stripped and an unclosed fence inside raw `<pre>` masks to EOF). */
export function stripCodeSpans(text: string): string {
  return maskSuppressedHtml(maskMarkdownCode(text));
}

function isInsideUrl(text: string, atStart: number, cache: number[]): boolean {
  if (atStart < cache[0]! || atStart >= cache[1]!) {
    let s = atStart;
    let e = atStart + 1;
    while (s > 0 && !URL_DELIM_RE.test(text[s - 1]!)) s--;
    while (e < text.length && !URL_DELIM_RE.test(text[e]!)) e++;
    const tok = text.slice(s, e);
    let hit = tok.length + 1;
    const mi = tok.search(/mailto:/i);
    const wi = tok.search(/www\./i);
    if (mi >= 0) hit = Math.min(hit, mi + 7);
    if (wi >= 0) hit = Math.min(hit, wi + 4);
    for (let p = 0; (p = tok.indexOf('://', p)) >= 0 && p < hit; p += 3) {
      let k = p;
      while (k > 0 && /[a-z0-9+.-]/i.test(tok[k - 1]!)) k--;
      if (/[a-z]/i.test(tok.slice(k, p))) { hit = Math.min(hit, p + 3); break; }
    }
    cache[0] = s;
    cache[1] = e;
    cache[2] = hit <= tok.length ? s + hit : -1;
  }
  return cache[2]! >= 0 && cache[2]! <= atStart;
}

/** Extracts deduplicated `@id` / `@role:<name>` mentions outside Markdown code, URLs/emails, HTML `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>`. */
export function extractMentions(text: string): readonly string[] {
  if (!text.includes('@')) return Object.freeze([]);
  const clean = stripCodeSpans(text);
  if (!clean.includes('@')) return Object.freeze([]);
  const urlCache = [0, 0, -1];
  const seen = new Set<string>();
  const out: string[] = [];
  MENTION_SCAN_RE.lastIndex = 0;
  let m: RegExpExecArray | null;
  while ((m = MENTION_SCAN_RE.exec(clean)) !== null) {
    const raw = m[2]!;
    const atStart = m.index + (m[1]?.length ?? 0);
    if (isInsideUrl(clean, atStart, urlCache)) continue;
    const endIdx = m.index + m[0].length;
    if (raw.length === 4 && raw.toLowerCase() === 'role' && clean[endIdx] === ':') continue;
    const trimmed = raw.replace(/[.:-]+$/, '');
    if (!trimmed || trimmed.length > MAX_MENTION_LEN) continue;
    const lower = trimmed.toLowerCase();
    const isRole = lower.startsWith('role:');
    if (isRole && (trimmed.length <= 5 || !/[a-z0-9]/i.test(trimmed[5]!))) continue;
    if (clean[endIdx] === ':') {
      let k = endIdx + 1;
      while (k < clean.length && (clean[k] === '.' || clean[k] === ':' || clean[k] === '-')) k++;
      if (k < clean.length && /[a-z0-9_]/i.test(clean[k]!)) continue;
    }
    if (!seen.has(lower)) {
      seen.add(lower);
      out.push(isRole ? lower : trimmed);
    }
  }
  return Object.freeze(out);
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
  if (!s) return null;
  if (kindHint === 'role' || /^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  s = s.replace(/^(?:@+|agent:)+/i, '').trim();
  if (!s) return null;
  if (/^role:/i.test(s)) {
    const role = s.replace(/^(?:@+|role:)+/i, '').trim().toLowerCase();
    return role ? { kind: 'role', id: role, token: `role:${role}` } : null;
  }
  return { kind: 'agent', id: s, token: s };
}

/** Returns the canonical `@<handle> ` omnibox prefill for a routable agent detail param, or `''`. */
export function resolveAgentMentionPrefill(rawAgent: string): string {
  const norm = normalizeMentionPrincipal(rawAgent);
  if (!norm || norm.kind !== 'agent' || norm.token.includes(':') || /^(?:system|store)$/i.test(norm.token)) return '';
  return extractMentions(`@${norm.token}`)[0] === norm.token ? `@${norm.token} ` : '';
}

function hasSpecificMentionStatus(c: MentionCandidate): boolean {
  const st = c.status?.trim().toLowerCase() ?? '';
  return st.length > 0 && st !== 'online';
}

function preferMentionCandidate(a: MentionCandidate, b: MentionCandidate): boolean {
  const aSpec = hasSpecificMentionStatus(a);
  const bSpec = hasSpecificMentionStatus(b);
  if (aSpec !== bSpec) return aSpec;
  if (a.online !== undefined && b.online === undefined) return true;
  if (b.online !== undefined && a.online === undefined) return false;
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
    const role = norm.kind === 'role' ? norm.id : (raw.role?.trim() ?? '');
    const status = raw.status?.trim() ?? '';
    const next: MentionCandidate = {
      id: norm.token,
      kind: norm.kind,
      ...(role ? { role } : {}),
      ...(typeof raw.online === 'boolean' ? { online: raw.online } : {}),
      ...(status ? { status } : {}),
    };
    const key = norm.token.toLowerCase();
    const prev = byKey.get(key);
    if (!prev) {
      byKey.set(key, next);
      continue;
    }
    const [win, lose] = preferMentionCandidate(next, prev) ? [next, prev] : [prev, next];
    const mergedRole = win.role || lose.role;
    const mergedStatus = win.status || lose.status;
    const mergedOnline = win.online ?? lose.online;
    byKey.set(key, {
      id: prev.id,
      kind: norm.kind,
      ...(mergedRole ? { role: mergedRole } : {}),
      ...(mergedOnline !== undefined ? { online: mergedOnline } : {}),
      ...(mergedStatus ? { status: mergedStatus } : {}),
    });
  }
  return Object.freeze([...byKey.values()]);
}
