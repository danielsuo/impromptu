// Linear O(n) Markdown code, suppressed HTML tag, and URL boundary helpers for @mention & aux:// extraction.

import type { JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import type { WidgetManifest } from '@imp/core/widgets.js';

const HTML_MASK_TAGS = ['code', 'pre', 'script', 'html-inline', 'html-widget'] as const;
const HTML_WS_RE = /^[\t\n\f\r ]$/;
const LINE_BLANK_RE = /^[\t\r ]*$/;
const URL_DELIM_RE = /^[\t\n\v\f\r "'<>`]$/;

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

/** Masks fenced (``` / ~~~, including blockquoted) and inline backtick code spans with spaces in O(n) time, preserving `\n` and offsets. */
export function maskCodeSpans(src: string): string {
  if (!src.includes('`') && !src.includes('~')) return src;
  const n = src.length;
  // Pre-index backtick runs `[start, rawLen, escapedLead]` and paragraph/fence break positions in one O(n) pass.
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

/** Masks closed/self-closing `<code>`, `<pre>`, `<script>`, `<html-inline>`, and `<html-widget>` spans with spaces in O(n) time, preserving `\n` and offsets. */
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
  // HTML raw-text `<script>` closes at the first `</script\s*>`; monotone cursor `sc = [exhausted, start, end]` is O(n).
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
  // Per-tag stack pre-pass pairs nested open/close tags (`<code>a<code>b</code>c</code>`) and leaves unclosed openers unmatched.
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

/** Two-phase Markdown-then-HTML O(n) masker for code spans/fences, `<code>`/`<pre>`/`<script>`, and `<html-inline>`/`<html-widget>` (preserving `\n` and offsets; HTML comments are not stripped and an unclosed fence inside raw `<pre>` masks to EOF). */
export function maskCodeAndEmbeds(src: string): string {
  return maskSuppressedHtml(maskCodeSpans(src));
}

/** Returns true when `text[atStart]` (`@`) sits after a scheme (`://`), `mailto:`, or `www.` inside its non-whitespace URL token, caching per token span in `cache = [start, end, prefixEnd]`. */
export function isInsideUrl(text: string, atStart: number, cache: number[]): boolean {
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

/** Canonical server-supported inline raster thumbnail widths (`GET /api/blobs/{id}?w=320|640`). */
export type AttachmentThumbWidth = 320 | 640;

/** Viewport width below which inline raster attachments pick the compact `320` px thumbnail tier. */
export const SWARM_THUMB_MOBILE_BREAKPOINT_PX = 768;

/** Validated inline thumbnail URL and canonical width tier for a raster attachment. */
export interface ResolvedAttachmentThumb {
  readonly thumbUrl: string;
  readonly thumbWidth: AttachmentThumbWidth;
}

/** Normalized content-addressed attachment projected from a Store message body. */
export interface MessageAttachment {
  readonly blobId: string;
  readonly name: string;
  readonly mime: string;
  readonly size?: number;
  readonly width?: number;
  readonly height?: number;
  readonly url: string;
  readonly thumbUrl?: string;
  readonly thumbWidth?: AttachmentThumbWidth;
}

const ATT_BLOB_ID_RE = /^[a-z0-9][a-z0-9_-]{0,127}$/i;
const SAFE_THUMB_PREFIX_RE = /^(?:\/(?!\.\.?(?:\/|$))[a-z0-9._-]+)+$/i;
const RASTER_THUMB_MIMES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp']);

/** Returns true strictly for safe inline raster MIME types eligible for `?w=320|640` thumbnails. */
export function isRasterThumbMime(mime: string): boolean {
  const base = (typeof mime === 'string' ? mime : '').split(';')[0]?.trim().toLowerCase() ?? '';
  return RASTER_THUMB_MIMES.has(base);
}

/** Selects the canonical inline thumbnail tier (`320` on compact mobile `< 768` px, else `640`). */
export function resolveThumbTier(viewportWidth?: number | null): AttachmentThumbWidth {
  return typeof viewportWidth === 'number' && Number.isFinite(viewportWidth)
    && viewportWidth > 0 && viewportWidth < SWARM_THUMB_MOBILE_BREAKPOINT_PX
    ? 320
    : 640;
}

/** Validates a `/api/blobs/<blobId>?w=320|640` `thumb_url` (or matching subpath `rawUrl`) and returns its tier. */
export function parseBlobThumbWidth(raw: unknown, blobId: string, rawUrl?: unknown): AttachmentThumbWidth | null {
  if (typeof raw !== 'string' || !ATT_BLOB_ID_RE.test(blobId)) return null;
  const s = raw.trim();
  if (!s) return null;
  const suffix = `/api/blobs/${encodeURIComponent(blobId)}`;
  const pick = (base: string): AttachmentThumbWidth | null =>
    s === `${base}?w=320` ? 320 : (s === `${base}?w=640` ? 640 : null);
  const direct = pick(suffix);
  if (direct) return direct;
  if (typeof rawUrl === 'string') {
    const u = rawUrl.trim();
    if (u.endsWith(suffix) && SAFE_THUMB_PREFIX_RE.test(u.slice(0, u.length - suffix.length))) {
      return pick(u);
    }
  }
  return null;
}

/** Resolves the canonical inline thumbnail URL/width for a raster attachment at `viewportWidth`, or `null`. */
export function resolveAttachmentThumb(
  att: {
    readonly blobId?: string;
    readonly mime: string;
    readonly url: string;
    readonly width?: number;
    readonly thumbUrl?: string;
    readonly thumbWidth?: AttachmentThumbWidth;
  },
  viewportWidth?: number | null,
): ResolvedAttachmentThumb | null {
  if (!isRasterThumbMime(att.mime)) return null;
  const rawId = att.blobId?.trim() || (att.url.startsWith('/api/blobs/') ? att.url.slice(11) : '');
  if (!ATT_BLOB_ID_RE.test(rawId)) return null;
  const tier = resolveThumbTier(viewportWidth);
  const w = typeof att.width === 'number' && Number.isFinite(att.width) && att.width > 0 ? att.width : null;
  const rawTw = parseBlobThumbWidth(att.thumbUrl, rawId, att.url);
  let tw: AttachmentThumbWidth | null = null;
  if (w !== null) {
    if (w > tier) tw = tier;
    else if (rawTw !== null && rawTw <= tier && w > rawTw) tw = rawTw;
  } else if (rawTw !== null) {
    tw = rawTw < tier ? rawTw : tier;
  }
  return tw ? { thumbUrl: `/api/blobs/${encodeURIComponent(rawId)}?w=${tw}`, thumbWidth: tw } : null;
}

/** Parses and sanitizes raw Store message `attachments`, deriving canonical raster `thumbUrl`/`thumbWidth`. */
export function parseMessageAttachments(raw: unknown): readonly MessageAttachment[] {
  if (!Array.isArray(raw)) return [];
  const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
  const num = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const out: MessageAttachment[] = [];
  for (const item of raw) {
    if (typeof item !== 'object' || item === null || Array.isArray(item)) continue;
    const rec = item as Record<string, unknown>;
    const blobId = str(rec['blobId'] ?? rec['blob_id'] ?? rec['sha256']);
    if (!blobId || !ATT_BLOB_ID_RE.test(blobId)) continue;
    const flat = (str(rec['name'] ?? rec['filename'] ?? rec['title']) || blobId.slice(0, 12))
      .replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim();
    const name = flat.length <= 120 ? flat : `${flat.slice(0, 119).trimEnd()}…`;
    const mime = str(rec['mime'] ?? rec['mime_type'] ?? rec['content_type']) || 'application/octet-stream';
    const size = num(rec['size'] ?? rec['size_bytes'] ?? rec['bytes']);
    const width = num(rec['width']);
    const height = num(rec['height']);
    const url = `/api/blobs/${encodeURIComponent(blobId)}`;
    const w = width !== null && width > 0 ? width : null;
    let tw: AttachmentThumbWidth | null = null;
    if (isRasterThumbMime(mime)) {
      const rawTw = parseBlobThumbWidth(rec['thumb_url'] ?? rec['thumbUrl'], blobId, rec['url']);
      const validRaw = rawTw !== null && (w === null || w > rawTw) ? rawTw : null;
      tw = validRaw ?? (w !== null && w > 640 ? 640 : null);
    }
    out.push({
      blobId,
      name,
      mime,
      url,
      ...(size !== null && size >= 0 ? { size } : {}),
      ...(w !== null ? { width: w } : {}),
      ...(height !== null && height > 0 ? { height } : {}),
      ...(tw ? { thumbUrl: `${url}?w=${tw}`, thumbWidth: tw } : {}),
    });
  }
  return out;
}

// --- Zero-dependency lazy-widget manifests & shared thread layout helper ---

export const SWARM_THREAD_KIND = 'swarm.thread' as const;
export type ThreadLayoutMode = 'split' | 'drawer' | 'stack';

export function resolveThreadLayout(viewportWidth: number): ThreadLayoutMode {
  if (viewportWidth < 768) return 'stack';
  if (viewportWidth < 1024) return 'drawer';
  return 'split';
}

export const SWARM_THREAD_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    thread: Object.freeze({ type: 'string', maxLength: 128 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
  }),
});

export const SWARM_AGENTS_KIND = 'swarm.agents' as const;

export const SWARM_AGENTS_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    status: Object.freeze({ type: 'string', enum: ['', 'all', 'attention', 'working', 'idle', 'offline'] }),
    q: Object.freeze({ type: 'string', maxLength: 256 }),
    focus: Object.freeze({ type: 'string', maxLength: 128 }),
    agent: Object.freeze({ type: 'string', maxLength: 128 }),
    human: Object.freeze({ type: 'string', maxLength: 128 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
    models: Object.freeze({ type: 'array', maxItems: 64, items: Object.freeze({ type: 'string', maxLength: 128 }) }),
    staleAfterMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    offlineTtlMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    now: Object.freeze({ type: 'number', minimum: 0 }),
  }),
});

