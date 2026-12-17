/**
 * Pure formatting, URL safety, and minimal DOM attribute-patching utilities.
 * Zero host/window/store assumptions — safe for both host shell and sandboxed @imp/components.
 */

const FMT_NUM_CACHE = new Map<string, Intl.NumberFormat>();
const FMT_DT_CACHE = new Map<string, Intl.DateTimeFormat>();
let FMT_PT_DAY: Intl.DateTimeFormat | null = null;
let FMT_PT_HM: Intl.DateTimeFormat | null = null;

function getFmtNum(opts?: Intl.NumberFormatOptions): Intl.NumberFormat | null {
  if (typeof Intl === 'undefined' || typeof Intl.NumberFormat !== 'function') return null;
  const key = opts ? JSON.stringify(opts) : '';
  let fmt = FMT_NUM_CACHE.get(key);
  if (!fmt) {
    fmt = new Intl.NumberFormat(undefined, opts);
    FMT_NUM_CACHE.set(key, fmt);
  }
  return fmt;
}

function getFmtDt(opts?: Intl.DateTimeFormatOptions): Intl.DateTimeFormat | null {
  if (typeof Intl === 'undefined' || typeof Intl.DateTimeFormat !== 'function') return null;
  const resolved: Intl.DateTimeFormatOptions = opts || { dateStyle: 'medium', timeStyle: 'short' };
  const key = JSON.stringify(resolved);
  let fmt = FMT_DT_CACHE.get(key);
  if (!fmt) {
    fmt = new Intl.DateTimeFormat(undefined, resolved);
    FMT_DT_CACHE.set(key, fmt);
  }
  return fmt;
}

const FMT_RTF = (() => {
  try {
    if (typeof Intl !== 'undefined' && typeof Intl.RelativeTimeFormat === 'function') {
      return new Intl.RelativeTimeFormat(undefined, { numeric: 'auto', style: 'narrow' });
    }
  } catch {
    // Ignore unsupported Intl.RelativeTimeFormat environments.
  }
  return null;
})();

const FMT_REL_UNITS: Array<[number, Intl.RelativeTimeFormatUnit, string]> = [
  [60, 'second', 's'],
  [3600, 'minute', 'm'],
  [86400, 'hour', 'h'],
  [2592000, 'day', 'd'],
  [31104000, 'month', 'mo'],
];

/** Format a finite number with locale grouping, returning `—` for nullish/non-finite inputs. */
export function fmtNumber(value: unknown, opts?: Intl.NumberFormatOptions): string {
  const n = typeof value === 'number' ? value : Number(value);
  if (value === null || value === undefined || value === '' || !Number.isFinite(n)) return '—';
  const fmt = getFmtNum(opts);
  return fmt ? fmt.format(n) : String(n);
}

/** Format a number using compact notation (e.g. `1.2K`, `3.4M`). */
export function fmtCompact(value: unknown): string {
  return fmtNumber(value, { notation: 'compact', maximumFractionDigits: 1 });
}

/** Format a 0..100 percentage value with configurable fraction digits. */
export function fmtPct(value: unknown, digits = 1): string {
  const n = typeof value === 'number' ? value : Number(value);
  if (value === null || value === undefined || value === '' || !Number.isFinite(n)) return '—';
  return fmtNumber(n / 100, { style: 'percent', maximumFractionDigits: digits });
}

/** Format a date/timestamp using `Intl.DateTimeFormat`. */
export function fmtDateTime(
  value: number | string | Date | null | undefined,
  opts?: Intl.DateTimeFormatOptions,
): string {
  if (value === null || value === undefined || value === '') return '—';
  const dt = value instanceof Date ? value : new Date(value);
  if (Number.isNaN(dt.getTime())) return '—';
  const fmt = getFmtDt(opts);
  return fmt ? fmt.format(dt) : dt.toISOString();
}

