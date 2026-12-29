// packages/diff/ui/diff_model.ts — Pure Diff Mode domain logic (zero DOM, zero I/O, OSS-pure).
// Matches packages/diff/src/{refs,reanchor,tour,types}.rs contracts (specs/diff-mode.md).

import type { BadgeTone } from '@imp/components/badge';
import type { CalloutTone } from '@imp/components/callout';
import type { DiffViewCommentOpenDetail, DiffViewContextExpandDetail } from '@imp/components/diff_view';
import {
  type AnchorBase,
  type AnchorSpan,
  type CalloutKind,
  type ChangeListItem,
  type ChangeSnapshot,
  type ChangeTour,
  type CheckState,
  type CommentAnchor,
  type CommentKind,
  type ContextLines,
  type CoverageReceipt,
  DRAFT_SPLIT_BYTES,
  type DiffCommentView,
  type DiffDefaultTab,
  type DiffDraft,
  type DiffFilterFacet,
  type DiffHunk,
  type DiffPickerScope,
  type DiffRouteState,
  type DiffSide,
  type DiffTab,
  type DiffThread,
  type DiffViewLine,
  type DiffWorktreeScope,
  FILE_COLLAPSE_BYTES,
  FILE_COLLAPSE_CHANGED_LINES,
  type FileDiff,
  type FileDiffMeta,
  type FileStatus,
  type InterdiffKind,
  MAX_ANCHOR_CONTEXT_LINES,
  MAX_QUOTE_BYTES,
  MAX_QUOTE_LINES,
  type ProviderDescribe,
  type PublishState,
  type ReanchorStatus,
  type RequirementState,
  type ReviewProviderCaps,
  type ReviewVerdict,
  type SliceRole,
  type SubmitGrouping,
  type SubmitMode,
  type TourSlice,
} from './diff_types.js';

const K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
const ENC = new TextEncoder();
const rotr = (x: number, n: number): number => (x >>> n) | (x << (32 - n));

/** Synchronous FIPS-180-4 SHA-256 hex digest over UTF-8 text (exact parity with Rust `sha256_hex`). */
export function sha256Hex(input: string): string {
  const src = ENC.encode(input);
  const len = src.length;
  const total = ((len + 9 + 63) >> 6) << 6;
  const buf = new Uint8Array(total);
  buf.set(src);
  buf[len] = 0x80;
  const dv = new DataView(buf.buffer);
  const bits = len * 8;
  dv.setUint32(total - 8, Math.floor(bits / 0x100000000), false);
  dv.setUint32(total - 4, bits >>> 0, false);
  let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
  let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
  const w = new Uint32Array(64);
  for (let off = 0; off < total; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15]!, y = w[i - 2]!;
      w[i] = (w[i - 16]! + (rotr(x, 7) ^ rotr(x, 18) ^ (x >>> 3)) + w[i - 7]! + (rotr(y, 17) ^ rotr(y, 19) ^ (y >>> 10))) >>> 0;
    }
    let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
    for (let i = 0; i < 64; i++) {
      const t1 = (h + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i]! + w[i]!) >>> 0;
      const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
      h = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0;
  }
  return [h0, h1, h2, h3, h4, h5, h6, h7].map((v) => v.toString(16).padStart(8, '0')).join('');
}

const hashCache = new Map<string, string>();
function cachedSha(key: string): string {
  let v = hashCache.get(key);
  if (v === undefined) {
    v = sha256Hex(key);
    if (hashCache.size > 4096) hashCache.clear();
    hashCache.set(key, v);
  }
  return v;
}

/** Matches `packages/diff/src/refs.rs::hunk_reviewed_hash`. */
export function hunkReviewedHash(path: string, h: Pick<DiffHunk, 'content_hash' | 'context_before_hash' | 'context_after_hash'>): string {
  return cachedSha(`hunk\0${path}\0${h.content_hash}\0${h.context_before_hash}\0${h.context_after_hash}`);
}

/** Matches `packages/diff/src/refs.rs::file_only_reviewed_hash`. */
export function fileOnlyReviewedHash(path: string, fileHash: string): string {
  return cachedSha(`file_only\0${path}\0${fileHash}`);
}

export const STATUS_META: Readonly<Record<FileStatus, { glyph: string; label: string; tone: BadgeTone }>> = Object.freeze({
  added: { glyph: 'A', label: 'Added', tone: 'ok' },
  modified: { glyph: 'M', label: 'Modified', tone: 'info' },
  deleted: { glyph: 'D', label: 'Deleted', tone: 'danger' },
  renamed: { glyph: 'R', label: 'Renamed', tone: 'accent' },
  copied: { glyph: 'C', label: 'Copied', tone: 'accent' },
  mode_only: { glyph: 'M!', label: 'Mode changed', tone: 'neutral' },
  conflicted: { glyph: '!', label: 'Conflicted', tone: 'danger' },
});

export const INTERDIFF_META: Readonly<Record<InterdiffKind, { label: string; tone: BadgeTone; detail: string }>> = Object.freeze({
  exact: { label: 'Exact interdiff', tone: 'ok', detail: 'Same base revision; direct snapshot-to-snapshot delta.' },
  rebased_3way: { label: 'Rebased 3-way', tone: 'info', detail: 'Base moved; upstream rebase edits excluded.' },
  patch_delta: { label: 'Patch delta', tone: 'warn', detail: 'Approximate diff-of-patches; inspect moved context carefully.' },
  fallback_raw: { label: 'Raw diff · base drift', tone: 'warn', detail: 'Provider lacks 3-way interdiff; upstream base drift is included.' },
});

export const VERDICT_META: Readonly<Record<ReviewVerdict, { label: string; tone: BadgeTone }>> = Object.freeze({
  pending: { label: 'Pending', tone: 'neutral' },
  approved: { label: 'Approved', tone: 'ok' },
  changes_requested: { label: 'Changes requested', tone: 'danger' },
  commented: { label: 'Commented', tone: 'info' },
  dismissed: { label: 'Dismissed', tone: 'neutral' },
});

