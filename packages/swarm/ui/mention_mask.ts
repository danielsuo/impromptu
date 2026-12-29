// Inline raster attachment thumbnail helpers, shared lazy widget manifests, and reaction trigger DOM.

import type { JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import type { WidgetManifest } from '@imp/core/widgets.js';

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

const frz = Object.freeze;
const sProp = (maxLength: number) => frz({ type: 'string', maxLength });
const nProp = (minimum: number) => frz({ type: 'number', minimum });
const objSchema = (properties: Record<string, JsonSchema>): JsonSchema =>
  frz({ type: 'object', additionalProperties: true, properties: frz(properties) });
const readCaps = (caps: readonly Capability[]) => frz({ capabilities: frz(caps), reads: frz(['*']) });
const AGENT_READ_CAPS = readCaps(['ui.read', 'ui.navigate', 'ui.select', 'state.read']);
const mkManifest = (rest: Omit<WidgetManifest, 'schemaVersion' | 'mode'>): WidgetManifest =>
  frz({ schemaVersion: 1, mode: 'module', ...rest });

export const SWARM_THREAD_PARAMS_SCHEMA: JsonSchema = objSchema({ thread: sProp(128), selfId: sProp(64) });

export const SWARM_AGENTS_KIND = 'swarm.agents' as const;

export const SWARM_AGENTS_PARAMS_SCHEMA: JsonSchema = objSchema({
  status: frz({ type: 'string', enum: ['', 'all', 'attention', 'working', 'idle', 'offline'] }),
  q: sProp(256),
  focus: sProp(128),
  agent: sProp(128),
  human: sProp(128),
  selfId: sProp(64),
  models: frz({ type: 'array', maxItems: 64, items: sProp(128) }),
  staleAfterMs: nProp(1_000),
  offlineTtlMs: nProp(1_000),
  now: nProp(0),
});

export const SWARM_AGENTS_MANIFEST: WidgetManifest = mkManifest({
  kind: SWARM_AGENTS_KIND,
  title: 'Agents',
  description: 'Live agent projection roster with attention sorting, instant filters, deep-linkable detail page, and Omni-Chat links.',
  icon: 'bot',
  entry: 'ui/dist/agents.js',
  slot: 'main',
  order: 20,
  paramsSchema: SWARM_AGENTS_PARAMS_SCHEMA,
  capabilities: AGENT_READ_CAPS,
});

export const SWARM_AGENT_DETAIL_KIND = 'swarm.agent_detail' as const;

export const SWARM_AGENT_DETAIL_PARAMS_SCHEMA: JsonSchema = objSchema({
  agent: sProp(128),
  focus: sProp(128),
  human: sProp(128),
});

export const SWARM_AGENT_DETAIL_MANIFEST: WidgetManifest = mkManifest({
  kind: SWARM_AGENT_DETAIL_KIND,
  title: 'Agent',
  description: 'Collapsible agent detail side pane docked beside the live Agents roster across desktop split, compact drawer, and mobile stack.',
  icon: 'bot',
  entry: 'ui/dist/agent_pane.js',
  slot: 'main',
  order: 21,
  paramsSchema: SWARM_AGENT_DETAIL_PARAMS_SCHEMA,
  capabilities: AGENT_READ_CAPS,
});

export const SWARM_AGENTS_PET_KIND = 'swarm.agents_pet' as const;

export const SWARM_AGENTS_PET_PARAMS_SCHEMA: JsonSchema = objSchema({
  quiet: frz({ type: 'boolean' }),
  staleAfterMs: nProp(1_000),
  offlineTtlMs: nProp(1_000),
  workingHoldMs: nProp(0),
  now: nProp(0),
});

export const SWARM_AGENTS_PET_MANIFEST: WidgetManifest = mkManifest({
  kind: SWARM_AGENTS_PET_KIND,
  title: 'Agents',
  description: 'Passive top-right icon-only 4-mood animated cat companion reflecting live agent health.',
  icon: 'cat',
  entry: 'ui/dist/agents_pet.js',
  slot: 'bottom-nav',
  order: 40,
  paramsSchema: SWARM_AGENTS_PET_PARAMS_SCHEMA,
  capabilities: readCaps(['ui.read', 'ui.navigate', 'state.read']),
});

const BRIEF_CAPS = frz({
  capabilities: frz(['ui.read', 'ui.navigate', 'ui.select', 'state.read', 'state.write'] as const),
  reads: frz(['*']),
  writes: frz(['message', 'view:*', 'replies_to', 'state']),
});

export const SWARM_BRIEF_KIND = 'swarm.brief' as const;
export const SWARM_BRIEF_DETAIL_KIND = 'swarm.brief_detail' as const;
export const BRIEF_DECIDE_EVENT = 'imp-swarm-brief-decide' as const;
const BRIEF_DECIDE_ID_RE = /^(?:approval|decision|blocked|review|triage):[^\s]+$/;
/** True when a Brief `item` ID belongs to the `decide` queue (not `know`). */
export const isBriefDecideItemId = (id: string): boolean => BRIEF_DECIDE_ID_RE.test(id.trim());

export const SWARM_BRIEF_MANIFEST: WidgetManifest = mkManifest({
  kind: SWARM_BRIEF_KIND,
  title: 'Brief',
  description: 'Decision-first Chief of Staff queue with inline actions, delta-only Know updates, and collapsed In-Motion pulse.',
  icon: 'inbox',
  entry: 'ui/dist/brief.js',
  slot: 'main',
  order: 15,
  paramsSchema: objSchema({ item: sProp(256), q: sProp(256) }),
  capabilities: BRIEF_CAPS,
});

export const SWARM_BRIEF_DETAIL_MANIFEST: WidgetManifest = mkManifest({
  kind: SWARM_BRIEF_DETAIL_KIND,
  title: 'Item',
  description: 'Collapsible Brief item detail side pane showing context, actions, and source-view drill-through.',
  icon: 'inbox',
  entry: 'ui/dist/brief_detail.js',
  slot: 'main',
  order: 16,
  paramsSchema: objSchema({ item: sProp(256) }),
  capabilities: BRIEF_CAPS,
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