/** Format a relative timestamp delta (e.g. `3m ago` or `just now`). */
export function fmtRelTime(ms: number | null | undefined, nowMs = Date.now()): string {
  if (!ms) return '';
  const diffSec = Math.round((ms - nowMs) / 1000);
  const absSec = Math.abs(diffSec);
  if (absSec < 5) return 'just now';
  for (const [limit, unit, suffix] of FMT_REL_UNITS) {
    if (absSec < limit) {
      const div = unit === 'second' ? 1 : limit === 3600 ? 60 : limit === 86400 ? 3600 : limit === 2592000 ? 86400 : 2592000;
      const val = Math.round(diffSec / div);
      if (FMT_RTF) return FMT_RTF.format(val, unit);
      return val < 0 ? `${Math.abs(val)}${suffix} ago` : `in ${val}${suffix}`;
    }
  }
  const years = Math.round(diffSec / 31104000);
  if (FMT_RTF) return FMT_RTF.format(years, 'year');
  return years < 0 ? `${Math.abs(years)}y ago` : `in ${years}y`;
}

/** Format a millisecond epoch timestamp in Pacific Time (`Mon D HH:MM PT`). */
export function formatPtDateTime(tsMs: number): string {
  if (!Number.isFinite(tsMs) || tsMs <= 0) return '';
  try {
    if (!FMT_PT_DAY) {
      FMT_PT_DAY = new Intl.DateTimeFormat('en-US', {
        timeZone: 'America/Los_Angeles',
        month: 'short',
        day: 'numeric',
      });
    }
    if (!FMT_PT_HM) {
      FMT_PT_HM = new Intl.DateTimeFormat('en-US', {
        timeZone: 'America/Los_Angeles',
        hour: '2-digit',
        minute: '2-digit',
        hour12: false,
      });
    }
    const d = new Date(tsMs);
    return `${FMT_PT_DAY.format(d)} ${FMT_PT_HM.format(d)} PT`;
  } catch {
    return new Date(tsMs).toISOString();
  }
}

/** Format a freshness age duration in milliseconds into `just now`, `Nm ago`, `Nh Mm ago`, or `Nd ago`. */
export function formatFreshnessAge(ageMs: number): string {
  if (!Number.isFinite(ageMs) || ageMs < 60_000) return 'just now';
  const mins = Math.floor(ageMs / 60_000);
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hrs < 24) return remMins > 0 ? `${hrs}h ${remMins}m ago` : `${hrs}h ago`;
  return `${Math.floor(hrs / 24)}d ago`;
}

/** Format a throughput/rate metric (`QPS` or `tok/s`) with unit-appropriate precision. */
export function fmtRate(v: number, unit: string): string {
  if (!Number.isFinite(v)) return '0';
  if (unit === 'QPS') {
    if (v >= 1000) return `${(v / 1000).toFixed(1)}k`;
    if (v >= 10) return v.toFixed(1);
    if (v >= 1) return v.toFixed(2);
    return v.toFixed(3);
  }
  if (v >= 1e9) return `${(v / 1e9).toFixed(1)}B`;
  if (v >= 1e6) return `${(v / 1e6).toFixed(1)}M`;
  if (v >= 100_000) return `${(v / 1000).toFixed(0)}k`;
  if (v >= 1000) return `${(v / 1000).toFixed(1)}k`;
  if (v >= 10) return v.toFixed(0);
  if (v >= 1) return v.toFixed(1);
  return v.toFixed(2);
}

/** Format a 0..1+ proximity ratio as a percentage string. */
export function fmtProx(p: number): string {
  if (!Number.isFinite(p) || p <= 0) return '0%';
  const pct = p * 100;
  return pct >= 100 ? `${pct.toFixed(0)}%` : `${pct.toFixed(1)}%`;
}

/** Format a millisecond duration as `~Nm`, `~N.Nh`, or `~N.Nd` (for pool ETA / reset windows). */
export function fmtDurationMs(ms: number): string {
  const mins = Math.max(1, Math.round(ms / 60_000));
  if (mins < 60) return `~${mins}m`;
  const hrs = ms / 3_600_000;
  if (hrs < 48) return `~${hrs.toFixed(1)}h`;
  return `~${(hrs / 24).toFixed(1)}d`;
}

/** Format a millisecond duration into human-readable `Nm` / `Nh Mm` / `Nd Nh` units (returns `—` when null/non-positive). */
export function fmtDurationCompact(ms: number | null): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return '—';
  const mins = Math.round(ms / 60000);
  if (mins < 60) return `${mins}m`;
  if (mins >= 2880) {
    const d = Math.floor(mins / 1440);
    const h = Math.round((mins % 1440) / 60);
    return h > 0 ? `${d}d ${h}h` : `${d}d`;
  }
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return m > 0 ? `${h}h ${m}m` : `${h}h`;
}