export const REQ_META: Readonly<Record<RequirementState, { label: string; tone: BadgeTone }>> = Object.freeze({
  satisfied: { label: 'Satisfied', tone: 'ok' },
  pending: { label: 'Pending', tone: 'warn' },
  blocked: { label: 'Blocked', tone: 'danger' },
  not_applicable: { label: 'N/A', tone: 'neutral' },
});

export const CHECK_META: Readonly<Record<CheckState, { label: string; tone: BadgeTone }>> = Object.freeze({
  queued: { label: 'Queued', tone: 'neutral' },
  running: { label: 'Running', tone: 'info' },
  passed: { label: 'Passed', tone: 'ok' },
  warning: { label: 'Warning', tone: 'warn' },
  failed: { label: 'Failed', tone: 'danger' },
  skipped: { label: 'Skipped', tone: 'neutral' },
});

export const ROLE_LABEL: Readonly<Record<SliceRole, string>> = Object.freeze({
  contract: 'Contract', core: 'Core', wiring: 'Wiring', config: 'Config', ui: 'UI',
  data_migration: 'Migration', test: 'Tests', docs: 'Docs',
  mechanical: 'Mechanical', generated: 'Generated', remaining: 'Remaining',
});

export const CALLOUT_META: Readonly<Record<CalloutKind, { label: string; tone: CalloutTone }>> = Object.freeze({
  invariant: { label: 'Invariant', tone: 'info' },
  risk: { label: 'Risk', tone: 'warning' },
  behavior_change: { label: 'Behavior change', tone: 'info' },
  edge_case: { label: 'Edge case', tone: 'warning' },
  compatibility: { label: 'Compatibility', tone: 'warning' },
});

export const PUBLISH_META: Readonly<Record<PublishState, { label: string; tone: BadgeTone }>> = Object.freeze({
  local_only: { label: 'Local only', tone: 'neutral' },
  local_draft: { label: 'Local draft', tone: 'warn' },
  remote_draft: { label: 'Remote draft', tone: 'info' },
  published: { label: 'Published', tone: 'ok' },
  publish_failed: { label: 'Publish failed', tone: 'danger' },
});

export const KIND_META: Readonly<Record<CommentKind, { label: string; tone: BadgeTone }>> = Object.freeze({
  action: { label: 'Action', tone: 'accent' },
  question: { label: 'Question', tone: 'info' },
  note: { label: 'Note', tone: 'neutral' },
  finding: { label: 'Finding', tone: 'warn' },
});

export const FILTER_FACETS: readonly { id: DiffFilterFacet; label: string }[] = Object.freeze([
  { id: 'all', label: 'All' },
  { id: 'unreviewed', label: 'Unreviewed' },
  { id: 'unresolved', label: 'Unresolved' },
  { id: 'commented', label: 'Commented' },
  { id: 'analyzer', label: 'Analyzer' },
  { id: 'changed', label: 'Changed' },
  { id: 'generated', label: 'Generated' },
]);

export const PICKER_SCOPES: readonly { id: DiffPickerScope; label: string }[] = Object.freeze([
  { id: 'incoming', label: 'Needs my review' },
  { id: 'authored', label: 'Authored' },
  { id: 'cc', label: 'CC' },
  { id: 'recent', label: 'Recent local' },
]);

export function driftBadge(status: ReanchorStatus, origRev: string): { label: string; tone: BadgeTone } | null {
  if (status === 'exact') return null;
  if (status === 'shifted') return { label: `Shifted · rev ${origRev}`, tone: 'info' };
  if (status === 'modified') return { label: `Changed since rev ${origRev}`, tone: 'warn' };
  if (status === 'outdated') return { label: `Outdated · rev ${origRev}`, tone: 'warn' };
  return { label: `Detached · rev ${origRev}`, tone: 'warn' };
}

const str = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

export function normalizeFilterFacet(raw: unknown): DiffFilterFacet {
  const v = str(raw).toLowerCase();
  return FILTER_FACETS.some((f) => f.id === v) ? (v as DiffFilterFacet) : 'all';
}

export function normalizePickerScope(raw: unknown): DiffPickerScope {
  const v = str(raw).toLowerCase();
  return v === 'authored' || v === 'cc' || v === 'recent' ? v : 'incoming';
}

export function normalizeWorktreeScope(raw: unknown): DiffWorktreeScope {
  const v = str(raw).toLowerCase();
  return v === 'staged' || v === 'unstaged' ? v : 'worktree';
}

export function parseDiffRoute(p: Readonly<Record<string, unknown>>): DiffRouteState {
  const rawTab = str(p['tab']).toLowerCase();
  const store = str(p['store']).toLowerCase();
  return Object.freeze({
    change: str(p['change']),
    rev: str(p['rev']),
    base: str(p['base']),
    tab: rawTab === 'tour' || rawTab === 'files' ? rawTab : '',
    task: str(p['task']),
    section: str(p['section']),
    focus: str(p['focus']),
    scope: str(p['scope']),
    filter: normalizeFilterFacet(p['filter']),
    q: typeof p['q'] === 'string' ? p['q'] : '',
    ...(store && store !== 'all' ? { store } : {}),
  });
}

export function resolveActiveTab(routeTab: '' | DiffTab, snap: ChangeSnapshot | null, pref: DiffDefaultTab = 'auto'): DiffTab {
  if (routeTab === 'tour' || routeTab === 'files') return routeTab;
  if (pref === 'tour' || pref === 'files') return pref;
  if (!snap) return 'files';
  const totalHunks = snap.stats.hunks ?? snap.files.reduce((n, f) => n + f.hunk_ids.length, 0);
  return snap.files.length <= 1 && totalHunks <= 2 ? 'files' : 'tour';
}

const CANON_SCHEME_RE = /^(?:(?:git|jj|patch|github|ws):[^-\s]\S*|(?:forge|review):[a-z][a-z0-9_-]{0,31}:[^-\s]\S*)$/;

export function hasChangeScheme(raw: string): boolean {
  const t = raw.trim();
  return !t.includes('://') && CANON_SCHEME_RE.test(t);
}

