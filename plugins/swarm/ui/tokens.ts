// Code-fence-safe inline/rich message token parsing, aux/artifact resolution & strict-CSP frame payload builder
// (WORKBENCH.md §§5.2.3, 5.2.4, 5.3). Pure ES2022, zero DOM dependencies, zero cross-plugin imports.
const GENERIC_HUMAN_HANDLES = new Set(['', 'human', 'owner', 'local', 'user', 'you']);
const NON_HUMAN_PREFIX_RE = /^(?:agent|role|system|store|node):/i;

/** Returns true when `handle` is empty or a generic placeholder (`human`, `owner`, `local`, `user`, `you`). */
export function isGenericHumanHandle(handle: string): boolean {
  return GENERIC_HUMAN_HANDLES.has(handle.trim().toLowerCase());
}

/** Normalizes a human handle or email-form principal into a lowercase ASCII display handle. */
export function normalizeUserHandle(raw: string): string {
  const trimmed = (typeof raw === 'string' ? raw : '').trim();
  if (!trimmed || NON_HUMAN_PREFIX_RE.test(trimmed)) return '';
  const noPrefix = trimmed.replace(/^human:/i, '').trim().replace(/^@+/, '');
  const local = noPrefix.split('@')[0] ?? '';
  return local.toLowerCase().replace(/[^a-z0-9._-]/g, '').slice(0, 64);
}

/** Formats an author string for display, mapping generic human handles to `viewerName` (or `'user'`). */
export function formatAuthorDisplay(raw: string, viewerName?: string): string {
  const trimmed = (typeof raw === 'string' ? raw : '').trim();
  if (!trimmed || /\s/.test(trimmed)) return trimmed;
  const viewerClean = normalizeUserHandle(viewerName ?? '');
  const effectiveViewer = viewerClean && !isGenericHumanHandle(viewerClean) ? viewerClean : 'user';
  if (/^human:/i.test(trimmed)) {
    const h = normalizeUserHandle(trimmed);
    return !h || isGenericHumanHandle(h) ? effectiveViewer : h;
  }
  if (/^(?:agent|system|store):/i.test(trimmed)) return trimmed.replace(/^(?:agent|system|store):/i, '') || trimmed;
  if (trimmed.includes('@')) {
    const h = normalizeUserHandle(trimmed);
    return h ? (isGenericHumanHandle(h) ? effectiveViewer : h) : trimmed;
  }
  return isGenericHumanHandle(trimmed) ? effectiveViewer : trimmed;
}