/** Format a short elapsed duration in milliseconds into `Ns`, `Nm Ns`, or `Nh Nm`. */
export function fmtElapsedMs(ms: number): string {
  const s = Math.max(0, Math.ceil(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const rs = s % 60;
  if (m < 60) return rs > 0 ? `${m}m ${rs}s` : `${m}m`;
  const h = Math.floor(m / 60);
  const rm = m % 60;
  return rm > 0 ? `${h}h ${rm}m` : `${h}h`;
}

/** Return true iff `raw` is a syntactically valid `http:` or `https:` URL. */
export function isSafeHttpUrl(raw: unknown): boolean {
  if (typeof raw !== 'string') return false;
  const s = raw.trim();
  if (!s) return false;
  try {
    const u = new URL(s);
    return u.protocol === 'http:' || u.protocol === 'https:';
  } catch {
    return false;
  }
}

/** Map a source link or inbox item kind identifier to a compact display badge label. */
export function kindBadgeLabel(
  kind: string,
  domain: 'source' | 'inbox' = 'source',
): string {
  if (domain === 'inbox') {
    switch (kind) {
      case 'input_request':
        return 'question';
      case 'tool_access_request':
        return 'approval';
      case 'review_request':
        return 'review';
      case 'digest':
        return 'digest';
      default:
        return kind || 'inbox';
    }
  }
  switch (kind) {
    case 'monitoring':
      return 'mon:';
    case 'config':
      return 'cfg:';
    case 'quota':
      return 'quota:';
    case 'api':
      return 'api:';
    case 'local':
      return 'local:';
    default:
      return `${kind.toLowerCase().slice(0, 6) || 'src'}:`;
  }
}

/** Update `el.textContent` only when changed to avoid unnecessary DOM churn. */
export function patchText(el: Element | null, next: string): void {
  if (el && el.textContent !== next) el.textContent = next;
}

/** Set an element attribute only when its current value differs from `value`. */
export function setAttrIfChanged(el: Element, name: string, value: string): void {
  if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

/** Set an element `dataset` entry only when its current value differs from `value`. */
export function setDatasetIfChanged(el: HTMLElement, key: string, value: string): void {
  if (el.dataset[key] !== value) el.dataset[key] = value;
}

/** Return true if a mounted pane body is currently visible (not hidden, collapsed, or display:none). */
export function isPaneBodyVisible(body: HTMLElement): boolean {
  if (!body.isConnected) return true;
  let cur: HTMLElement | null = body;
  while (cur) {
    if (cur.hidden || cur.hasAttribute('hidden')) return false;
    if (cur.style && cur.style.display === 'none') return false;
    if (cur.classList && cur.classList.contains('is-collapsed') && cur.classList.contains('pane')) {
      return false;
    }
    if (cur.id === 'stage' || cur === document.body) break;
    cur = cur.parentElement;
  }
  return true;
}

/** Skip SSE/update re-renders while a mounted pane body is hidden, marking it dirty until shown. */
export function deferHiddenPaneRender(body: HTMLElement, onShow?: () => void): boolean {
  if (!body.isConnected || body.childElementCount === 0 || isPaneBodyVisible(body)) {
    if (body.dataset.impDeferredDirty) delete body.dataset.impDeferredDirty;
    return false;
  }
  setDatasetIfChanged(body, 'impDeferredDirty', '1');
  const paneEl = body.closest<HTMLElement>('.pane');
  if (paneEl?.classList.contains('is-collapsed') && onShow && !paneEl.dataset.impUncollapseHook) {
    paneEl.dataset.impUncollapseHook = '1';
    paneEl.querySelector(':scope > .pane-hdr')?.addEventListener('click', () => {
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          if (!paneEl.classList.contains('is-collapsed') && body.dataset.impDeferredDirty === '1') {
            delete body.dataset.impDeferredDirty;
            onShow();
          }
        });
      }
    });
  }
  return true;
}

/** Build a `?store=...&...` query string from an optional store ID and extra parameters. */
export function buildStoreQuery(
  storeId: string | null | undefined,
  extra?: Record<string, string | undefined>,
): string {
  const params = new URLSearchParams();
  if (storeId) params.set('store', storeId);
  if (extra) {
    for (const [k, v] of Object.entries(extra)) {
      if (v) params.set(k, v);
    }
  }
  const s = params.toString();
  return s ? `?${s}` : '';
}