/** Resolves a bare schemeless ref against registered provider schemes (zero vendor literals). */
export function resolveCanonicalChangeRef(
  raw: string,
  providers: readonly ProviderDescribe<unknown>[],
  reviewProviders: readonly ProviderDescribe<unknown>[] = [],
): string {
  const t = raw.trim();
  if (!t || hasChangeScheme(t) || t.includes('://')) return t;
  const schemes = new Set<string>();
  for (const p of [...providers, ...reviewProviders]) for (const s of p.schemes) schemes.add(s);
  const reviewSchemes = [...schemes].filter((s) => s.startsWith('review:'));
  const num = /^(?:[a-z]{1,6}\/)?(\d+)$/i.exec(t);
  if (num && reviewSchemes.length === 1) return `${reviewSchemes[0]!}:${num[1]!}`;
  if (t === '@' && schemes.has('jj')) return 'jj:@';
  if ((t === 'HEAD' || /^[0-9a-f]{7,40}$/i.test(t)) && schemes.has('git')) return `git:${t}`;
  return t;
}

export function shortChangeRef(ref: string): string {
  const t = ref.trim();
  if (t.length <= 28) return t;
  const idx = t.lastIndexOf(':');
  if (idx > 0 && t.length - idx > 16) return `${t.slice(0, idx + 1)}${t.slice(idx + 1, idx + 13)}\u2026`;
  return `${t.slice(0, 25)}\u2026`;
}

export type ParsedFocus =
  | { readonly kind: 'file'; readonly path: string; readonly side?: DiffSide; readonly start?: number; readonly end?: number }
  | { readonly kind: 'hunk'; readonly hunkId: string }
  | { readonly kind: 'comment'; readonly commentId: string };

export function parseFocus(raw: string): ParsedFocus | null {
  const t = raw.trim();
  if (t.startsWith('hunk:')) {
    const hunkId = t.slice(5).trim();
    return hunkId ? { kind: 'hunk', hunkId } : null;
  }
  if (t.startsWith('comment:')) {
    const commentId = t.slice(8).trim();
    return commentId ? { kind: 'comment', commentId } : null;
  }
  if (t.startsWith('file:')) {
    const rest = t.slice(5);
    const m = /^(.+):([LR])(\d+)(?:-(\d+))?$/.exec(rest);
    if (m) {
      const start = Number(m[3]);
      const end = m[4] ? Math.max(start, Number(m[4])) : start;
      return { kind: 'file', path: m[1]!, side: m[2] === 'L' ? 'old' : 'new', start, end };
    }
    return rest ? { kind: 'file', path: rest } : null;
  }
  return null;
}

export function formatFileFocus(path: string, side?: DiffSide, start?: number, end?: number): string {
  if (!start || start < 1) return `file:${path}`;
  const tag = side === 'old' ? 'L' : 'R';
  return end && end > start ? `file:${path}:${tag}${start}-${end}` : `file:${path}:${tag}${start}`;
}

export function isSvgPath(path: string, mime?: string | null): boolean {
  const m = (mime ?? '').split(';')[0]!.trim().toLowerCase();
  return m === 'image/svg+xml' || /\.svgz?$/i.test(path);
}

const SAFE_RASTER_MIMES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/avif']);
export function isSafeRaster(path: string, mime: string | null | undefined, serverFlag?: boolean): boolean {
  if (!serverFlag || isSvgPath(path, mime)) return false;
  return SAFE_RASTER_MIMES.has((mime ?? '').split(';')[0]!.trim().toLowerCase());
}

export function isGeneratedCategory(cat: FileDiffMeta['category']): boolean {
  return cat === 'generated' || cat === 'lockfile' || cat === 'vendored';
}

export function autoCollapseReason(file: FileDiffMeta, orphanDistOnly: boolean, hasUnresolved: boolean): string | null {
  if (orphanDistOnly || file.status === 'conflicted' || hasUnresolved) return null;
  if (file.category === 'generated') return file.collapsed_reason || 'Generated file';
  if (file.category === 'lockfile') return file.collapsed_reason || 'Lockfile';
  if (file.category === 'vendored') return file.collapsed_reason || 'Vendored file';
  if (file.added + file.deleted > FILE_COLLAPSE_CHANGED_LINES) return `Large diff (${file.added + file.deleted} changed lines)`;
  if ((file.size_bytes ?? 0) > FILE_COLLAPSE_BYTES) return 'Large file (> 256 KiB)';
  return null;
}

export function isFileExpanded(
  file: FileDiffMeta,
  overrides: ReadonlyMap<string, boolean>,
  orphanDistOnly: boolean,
  hasUnresolved: boolean,
): boolean {
  const ov = overrides.get(file.path);
  if (ov !== undefined) return ov;
  return autoCollapseReason(file, orphanDistOnly, hasUnresolved) === null;
}

export function isSliceExpanded(
  slice: TourSlice,
  overrides: ReadonlyMap<string, boolean>,
  orphanDistOnly: boolean,
  hasUnresolved: boolean,
): boolean {
  const ov = overrides.get(slice.slice_id);
  if (ov !== undefined) return ov;
  if (slice.role === 'remaining' || orphanDistOnly || hasUnresolved) return true;
  if (typeof slice.default_expanded === 'boolean') return slice.default_expanded;
  return slice.role !== 'mechanical' && slice.role !== 'generated';
}

export function hasReviewWriteCaps(caps: ReviewProviderCaps | null | undefined): boolean {
  if (!caps) return false;
  return Boolean(
    caps.publish_comments || caps.publish_replies || caps.remote_resolve ||
    caps.votes || caps.quick_ack_done || caps.remote_drafts,
  );
}

export function isVerdictStale(verdict: ReviewVerdict | undefined, verdictRev: string | null | undefined, currentRev: string): boolean {
  return Boolean(verdict && verdict !== 'pending' && verdictRev && currentRev && verdictRev !== currentRev);
}

export interface TourIndex {
  readonly hunkToFile: ReadonlyMap<string, FileDiffMeta>;
  readonly fileByPath: ReadonlyMap<string, FileDiffMeta>;
  readonly hunkToSlice: ReadonlyMap<string, TourSlice>;
  readonly fileOnlyToSlice: ReadonlyMap<string, TourSlice>;
  readonly sliceById: ReadonlyMap<string, TourSlice>;
  readonly filesOrderHunks: readonly string[];
  readonly tourOrderHunks: readonly string[];
}

