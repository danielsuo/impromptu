// packages/diff/ui/diff_review_render.ts — Pure synchronous keyed DOM renderers for multi-party
// review bar/roster, anchored threads, inline composer, and Review (N) drawer (*_render.ts zone).

import type { ImpAvatar } from '@imp/components/avatar';
import type { BadgeTone } from '@imp/components/badge';
import type { ImpCallout } from '@imp/components/callout';
import type { ImpCheckbox } from '@imp/components/checkbox';
import type { ImpInput } from '@imp/components/input';
import type { ImpMarkdown } from '@imp/components/markdown';
import type { ImpMeter } from '@imp/components/meter';
import type { ImpSelect } from '@imp/components/select';
import type { ImpStateCard } from '@imp/components/state_card';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import type { ImpTextarea } from '@imp/components/textarea';
import { formatBytes, formatRelativeTime } from '@imp/core/format';
import { el, handleListNavKey, isSafeExternalUrl, mkBadge, mkButton, mkCommitBadge, mkDelta, mkIcon, mkSelect, setAttr, setBoolAttr, setButtonLabel, setHidden, setText, syncChildren, syncDelayedSkeleton, syncSelect } from './diff_dom.js';
import { attachDiffSpaceBadge, renderDiffDegradedBar } from './diff_direct_store.js';
import {
  CHECK_META,
  KIND_META,
  PICKER_SCOPES,
  PUBLISH_META,
  REQ_META,
  type ThreadIndex,
  type ThreadPlacement,
  VERDICT_META,
  driftBadge,
  filterPickerItems,
  formatAnchorLabel,
  formatCoverageLabel,
  hasReviewWriteCaps,
  isCoverageVerified,
  isSafeRaster,
  isSvgPath,
  isVerdictStale,
  previewTaskGroupCount,
  shortChangeRef,
} from './diff_model.js';
import type {
  ChangeSnapshot,
  ComposerCommentKind,
  DiffCallbacks,
  DiffCommentView,
  DiffCommitBadgeInfo,
  DiffComposerState,
  DiffDraft,
  DiffPickerScope,
  DiffTaskInfo,
  DiffThread,
  DiffUiState,
  FileDiff,
  FileDiffMeta,
  ImageCompareMode,
  ReviewState,
  SubmitGrouping,
  SubmitMode,
  SuggestedFix,
} from './diff_types.js';

const KIND_OPTS = [
  { value: 'action', label: 'Action (task)' },
  { value: 'question', label: 'Question' },
  { value: 'note', label: 'Note' },
] as const;

const GROUP_OPTS = [
  { value: 'smart', label: 'Smart grouping' },
  { value: 'single_task', label: 'Single task' },
  { value: 'per_comment', label: 'One task per comment' },
] as const;

function taskTone(status: string): BadgeTone {
  if (status === 'done' || status === 'approved') return 'ok';
  if (status === 'in_progress' || status === 'in_review') return 'info';
  if (status === 'blocked') return 'danger';
  return 'neutral';
}

function mkAvatar(doc: Document, name: string): ImpAvatar {
  const a = doc.createElement('imp-avatar') as ImpAvatar;
  a.setAttribute('name', name || '?');
  a.setAttribute('size', 'xs');
  return a;
}

function mkExtLink(doc: Document, url: string, label: string): HTMLAnchorElement | null {
  if (!isSafeExternalUrl(url)) return null;
  const a = el(doc, 'a', 'df-ext-link', label);
  a.href = url;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  a.appendChild(mkIcon(doc, 'external-link', 'sm'));
  return a;
}

function renderSuggestedFix(doc: Document, fix: SuggestedFix): HTMLDetailsElement {
  const det = el(doc, 'details', 'df-fix');
  det.dataset['part'] = 'suggested-fix';
  const sum = el(doc, 'summary', 'df-fix-sum', `Suggested fix: ${fix.description || 'Preview'}`);
  det.appendChild(sum);
  for (const rep of fix.replacements ?? []) {
    const loc = [rep.path, rep.start_line ? `L${rep.start_line}${rep.end_line && rep.end_line !== rep.start_line ? `-${rep.end_line}` : ''}` : '']
      .filter(Boolean).join(':');
    if (loc) det.appendChild(el(doc, 'div', 'df-fix-loc', loc));
    const pre = el(doc, 'pre', 'df-fix-code');
    pre.textContent = rep.new_content;
    det.appendChild(pre);
  }
  if (fix.truncated) det.appendChild(el(doc, 'div', 'df-muted', 'Preview truncated.'));
  return det;
}

function renderParticipantChip(doc: Document, p: ReviewState['participants'][number], curRev: string, full: boolean): HTMLElement {
  const row = el(doc, 'div', full ? 'df-roster-row' : 'df-participant');
  row.dataset['participantId'] = p.id;
  row.appendChild(mkAvatar(doc, p.display_name));
  const name = el(doc, 'span', 'df-participant-name', p.display_name);
  row.appendChild(name);
  if (full || p.role === 'required_reviewer' || p.role === 'author') {
    const roleLbl = p.role === 'required_reviewer' ? 'Required' : p.role === 'author' ? 'Author' : p.role === 'cc' ? 'CC' : 'Reviewer';
    row.appendChild(mkBadge(doc, roleLbl, 'neutral', 'outline'));
  }
  if (p.role !== 'author') {
    const v = p.verdict ?? 'pending';
    const vm = VERDICT_META[v];
    row.appendChild(mkBadge(doc, vm.label, vm.tone));
    if (isVerdictStale(v, p.verdict_rev, curRev)) {
      const stale = mkBadge(doc, `Stale \u00b7 rev ${p.verdict_rev}`, 'warn', 'outline');
      stale.dataset['part'] = 'stale-verdict';
      row.appendChild(stale);
    }
  }
  if (p.in_attention) {
    const att = mkBadge(doc, 'Attention', 'accent', 'outline');
    if (p.attention_reason) att.title = p.attention_reason;
    row.appendChild(att);
  }
  for (const lb of p.labels ?? []) {
    row.appendChild(mkBadge(doc, lb.value ? `${lb.label}: ${lb.value}` : lb.label, lb.approved ? 'ok' : 'neutral', 'outline'));
  }
  return row;
}

function mkSyncButton(doc: Document, state: DiffUiState, cb: DiffCallbacks): HTMLElement {
  const syncBtn = mkButton(doc, state.syncingReview ? 'Syncing\u2026' : 'Sync', {
    variant: 'ghost', action: 'sync-review', icon: 'refresh-cw',
    ariaLabel: 'Sync review', onAction: () => cb.onSyncReview(),
  });
  setBoolAttr(syncBtn, 'disabled', state.syncingReview || state.offline);
  setBoolAttr(syncBtn, 'loading', state.syncingReview);
  return syncBtn;
}

function mkRosterStat(doc: Document, icon: Parameters<typeof mkIcon>[1], text: string, tone?: 'ok' | 'warn' | 'danger'): HTMLElement {
  const sp = el(doc, 'span', 'df-rstat');
  if (tone) sp.dataset['tone'] = tone;
  sp.append(mkIcon(doc, icon, 'sm'), el(doc, 'span', undefined, text));
  return sp;
}