export const MIN_INLINE_FRAME_PX = 48;
export const MAX_INLINE_FRAME_PX = 720;
export const MAX_INLINE_HTML_BYTES = 196_608;
export const SWARM_MENTIONS_PROVIDER_ID = 'swarm.omnibox.mentions' as const;
export const MENTION_TRIGGER_RE = /(?:^|[\s(])@([a-z0-9_:-]*)$/i;

export type KnowledgeKind =
  | 'doc' | 'report' | 'plot' | 'dataset' | 'snapshot' | 'decision' | 'runbook' | 'note' | 'artifact';
export type KnowledgeFormat = 'markdown' | 'plot-json' | 'html' | 'text' | 'image';

export interface KnowledgeDoc {
  readonly id: string;
  readonly uri: string;
  readonly kind: KnowledgeKind;
  readonly format: KnowledgeFormat;
  readonly title: string;
  readonly summary: string;
  readonly body: string;
  readonly author: string;
  readonly version: number;
  readonly updatedAt: number;
  readonly tags: readonly string[];
  readonly blobId?: string;
  readonly mime?: string;
  readonly userFacing?: boolean;
}

export interface ResolvedAuxRef {
  readonly scheme: 'aux' | 'artifact';
  readonly id: string;
  readonly uri: string;
  readonly resolved: boolean;
  readonly title: string;
  readonly kind: KnowledgeKind;
  readonly format: KnowledgeFormat;
  readonly doc?: KnowledgeDoc;
}

export type RichBodySegment =
  | { readonly kind: 'markdown'; readonly text: string }
  | { readonly kind: 'html-inline'; readonly html: string; readonly title: string }
  | { readonly kind: 'html-widget'; readonly html: string; readonly title: string };

export type InlineToken =
  | { readonly kind: 'text'; readonly text: string }
  | { readonly kind: 'mention'; readonly handle: string; readonly target: string; readonly isRole: boolean }
  | { readonly kind: 'aux'; readonly scheme: 'aux' | 'artifact'; readonly id: string; readonly uri: string; readonly label?: string }
  | { readonly kind: 'about'; readonly id: string; readonly handle: string };

const AUX_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/i;
const SHA256_RE = /^[0-9a-f]{64}$/i;
/** Matches raw internal message, post, thread, or Store node IDs hidden from thread titles and footer ref chips. */
export const RAW_INTERNAL_ID_RE = /^(?:node|msg|post|thread)[-_][a-z0-9._-]+$/i;
const STYLE_ATTR_RE = /\sstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi;
const ON_ATTR_RE = /\son[a-z][a-z0-9_-]*\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'=<>`]+)/gi;

export function shortMessageId(id: string): string {
  const m = /(?:msg|post|m|node)[-_]?0*(\d+)$/i.exec(id);
  if (m?.[1]) return m[1];
  return id.length <= 10 ? id : id.slice(-8);
}

/** Resolves a viewer username into a non-generic display handle, falling back to `'user'`. */
export function resolveViewerHandle(raw?: string): string {
  const clean = normalizeUserHandle(raw ?? '');
  return clean && !isGenericHumanHandle(clean) ? clean : 'user';
}

/** Formats a human message author as a canonical `human:<handle>` principal for Store commits. */
export function formatHumanPrincipal(raw?: string, fallbackViewer?: string): string {
  const trimmed = (raw ?? '').trim();
  if (trimmed && /^(?:agent|system|store):/i.test(trimmed)) return trimmed;
  const clean = normalizeUserHandle(trimmed);
  if (clean && !isGenericHumanHandle(clean)) return `human:${clean}`;
  const viewer = normalizeUserHandle(fallbackViewer ?? '');
  if (viewer && !isGenericHumanHandle(viewer)) return `human:${viewer}`;
  return 'human:owner';
}

/** Normalizes a Store actor/author principal into `{ id, kind }`, substituting `viewerName` for generic human handles. */
export function normalizePrincipal(
  raw: string,
  viewerName?: string,
): { readonly id: string; readonly kind: 'human' | 'agent' | 'system' } {
  const s = raw.trim();
  if (!s) return { id: 'unknown', kind: 'system' };
  if (s === 'system' || s === 'store' || s.startsWith('system:') || s.startsWith('store:')) {
    return { id: s.replace(/^(?:system|store):/, '') || 'system', kind: 'system' };
  }
  if (s.startsWith('agent:')) return { id: s.slice(6) || 'agent', kind: 'agent' };
  const viewer = resolveViewerHandle(viewerName);
  const viewerExplicit = normalizeUserHandle(viewerName ?? '');
  if (/^human:/i.test(s)) {
    const handle = normalizeUserHandle(s);
    return { id: !handle || isGenericHumanHandle(handle) ? viewer : handle, kind: 'human' };
  }
  const lower = s.toLowerCase();
  if (lower === 'human' || lower === 'owner' || lower === 'user' || lower === 'you') {
    return { id: viewer, kind: 'human' };
  }
  if (s.includes('@') && !/\s/.test(s)) {
    const handle = normalizeUserHandle(s);
    if (handle) return { id: isGenericHumanHandle(handle) ? viewer : handle, kind: 'human' };
  }
  if (viewerExplicit && !isGenericHumanHandle(viewerExplicit) && lower === viewerExplicit) {
    return { id: viewerExplicit, kind: 'human' };
  }
  return { id: s, kind: 'agent' };
}

/** Formats compact countdown/age (`1m 40s`, `4m`, `2h 5m`, `3d`) for `tabular-nums` readouts. */
export function formatCompactSpan(ms: number, includeSeconds = false): string {
  const totalSec = Math.max(0, Math.ceil(ms / 1_000));
  if (totalSec < 60) return `${Math.max(1, totalSec)}s`;
  const totalMin = Math.floor(totalSec / 60);
  const remSec = totalSec % 60;
  if (totalMin < 60) return includeSeconds && remSec > 0 ? `${totalMin}m ${remSec}s` : `${totalMin}m`;
  const totalHr = Math.floor(totalMin / 60);
  const remMin = totalMin % 60;
  if (totalHr < 24) return remMin > 0 ? `${totalHr}h ${remMin}m` : `${totalHr}h`;
  return `${Math.floor(totalHr / 24)}d`;
}

/**
 * Replaces fenced code blocks (`` ``` `` / `~~~`) and inline backtick code spans with same-length
 * spaces (preserving `\n`) so `@mention`, `aux://`, `artifact://`, and `<html-*>` scans are 100%
 * inert inside code while keeping byte/character offsets exact.
 */
export function maskCodeSpans(src: string): string {
  const n = src.length;
  const out: string[] = [];
  let i = 0;
  let bol = true;

  while (i < n) {
    if (bol) {
      let sp = i;
      while (sp < n && sp - i < 3 && src[sp] === ' ') sp++;
      const ch = src[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < n && src[fe] === ch) fe++;
        const flen = fe - sp;
        if (flen >= 3) {
          let le = src.indexOf('\n', fe);
          if (le < 0) le = n;
          if (ch !== '`' || !src.slice(fe, le).includes('`')) {
            let cur = le < n ? le + 1 : n;
            let end = n;
            while (cur < n) {
              let nl = src.indexOf('\n', cur);
              if (nl < 0) nl = n;
              let cs = cur;
              while (cs < nl && cs - cur < 3 && src[cs] === ' ') cs++;
              let ce = cs;
              while (ce < nl && src[ce] === ch) ce++;
              if (ce - cs >= flen && src.slice(ce, nl).trim() === '') {
                end = nl < n ? nl + 1 : n;
                break;
              }
              cur = nl < n ? nl + 1 : n;
            }
            for (let k = i; k < end; k++) out.push(src[k] === '\n' ? '\n' : ' ');
            i = end;
            bol = true;
            continue;
          }
        }
      }
    }

    const c = src[i]!;
    if (c === '`') {
      let te = i;
      while (te < n && src[te] === '`') te++;
      const tlen = te - i;
      let s = te;
      let closeEnd = -1;
      while (s < n) {
        const idx = src.indexOf('`', s);
        if (idx < 0) break;
        let runEnd = idx;
        while (runEnd < n && src[runEnd] === '`') runEnd++;
        if (runEnd - idx === tlen) { closeEnd = runEnd; break; }
        s = runEnd;
      }
      if (closeEnd > 0) {
        for (let k = i; k < closeEnd; k++) out.push(src[k] === '\n' ? '\n' : ' ');
        i = closeEnd;
        bol = src[closeEnd - 1] === '\n';
        continue;
      }
      for (let k = i; k < te; k++) out.push(src[k]!);
      i = te;
      bol = false;
      continue;
    }

    out.push(c);
    bol = c === '\n';
    i++;
  }
  return out.join('');
}