export function indexTour(snap: ChangeSnapshot | null, tour: ChangeTour | null): TourIndex {
  const hunkToFile = new Map<string, FileDiffMeta>();
  const fileByPath = new Map<string, FileDiffMeta>();
  const hunkToSlice = new Map<string, TourSlice>();
  const fileOnlyToSlice = new Map<string, TourSlice>();
  const sliceById = new Map<string, TourSlice>();
  const filesOrderHunks: string[] = [];
  const tourOrderHunks: string[] = [];
  if (snap) {
    for (const f of snap.files) {
      fileByPath.set(f.path, f);
      for (const hid of f.hunk_ids) {
        hunkToFile.set(hid, f);
        filesOrderHunks.push(hid);
      }
    }
  }
  if (tour) {
    for (const s of tour.slices) {
      sliceById.set(s.slice_id, s);
      for (const hid of s.hunk_refs) {
        if (!hunkToSlice.has(hid)) hunkToSlice.set(hid, s);
        tourOrderHunks.push(hid);
      }
      for (const p of s.file_only_refs) if (!fileOnlyToSlice.has(p)) fileOnlyToSlice.set(p, s);
    }
  }
  return { hunkToFile, fileByPath, hunkToSlice, fileOnlyToSlice, sliceById, filesOrderHunks, tourOrderHunks };
}

export function isCoverageVerified(c: CoverageReceipt): boolean {
  return c.verified &&
    c.covered_hunks === c.total_hunks &&
    c.covered_file_only === c.total_file_only &&
    c.covered_changed_lines === c.total_changed_lines;
}

export function formatCoverageLabel(c: CoverageReceipt): string {
  const omitted = Math.max(0, c.total_hunks - c.covered_hunks) + Math.max(0, c.total_file_only - c.covered_file_only);
  const parts = [`${c.covered_hunks}/${c.total_hunks} hunks`];
  if (c.total_file_only > 0) parts.push(`${c.covered_file_only}/${c.total_file_only} file-only`);
  if (c.generated_hunks > 0) parts.push(`${c.generated_hunks} generated`);
  if (c.remaining_hunks > 0) parts.push(`${c.remaining_hunks} remaining`);
  parts.push(`${omitted} omitted`);
  return parts.join(' \u00b7 ');
}

export function anchorPath(a: CommentAnchor): string | null {
  if (a.kind === 'line' || a.kind === 'range' || a.kind === 'hunk' || a.kind === 'file') return a.path;
  if (a.kind === 'multi_hunk') return a.spans[0]?.path ?? null;
  return null;
}

export function anchorHunkId(a: CommentAnchor): string | null {
  if (a.kind === 'hunk') return a.hunk_id;
  if (a.kind === 'line' || a.kind === 'range') return a.hunk_id ?? null;
  if (a.kind === 'multi_hunk') return a.spans[0]?.hunk_id ?? null;
  return null;
}

export interface ThreadPlacement {
  readonly path: string | null;
  readonly hunkId: string | null;
  readonly side: DiffSide | null;
  readonly line: number | null;
  readonly startLine: number | null;
  readonly endLine: number | null;
  readonly sliceId: string | null;
  readonly status: ReanchorStatus;
  readonly origRev: string;
  readonly inline: boolean;
}

export function resolveThreadPlacement(c: DiffCommentView): ThreadPlacement {
  const a = c.anchor, r = c.resolved_anchor;
  const status: ReanchorStatus = r?.status ?? 'exact';
  const origRev = r?.original_rev_id ?? a.rev_id;
  const path = r?.path ?? anchorPath(a);
  const hunkId = r?.hunk_id ?? anchorHunkId(a);
  const side = r?.side ?? (a.kind === 'line' || a.kind === 'range' ? a.side : a.kind === 'multi_hunk' ? (a.spans[0]?.side ?? null) : null);
  const startLine = r?.start_line ?? (a.kind === 'line' ? a.line : a.kind === 'range' ? a.start_line : a.kind === 'multi_hunk' ? (a.spans[0]?.start_line ?? null) : null);
  const endLine = r?.end_line ?? (a.kind === 'line' ? a.line : a.kind === 'range' ? a.end_line : a.kind === 'multi_hunk' ? (a.spans[0]?.end_line ?? null) : null);
  const sliceId = r?.slice_id ?? (a.kind === 'slice' ? a.slice_id : (a.slice_id ?? null));
  const inline = Boolean(
    path && status !== 'outdated' && status !== 'detached' &&
    (a.kind === 'line' || a.kind === 'range' || a.kind === 'hunk' || a.kind === 'multi_hunk') &&
    (hunkId || endLine || startLine),
  );
  return { path, hunkId, side, line: endLine ?? startLine, startLine, endLine, sliceId, status, origRev, inline };
}

export interface ThreadCounts { total: number; unresolved: number; analyzer: number; }
export interface ThreadIndex {
  readonly all: readonly DiffThread[];
  readonly unresolved: readonly DiffThread[];
  readonly byId: ReadonlyMap<string, DiffThread>;
  readonly placement: ReadonlyMap<string, ThreadPlacement>;
  readonly inlineByFile: ReadonlyMap<string, readonly DiffThread[]>;
  readonly headerByFile: ReadonlyMap<string, readonly DiffThread[]>;
  readonly bySlice: ReadonlyMap<string, readonly DiffThread[]>;
  readonly detached: readonly DiffThread[];
  readonly changeLevel: readonly DiffThread[];
  readonly outdatedChange: readonly DiffThread[];
  readonly fileCounts: ReadonlyMap<string, ThreadCounts>;
  readonly sliceCounts: ReadonlyMap<string, ThreadCounts>;
  readonly authors: readonly { id: string; label: string }[];
}

const pushMap = <T>(m: Map<string, T[]>, k: string, v: T): void => {
  const list = m.get(k);
  if (list) list.push(v); else m.set(k, [v]);
};
const bump = (m: Map<string, ThreadCounts>, k: string, c: DiffCommentView): void => {
  let e = m.get(k);
  if (!e) { e = { total: 0, unresolved: 0, analyzer: 0 }; m.set(k, e); }
  e.total++;
  if (c.status !== 'resolved') e.unresolved++;
  if (c.kind === 'finding' || c.author.kind === 'analyzer' || c.author.kind === 'ci') e.analyzer++;
};