/** Renders the compact review summary bar (mobile collapses to an icon+count pill opening `<imp-sheet>`). */
export function syncReviewBar(host: HTMLElement, state: DiffUiState, cb: DiffCallbacks): void {
  const doc = host.ownerDocument;
  const rv = state.review?.review ?? null;
  const snap = state.snapshot;
  if (!snap || (!rv && !state.canSyncReview && state.unresolvedCount === 0)) {
    setHidden(host, true);
    return;
  }
  setHidden(host, false);
  const compact = state.viewportWidth < 600;
  const sig = JSON.stringify([
    compact, snap.rev.rev_id, state.review?.version ?? 0, state.review?.synced_at_ms ?? 0,
    state.review?.sync_error ?? '', state.unresolvedCount, state.syncingReview, state.canSyncReview,
    state.offline, rv?.participants.length ?? 0, rv?.requirements.length ?? 0, rv?.checks.length ?? 0,
  ]);
  if (host.dataset['sig'] === sig) return;
  host.dataset['sig'] = sig;

  const nodes: HTMLElement[] = [];
  const reqs = rv?.requirements ?? [];
  const reqOk = reqs.filter((r) => r.state === 'satisfied').length;
  const reqBlocked = reqs.some((r) => r.state === 'blocked');
  const checks = rv?.checks ?? [];
  const chkFail = checks.filter((c) => c.state === 'failed').length;
  const chkWarn = checks.filter((c) => c.state === 'warning').length;
  const chkPass = checks.filter((c) => c.state === 'passed').length;

  if (compact) {
    const summaryParts: string[] = [];
    const stats = el(doc, 'span', 'df-rstats');
    stats.setAttribute('aria-hidden', 'true');
    if (rv) {
      const app = rv.participants.filter((p) => p.verdict === 'approved').length;
      const revN = rv.participants.filter((p) => p.role === 'reviewer' || p.role === 'required_reviewer').length;
      summaryParts.push(`${app}/${revN} approved`);
      stats.appendChild(mkRosterStat(doc, 'user', `${app}/${revN}`, revN > 0 && app >= revN ? 'ok' : undefined));
      if (checks.length) {
        summaryParts.push(chkFail ? `${chkFail} failed` : `${chkPass}/${checks.length} checks`);
        stats.appendChild(mkRosterStat(
          doc,
          chkFail ? 'x-circle' : chkWarn ? 'alert-triangle' : 'check-circle',
          chkFail ? `${chkFail}!` : `${chkPass}/${checks.length}`,
          chkFail ? 'danger' : chkWarn ? 'warn' : chkPass === checks.length ? 'ok' : undefined,
        ));
      }
    }
    summaryParts.push(`${state.unresolvedCount} unresolved`);
    stats.appendChild(mkRosterStat(doc, 'message-circle', String(state.unresolvedCount), state.unresolvedCount > 0 ? 'warn' : 'ok'));
    const pill = mkButton(doc, '', {
      variant: 'ghost', action: 'open-roster', part: 'roster-pill',
      ariaLabel: summaryParts.join(', '),
      onAction: () => cb.onSetRosterOpen(true),
    });
    pill.title = summaryParts.join(' \u00b7 ');
    pill.appendChild(stats);
    nodes.push(pill);
  } else {
    if (rv) {
      const roster = el(doc, 'div', 'df-review-roster');
      for (const p of rv.participants.slice(0, 6)) {
        roster.appendChild(renderParticipantChip(doc, p, snap.rev.rev_id, false));
      }
      if (rv.participants.length > 6) {
        roster.appendChild(mkBadge(doc, `+${rv.participants.length - 6}`, 'neutral', 'outline'));
      }
      nodes.push(roster);
    }
    const meta = el(doc, 'div', 'df-review-meta');
    if (reqs.length) {
      const tone: BadgeTone = reqBlocked ? 'danger' : reqOk === reqs.length ? 'ok' : 'warn';
      const b = mkBadge(doc, `Requirements ${reqOk}/${reqs.length}`, tone);
      b.dataset['part'] = 'requirements-summary';
      meta.appendChild(b);
    }
    if (checks.length) {
      const tone: BadgeTone = chkFail ? 'danger' : chkWarn ? 'warn' : chkPass === checks.length ? 'ok' : 'info';
      const lbl = chkFail ? `Checks ${chkFail} failed` : `Checks ${chkPass}/${checks.length}`;
      const b = mkBadge(doc, lbl, tone);
      b.dataset['part'] = 'checks-summary';
      meta.appendChild(b);
    }
    const unr = mkBadge(doc, `${state.unresolvedCount} unresolved`, state.unresolvedCount > 0 ? 'warn' : 'ok', 'outline');
    unr.dataset['part'] = 'unresolved-summary';
    meta.appendChild(unr);
    if (rv) {
      meta.appendChild(mkButton(doc, 'Details', {
        variant: 'ghost', action: 'open-roster', part: 'roster-details',
        onAction: () => cb.onSetRosterOpen(true),
      }));
    }
    if (state.canSyncReview) meta.appendChild(mkSyncButton(doc, state, cb));
    nodes.push(meta);
  }
  syncChildren(host, nodes);
}

/** Renders full roster, requirements, and checks/analyzers inside the roster `<imp-sheet>`. */
export function syncRosterDetail(host: HTMLElement, state: DiffUiState, cb?: DiffCallbacks): void {
  const doc = host.ownerDocument;
  const rv = state.review?.review ?? null;
  const curRev = state.snapshot?.rev.rev_id ?? '';
  const nodes: HTMLElement[] = [];
  if (cb && state.canSyncReview) {
    const acts = el(doc, 'div', 'df-link-row');
    acts.appendChild(mkSyncButton(doc, state, cb));
    nodes.push(acts);
  }
  if (!rv) {
    nodes.push(el(doc, 'p', 'df-muted', 'No external review metadata loaded for this change.'));
    syncChildren(host, nodes);
    return;
  }
  if (state.review?.sync_error) nodes.push(el(doc, 'p', 'df-err-text', `Sync error: ${state.review.sync_error}`));

  const mkSheetSec = (title: string): HTMLElement => {
    const sec = el(doc, 'section', 'df-sheet-sec');
    sec.dataset['impStickySection'] = '1';
    const h = el(doc, 'h3', 'df-sec-title imp-section-sticky-head', title);
    h.dataset['impStickyHead'] = '1';
    h.dataset['impStickyCollapsed'] = 'false';
    sec.appendChild(h);
    return sec;
  };
  const pSec = mkSheetSec(`Participants (${rv.participants.length})`);
  for (const p of rv.participants) pSec.appendChild(renderParticipantChip(doc, p, curRev, true));
  nodes.push(pSec);

  if (rv.requirements.length) {
    const rSec = mkSheetSec(`Requirements (${rv.requirements.length})`);
    for (const r of rv.requirements) {
      const row = el(doc, 'div', 'df-roster-row');
      const rm = REQ_META[r.state];
      row.append(el(doc, 'span', 'df-grow', r.label), mkBadge(doc, rm.label, rm.tone));
      if (r.detail) row.appendChild(el(doc, 'span', 'df-muted', r.detail));
      rSec.appendChild(row);
    }
    nodes.push(rSec);
  }

  if (rv.checks.length) {
    const cSec = mkSheetSec(`Checks & analyzers (${rv.checks.length})`);
    for (const c of rv.checks) {
      const row = el(doc, 'div', 'df-roster-row');
      const cm = CHECK_META[c.state];
      row.append(el(doc, 'span', 'df-grow', c.name), mkBadge(doc, cm.label, cm.tone));
      if (c.findings) row.appendChild(mkBadge(doc, `${c.findings} findings`, 'warn', 'outline'));
      if (c.stale_snapshot && c.rev_id) row.appendChild(mkBadge(doc, `Stale \u00b7 rev ${c.rev_id}`, 'warn', 'outline'));
      if (c.url) { const lnk = mkExtLink(doc, c.url, 'Open'); if (lnk) row.appendChild(lnk); }
      cSec.appendChild(row);
    }
    nodes.push(cSec);
  }

  if (!hasReviewWriteCaps(rv.caps)) {
    nodes.push(el(doc, 'p', 'df-muted', 'Read-only review provider: comments and replies stay local.'));
  }
  syncChildren(host, nodes);
}