/** Shorten long opaque `node-*` IDs to `#…<last8>` for compact UI display. */
export function shortNodeRef(id: string): string {
  const clean = String(id || '').trim();
  if (clean.length <= 16) return clean;
  return `#…${clean.slice(-8)}`;
}

/** Humanize a Store node status slug into display title case. */
export function humanizeNodeStatus(raw: string): string {
  switch (String(raw || '').trim().toLowerCase()) {
    case 'open':
    case 'todo':
      return 'To do';
    case 'in_progress':
      return 'In progress';
    case 'in_review':
      return 'In review';
    case 'blocked':
      return 'Blocked';
    case 'done':
    case 'resolved':
    case 'closed':
      return 'Done';
    case 'active':
      return 'Active';
    case 'available':
      return 'Available';
    default:
      return String(raw || 'To do').replace(/[_-]+/g, ' ');
  }
}

const RAW_MACHINE_ID_BODY =
  '(?:(?:aux:\\/\\/|node:)?(?:(?:[a-z][a-z0-9_]*-)*(?:node|post|fb|art|review|msg|task)-\\d{8,}(?:-\\d+)?(?:-(?:[0-9a-f]{6,}|a\\d+))?|art-[0-9a-f]{4,}))';
const RAW_MACHINE_ID_TOKEN_RE = new RegExp(
  `(?<![A-Za-z0-9_-])${RAW_MACHINE_ID_BODY}(?![A-Za-z0-9_-])`,
  'gi',
);
const RAW_MACHINE_ID_EXACT_RE = new RegExp(`^${RAW_MACHINE_ID_BODY}$`, 'i');
const RAW_MACHINE_ID_PAREN_RE = new RegExp(
  `\\s*\\(\\s*${RAW_MACHINE_ID_BODY}(?:\\s*[,;/·]\\s*${RAW_MACHINE_ID_BODY})*\\s*\\)`,
  'gi',
);

/**
 * Return true when `id` is a machine-generated Store or artifact node ID.
 * @param {string} id Candidate node identifier.
 * @return {boolean} Whether the identifier is machine-generated.
 */
function isRawMachineNodeId(id: string): boolean {
  return RAW_MACHINE_ID_EXACT_RE.test(String(id || '').trim());
}