export function indexThreads(
  comments: readonly DiffCommentView[],
  tIdx: TourIndex,
  authorFilter = '',
): ThreadIndex {
  const roots: DiffCommentView[] = [];
  const repliesByParent = new Map<string, DiffCommentView[]>();
  const authorMap = new Map<string, string>();
  for (const c of comments) {
    if (c.is_reply && c.parent_id) pushMap(repliesByParent, c.parent_id, c);
    else {
      roots.push(c);
      if (c.author.id && !authorMap.has(c.author.id)) authorMap.set(c.author.id, c.author.display_name || c.author.id);
    }
  }
  roots.sort((a, b) => a.created_at_ms - b.created_at_ms || a.id.localeCompare(b.id));
  const all: DiffThread[] = [], unresolved: DiffThread[] = [];
  const byId = new Map<string, DiffThread>();
  const placement = new Map<string, ThreadPlacement>();
  const inlineByFile = new Map<string, DiffThread[]>();
  const headerByFile = new Map<string, DiffThread[]>();
  const bySlice = new Map<string, DiffThread[]>();
  const detached: DiffThread[] = [], changeLevel: DiffThread[] = [], outdatedChange: DiffThread[] = [];
  const fileCounts = new Map<string, ThreadCounts>(), sliceCounts = new Map<string, ThreadCounts>();

  for (const root of roots) {
    if (authorFilter && root.author.id !== authorFilter) continue;
    const replies = [...(repliesByParent.get(root.id) ?? [])].sort((a, b) => a.created_at_ms - b.created_at_ms || a.id.localeCompare(b.id));
    const th: DiffThread = { root, replies };
    const pl = resolveThreadPlacement(root);
    all.push(th);
    if (root.status !== 'resolved') unresolved.push(th);
    byId.set(root.id, th);
    placement.set(root.id, pl);

    if (root.anchor.kind === 'change') {
      changeLevel.push(th);
      continue;
    }
    if (root.anchor.kind === 'slice') {
      if (pl.status === 'detached' || !pl.sliceId || !tIdx.sliceById.has(pl.sliceId)) detached.push(th);
      else { pushMap(bySlice, pl.sliceId, th); bump(sliceCounts, pl.sliceId, root); }
      continue;
    }
    if (pl.path && tIdx.fileByPath.has(pl.path)) {
      bump(fileCounts, pl.path, root);
      if (pl.inline) pushMap(inlineByFile, pl.path, th);
      else pushMap(headerByFile, pl.path, th);
      const owning = (pl.hunkId ? tIdx.hunkToSlice.get(pl.hunkId) : undefined) ?? tIdx.fileOnlyToSlice.get(pl.path);
      if (owning) bump(sliceCounts, owning.slice_id, root);
    } else {
      outdatedChange.push(th);
    }
  }
  const authors = [...authorMap.entries()].map(([id, label]) => ({ id, label })).sort((a, b) => a.label.localeCompare(b.label));
  return { all, unresolved, byId, placement, inlineByFile, headerByFile, bySlice, detached, changeLevel, outdatedChange, fileCounts, sliceCounts, authors };
}

export type ReviewedState = 'none' | 'partial' | 'all';

export function fileReviewedHashes(file: FileDiffMeta, fd: FileDiff | undefined): string[] {
  if (file.is_file_only || file.hunk_ids.length === 0) return [fileOnlyReviewedHash(file.path, file.file_hash)];
  if (fd && fd.hunks.length > 0 && !fd.has_more) return fd.hunks.map((h) => hunkReviewedHash(file.path, h));
  const byId = new Map<string, DiffHunk>();
  if (fd) for (const h of fd.hunks) byId.set(h.hunk_id, h);
  return file.hunk_ids.map((hid) => {
    const h = byId.get(hid);
    return h ? hunkReviewedHash(file.path, h) : hid;
  });
}

export function sliceReviewedHashes(slice: TourSlice, tIdx: TourIndex, fds: ReadonlyMap<string, FileDiff>): string[] {
  const out: string[] = [];
  for (const hid of slice.hunk_refs) {
    const f = tIdx.hunkToFile.get(hid);
    if (!f) { out.push(hid); continue; }
    const h = fds.get(f.path)?.hunks.find((x) => x.hunk_id === hid);
    out.push(h ? hunkReviewedHash(f.path, h) : hid);
  }
  for (const p of slice.file_only_refs) {
    const f = tIdx.fileByPath.get(p);
    if (f) out.push(fileOnlyReviewedHash(f.path, f.file_hash));
  }
  return out;
}

export function computeReviewedState(hashes: readonly string[], reviewed: ReadonlySet<string>): ReviewedState {
  if (hashes.length === 0) return 'none';
  let hit = 0;
  for (const h of hashes) if (reviewed.has(h)) hit++;
  return hit === 0 ? 'none' : hit === hashes.length ? 'all' : 'partial';
}

export function fuzzyMatch(haystack: string, needle: string): boolean {
  const q = needle.trim().toLowerCase();
  if (!q) return true;
  const h = haystack.toLowerCase();
  if (h.includes(q)) return true;
  let j = 0;
  for (let i = 0; i < h.length && j < q.length; i++) if (h[i] === q[j]) j++;
  return j === q.length;
}

export function touchLru<K, V>(map: Map<K, V>, key: K): V | undefined {
  const v = map.get(key);
  if (v !== undefined) { map.delete(key); map.set(key, v); }
  return v;
}