interface ThreadRefs {
  root: HTMLElement;
  head: HTMLElement;
  body: ImpMarkdown;
  extras: HTMLElement;
  replies: HTMLElement;
  actions: HTMLElement;
  selectCb: ImpCheckbox;
  fixBtn: HTMLElement;
  replyBtn: HTMLElement;
  resolveBtn: HTMLElement;
  replyBox: HTMLElement | null;
  replyTa: ImpTextarea | null;
  replySend: HTMLElement | null;
  sig: string;
}

export function renderCommitRecoveryRow(doc: Document, info: DiffCommitBadgeInfo, cb: DiffCallbacks): HTMLElement | null {
  if (info.badge.state !== 'review') return null;
  const bar = el(doc, 'div', 'df-commit-recovery');
  bar.dataset['part'] = 'commit-recovery';
  bar.dataset['opId'] = info.clientOpId;
  bar.appendChild(el(doc, 'span', 'df-muted', info.error || 'Needs review before syncing.'));
  const acts = el(doc, 'div', 'df-link-row');
  if (info.status === 'conflict') {
    if (cb.onCommitKeepMine) acts.appendChild(mkButton(doc, 'Keep mine', { variant: 'secondary', action: 'commit-keep-mine', onAction: () => cb.onCommitKeepMine!(info.clientOpId) }));
    if (cb.onCommitTakeServer) acts.appendChild(mkButton(doc, 'Take server', { variant: 'ghost', action: 'commit-take-server', onAction: () => cb.onCommitTakeServer!(info.clientOpId) }));
    if (cb.onCommitEditRetry) acts.appendChild(mkButton(doc, 'Edit & retry', { variant: 'outline', action: 'commit-edit-retry', onAction: () => cb.onCommitEditRetry!(info.clientOpId) }));
  } else if (info.status === 'unknown') {
    if (cb.onCommitCheckUnknown) acts.appendChild(mkButton(doc, 'Check status', { variant: 'secondary', action: 'commit-check-unknown', onAction: () => cb.onCommitCheckUnknown!(info.clientOpId) }));
    if (cb.onCommitDismiss) acts.appendChild(mkButton(doc, 'Dismiss', { variant: 'ghost', action: 'commit-dismiss', onAction: () => cb.onCommitDismiss!(info.clientOpId) }));
  } else {
    if (cb.onCommitEditRetry) acts.appendChild(mkButton(doc, 'Edit & retry', { variant: 'outline', action: 'commit-edit-retry', onAction: () => cb.onCommitEditRetry!(info.clientOpId) }));
    if (cb.onCommitDismiss) acts.appendChild(mkButton(doc, 'Dismiss', { variant: 'ghost', action: 'commit-dismiss', onAction: () => cb.onCommitDismiss!(info.clientOpId) }));
  }
  bar.appendChild(acts);
  return bar;
}

function renderReplyRow(doc: Document, r: DiffCommentView, nowMs: number, badge: DiffCommitBadgeInfo | undefined, cb: DiffCallbacks): HTMLElement {
  const row = el(doc, 'div', 'df-reply');
  row.dataset['replyId'] = r.id;
  if (badge) row.dataset['commitState'] = badge.badge.state;
  const hd = el(doc, 'div', 'df-thread-head');
  hd.append(mkAvatar(doc, r.author.display_name), el(doc, 'span', 'df-author', r.author.display_name));
  const pm = PUBLISH_META[r.publish_state];
  if (r.publish_state !== 'published') hd.appendChild(mkBadge(doc, pm.label, pm.tone, 'outline'));
  if (badge) hd.appendChild(mkCommitBadge(doc, badge));
  if (r.created_at_ms > 0) hd.appendChild(el(doc, 'span', 'df-muted', formatRelativeTime(r.created_at_ms, { now: nowMs, style: 'short' })));
  const md = doc.createElement('imp-markdown') as ImpMarkdown;
  md.className = 'df-comment-body';
  md.src = r.body;
  row.append(hd, md);
  const rec = badge ? renderCommitRecoveryRow(doc, badge, cb) : null;
  if (rec) row.appendChild(rec);
  return row;
}

function renderTaskChip(doc: Document, tid: string, info: DiffTaskInfo | undefined, cb: DiffCallbacks): HTMLElement {
  const wrap = el(doc, 'span', 'df-task-chip-wrap');
  const btn = el(doc, 'button', 'df-task-chip');
  btn.type = 'button';
  btn.dataset['action'] = 'open-task';
  btn.dataset['taskId'] = tid;
  const st = info?.status || 'todo';
  btn.append(el(doc, 'span', 'df-mono', tid), mkBadge(doc, st.replace(/_/g, ' '), taskTone(st)));
  if (info?.title) btn.title = info.title;
  btn.addEventListener('click', () => cb.onOpenTask(tid));
  wrap.appendChild(btn);
  if (info?.assignee) {
    const handle = info.assignee.replace(/^agent:/, '').replace(/^@+/, '');
    const ab = el(doc, 'button', 'df-agent-chip', `@${handle}`);
    ab.type = 'button';
    ab.dataset['action'] = 'open-agent';
    ab.dataset['agent'] = handle;
    ab.addEventListener('click', () => cb.onOpenAgent(handle));
    wrap.appendChild(ab);
  }
  return wrap;
}

export class DiffReviewDom {
  private readonly _a = new Map<string, ThreadRefs>();
  private readonly _b = new Map<string, HTMLElement>();
  private _c: HTMLElement | null = null;
  private _d: HTMLElement | null = null;
  private _e: ImpSelect | null = null;
  private _f: ImpTextarea | null = null;
  private _g: HTMLElement | null = null;
  private _h: HTMLElement | null = null;
  private _i = '';
  private _j = false;
  private _k: HTMLElement | null = null;
  private _l: ImpSelect | null = null;
  private _m: ImpSelect | null = null;
  private _n: HTMLElement | null = null;
  private _o: HTMLElement | null = null;
  private _p: HTMLElement | null = null;
  private _q: HTMLElement | null = null;
  private readonly _r = new Map<string, HTMLInputElement>();
  private readonly _s = new Map<string, { row: HTMLElement; body: HTMLElement; inp: HTMLInputElement }>();