/** Masks both code spans/fences AND `<html-inline>`/`<html-widget>` blocks so CSS `@import`/`@media` never emit mentions. */
function maskCodeAndEmbeds(src: string): string {
  const masked = maskCodeSpans(src);
  const lower = masked.toLowerCase();
  if (!lower.includes('<html-inline') && !lower.includes('<html-widget')) return masked;
  return masked.replace(/<(html-inline|html-widget)(?:\s[^>]*)?>[\s\S]*?<\/\1>/gi, (m) => m.replace(/[^\n]/g, ' '));
}

/** Extracts unique `@agent` and `@role:<name>` targets outside code spans/fences and `<html-*>` blocks. */
export function extractMentions(text: string): readonly string[] {
  if (!text.includes('@')) return [];
  const masked = maskCodeAndEmbeds(text);
  const re = /(^|[^a-zA-Z0-9._%+/-])@(role:[a-z0-9][a-z0-9_-]{0,47}|[a-z0-9][a-z0-9_-]{0,47})(?![a-zA-Z0-9_-])/gi;
  const seen = new Set<string>();
  const out: string[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(masked)) !== null) {
    const raw = m[2]!;
    const key = raw.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(key.startsWith('role:') ? key : raw);
    }
  }
  return out;
}

/** Extracts unique `aux://<id>` and `artifact://<id>` citations outside code spans/fences and `<html-*>` blocks. */
export function extractAuxRefs(text: string): readonly { readonly scheme: 'aux' | 'artifact'; readonly id: string; readonly uri: string }[] {
  if (!text.includes('://')) return [];
  const masked = maskCodeAndEmbeds(text);
  const re = /\b(aux|artifact):\/\/([a-zA-Z0-9][a-zA-Z0-9._-]{0,79})/g;
  const seen = new Set<string>();
  const out: { readonly scheme: 'aux' | 'artifact'; readonly id: string; readonly uri: string }[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(masked)) !== null) {
    const scheme = m[1] as 'aux' | 'artifact';
    const id = m[2]!.replace(/[.,;:!?)]+$/, '');
    if (!id) continue;
    const uri = `${scheme}://${id}`;
    if (!seen.has(uri)) { seen.add(uri); out.push({ scheme, id, uri }); }
  }
  return out;
}