/** Strip inline Markdown formatting markers (`[text](url)`, `` `code` ``, `**bold**`, `*em*`). */
export function stripInlineMarkdown(raw: string): string {
  return String(raw || '')
    .replace(/\[([^\]\n]+)\]\([^)\s]+\)/g, '$1')
    .replace(
      /(`[^`\n]+`)|\*\*((?:`[^`\n]+`|[^*`\n])+)\*\*/g,
      (_m, code: string | undefined, bold: string | undefined) => code ?? bold ?? '',
    )
    .replace(
      /(`[^`\n]+`)|\*((?:`[^`\n]+`|[^*`\n])+)\*/g,
      (_m, code: string | undefined, em: string | undefined) => code ?? em ?? '',
    )
    .replace(/`([^`\n]+)`/g, '$1');
}

/** Strip raw/composite machine-generated node IDs and `#…*` refs from plain-text headlines/subtitles. */
export function stripRawNodeId(raw: string): string {
  const plain = stripInlineMarkdown(String(raw || ''));
  let out = plain
    .replace(RAW_MACHINE_ID_PAREN_RE, '')
    .replace(RAW_MACHINE_ID_TOKEN_RE, '')
    .replace(/#…[\w-]+/g, '')
    .replace(/#\.\.\.[\w-]+/g, '');
  const removed = out !== plain;
  out = out
    .replace(/(?:\s*·\s*){2,}/g, ' · ')
    .replace(/^\s*·\s*|\s*·\s*$/g, '');
  if (removed) {
    out = out
      .replace(/[ \t]{2,}/g, ' ')
      .replace(/\s+([,;:.)])/g, '$1')
      .replace(/^\s*(?:[-–—:|/·]\s*)+/, '')
      .replace(/(?:\s*[-–—|/·])+\s*$/, '');
  }
  return out.trim();
}

/** Render inline Markdown (`code`, `**bold**`, `*em*`, `[text](url)`) safely into `parent`. */
export function appendInlineMarkdown(parent: HTMLElement, text: string): void {
  const re =
    /(`[^`\n]+`|\*\*(?:`[^`\n]+`|[^*`\n])+\*\*|\*(?:`[^`\n]+`|[^*`\n])+\*|\[[^\]\n]+\]\([^)\s]+\))/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    const tok = m[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      const code = document.createElement('code');
      code.textContent = tok.slice(1, -1);
      parent.appendChild(code);
    } else if (tok.startsWith('**') && tok.endsWith('**')) {
      const el = document.createElement('strong');
      appendInlineMarkdown(el, tok.slice(2, -2));
      parent.appendChild(el);
    } else if (tok.startsWith('*') && tok.endsWith('*')) {
      const el = document.createElement('em');
      appendInlineMarkdown(el, tok.slice(1, -1));
      parent.appendChild(el);
    } else if (tok.startsWith('[')) {
      const lm = tok.match(/^\[([^\]\n]+)\]\(([^)\s]+)\)$/);
      parent.appendChild(document.createTextNode(lm ? lm[1] : tok));
    }
    last = re.lastIndex;
  }
  if (last < text.length) parent.appendChild(document.createTextNode(text.slice(last)));
}

/** Minimal Store node shape accepted by node headline/subtitle formatters. */
export interface NodeTextShape {
  id: string;
  title?: string;
  owner?: string;
  tags?: readonly string[];
  body?: Record<string, unknown> | null;
}

/** Derive a concise human headline for a node-like record. */
export function deriveNodeHeadline(
  n: NodeTextShape,
  opts?: { defaultKind?: string },
): string {
  const b = n.body && typeof n.body === 'object' ? n.body : {};
  const explicit = stripRawNodeId(String(b.title || n.title || '').trim());
  if (explicit && explicit !== n.id) return explicit;
  const rawSnippet = [b.text, b.content, b.summary, b.description, b.body, b.message].find(
    (v) => typeof v === 'string' && v.trim().length > 0,
  ) as string | undefined;
  if (rawSnippet) {
    const firstLine =
      rawSnippet
        .replace(/\[AGENTS\.md:[^\]]+\]\s*/g, '')
        .split(/\r?\n/)
        .map((l) => stripRawNodeId(l.trim().replace(/^#+\s*/, '')))
        .find((l) => l.length > 0) || '';
    if (firstLine) return firstLine.length > 72 ? `${firstLine.slice(0, 69)}…` : firstLine;
  }
  const machineId = isRawMachineNodeId(n.id);
  if (machineId || opts?.defaultKind) {
    const firstTag = Array.isArray(n.tags)
      ? n.tags.find((t) => Boolean(t) && stripRawNodeId(t) === t) || ''
      : '';
    const kindWord = String(firstTag || opts?.defaultKind || 'item').replace(/[_-]+/g, ' ');
    const kindTitle = kindWord.charAt(0).toUpperCase() + kindWord.slice(1);
    if (n.owner && stripRawNodeId(n.owner) === n.owner) return `${kindTitle} · @${n.owner}`;
    return machineId ? kindTitle : `${kindTitle} ${shortNodeRef(n.id)}`;
  }
  return n.id;
}

/** Derive a concise human subtitle for a node-like record. */
export function deriveNodeSubtitle(n: NodeTextShape, headline: string): string {
  if (!headline || headline === n.id) return '';
  const b = n.body && typeof n.body === 'object' ? (n.body as Record<string, unknown>) : {};
  const rawSnippet = [b.summary, b.description, b.body, b.message, b.text].find(
    (v) => typeof v === 'string' && v.trim().length > 0,
  );
  if (typeof rawSnippet === 'string') {
    const clean = stripRawNodeId(
      rawSnippet
        .replace(/\[AGENTS\.md:[^\]]+\]\s*/g, '')
        .replace(/\s*\(<[a-z][a-z0-9-]*>\)/gi, '')
        .replace(/<\/?([a-z][a-z0-9-]*)\b[^>]*>/gi, '$1')
        .split(/\r?\n/)
        .map((l) => l.trim().replace(/^#+\s*/, ''))
        .find((l) => l.length > 0) || '',
    );
    if (clean && clean !== headline && clean !== n.id) {
      return clean.length > 96 ? `${clean.slice(0, 95)}…` : clean;
    }
  }
  if (isRawMachineNodeId(n.id)) return '';
  return n.id;
}