  syncThread(doc: Document, th: DiffThread, pl: ThreadPlacement, state: DiffUiState, cb: DiffCallbacks): HTMLElement {
    const c = th.root;
    let ref = this._a.get(c.id);
    if (!ref) {
      const root = el(doc, 'article', 'df-thread');
      root.dataset['commentId'] = c.id;
      root.tabIndex = -1;
      const head = el(doc, 'div', 'df-thread-head');
      const body = doc.createElement('imp-markdown') as ImpMarkdown;
      body.className = 'df-comment-body';
      const extras = el(doc, 'div', 'df-thread-extras');
      const replies = el(doc, 'div', 'df-replies');
      const actions = el(doc, 'div', 'df-thread-actions');
      const selectCb = doc.createElement('imp-checkbox') as ImpCheckbox;
      selectCb.dataset['action'] = 'select-comment';
      selectCb.setAttribute('aria-label', 'Include comment in review batch');
      selectCb.addEventListener('imp-change', () => cb.onToggleSelectComment(c.id));
      const fixBtn = mkButton(doc, 'Fix with task', { variant: 'outline', action: 'fix-with-task', onAction: () => cb.onFixWithTask(c.id) });
      const replyBtn = mkButton(doc, 'Reply', { variant: 'ghost', action: 'toggle-reply', onAction: () => cb.onToggleReply(c.id) });
      const resolveBtn = mkButton(doc, 'Resolve', {
        variant: 'ghost', action: 'resolve-comment',
        onAction: () => cb.onResolveComment(c.id, root.dataset['status'] !== 'resolved'),
      });
      actions.append(selectCb, fixBtn, replyBtn, resolveBtn);

      root.append(head, body, extras, replies, actions);
      ref = { root, head, body, extras, replies, actions, selectCb, fixBtn, replyBtn, resolveBtn, replyBox: null, replyTa: null, replySend: null, sig: '' };
      this._a.set(c.id, ref);
    }

    const busy = state.busyComments.has(c.id);
    const selected = state.selectedComments.has(c.id);
    const linked = c.linked_task_ids ?? [];
    const snap = state.snapshot;
    const revs = snap ? (snap.revisions.length ? snap.revisions : [snap.rev]) : [];
    const canViewAtRev = Boolean(
      pl.status === 'outdated' && pl.origRev && snap
      && (pl.origRev !== snap.rev.rev_id || state.route.base)
      && revs.some((r) => r.rev_id === pl.origRev),
    );
    const taskSig = linked.map((id) => { const t = state.tasks.get(id); return `${id}:${t?.status ?? ''}:${t?.assignee ?? ''}`; }).join('|');
    const cBadge = state.commentBadges?.get(c.id);
    const sig = JSON.stringify([
      c.version, c.status, c.publish_state, c.body, pl.status, pl.origRev, canViewAtRev,
      c.remote_resolved_badge ?? false, c.resolution_ref?.to_rev ?? '',
      cBadge ? `${cBadge.clientOpId}:${cBadge.status}:${cBadge.badge.state}:${cBadge.error ?? ''}` : '',
      th.replies.map((r) => {
        const rb = state.commentBadges?.get(r.id);
        return `${r.id}:${r.version}:${r.publish_state}:${rb ? `${rb.clientOpId}:${rb.status}:${rb.badge.state}` : ''}`;
      }), taskSig,
    ]);

    setAttr(ref.root, 'data-status', c.status);
    setAttr(ref.root, 'data-drift', pl.status);
    setAttr(ref.root, 'data-commit-state', cBadge?.badge.state ?? null);
    setAttr(ref.root, 'data-active', state.activeCommentId === c.id ? 'true' : null);
    if (ref.selectCb.checked !== selected) ref.selectCb.checked = selected;
    setBoolAttr(ref.fixBtn, 'disabled', busy || state.submitting);
    setBoolAttr(ref.resolveBtn, 'disabled', busy);
    setButtonLabel(ref.resolveBtn, c.status === 'resolved' ? 'Reopen' : 'Resolve');

    if (ref.sig !== sig) {
      ref.sig = sig;
      const hNodes: HTMLElement[] = [
        mkAvatar(doc, c.author.display_name),
        el(doc, 'span', 'df-author', c.author.display_name),
      ];
      if (c.author.kind !== 'human') hNodes.push(mkBadge(doc, c.author.kind, 'neutral', 'outline'));
      const km = KIND_META[c.kind];
      hNodes.push(mkBadge(doc, km.label, km.tone, 'outline'));
      if (c.finding) {
        const sevTone: BadgeTone = c.finding.severity === 'error' ? 'danger' : c.finding.severity === 'warning' ? 'warn' : 'info';
        hNodes.push(mkBadge(doc, `${c.finding.analyzer} \u00b7 ${c.finding.severity}`, sevTone));
      }
      const pm = PUBLISH_META[c.publish_state];
      hNodes.push(mkBadge(doc, pm.label, pm.tone, 'outline'));
      const db = driftBadge(pl.status, pl.origRev);
      if (db) {
        const b = mkBadge(doc, db.label, db.tone);
        b.dataset['part'] = 'drift-badge';
        hNodes.push(b);
      }
      if (c.status === 'resolved') hNodes.push(mkBadge(doc, 'Resolved', 'ok'));
      else if (c.status === 'in_progress') hNodes.push(mkBadge(doc, 'In progress', 'info'));
      if (c.remote_resolved_badge) hNodes.push(mkBadge(doc, 'Resolved remotely', 'info', 'outline'));
      if (cBadge) hNodes.push(mkCommitBadge(doc, cBadge));
      if (c.created_at_ms > 0) hNodes.push(el(doc, 'span', 'df-muted', formatRelativeTime(c.created_at_ms, { now: state.nowMs, style: 'short' })));
      if (c.external?.external_url) { const lnk = mkExtLink(doc, c.external.external_url, 'Link'); if (lnk) hNodes.push(lnk); }
      syncChildren(ref.head, hNodes);

      ref.body.src = c.body;

      const ex: HTMLElement[] = [];
      if (pl.status !== 'exact' && c.anchor.quote) {
        const det = el(doc, 'details', 'df-quote');
        det.append(el(doc, 'summary', 'df-fix-sum', `Original quote (rev ${pl.origRev})`), el(doc, 'pre', 'df-fix-code', c.anchor.quote));
        ex.push(det);
      }
      if (canViewAtRev) {
        ex.push(mkButton(doc, `View at rev ${pl.origRev}`, {
          variant: 'ghost', action: 'view-at-rev', onAction: () => cb.onViewAtRev(pl.origRev, c.id),
        }));
      }
      if (pl.status === 'detached' && c.resolved_anchor?.surviving_hunk_ids?.length) {
        const row = el(doc, 'div', 'df-link-row');
        for (const hid of c.resolved_anchor.surviving_hunk_ids) {
          row.appendChild(mkButton(doc, `Jump ${hid.slice(0, 10)}`, {
            variant: 'ghost', action: 'jump-hunk', onAction: () => cb.onJumpHunk(hid),
          }));
        }
        ex.push(row);
      }
      const fix = c.suggested_fix ?? c.finding?.suggested_fix;
      if (fix) ex.push(renderSuggestedFix(doc, fix));
      if (c.resolution_ref) {
        const rr = c.resolution_ref;
        const bar = el(doc, 'div', 'df-addressed');
        bar.dataset['part'] = 'addressed-banner';
        bar.appendChild(mkButton(doc, `Addressed in rev ${rr.to_rev} \u2014 view delta`, {
          variant: 'outline', action: 'view-delta',
          onAction: () => cb.onViewDelta(rr.from_rev, rr.to_rev, c.id),
        }));
        if (rr.summary) bar.appendChild(el(doc, 'span', 'df-muted', rr.summary));
        ex.push(bar);
      }
      if (linked.length) {
        const row = el(doc, 'div', 'df-task-row');
        row.dataset['part'] = 'linked-tasks';
        for (const tid of linked) row.appendChild(renderTaskChip(doc, tid, state.tasks.get(tid), cb));
        ex.push(row);
      }
      const rec = cBadge ? renderCommitRecoveryRow(doc, cBadge, cb) : null;
      if (rec) ex.push(rec);
      setHidden(ref.extras, ex.length === 0);
      syncChildren(ref.extras, ex);

      setHidden(ref.replies, th.replies.length === 0);
      syncChildren(ref.replies, th.replies.map((r) => renderReplyRow(doc, r, state.nowMs, state.commentBadges?.get(r.id), cb)));
    }

    const replyOpen = state.replyOpenId === c.id;
    if (replyOpen) {
      if (!ref.replyBox) {
        const replyBox = el(doc, 'div', 'df-reply-box');
        const replyTa = doc.createElement('imp-textarea') as ImpTextarea;
        replyTa.setAttribute('rows', '2');
        replyTa.setAttribute('placeholder', 'Write a reply\u2026');
        replyTa.setAttribute('aria-label', 'Reply body');
        replyTa.addEventListener('imp-input', (ev) => {
          const d = (ev as CustomEvent<{ value?: string }>).detail;
          cb.onReplyInput(c.id, typeof d?.value === 'string' ? d.value : replyTa.value);
        });
        replyTa.addEventListener('keydown', (ev) => {
          if ((ev.metaKey || ev.ctrlKey) && ev.key === 'Enter') { ev.preventDefault(); cb.onSubmitReply(c.id); }
          else if (ev.key === 'Escape' && !ev.isComposing && ev.keyCode !== 229 && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) { ev.preventDefault(); ev.stopPropagation(); cb.onToggleReply(null); }
        });
        const replyBar = el(doc, 'div', 'df-composer-bar');
        const replySend = mkButton(doc, 'Save reply', { variant: 'primary', action: 'submit-reply', onAction: () => cb.onSubmitReply(c.id) });
        const replyCancel = mkButton(doc, 'Cancel', { variant: 'ghost', action: 'cancel-reply', onAction: () => cb.onToggleReply(null) });
        replyBar.append(replyCancel, replySend);
        replyBox.append(replyTa, replyBar);
        ref.root.appendChild(replyBox);
        ref.replyBox = replyBox; ref.replyTa = replyTa; ref.replySend = replySend;
      }
      setHidden(ref.replyBox, false);
      const txt = state.replyDrafts.get(c.id) ?? '';
      if (ref.replyTa!.value !== txt) ref.replyTa!.value = txt;
      setBoolAttr(ref.replySend!, 'disabled', busy || !txt.trim());
    } else if (ref.replyBox) {
      setHidden(ref.replyBox, true);
    }
    return ref.root;
  }