/** Returns active `@query` span at `caret` when outside fenced/inline code, or `null` inside code / emails. */
export function matchMentionTrigger(
  text: string,
  caret = text.length,
): { readonly query: string; readonly start: number; readonly end: number } | null {
  const pos = Math.max(0, Math.min(text.length, caret));
  const prefix = text.slice(0, pos);
  if (!prefix.includes('@')) return null;

  let i = 0;
  let bol = true;
  let inFence: { readonly ch: string; readonly len: number } | null = null;
  while (i < prefix.length) {
    let nl = prefix.indexOf('\n', i);
    if (nl < 0) nl = prefix.length;
    if (bol) {
      let sp = i;
      while (sp < nl && sp - i < 3 && prefix[sp] === ' ') sp++;
      const ch = prefix[sp];
      if (ch === '`' || ch === '~') {
        let fe = sp;
        while (fe < nl && prefix[fe] === ch) fe++;
        const flen = fe - sp;
        if (flen >= 3) {
          if (!inFence && (ch !== '`' || !prefix.slice(fe, nl).includes('`'))) {
            inFence = { ch, len: flen };
          } else if (inFence && inFence.ch === ch && flen >= inFence.len && prefix.slice(fe, nl).trim() === '') {
            inFence = null;
          }
        }
      }
    }
    i = nl < prefix.length ? nl + 1 : prefix.length;
    bol = true;
  }
  if (inFence) return null;

  const masked = maskCodeSpans(prefix);
  const lastLineStart = masked.lastIndexOf('\n') + 1;
  const line = masked.slice(lastLineStart);
  if ((line.split('`').length - 1) % 2 === 1) return null;

  const m = MENTION_TRIGGER_RE.exec(masked);
  if (!m) return null;
  const query = m[1]!;
  const start = pos - query.length - 1;
  if (masked[start] !== '@') return null;
  return { query, start, end: pos };
}

export function humanizeAuxFallback(scheme: 'aux' | 'artifact', id: string): string {
  if (scheme === 'artifact' && SHA256_RE.test(id)) return `Artifact ${id.slice(0, 8)}`;
  if (/^kn-\d+$/i.test(id)) return `Document ${id.toLowerCase()}`;
  const nice = id.replace(/[-_]+/g, ' ').trim();
  return nice ? `${nice[0]!.toUpperCase()}${nice.slice(1)}` : 'Artifact';
}

export function resolveAuxRef(
  scheme: 'aux' | 'artifact',
  rawId: string,
  knowledgeById: ReadonlyMap<string, KnowledgeDoc>,
): ResolvedAuxRef {
  const id = rawId.trim().replace(/[.,;:!?)]+$/, '');
  const uri = `${scheme}://${id}`;
  const doc = knowledgeById.get(id) ?? (scheme === 'artifact' ? knowledgeById.get(`blob:${id}`) : undefined);
  if (doc) {
    return { scheme, id, uri, resolved: true, title: doc.title, kind: doc.kind, format: doc.format, doc };
  }
  return {
    scheme,
    id,
    uri,
    resolved: false,
    title: humanizeAuxFallback(scheme, id),
    kind: scheme === 'artifact' ? 'artifact' : 'doc',
    format: 'markdown',
  };
}