export function putLru<K, V>(map: Map<K, V>, key: K, val: V, max: number): void {
  if (map.has(key)) map.delete(key);
  if (max <= 0) return;
  map.set(key, val);
  while (map.size > max) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

export function sliceFilePaths(slice: TourSlice | undefined, tIdx: TourIndex): string[] {
  if (!slice) return [];
  const out: string[] = [];
  for (const hid of slice.hunk_refs) {
    const f = tIdx.hunkToFile.get(hid);
    if (f && !f.is_file_only && !out.includes(f.path)) out.push(f.path);
  }
  return out;
}

export function nextSliceFilePaths(tour: ChangeTour | null, activeSliceId: string, tIdx: TourIndex): string[] {
  const slices = tour?.slices;
  if (!slices || slices.length < 2) return [];
  const idx = activeSliceId ? slices.findIndex((s) => s.slice_id === activeSliceId) : 0;
  if (idx < 0 || idx + 1 >= slices.length) return [];
  return sliceFilePaths(slices[idx + 1], tIdx);
}

export function collectVisibleFilePaths(
  snap: ChangeSnapshot,
  tour: ChangeTour | null,
  tab: DiffTab,
  expandedFiles: ReadonlyMap<string, boolean>,
  expandedSlices: ReadonlyMap<string, boolean>,
  comments: readonly DiffCommentView[],
  authorFilter: string,
  activeSliceId = '',
): string[] {
  if (tab === 'tour' && !tour) return [];
  const orphan = Boolean(snap.stats.orphan_dist_only);
  const ti = indexTour(snap, tour), ci = indexThreads(comments, ti, authorFilter);
  const want: string[] = [];
  if (tab === 'tour' && tour) {
    const addSlice = (s: TourSlice): void => {
      if (!isSliceExpanded(s, expandedSlices, orphan, Boolean(ci.sliceCounts.get(s.slice_id)?.unresolved))) return;
      for (const p of sliceFilePaths(s, ti)) if (!want.includes(p)) want.push(p);
    };
    const active = activeSliceId ? ti.sliceById.get(activeSliceId) : undefined;
    if (active) addSlice(active);
    for (const s of tour.slices) if (s !== active) addSlice(s);
  } else {
    for (const f of snap.files) {
      if (isFileExpanded(f, expandedFiles, orphan, Boolean(ci.fileCounts.get(f.path)?.unresolved))) want.push(f.path);
    }
  }
  return want;
}

export function hasActiveFileFilter(filter: DiffFilterFacet, q: string): boolean {
  return filter !== 'all' || Boolean(q.trim());
}

export function filterFiles(
  files: readonly FileDiffMeta[],
  opts: {
    readonly filter: DiffFilterFacet;
    readonly q: string;
    readonly reviewed: ReadonlySet<string>;
    readonly fileDiffs: ReadonlyMap<string, FileDiff>;
    readonly fileCounts: ReadonlyMap<string, ThreadCounts>;
    readonly hasPriorSeen: boolean;
  },
): FileDiffMeta[] {
  const q = opts.q.trim();
  return files.filter((f) => {
    const cnt = opts.fileCounts.get(f.path);
    const rs = computeReviewedState(fileReviewedHashes(f, opts.fileDiffs.get(f.path)), opts.reviewed);
    if (opts.filter === 'unreviewed' && rs === 'all') return false;
    if (opts.filter === 'unresolved' && !(cnt && cnt.unresolved > 0)) return false;
    if (opts.filter === 'commented' && !(cnt && cnt.total > 0)) return false;
    if (opts.filter === 'analyzer' && !(cnt && cnt.analyzer > 0)) return false;
    if (opts.filter === 'changed' && !(rs === 'partial' || (opts.hasPriorSeen && rs !== 'all'))) return false;
    if (opts.filter === 'generated' && !isGeneratedCategory(f.category)) return false;
    if (!q) return true;
    if (fuzzyMatch(f.path, q) || (f.old_path && fuzzyMatch(f.old_path, q))) return true;
    const fd = opts.fileDiffs.get(f.path);
    return Boolean(fd?.hunks.some((h) => h.header_symbol && fuzzyMatch(h.header_symbol, q)));
  });
}

export interface FileTreeRow {
  readonly key: string;
  readonly kind: 'dir' | 'file';
  readonly label: string;
  readonly depth: number;
  readonly expanded?: boolean;
  readonly fileCount?: number;
  readonly file?: FileDiffMeta;
}

interface DirNode { name: string; path: string; dirs: Map<string, DirNode>; files: FileDiffMeta[]; }

/** Builds a flattened directory tree collapsing single-child directory chains (§6.1). */
export function buildFileTreeRows(
  files: readonly FileDiffMeta[],
  collapsedDirs: ReadonlySet<string>,
  flat: boolean,
  forceExpand = false,
): FileTreeRow[] {
  if (flat) {
    return [...files]
      .sort((a, b) => a.path.localeCompare(b.path))
      .map((f) => ({ key: `f:${f.path}`, kind: 'file', label: f.path, depth: 0, file: f }));
  }
  const root: DirNode = { name: '', path: '', dirs: new Map(), files: [] };
  for (const f of files) {
    const segs = f.path.split('/').filter(Boolean);
    let cur = root;
    for (let i = 0; i < segs.length - 1; i++) {
      const seg = segs[i]!;
      let nxt = cur.dirs.get(seg);
      if (!nxt) {
        nxt = { name: seg, path: cur.path ? `${cur.path}/${seg}` : seg, dirs: new Map(), files: [] };
        cur.dirs.set(seg, nxt);
      }
      cur = nxt;
    }
    cur.files.push(f);
  }
  const countFiles = (d: DirNode): number => {
    let n = d.files.length;
    for (const c of d.dirs.values()) n += countFiles(c);
    return n;
  };
  const out: FileTreeRow[] = [];
  const visit = (node: DirNode, depth: number): void => {
    const dirs = [...node.dirs.values()].sort((a, b) => a.name.localeCompare(b.name));
    for (let d of dirs) {
      let label = d.name;
      while (d.files.length === 0 && d.dirs.size === 1) {
        d = d.dirs.values().next().value!;
        label = `${label}/${d.name}`;
      }
      const key = `d:${d.path}`;
      const expanded = forceExpand || !collapsedDirs.has(key);
      out.push({ key, kind: 'dir', label, depth, expanded, fileCount: countFiles(d) });
      if (expanded) visit(d, depth + 1);
    }
    const fs = [...node.files].sort((a, b) => a.path.localeCompare(b.path));
    for (const f of fs) {
      const base = f.path.slice(f.path.lastIndexOf('/') + 1);
      out.push({ key: `f:${f.path}`, kind: 'file', label: base, depth, file: f });
    }
  };
  visit(root, 0);
  return out;
}

export function filterPickerItems(items: readonly ChangeListItem[], q: string): ChangeListItem[] {
  const needle = q.trim();
  if (!needle) return [...items];
  return items.filter((it) =>
    fuzzyMatch(it.title, needle) || fuzzyMatch(it.change_ref, needle) || (it.author ? fuzzyMatch(it.author, needle) : false),
  );
}

/** Computes lossless 1-tap / `m` pivot params between `Tour` and `Files` (§6.4). */
export function computePivotTarget(opts: {
  readonly fromTab: DiffTab;
  readonly tIdx: TourIndex;
  readonly fileDiffs: ReadonlyMap<string, FileDiff>;
  readonly activePath: string;
  readonly activeHunkId: string;
  readonly activeSliceId: string;
  readonly side?: DiffSide | undefined;
  readonly line?: number | undefined;
  readonly endLine?: number | undefined;
}): { tab: DiffTab; section: string; focus: string; path: string; hunkId: string } {
  const { fromTab, tIdx, fileDiffs } = opts;
  if (fromTab === 'tour') {
    let hid = opts.activeHunkId;
    let path = opts.activePath;
    if (!hid && opts.activeSliceId) {
      const sl = tIdx.sliceById.get(opts.activeSliceId);
      hid = sl?.hunk_refs[0] ?? '';
      if (!path && !hid) path = sl?.file_only_refs[0] ?? '';
    }
    if (hid && !path) path = tIdx.hunkToFile.get(hid)?.path ?? '';
    if (!path) path = tIdx.fileByPath.keys().next().value ?? '';
    let side = opts.side;
    let line = opts.line;
    if (!line && path && hid) {
      const h = fileDiffs.get(path)?.hunks.find((x) => x.hunk_id === hid);
      if (h) {
        const ch = h.lines.find((l) => l.kind !== 'context') ?? h.lines[0];
        if (ch?.new_line) { side = 'new'; line = ch.new_line; }
        else if (ch?.old_line) { side = 'old'; line = ch.old_line; }
        else if (h.new_start > 0) { side = 'new'; line = h.new_start; }
      }
    }
    return { tab: 'files', section: '', focus: path ? formatFileFocus(path, side, line, opts.endLine) : '', path, hunkId: hid };
  }
  let hid = opts.activeHunkId;
  let path = opts.activePath || (hid ? (tIdx.hunkToFile.get(hid)?.path ?? '') : '');
  if (!hid && path) hid = tIdx.fileByPath.get(path)?.hunk_ids[0] ?? '';
  const slice = (hid ? tIdx.hunkToSlice.get(hid) : undefined) ??
    (path ? tIdx.fileOnlyToSlice.get(path) : undefined) ??
    tIdx.sliceById.values().next().value;
  return {
    tab: 'tour',
    section: slice?.slice_id ?? '',
    focus: hid ? `hunk:${hid}` : (path ? `file:${path}` : ''),
    path,
    hunkId: hid,
  };
}

/** Bounds an anchor quote to `<= 40` lines, `<= 4096` UTF-8 bytes, and zero NUL bytes. */
export function boundQuote(raw: string): string {
  const clean = raw.replace(/\0/g, '').split('\n').slice(0, MAX_QUOTE_LINES).join('\n');
  const bytes = ENC.encode(clean);
  if (bytes.length <= MAX_QUOTE_BYTES) return clean;
  let end = MAX_QUOTE_BYTES;
  while (end > 0 && (bytes[end]! & 0xc0) === 0x80) end--;
  return new TextDecoder().decode(bytes.subarray(0, end));
}

function anchorBase(snap: ChangeSnapshot, quote?: string, extra?: { sliceId?: string | undefined; symbol?: string | null | undefined; before?: string[]; after?: string[] }): AnchorBase {
  const q = quote ? boundQuote(quote) : '';
  return {
    rev_id: snap.rev.rev_id,
    snapshot_hash: snap.rev.snapshot_hash,
    ...(snap.rev.base_rev ? { base_rev: snap.rev.base_rev } : {}),
    ...(extra?.sliceId ? { slice_id: extra.sliceId } : {}),
    ...(extra?.symbol ? { symbol: extra.symbol } : {}),
    ...(q ? { quote: q, quote_sha256: sha256Hex(q) } : {}),
    ...(extra?.before?.length ? { context_before: extra.before.slice(-MAX_ANCHOR_CONTEXT_LINES) } : {}),
    ...(extra?.after?.length ? { context_after: extra.after.slice(0, MAX_ANCHOR_CONTEXT_LINES) } : {}),
  };
}

export function buildInlineAnchor(
  snap: ChangeSnapshot,
  path: string,
  detail: DiffViewCommentOpenDetail,
  fd?: FileDiff,
  sliceId?: string,
): CommentAnchor {
  const hunk = fd?.hunks.find((h) => h.hunk_id === detail.hunk_id);
  const side: DiffSide = detail.side ?? 'new';
  const start = detail.start_line ?? detail.line ?? 0;
  const end = detail.end_line ?? start;
  const before: string[] = [], after: string[] = [];
  if (hunk && start > 0) {
    const ln = (l: DiffViewLine) => (side === 'old' ? l.old_line : l.new_line) ?? 0;
    for (const l of hunk.lines) {
      const n = ln(l);
      if (n > 0 && n < start) before.push(l.text);
      else if (n > end && after.length < MAX_ANCHOR_CONTEXT_LINES) after.push(l.text);
    }
  }
  const base = anchorBase(snap, detail.quote, { sliceId, symbol: hunk?.header_symbol, before, after });
  if (detail.kind === 'range' && start > 0 && end >= start) {
    return { ...base, kind: 'range', path, side, start_line: start, end_line: end, ...(detail.hunk_id ? { hunk_id: detail.hunk_id } : {}) };
  }
  if (detail.kind === 'line' && start > 0) {
    return { ...base, kind: 'line', path, side, line: start, ...(detail.hunk_id ? { hunk_id: detail.hunk_id } : {}) };
  }
  return { ...base, kind: 'hunk', path, hunk_id: detail.hunk_id };
}

export function buildMultiHunkAnchor(snap: ChangeSnapshot, spans: readonly AnchorSpan[], sliceId?: string): CommentAnchor {
  return { ...anchorBase(snap, spans[0]?.quote, { sliceId }), kind: 'multi_hunk', spans: spans.slice(0, 16) };
}

export function buildFileAnchor(snap: ChangeSnapshot, file: FileDiffMeta): CommentAnchor {
  return { ...anchorBase(snap), kind: 'file', path: file.path, ...(file.old_path ? { old_path: file.old_path } : {}) };
}

export function buildSliceAnchor(snap: ChangeSnapshot, tour: ChangeTour, slice: TourSlice): CommentAnchor {
  return {
    ...anchorBase(snap),
    kind: 'slice',
    slice_id: slice.slice_id,
    tour_id: tour.tour_id,
    slice_title: slice.title,
    member_hunk_ids: [...slice.hunk_refs],
  };
}

export function buildChangeAnchor(snap: ChangeSnapshot): CommentAnchor {
  return { ...anchorBase(snap), kind: 'change' };
}

export function formatAnchorLabel(a: CommentAnchor): string {
  if (a.kind === 'line') return `${a.path}:${a.side === 'old' ? 'L' : 'R'}${a.line}`;
  if (a.kind === 'range') return `${a.path}:${a.side === 'old' ? 'L' : 'R'}${a.start_line}-${a.end_line}`;
  if (a.kind === 'hunk') return `${a.path} (${a.symbol || a.hunk_id.slice(0, 10)})`;
  if (a.kind === 'multi_hunk') return `${a.spans.length} hunks (${a.spans[0]?.path ?? ''})`;
  if (a.kind === 'file') return `File: ${a.path}`;
  if (a.kind === 'slice') return `Slice: ${a.slice_title}`;
  return 'Whole change';
}

/** Merges fetched `ContextLines` into the adjacent hunk of a `FileDiff` without mutating hashes. */
export function mergeContextLines(fd: FileDiff, detail: DiffViewContextExpandDetail, ctx: ContextLines): FileDiff {
  if (!ctx.lines.length || !fd.hunks.length) {
    return ctx.total_lines
      ? { ...fd, ...(ctx.side === 'old' ? { total_old_lines: ctx.total_lines } : { total_new_lines: ctx.total_lines }) }
      : fd;
  }
  const offset = detail.old_start - detail.new_start;
  const added: DiffViewLine[] = ctx.lines.map((cl) => ({
    kind: 'context',
    old_line: ctx.side === 'old' ? cl.line : Math.max(1, cl.line + offset),
    new_line: ctx.side === 'new' ? cl.line : Math.max(1, cl.line - offset),
    text: cl.text,
    ...(cl.truncated ? { truncated: true } : {}),
    ...(cl.full_bytes != null ? { full_bytes: cl.full_bytes } : {}),
  }));
  const targetId = detail.direction === 'below' ? (detail.prev_hunk_id ?? detail.next_hunk_id) : (detail.next_hunk_id ?? detail.prev_hunk_id);
  const hunks = fd.hunks.map((h) => {
    if (h.hunk_id !== targetId) return h;
    const seen = new Set(h.lines.map((l) => `${l.old_line ?? 0}:${l.new_line ?? 0}`));
    const fresh = added.filter((l) => !seen.has(`${l.old_line ?? 0}:${l.new_line ?? 0}`));
    if (!fresh.length) return h;
    const append = detail.direction === 'below' && h.hunk_id === detail.prev_hunk_id;
    const lines = append ? [...h.lines, ...fresh] : [...fresh, ...h.lines];
    return {
      ...h,
      old_start: append ? h.old_start : Math.min(h.old_start, fresh[0]!.old_line ?? h.old_start),
      new_start: append ? h.new_start : Math.min(h.new_start, fresh[0]!.new_line ?? h.new_start),
      old_count: h.old_count + fresh.length,
      new_count: h.new_count + fresh.length,
      lines,
    };
  });
  return {
    ...fd,
    hunks,
    ...(ctx.total_lines ? (ctx.side === 'old' ? { total_old_lines: ctx.total_lines } : { total_new_lines: ctx.total_lines }) : {}),
  };
}

let opSeq = 0;
export function makeClientOpId(prefix = 'diff'): string {
  const rnd = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID().replace(/-/g, '')
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}-${++opSeq}`;
  return `${prefix}-${rnd}`;
}

export function previewTaskGroupCount(actionCount: number, grouping: SubmitGrouping, mode: SubmitMode): number {
  if (actionCount <= 0) return 0;
  if (grouping === 'single_task') return 1;
  if (grouping === 'per_comment') return actionCount;
  return mode === 'amend' ? Math.ceil(actionCount / 8) : Math.min(actionCount, Math.max(1, Math.ceil(actionCount / 4)));
}

export function serializeDraftChunks(changeKey: string, drafts: readonly DiffDraft[]): { root: string; extra: [string, string][] } {
  const full = JSON.stringify(drafts);
  if (ENC.encode(full).length <= DRAFT_SPLIT_BYTES) return { root: full, extra: [] };
  const extra: [string, string][] = drafts.map((d) => [`diff:${changeKey}:${d.id}`, JSON.stringify(d)]);
  return { root: JSON.stringify({ split: drafts.map((d) => d.id) }), extra };
}

export function parseDraftChunks(changeKey: string, read: (key: string) => string): DiffDraft[] {
  const raw = read(`diff:${changeKey}`);
  if (!raw) return [];
  const ok = (v: unknown): v is DiffDraft =>
    Boolean(v && typeof v === 'object' && typeof (v as DiffDraft).id === 'string' &&
      typeof (v as DiffDraft).body === 'string' && (v as DiffDraft).anchor &&
      typeof (v as DiffDraft).anchor.kind === 'string');
  try {
    const parsed: unknown = JSON.parse(raw);
    if (Array.isArray(parsed)) return parsed.filter(ok);
    if (parsed && typeof parsed === 'object' && Array.isArray((parsed as { split?: unknown }).split)) {
      const out: DiffDraft[] = [];
      for (const id of (parsed as { split: unknown[] }).split) {
        if (typeof id !== 'string') continue;
        const itemRaw = read(`diff:${changeKey}:${id}`);
        if (!itemRaw) continue;
        try { const d: unknown = JSON.parse(itemRaw); if (ok(d)) out.push(d); } catch { /* skip corrupt */ }
      }
      return out;
    }
  } catch { /* ignore corrupt draft */ }
  return [];
}