  syncDraftCard(doc: Document, d: DiffDraft, cb: DiffCallbacks): HTMLElement {
    let card = this._b.get(d.id);
    if (!card) {
      card = el(doc, 'div', 'df-draft-card');
      card.dataset['draftId'] = d.id;
      this._b.set(d.id, card);
    }
    const sig = `${d.kind}\0${d.publish_state}\0${d.body}`;
    if (card.dataset['sig'] === sig) return card;
    card.dataset['sig'] = sig;
    const hd = el(doc, 'div', 'df-thread-head');
    hd.append(
      mkBadge(doc, 'Draft', 'warn'),
      mkBadge(doc, KIND_META[d.kind].label, KIND_META[d.kind].tone, 'outline'),
      mkBadge(doc, PUBLISH_META[d.publish_state].label, PUBLISH_META[d.publish_state].tone, 'outline'),
      el(doc, 'span', 'df-muted df-mono', formatAnchorLabel(d.anchor)),
    );
    const body = el(doc, 'p', 'df-draft-body', d.body);
    const acts = el(doc, 'div', 'df-thread-actions');
    acts.append(
      mkButton(doc, 'Edit', { variant: 'ghost', action: 'edit-draft', onAction: () => cb.onEditDraft(d.id) }),
      mkButton(doc, 'Remove', { variant: 'ghost', action: 'remove-draft', onAction: () => cb.onRemoveDraft(d.id) }),
    );
    syncChildren(card, [hd, body, acts]);
    return card;
  }

  syncComposer(doc: Document, comp: DiffComposerState, submitting: boolean, cb: DiffCallbacks): HTMLElement {
    if (!this._c) {
      const box = el(doc, 'div', 'df-composer');
      box.dataset['part'] = 'comment-composer';
      const top = el(doc, 'div', 'df-composer-top');
      const lbl = el(doc, 'span', 'df-composer-anchor df-mono');
      const kindSel = mkSelect(doc, 'Comment kind', 'composer-kind', (v) => {
        if (v === 'action' || v === 'question' || v === 'note') cb.onComposerPatch({ kind: v as ComposerCommentKind });
      });
      top.append(lbl, kindSel);
      const ta = doc.createElement('imp-textarea') as ImpTextarea;
      ta.dataset['part'] = 'composer-input';
      ta.setAttribute('rows', '3');
      ta.setAttribute('placeholder', 'Describe the change, question, or note\u2026');
      ta.setAttribute('aria-label', 'Comment body');
      ta.addEventListener('imp-input', (ev) => {
        const d = (ev as CustomEvent<{ value?: string }>).detail;
        cb.onComposerPatch({ body: typeof d?.value === 'string' ? d.value : ta.value });
      });
      ta.addEventListener('keydown', (ev) => {
        if ((ev.metaKey || ev.ctrlKey) && ev.key === 'Enter') { ev.preventDefault(); cb.onComposerSave(false); }
        else if (ev.key === 'Escape' && !ev.isComposing && ev.keyCode !== 229 && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) { ev.preventDefault(); ev.stopPropagation(); cb.onComposerCancel(); }
      });
      const bar = el(doc, 'div', 'df-composer-bar');
      const cancel = mkButton(doc, 'Cancel', { variant: 'ghost', action: 'composer-cancel', onAction: () => cb.onComposerCancel() });
      const now = mkButton(doc, 'Start work now', { variant: 'outline', action: 'composer-start-now', onAction: () => cb.onComposerSave(true) });
      const save = mkButton(doc, 'Add to review', { variant: 'primary', action: 'composer-save', onAction: () => cb.onComposerSave(false) });
      bar.append(cancel, now, save);
      box.append(top, ta, bar);
      this._c = box; this._d = lbl; this._e = kindSel;
      this._f = ta; this._g = save; this._h = now;
    }
    setText(this._d!, comp.label);
    setAttr(this._c, 'data-anchor-kind', comp.anchor.kind);
    syncSelect(this._e!, KIND_OPTS, comp.kind);
    if (this._i !== comp.key || this._f!.value !== comp.body) {
      this._f!.value = comp.body;
      this._i = comp.key;
    }
    const empty = !comp.body.trim();
    setButtonLabel(this._g!, comp.editingDraftId ? 'Update draft' : 'Add to review');
    setButtonLabel(this._h!, comp.kind === 'action' ? 'Start work now' : 'Save now');
    setBoolAttr(this._g!, 'disabled', empty || submitting);
    setBoolAttr(this._h!, 'disabled', empty || submitting);
    return this._c;
  }

  getComposerInput(): HTMLElement | null {
    return this._f?.textareaElement ?? this._f;
  }