/** Splits a message body into markdown and `<html-inline>` / `<html-widget>` blocks (ignoring fenced/inline code). */
export function parseRichMessageBody(raw: string): readonly RichBodySegment[] {
  if (!raw) return [];
  const lower = raw.toLowerCase();
  if (!lower.includes('<html-inline') && !lower.includes('<html-widget')) {
    return [{ kind: 'markdown', text: raw }];
  }
  const masked = maskCodeSpans(raw);
  const openRe = /<(html-inline|html-widget)(?:\s[^>]*)?>/gi;
  const segs: RichBodySegment[] = [];
  let cursor = 0;
  let m: RegExpExecArray | null;

  while ((m = openRe.exec(masked)) !== null) {
    const tag = m[1]!.toLowerCase() as 'html-inline' | 'html-widget';
    const openStart = m.index;
    const innerStart = openStart + m[0].length;
    const closeNeedle = `</${tag}>`;
    const closeIdx = masked.toLowerCase().indexOf(closeNeedle, innerStart);
    if (closeIdx < 0) continue;

    if (openStart > cursor) segs.push({ kind: 'markdown', text: raw.slice(cursor, openStart) });
    const openTag = raw.slice(openStart, innerStart);
    const tm = /\btitle\s*=\s*(?:"([^"]*)"|'([^']*)')/i.exec(openTag);
    const title = (tm?.[1] ?? tm?.[2] ?? '').trim() || (tag === 'html-widget' ? 'Interactive widget' : 'Inline card');
    segs.push({ kind: tag, html: raw.slice(innerStart, closeIdx), title });
    cursor = closeIdx + closeNeedle.length;
    openRe.lastIndex = cursor;
  }
  if (cursor < raw.length) segs.push({ kind: 'markdown', text: raw.slice(cursor) });
  return segs.length > 0 ? segs : [{ kind: 'markdown', text: raw }];
}

/** Tokenizes inline text into plain text, `@mention` pills, `aux://`/`artifact://` chips, and `node:<id>` graph chips. */
export function tokenizeSwarmInline(text: string): readonly InlineToken[] {
  if (!text) return [];
  if (!text.includes('@') && !text.includes('aux://') && !text.includes('artifact://') && !text.includes('node:')) {
    return [{ kind: 'text', text }];
  }
  const re = /\[([^\]\n]{1,160})\]\((aux|artifact):\/\/([a-zA-Z0-9][a-zA-Z0-9._-]{0,79})\)|\b(aux|artifact):\/\/([a-zA-Z0-9][a-zA-Z0-9._-]{0,79})|(^|[^a-zA-Z0-9._%+/-])@(role:[a-z0-9][a-z0-9_-]{0,47}|[a-z0-9][a-z0-9_-]{0,47})(?![a-zA-Z0-9_-])|\bnode:([a-zA-Z0-9][a-zA-Z0-9._-]{0,63})/gi;
  const out: InlineToken[] = [];
  let cursor = 0;
  const pushText = (s: string): void => {
    if (!s) return;
    const prev = out[out.length - 1];
    if (prev?.kind === 'text') out[out.length - 1] = { kind: 'text', text: prev.text + s };
    else out.push({ kind: 'text', text: s });
  };

  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m[2] && m[3]) {
      if (m.index > cursor) pushText(text.slice(cursor, m.index));
      const scheme = m[2].toLowerCase() as 'aux' | 'artifact';
      const id = m[3];
      out.push({ kind: 'aux', scheme, id, uri: `${scheme}://${id}`, label: m[1]!.trim() });
      cursor = m.index + m[0].length;
    } else if (m[4] && m[5]) {
      if (m.index > cursor) pushText(text.slice(cursor, m.index));
      const scheme = m[4].toLowerCase() as 'aux' | 'artifact';
      const rawId = m[5];
      const id = rawId.replace(/[.,;:!?)]+$/, '');
      const trail = rawId.slice(id.length);
      if (id && (AUX_ID_RE.test(id) || SHA256_RE.test(id))) {
        out.push({ kind: 'aux', scheme, id, uri: `${scheme}://${id}` });
        if (trail) pushText(trail);
      } else {
        pushText(m[0]);
      }
      cursor = m.index + m[0].length;
    } else if (m[7]) {
      const lead = m[6] ?? '';
      const rawTarget = m[7];
      const atStart = m.index + lead.length;
      if (atStart > cursor) pushText(text.slice(cursor, atStart));
      const isRole = rawTarget.toLowerCase().startsWith('role:');
      const target = isRole ? rawTarget.toLowerCase() : rawTarget;
      out.push({ kind: 'mention', handle: `@${target}`, target, isRole });
      cursor = m.index + m[0].length;
    } else if (m[8]) {
      if (m.index > cursor) pushText(text.slice(cursor, m.index));
      const rawId = m[8];
      const id = rawId.replace(/[.,;:!?)]+$/, '');
      const trail = rawId.slice(id.length);
      if (id) {
        out.push({ kind: 'about', id, handle: `node:${id}` });
        if (trail) pushText(trail);
      } else {
        pushText(m[0]);
      }
      cursor = m.index + m[0].length;
    }
  }
  if (cursor < text.length) pushText(text.slice(cursor));
  return out;
}