export const SWARM_AGENTS_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_AGENTS_KIND,
  title: 'Agents',
  description: 'Live agent projection roster with attention sorting, instant filters, deep-linkable detail page, and Omni-Chat links.',
  icon: 'bot',
  mode: 'module',
  entry: 'ui/dist/agents.js',
  slot: 'main',
  order: 20,
  paramsSchema: SWARM_AGENTS_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.select', 'state.read',
    ]),
    reads: Object.freeze(['*']),
  }),
});

export const SWARM_AGENT_DETAIL_KIND = 'swarm.agent_detail' as const;

export const SWARM_AGENT_DETAIL_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    agent: Object.freeze({ type: 'string', maxLength: 128 }),
    focus: Object.freeze({ type: 'string', maxLength: 128 }),
    human: Object.freeze({ type: 'string', maxLength: 128 }),
  }),
});

export const SWARM_AGENT_DETAIL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_AGENT_DETAIL_KIND,
  title: 'Agent',
  description: 'Collapsible agent detail side pane docked beside the live Agents roster across desktop split, compact drawer, and mobile stack.',
  icon: 'bot',
  mode: 'module',
  entry: 'ui/dist/agent_pane.js',
  slot: 'main',
  order: 21,
  paramsSchema: SWARM_AGENT_DETAIL_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.select', 'state.read',
    ]),
    reads: Object.freeze(['*']),
  }),
});