  syncReviewDrawer(host: HTMLElement, state: DiffUiState, thIdx: ThreadIndex, cb: DiffCallbacks): void {
    const doc = host.ownerDocument;
    if (!this._j) {
      this._j = true;
      const top = el(doc, 'div', 'df-drawer-top');
      this._q = mkButton(doc, 'Address unresolved', {
        variant: 'outline', action: 'select-unresolved', onAction: () => cb.onSelectAllUnresolved(),
      });
      top.appendChild(this._q);
      this._k = el(doc, 'div', 'df-drawer-list');
      const opts = el(doc, 'div', 'df-drawer-opts');
      this._l = mkSelect(doc, 'Task grouping', 'review-grouping', (v) => {
        if (v === 'smart' || v === 'single_task' || v === 'per_comment') cb.onSetGrouping(v as SubmitGrouping);
      });
      this._m = mkSelect(doc, 'Dispatch mode', 'review-mode', (v) => {
        if (v === 'amend' || v === 'follow_up') cb.onSetSubmitMode(v as SubmitMode);
      });
      opts.append(this._l, this._m);
      this._n = el(doc, 'p', 'df-muted');
      this._o = el(doc, 'p', 'df-err-text');
      this._o.hidden = true;
      const foot = el(doc, 'div', 'df-drawer-foot');
      this._p = mkButton(doc, 'Start work on 0 comments', {
        variant: 'primary', size: 'md', action: 'start-work', onAction: () => cb.onSubmitReview(),
      });
      foot.append(this._p);
      host.append(top, this._k, opts, this._n, this._o, foot);
    }

    const unrN = thIdx.unresolved.length;
    setHidden(this._q!, unrN === 0);
    setButtonLabel(this._q!, `Address unresolved (${unrN})`);

    const items: HTMLElement[] = [];
    for (const d of state.drafts) {
      const row = el(doc, 'div', 'df-drawer-item');
      row.dataset['draftId'] = d.id;
      const hd = el(doc, 'div', 'df-thread-head');
      hd.append(
        mkBadge(doc, KIND_META[d.kind].label, KIND_META[d.kind].tone),
        mkBadge(doc, PUBLISH_META[d.publish_state].label, PUBLISH_META[d.publish_state].tone, 'outline'),
        el(doc, 'span', 'df-muted df-mono df-grow', formatAnchorLabel(d.anchor)),
      );
      const acts = el(doc, 'div', 'df-thread-actions');
      acts.append(
        mkButton(doc, 'Edit', { variant: 'ghost', action: 'edit-draft', onAction: () => cb.onEditDraft(d.id) }),
        mkButton(doc, 'Remove', { variant: 'ghost', action: 'remove-draft', onAction: () => cb.onRemoveDraft(d.id) }),
      );
      row.append(hd, el(doc, 'p', 'df-draft-body', d.body), acts);
      items.push(row);
    }

    const keepIntents = new Set<string>();
    for (const [cid, intent] of state.selectedComments) {
      const th = thIdx.byId.get(cid);
      if (!th) continue;
      keepIntents.add(cid);
      let entry = this._s.get(cid);
      if (!entry) {
        const row = el(doc, 'div', 'df-drawer-item');
        row.dataset['selectedCommentId'] = cid;
        const hd = el(doc, 'div', 'df-thread-head');
        hd.append(
          el(doc, 'span', 'df-author', th.root.author.display_name),
          mkBadge(doc, KIND_META[th.root.kind].label, KIND_META[th.root.kind].tone, 'outline'),
          el(doc, 'span', 'df-muted df-mono df-grow', formatAnchorLabel(th.root.anchor)),
          mkButton(doc, 'Remove', { variant: 'ghost', action: 'unselect-comment', onAction: () => cb.onToggleSelectComment(cid) }),
        );
        const body = el(doc, 'p', 'df-draft-body');
        const inp = el(doc, 'input', 'df-intent-input');
        inp.type = 'text';
        inp.placeholder = 'Optional steering note\u2026';
        inp.setAttribute('aria-label', `Steering note for ${cid}`);
        inp.addEventListener('input', () => cb.onCommentIntent(cid, inp.value));
        this._r.set(cid, inp);
        row.append(hd, body, inp);
        entry = { row, body, inp };
        this._s.set(cid, entry);
      }
      setText(entry.body, th.root.body.slice(0, 240));
      if (entry.inp.value !== intent) entry.inp.value = intent;
      items.push(entry.row);
    }
    for (const k of this._s.keys()) {
      if (!keepIntents.has(k)) { this._s.delete(k); this._r.delete(k); }
    }
    if (!items.length) items.push(el(doc, 'p', 'df-muted', 'No drafts or selected comments yet. Press c on any hunk or select a thread.'));
    syncChildren(this._k!, items);

    const mutable = state.snapshot?.mutable ?? false;
    syncSelect(this._l!, GROUP_OPTS, state.grouping);
    syncSelect(this._m!, [
      { value: 'amend', label: mutable ? 'Amend change' : 'Amend (immutable)', disabled: !mutable },
      { value: 'follow_up', label: 'Follow-up task' },
    ], mutable ? state.submitMode : 'follow_up');

    const total = state.drafts.length + keepIntents.size;
    const actionCount = state.drafts.filter((d) => d.kind === 'action').length + keepIntents.size;
    const est = previewTaskGroupCount(actionCount, state.grouping, mutable ? state.submitMode : 'follow_up');
    setText(
      this._n!,
      actionCount > 0
        ? `Local action only (never publishes externally). Creates ~${est} linked task${est === 1 ? '' : 's'}.`
        : 'Local action only (never publishes externally). Questions and notes save without spawning tasks.',
    );
    setHidden(this._o!, !state.submitError);
    setText(this._o!, state.submitError ?? '');
    setButtonLabel(this._p!, state.submitting ? 'Starting work\u2026' : `Start work on ${total} comment${total === 1 ? '' : 's'}`);
    setBoolAttr(this._p!, 'disabled', total === 0 || state.submitting || (state.offline && !state.outboxEnabled));
    setBoolAttr(this._p!, 'loading', state.submitting);
  }

  prune(liveCommentIds: ReadonlySet<string>, liveDraftIds: ReadonlySet<string>): void {
    for (const k of this._a.keys()) if (!liveCommentIds.has(k)) this._a.delete(k);
    for (const k of this._b.keys()) if (!liveDraftIds.has(k)) this._b.delete(k);
  }
}

const IMG_MODES: readonly { id: ImageCompareMode; label: string }[] = [
  { id: 'side', label: 'Side by side' },
  { id: 'wipe', label: 'Wipe' },
  { id: 'toggle', label: 'Toggle' },
  { id: 'overlay', label: 'Overlay' },
];

export function mkStateCard(doc: Document, kind: 'empty' | 'error' | 'offline', title: string, desc: string, action?: HTMLElement): ImpStateCard {
  const sc = doc.createElement('imp-state-card') as ImpStateCard;
  sc.setAttribute('kind', kind);
  sc.title = title;
  sc.setAttribute('description', desc);
  if (action) { action.dataset['slot'] = 'actions'; sc.appendChild(action); }
  return sc;
}

export function mkCallout(doc: Document, tone: 'info' | 'success' | 'warning' | 'danger', title: string, text: string, action?: HTMLElement): ImpCallout {
  const c = doc.createElement('imp-callout') as ImpCallout;
  c.setAttribute('tone', tone);
  c.title = title;
  if (text) c.appendChild(el(doc, 'span', undefined, text));
  if (action) { action.dataset['slot'] = 'actions'; c.appendChild(action); }
  return c;
}

export function syncCoverageMeter(meter: ImpMeter, labelEl: HTMLElement, state: DiffUiState): void {
  const cov = state.tour?.coverage;
  if (!cov) { meter.hidden = true; labelEl.hidden = true; return; }
  meter.hidden = false;
  labelEl.hidden = false;
  const total = cov.total_hunks + cov.total_file_only;
  const covered = cov.covered_hunks + cov.covered_file_only;
  const ok = isCoverageVerified(cov);
  const lbl = formatCoverageLabel(cov);
  setAttr(meter, 'min', '0');
  setAttr(meter, 'max', String(Math.max(1, total)));
  setAttr(meter, 'value', String(total === 0 ? 1 : covered));
  setAttr(meter, 'tone', ok ? 'ok' : 'warn');
  setAttr(meter, 'label', lbl);
  setAttr(meter, 'data-verified', ok ? 'true' : 'false');
  setText(labelEl, ok ? 'Verified 100% coverage' : 'Coverage incomplete');
}