function sanitizeInlineCss(css: string): string {
  return css
    .replace(/@import\b[^;]*;?/gi, '')
    .replace(/url\(\s*(?:"(?!data:)[^"]*"|'(?!data:)[^']*'|(?!['"]?data:)[^)]*)\)/gi, 'none')
    .trim();
}

const JS_SCRIPT_MIMES: ReadonlySet<string> = new Set([
  'text/javascript',
  'application/javascript',
  'text/ecmascript',
  'application/ecmascript',
  'application/x-javascript',
  'application/x-ecmascript',
  'text/jscript',
  'text/livescript',
  'text/javascript1.0',
  'text/javascript1.1',
  'text/javascript1.2',
  'text/javascript1.3',
  'text/javascript1.4',
  'text/javascript1.5',
]);

const TOP_LEVEL_ESM_RE = /(?:^|[;\r\n])\s*(?:import(?:\s+(?!\()|['"{*])|export(?:\s|[{*]))/;

/** Classifies a `<script>` opening tag's `type` attribute per WHATWG HTML script execution rules. */
function classifyScriptTag(attrs: string): 'classic-js' | 'module-js' | 'data' {
  const m = /\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/i.exec(attrs);
  if (!m) return 'classic-js';
  const raw = (m[1] ?? m[2] ?? m[3] ?? '').trim().toLowerCase();
  if (!raw) return 'classic-js';
  if (raw === 'module') return 'module-js';
  const essence = raw.split(';', 1)[0]!.trim();
  return JS_SCRIPT_MIMES.has(essence) ? 'classic-js' : 'data';
}

const HOIST_HSCROLL_RE = /\boverflow(?:-x)?\s*:\s*(?:auto|scroll)\b/i;
const HOIST_HSCROLL_DEFAULTS =
  'min-inline-size:0;max-inline-size:100%;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y';

/** Hoists inline `style="..."` and strips `on*=` attributes so strict zero-`unsafe-inline` `protocol: 'imp'` CSP has 0 violations. */
function hoistTagStyles(html: string, hoisted: string[]): string {
  const seen = new Map<string, number>();
  return html.replace(/<([a-z][a-z0-9-]*)(\s[^>]*?)?(\/?)>/gi, (full, tag: string, attrs: string | undefined, selfClose: string) => {
    if (!attrs) return full;
    let next = attrs.replace(ON_ATTR_RE, '');
    if (/style\s*=/i.test(next)) {
      const decls: string[] = [];
      next = next.replace(STYLE_ATTR_RE, (_sm, dq: string | undefined, sq: string | undefined) => {
        const clean = sanitizeInlineCss((dq ?? sq ?? '').replace(/[{}]/g, ''));
        if (clean) decls.push(clean);
        return '';
      });
      if (decls.length > 0) {
        const joined = decls.join(';');
        let idx = seen.get(joined);
        if (idx === undefined) {
          idx = seen.size;
          seen.set(joined, idx);
          const rule = HOIST_HSCROLL_RE.test(joined) ? `${HOIST_HSCROLL_DEFAULTS};${joined}` : joined;
          hoisted.push(`[data-sw-s="${idx}"]{${rule}}`);
        }
        next += ` data-sw-s="${idx}"`;
      }
    }
    return `<${tag}${next}${selfClose}>`;
  });
}

/** Builds strict `/api/frame` payload (`default-src 'none'`, zero `unsafe-inline`/`blob:`, 1-paint `--sd-*`->`--imp-*` bridge). */
export function buildSandboxFramePayload(
  kind: 'html-inline' | 'html-widget',
  rawHtml: string,
  opts: { readonly escapeToken: string; readonly parentOrigin: string; readonly maxHeight?: number },
): { readonly srcHtml: string; readonly srcModule: string } {
  const styles: string[] = [];
  const scripts: { readonly code: string; readonly isModule: boolean }[] = [];
  const dataIslands: string[] = [];
  let html = rawHtml.slice(0, MAX_INLINE_HTML_BYTES);

  html = html.replace(/<style\b[^>]*>([\s\S]*?)<\/style>/gi, (_m, css: string) => {
    const safe = sanitizeInlineCss(css);
    if (safe) styles.push(safe);
    return '';
  });

  if (kind === 'html-widget') {
    html = html.replace(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi, (_m, attrs: string, code: string) => {
      const scriptKind = classifyScriptTag(attrs);
      if (scriptKind === 'data') {
        if (/\bsrc\s*=/i.test(attrs)) return '';
        const cleanAttrs = attrs.replace(ON_ATTR_RE, '');
        const idx = dataIslands.length;
        dataIslands.push(`<script${cleanAttrs}>${code}</script>`);
        return `\u0000SW_DATA_${idx}\u0000`;
      }
      if (/\bsrc\s*=/i.test(attrs)) return '';
      if (code.trim()) scripts.push({ code, isModule: scriptKind === 'module-js' });
      return '';
    });
  } else {
    html = html.replace(/<script\b[\s\S]*?<\/script>/gi, '');
  }

  const hoisted: string[] = [];
  html = hoistTagStyles(html, hoisted);
  if (dataIslands.length > 0) {
    html = html.replace(/\u0000SW_DATA_(\d+)\u0000/g, (_m, idx: string) => dataIslands[Number(idx)] ?? '');
  }

  const baseCss = [
    ':root{--sd-bg:var(--imp-surface-2);--sd-card:var(--imp-surface-1);--sd-soft:var(--imp-surface-3);--sd-fg:var(--imp-fg);--sd-muted:var(--imp-fg-muted);--sd-accent:var(--imp-accent-text);--sd-working:var(--imp-ok);--sd-waiting:var(--imp-warn);--sd-bad:var(--imp-danger);--sd-code:var(--imp-accent-text);--sd-bd:var(--imp-border);--sd-card-bd:var(--imp-border);}',
    'html,body{margin:0;padding:0;box-sizing:border-box;min-inline-size:0;inline-size:100%;max-inline-size:100%;background:transparent;color:var(--imp-fg);font-family:var(--imp-font-sans);font-size:13px;line-height:1.5;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}',
    'body{padding:8px 10px;overflow-y:hidden;}',
    ':where(div,section,article,figure):has(>table){box-sizing:border-box;min-inline-size:0;max-inline-size:100%;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}',
    'table{border-collapse:collapse;inline-size:100%;font-variant-numeric:tabular-nums lining-nums;}',
    'th,td{padding:6px 8px;border-block-end:var(--imp-border-width) solid var(--imp-border);text-align:start;}',
    'th{color:var(--imp-fg-muted);font-weight:600;font-size:12px;}',
    'code,pre{font-family:var(--imp-font-mono);font-size:12px;}',
    'code{color:var(--sd-code);background:var(--imp-surface-3);padding:1px 5px;border-radius:var(--imp-radius-sm);}',
    'pre{box-sizing:border-box;min-inline-size:0;max-inline-size:100%;background:var(--imp-surface-1);border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-md);padding:8px 10px;overflow-x:auto;-webkit-overflow-scrolling:touch;overscroll-behavior-x:contain;touch-action:pan-x pan-y;}',
    'pre code{background:transparent;padding:0;color:inherit;}',
    'a{color:var(--imp-accent-text);}',
    ...styles,
    ...hoisted,
  ].join('\n');

  const safeOrigin = /^https?:\/\/[a-z0-9.:\-[\]]+$/i.test(opts.parentOrigin) ? opts.parentOrigin : '';
  const safeTok = /^[0-9a-f]{32,64}$/.test(opts.escapeToken) ? opts.escapeToken : '';
  const maxH = Math.max(MIN_INLINE_FRAME_PX, Math.min(2_000, Math.round(opts.maxHeight ?? MAX_INLINE_FRAME_PX)));

  // Scrub executable <script> DOM nodes (including our own module text containing TOK) BEFORE any guest code runs,
  // while leaving inert <script type="application/json"> data islands intact.
  const prelude = `(()=>{
for(const s of document.querySelectorAll('script')){const t=(s.getAttribute('type')||'').trim().toLowerCase();if(!t||t==='module'||t.includes('javascript')||t.includes('ecmascript'))s.remove();}
const f=window.impFrame,p=window.parent,pm=p&&p!==window?p.postMessage.bind(p):null;
const ORIGIN=${JSON.stringify(safeOrigin)},TOK=${JSON.stringify(safeTok)},MIN=${MIN_INLINE_FRAME_PX},MAX=${maxH};
try{const sh=new CSSStyleSheet();sh.replaceSync(${JSON.stringify(baseCss)});document.adoptedStyleSheets=[...document.adoptedStyleSheets,sh];}catch{}
const bubble=(chord,ev)=>{
  ev.preventDefault();ev.stopImmediatePropagation();
  if(f)try{f.escapeFocus('prev');}catch{}
  if(pm&&ORIGIN&&TOK)try{pm({v:1,type:'swarm.frame.chord',token:TOK,chord},ORIGIN);}catch{}
};
window.addEventListener('keydown',(ev)=>{
  if(!ev.isTrusted||ev.isComposing||ev.keyCode===229)return;
  const mod=(ev.metaKey||ev.ctrlKey)&&ev.shiftKey&&!ev.altKey;
  const k=typeof ev.key==='string'?ev.key.toLowerCase():'';
  if(mod&&(k==='p'||k==='f')){bubble(k==='p'?'Mod+Shift+p':'Mod+Shift+f',ev);return;}
  if(ev.key==='Escape'&&!ev.metaKey&&!ev.ctrlKey&&!ev.altKey&&!ev.shiftKey){bubble('Escape',ev);}
},true);
let lastH=0,pend=0;
const measure=()=>{
  pend=0;
  const b=document.body,d=document.documentElement;
  if(!b||!d||!f||(d.clientWidth===0&&b.clientWidth===0))return;
  const rawH=Math.ceil(Math.max(b.scrollHeight,b.offsetHeight))+2;
  const h=Math.max(MIN,Math.min(MAX,rawH));
  const oy=rawH>MAX?'auto':'hidden';
  d.style.overflowY=oy;
  b.style.overflowY=oy;
  if(Math.abs(h-lastH)>=2){lastH=h;try{f.resize(h);}catch{}}
};
const sched=()=>{if(!pend)pend=requestAnimationFrame(measure);};
if(typeof ResizeObserver==='function'&&document.body)new ResizeObserver(sched).observe(document.body);
if(f){try{f.onTheme(()=>{lastH=0;sched();});}catch{}try{f.notifyReady();}catch{}}
measure();setTimeout(measure,80);setTimeout(measure,240);
})();`;

  const guestBlocks = scripts.map(({ code, isModule }) => (
    isModule && TOP_LEVEL_ESM_RE.test(code)
      ? `\n${code}\n`
      : `\n;(async()=>{try{\n${code}\n}catch(e){if(window.impFrame)try{window.impFrame.reportError(String(e));}catch{}}})();`
  )).join('');

  return { srcHtml: html, srcModule: prelude + guestBlocks };
}