export const SWARM_AGENTS_PET_KIND = 'swarm.agents_pet' as const;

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

const RX_SVG_NS = 'http://www.w3.org/2000/svg';
const RX_SMILE_PLUS = [
  'M22 11v1a10 10 0 1 1-9-10', 'M8 14s1.5 2 4 2 4-2 4-2',
  'M9 9h.01', 'M15 9h.01', 'M16 5h6', 'M19 2v6',
] as const;

/** Ensures a message row carries its `.swarm-rx-trigger` button before `reactions.js` loads (reused in place). */
export function ensureReactionTrigger(
  doc: Document,
  article: HTMLElement,
  compact: boolean,
  getTpl: () => HTMLButtonElement | null,
  setTpl: (b: HTMLButtonElement) => void,
): HTMLButtonElement {
  const im = compact ? null : article.querySelector<HTMLElement>(':scope > imp-message');
  const actionHost = im ?? article;
  let bar = actionHost.querySelector<HTMLElement>(':scope > .swarm-row-actions');
  if (!bar) {
    bar = doc.createElement('div');
    bar.className = 'swarm-row-actions';
    bar.dataset['part'] = 'row-actions';
    bar.dataset['impChrome'] = '';
    bar.setAttribute('role', 'toolbar');
    bar.setAttribute('aria-label', 'Message actions');
    actionHost.insertBefore(bar, actionHost.querySelector(':scope > .swarm-entry-actions'));
  }
  const existing = bar.querySelector<HTMLButtonElement>(':scope > .swarm-rx-trigger');
  if (existing) return existing;
  let tpl = getTpl();
  if (!tpl) {
    tpl = doc.createElement('button');
    tpl.type = 'button';
    tpl.className = 'swarm-rx-trigger';
    tpl.dataset['action'] = 'add-reaction';
    tpl.setAttribute('aria-label', 'Add reaction');
    tpl.setAttribute('aria-haspopup', 'true');
    tpl.setAttribute('aria-expanded', 'false');
    tpl.title = 'Add reaction';
    const svg = doc.createElementNS(RX_SVG_NS, 'svg');
    for (const [k, v] of [
      ['viewBox', '0 0 24 24'], ['width', '14'], ['height', '14'], ['fill', 'none'],
      ['stroke', 'currentColor'], ['stroke-width', '1.75'], ['stroke-linecap', 'round'],
      ['stroke-linejoin', 'round'], ['aria-hidden', 'true'], ['focusable', 'false'],
    ] as const) svg.setAttribute(k, v);
    for (const d of RX_SMILE_PLUS) {
      const p = doc.createElementNS(RX_SVG_NS, 'path');
      p.setAttribute('d', d);
      svg.appendChild(p);
    }
    tpl.appendChild(svg);
    setTpl(tpl);
  }
  const trigger = tpl.cloneNode(true) as HTMLButtonElement;
  bar.appendChild(trigger);
  return trigger;
}