export function renderBinaryOrImage(
  doc: Document,
  file: FileDiffMeta,
  fd: FileDiff | undefined,
  state: DiffUiState,
  cb: DiffCallbacks,
): HTMLElement {
  const box = el(doc, 'div', 'df-media-box');
  box.dataset['part'] = 'binary-diff';
  const bin = fd?.binary;
  const mime = bin?.mime_type || (isSvgPath(file.path) ? 'image/svg+xml' : file.category === 'image' ? 'image/*' : 'application/octet-stream');
  if (isSvgPath(file.path, mime)) {
    box.dataset['kind'] = 'svg';
    box.appendChild(mkCallout(doc, 'info', 'SVG shown as text only', 'Inline SVG rendering is disabled for safety. Inspect the source diff below or open the file directly.'));
    return box;
  }
  const pair = state.fileBlobs.get(file.path);
  const oldSz = bin?.old_size_bytes ?? pair?.oldMeta?.size_bytes ?? null;
  const newSz = bin?.new_size_bytes ?? pair?.newMeta?.size_bytes ?? (file.size_bytes || null);
  const metaParts = [mime];
  if (oldSz !== null && newSz !== null) {
    const d = newSz - oldSz;
    metaParts.push(`${formatBytes(oldSz)} \u2192 ${formatBytes(newSz)} (${d >= 0 ? '+' : '-'}${formatBytes(Math.abs(d))})`);
  } else if (newSz !== null) metaParts.push(formatBytes(newSz));
  else if (oldSz !== null) metaParts.push(formatBytes(oldSz));
  box.appendChild(el(doc, 'div', 'df-media-meta df-mono', metaParts.join(' \u00b7 ')));

  const oldSha = bin?.old_sha256 ?? pair?.oldMeta?.sha256;
  const newSha = bin?.new_sha256 ?? pair?.newMeta?.sha256;
  if (oldSha || newSha) {
    const shas = el(doc, 'div', 'df-muted df-mono');
    shas.textContent = [oldSha ? `old ${oldSha.slice(0, 16)}` : '', newSha ? `new ${newSha.slice(0, 16)}` : ''].filter(Boolean).join(' \u00b7 ');
    box.appendChild(shas);
  }

  const safeOld = isSafeRaster(file.path, pair?.oldMeta?.mime_type ?? mime, pair?.oldMeta?.safe_inline_image ?? bin?.safe_inline_image);
  const safeNew = isSafeRaster(file.path, pair?.newMeta?.mime_type ?? mime, pair?.newMeta?.safe_inline_image ?? bin?.safe_inline_image);
  const canPreview = (safeOld || safeNew) && !isSvgPath(file.path, mime);
  if (!canPreview) {
    box.dataset['kind'] = 'binary';
    if (file.status === 'renamed' && file.old_path) {
      box.appendChild(el(doc, 'p', 'df-muted', `Renamed from ${file.old_path} with no content hunks.`));
    } else if (file.status === 'mode_only') {
      box.appendChild(el(doc, 'p', 'df-muted', `Mode changed: ${file.old_mode ?? '?'} \u2192 ${file.new_mode ?? '?'}.`));
    } else if (file.category !== 'binary' && file.category !== 'image') {
      box.appendChild(el(doc, 'p', 'df-muted', 'No text hunks in this file.'));
    }
    return box;
  }

  box.dataset['kind'] = 'image';
  if (!pair?.oldUrl && !pair?.newUrl) {
    if (pair?.error) box.appendChild(el(doc, 'p', 'df-err-text', pair.error));
    if (state.snapshot?.caps.blobs || bin?.old_blob_ref || bin?.new_blob_ref) {
      const btn = mkButton(doc, pair?.loading ? 'Loading image\u2026' : 'Load image preview', {
        variant: 'outline', action: 'load-image', onAction: () => cb.onLoadBlobs(file.path),
      });
      setBoolAttr(btn, 'disabled', Boolean(pair?.loading));
      box.appendChild(btn);
    }
    return box;
  }

  const mode = state.imageModes.get(file.path) ?? 'side';
  const step = state.imageSteps.get(file.path) ?? 5;
  const showBefore = state.imageShowBefore.has(file.path);
  const hasBoth = Boolean(pair.oldUrl && pair.newUrl);
  if (hasBoth) {
    const bar = el(doc, 'div', 'df-img-bar');
    for (const m of IMG_MODES) {
      const b = mkButton(doc, m.label, {
        variant: mode === m.id ? 'primary' : 'ghost', action: `img-mode-${m.id}`,
        onAction: () => cb.onImageMode(file.path, m.id),
      });
      setAttr(b, 'aria-pressed', mode === m.id ? 'true' : 'false');
      bar.appendChild(b);
    }
    if (mode === 'wipe' || mode === 'overlay') {
      const rng = el(doc, 'input', 'df-img-range');
      rng.type = 'range'; rng.min = '0'; rng.max = '10'; rng.value = String(step);
      rng.setAttribute('aria-label', mode === 'wipe' ? 'Wipe split position' : 'After image opacity');
      rng.addEventListener('input', () => cb.onImageStep(file.path, Number(rng.value)));
      bar.appendChild(rng);
    } else if (mode === 'toggle') {
      bar.appendChild(mkButton(doc, showBefore ? 'Showing: Before' : 'Showing: After', {
        variant: 'outline', action: 'img-toggle-side', onAction: () => cb.onImageToggleSide(file.path),
      }));
    }
    box.appendChild(bar);
  }

  const mkImg = (src: string, alt: string, cls: string): HTMLImageElement => {
    const img = el(doc, 'img', cls);
    img.src = src; img.alt = alt; img.decoding = 'async';
    return img;
  };
  const stage = el(doc, 'div', 'df-img-stage');
  stage.dataset['mode'] = hasBoth ? mode : 'side';
  stage.dataset['step'] = String(step);
  if (!hasBoth || mode === 'side') {
    if (pair.oldUrl) {
      const fig = el(doc, 'figure', 'df-img-fig');
      fig.append(el(doc, 'figcaption', 'df-muted', 'Before'), mkImg(pair.oldUrl, `Before ${file.path}`, 'df-img'));
      stage.appendChild(fig);
    }
    if (pair.newUrl) {
      const fig = el(doc, 'figure', 'df-img-fig');
      fig.append(el(doc, 'figcaption', 'df-muted', 'After'), mkImg(pair.newUrl, `After ${file.path}`, 'df-img'));
      stage.appendChild(fig);
    }
  } else if (mode === 'toggle') {
    stage.appendChild(mkImg(showBefore ? pair.oldUrl! : pair.newUrl!, `${showBefore ? 'Before' : 'After'} ${file.path}`, 'df-img'));
  } else {
    stage.append(
      mkImg(pair.oldUrl!, `Before ${file.path}`, 'df-img df-img-before'),
      mkImg(pair.newUrl!, `After ${file.path}`, 'df-img df-img-after'),
    );
  }
  box.appendChild(stage);
  return box;
}

export function renderVisualChecks(doc: Document, snap: ChangeSnapshot, state: DiffUiState, cb: DiffCallbacks): HTMLElement | null {
  const media = snap.media ?? [];
  if (!media.length) return null;
  const det = el(doc, 'details', 'df-visual-checks');
  det.dataset['part'] = 'visual-checks';
  det.appendChild(el(doc, 'summary', 'df-fix-sum', `Visual checks (${media.length})`));
  const grid = el(doc, 'div', 'df-media-grid');
  for (const m of media) {
    const card = el(doc, 'div', 'df-media-item');
    card.appendChild(el(doc, 'div', 'df-author', m.label));
    const info = [m.mime_type, m.width && m.height ? `${m.width}\u00d7${m.height}` : '', m.size_bytes ? formatBytes(m.size_bytes) : ''].filter(Boolean).join(' \u00b7 ');
    card.appendChild(el(doc, 'div', 'df-muted df-mono', info));
    const safe = isSafeRaster(m.path ?? m.label, m.mime_type, m.safe_inline_image);
    for (const [tag, ref] of [['Before', m.before_blob], ['After', m.after_blob], ['Capture', m.blob_ref]] as const) {
      if (!ref || !safe) continue;
      const url = state.mediaUrls.get(ref);
      if (url) {
        const img = el(doc, 'img', 'df-img');
        img.src = url; img.alt = `${m.label} (${tag})`;
        card.appendChild(img);
      } else {
        card.appendChild(mkButton(doc, `Load ${tag}`, { variant: 'outline', onAction: () => cb.onLoadMedia(ref) }));
      }
    }
    grid.appendChild(card);
  }
  det.appendChild(grid);
  return det;
}

export class DiffPickerDom {
  private _t = false;
  private _u: ImpTabs | null = null;
  private _v: ImpInput | null = null;
  private _o: HTMLElement | null = null;
  private _w: HTMLElement | null = null;
  private _x: HTMLElement | null = null;
  private _dx: HTMLElement | null = null;
  private sig = '';

  sync(host: HTMLElement, state: DiffUiState, cb: DiffCallbacks): void {
    const doc = host.ownerDocument;
    if (!this._t) {
      this._t = true;
      const wrap = el(doc, 'div', 'df-picker-wrap');
      const hd = el(doc, 'div', 'df-picker-head');
      hd.appendChild(el(doc, 'h1', 'df-title', 'Changes & reviews'));
      const form = el(doc, 'form', 'df-picker-form');
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.dataset['part'] = 'picker-ref-input';
      inp.setAttribute('size', 'sm');
      inp.setAttribute('placeholder', 'Open ref (git:HEAD, jj:@, patch:\u2026, review:\u2026)');
      inp.setAttribute('aria-label', 'Change reference');
      inp.addEventListener('imp-input', (ev) => {
        const d = (ev as CustomEvent<{ value?: string }>).detail;
        setBoolAttr(openBtn, 'disabled', !inp.value.trim());
        cb.onPickerInput(typeof d?.value === 'string' ? d.value : inp.value);
      });
      const openBtn = mkButton(doc, 'Open', {
        variant: 'primary', action: 'picker-open',
        onAction: () => { if (inp.value.trim()) cb.onOpenChange(inp.value.trim()); },
      });
      form.addEventListener('submit', (ev) => {
        ev.preventDefault();
        if (inp.value.trim()) cb.onOpenChange(inp.value.trim());
      });
      form.append(inp, openBtn);
      this._w = mkButton(doc, 'Refresh', {
        variant: 'ghost', icon: 'refresh-cw', action: 'picker-refresh',
        onAction: () => cb.onRefreshPicker(true),
      });
      hd.append(form, this._w);

      const tabs = doc.createElement('imp-tabs') as ImpTabs;
      tabs.dataset['part'] = 'picker-tabs';
      tabs.setAttribute('variant', 'line');
      tabs.setAttribute('aria-label', 'Change buckets');
      tabs.tabs = PICKER_SCOPES.map((s) => ({ id: s.id, label: s.label }));
      tabs.addEventListener('imp-change', (ev) => {
        const v = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
        if (v === 'incoming' || v === 'authored' || v === 'cc' || v === 'recent') cb.onPickerScope(v as DiffPickerScope);
      });
      this._dx = el(doc, 'div', 'df-picker-degraded');
      this._dx.hidden = true;
      this._x = el(doc, 'div', 'df-picker-list');
      this._x.addEventListener('keydown', (ev) => { handleListNavKey(ev, this._x!, '.df-picker-row'); });
      this._u = tabs;
      this._v = inp;
      this._o = openBtn;
      wrap.append(hd, tabs, this._dx, this._x);
      host.appendChild(wrap);
    }

    if (this._u!.value !== state.pickerScope) this._u!.value = state.pickerScope;
    if (this._v!.value !== state.pickerInput) this._v!.value = state.pickerInput;
    setBoolAttr(this._o!, 'disabled', !state.pickerInput.trim());
    setBoolAttr(this._w!, 'loading', state.pickerLoading);
    setBoolAttr(this._w!, 'disabled', state.pickerLoading || state.offline);

    const degBar = renderDiffDegradedBar(doc, state.picker?.degraded_stores);
    if (this._dx) {
      syncChildren(this._dx, degBar ? [degBar] : []);
      this._dx.hidden = !degBar;
    }

    const items = filterPickerItems(state.picker?.page.items ?? [], state.route.q);
    const hasPicker = Boolean(state.picker);
    const sig = JSON.stringify([
      hasPicker, !hasPicker && state.pickerLoading, !hasPicker && state.pickerLoadingVisible, state.pickerError, state.pickerScope, state.route.q, state.route.store ?? '', state.offline,
      state.picker?.degraded_stores ?? [],
      items.map((i) => `${i.storeId ?? ''}:${i.storeLabel ?? ''}:${+Boolean(i.isShared)}:${+Boolean(i.cached)}:${i.change_ref}:${i.latest_rev ?? ''}:${i.unresolved_count ?? 0}:${i.updated_at_ms ?? 0}`),
    ]);
    if (this.sig === sig) return;
    this.sig = sig;

    if (!state.picker && state.pickerError) {
      syncChildren(this._x!, [mkStateCard(
        doc, state.offline ? 'offline' : 'error', 'Could not load changes', state.pickerError,
        mkButton(doc, 'Retry', { variant: 'primary', onAction: () => cb.onRefreshPicker(false) }),
      )]);
      return;
    }
    if (!state.picker) {
      syncDelayedSkeleton(this._x!, 4, state.pickerLoading && state.pickerLoadingVisible);
      return;
    }
    if (!items.length) {
      if (state.route.q.trim()) {
        syncChildren(this._x!, [mkStateCard(
          doc, 'empty', 'No matching changes',
          'Clear the active search filter to view all changes in this bucket.',
          mkButton(doc, 'Clear filter', { variant: 'outline', action: 'clear-filter', onAction: () => cb.onQueryChange('') }),
        )]);
        return;
      }
      const bucket = PICKER_SCOPES.find((s) => s.id === state.pickerScope)?.label ?? 'this bucket';
      syncChildren(this._x!, [mkStateCard(
        doc, 'empty', `No changes in ${bucket}`,
        'Enter a change reference above (or run /diff <ref> from the omnibox) to open a diff.',
        state.picker.review_providers?.some((p) => p.caps?.list_changes)
          ? mkButton(doc, 'Check remote reviews', { variant: 'outline', onAction: () => cb.onRefreshPicker(true) })
          : undefined,
      )]);
      return;
    }
    const rows = items.map((it) => {
      const a = el(doc, 'a', 'df-picker-row');
      const sid = it.storeId?.trim();
      a.href = `/?view=diff&change=${encodeURIComponent(it.change_ref)}${sid ? `&store=${encodeURIComponent(sid)}` : ''}`;
      a.dataset['changeRef'] = it.change_ref;
      if (sid) a.dataset['storeId'] = sid;
      a.addEventListener('click', (ev) => {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
        ev.preventDefault();
        cb.onOpenChange(it.change_ref, sid ? { store: sid } : undefined);
      });
      const top = el(doc, 'div', 'df-picker-row-top');
      top.appendChild(el(doc, 'span', 'df-picker-title', it.title || it.change_ref));
      if (it.in_attention) top.appendChild(mkBadge(doc, 'Attention', 'accent'));
      top.appendChild(mkBadge(doc, it.state, it.state === 'landed' ? 'ok' : it.state === 'abandoned' ? 'neutral' : 'info', 'outline'));
      if (it.unresolved_count) top.appendChild(mkBadge(doc, `${it.unresolved_count} unresolved`, 'warn'));
      attachDiffSpaceBadge(doc, top, it, state.route.store);
      const meta = [
        shortChangeRef(it.change_ref), it.author, it.latest_rev ? `rev ${it.latest_rev}` : '',
        it.updated_at_ms ? formatRelativeTime(it.updated_at_ms, { now: state.nowMs, style: 'short' }) : '',
      ].filter(Boolean).join(' \u00b7 ');
      const sub = el(doc, 'div', 'df-picker-meta');
      sub.appendChild(el(doc, 'span', 'df-muted df-mono', meta));
      if (it.stats) sub.appendChild(mkDelta(doc, it.stats.added, it.stats.deleted));
      a.append(top, sub);
      return a;
    });
    const ae = doc.activeElement as HTMLElement | null;
    const focusRef = ae && this._x!.contains(ae) ? ae.dataset['changeRef'] : undefined;
    const focusStore = focusRef ? (ae!.dataset['storeId'] ?? '') : '';
    syncChildren(this._x!, rows);
    if (focusRef) {
      rows.find((r) => r.dataset['changeRef'] === focusRef && (r.dataset['storeId'] ?? '') === focusStore)?.focus({ preventScroll: true });
    }
  }
}
