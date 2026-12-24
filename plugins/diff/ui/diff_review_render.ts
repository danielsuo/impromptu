// plugins/diff/ui/diff_review_render.ts — Pure synchronous keyed DOM renderers for multi-party
// review bar/roster, anchored threads, inline composer, and Review (N) drawer (*_render.ts zone).

import type { ImpAvatar } from '@imp/components/avatar';
import type { BadgeTone } from '@imp/components/badge';
import type { ImpCheckbox } from '@imp/components/checkbox';
import type { ImpMarkdown } from '@imp/components/markdown';
import type { ImpSelect } from '@imp/components/select';
import type { ImpTextarea } from '@imp/components/textarea';
import { formatRelativeTime } from '@imp/core/format';
import { el, isSafeExternalUrl, mkBadge, mkButton, mkIcon, mkSelect, setAttr, setBoolAttr, setButtonLabel, setHidden, setText, syncChildren, syncSelect } from './diff_dom.js';
import {
  CHECK_META,
  KIND_META,
  PUBLISH_META,
  REQ_META,
  type ThreadIndex,
  type ThreadPlacement,
  VERDICT_META,
  driftBadge,
  formatAnchorLabel,
  hasReviewWriteCaps,
  isVerdictStale,
  previewTaskGroupCount,
} from './diff_model.js';
import type {
  ComposerCommentKind,
  DiffCallbacks,
  DiffCommentView,
  DiffComposerState,
  DiffDraft,
  DiffTaskInfo,
  DiffThread,
  DiffUiState,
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

  const pSec = el(doc, 'section', 'df-sheet-sec');
  pSec.appendChild(el(doc, 'h3', 'df-sec-title', `Participants (${rv.participants.length})`));
  for (const p of rv.participants) pSec.appendChild(renderParticipantChip(doc, p, curRev, true));
  nodes.push(pSec);

  if (rv.requirements.length) {
    const rSec = el(doc, 'section', 'df-sheet-sec');
    rSec.appendChild(el(doc, 'h3', 'df-sec-title', `Requirements (${rv.requirements.length})`));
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
    const cSec = el(doc, 'section', 'df-sheet-sec');
    cSec.appendChild(el(doc, 'h3', 'df-sec-title', `Checks & analyzers (${rv.checks.length})`));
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

function renderReplyRow(doc: Document, r: DiffCommentView, nowMs: number): HTMLElement {
  const row = el(doc, 'div', 'df-reply');
  row.dataset['replyId'] = r.id;
  const hd = el(doc, 'div', 'df-thread-head');
  hd.append(mkAvatar(doc, r.author.display_name), el(doc, 'span', 'df-author', r.author.display_name));
  const pm = PUBLISH_META[r.publish_state];
  if (r.publish_state !== 'published') hd.appendChild(mkBadge(doc, pm.label, pm.tone, 'outline'));
  if (r.created_at_ms > 0) hd.appendChild(el(doc, 'span', 'df-muted', formatRelativeTime(r.created_at_ms, { now: nowMs, style: 'short' })));
  const md = doc.createElement('imp-markdown') as ImpMarkdown;
  md.className = 'df-comment-body';
  md.src = r.body;
  row.append(hd, md);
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
  private readonly threads = new Map<string, ThreadRefs>();
  private readonly drafts = new Map<string, HTMLElement>();
  private composerEl: HTMLElement | null = null;
  private composerLabel: HTMLElement | null = null;
  private composerKind: ImpSelect | null = null;
  private composerTa: ImpTextarea | null = null;
  private composerSave: HTMLElement | null = null;
  private composerNow: HTMLElement | null = null;
  private composerKey = '';
  private drawerBuilt = false;
  private drawerList: HTMLElement | null = null;
  private drawerGroup: ImpSelect | null = null;
  private drawerMode: ImpSelect | null = null;
  private drawerNote: HTMLElement | null = null;
  private drawerErr: HTMLElement | null = null;
  private drawerStart: HTMLElement | null = null;
  private drawerSelectAll: HTMLElement | null = null;
  private readonly intentInputs = new Map<string, HTMLInputElement>();
  private readonly selectedRows = new Map<string, { row: HTMLElement; body: HTMLElement; inp: HTMLInputElement }>();

  syncThread(doc: Document, th: DiffThread, pl: ThreadPlacement, state: DiffUiState, cb: DiffCallbacks): HTMLElement {
    const c = th.root;
    let ref = this.threads.get(c.id);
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
      this.threads.set(c.id, ref);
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
    const sig = JSON.stringify([
      c.version, c.status, c.publish_state, c.body, pl.status, pl.origRev, canViewAtRev,
      c.remote_resolved_badge ?? false, c.resolution_ref?.to_rev ?? '',
      th.replies.map((r) => `${r.id}:${r.version}:${r.publish_state}`), taskSig,
    ]);

    setAttr(ref.root, 'data-status', c.status);
    setAttr(ref.root, 'data-drift', pl.status);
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
      setHidden(ref.extras, ex.length === 0);
      syncChildren(ref.extras, ex);

      setHidden(ref.replies, th.replies.length === 0);
      syncChildren(ref.replies, th.replies.map((r) => renderReplyRow(doc, r, state.nowMs)));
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
    let card = this.drafts.get(d.id);
    if (!card) {
      card = el(doc, 'div', 'df-draft-card');
      card.dataset['draftId'] = d.id;
      this.drafts.set(d.id, card);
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
    if (!this.composerEl) {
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
      this.composerEl = box; this.composerLabel = lbl; this.composerKind = kindSel;
      this.composerTa = ta; this.composerSave = save; this.composerNow = now;
    }
    setText(this.composerLabel!, comp.label);
    setAttr(this.composerEl, 'data-anchor-kind', comp.anchor.kind);
    syncSelect(this.composerKind!, KIND_OPTS, comp.kind);
    if (this.composerKey !== comp.key || this.composerTa!.value !== comp.body) {
      this.composerTa!.value = comp.body;
      this.composerKey = comp.key;
    }
    const empty = !comp.body.trim();
    setButtonLabel(this.composerSave!, comp.editingDraftId ? 'Update draft' : 'Add to review');
    setButtonLabel(this.composerNow!, comp.kind === 'action' ? 'Start work now' : 'Save now');
    setBoolAttr(this.composerSave!, 'disabled', empty || submitting);
    setBoolAttr(this.composerNow!, 'disabled', empty || submitting);
    return this.composerEl;
  }

  getComposerInput(): HTMLElement | null {
    return this.composerTa?.textareaElement ?? this.composerTa;
  }

  syncReviewDrawer(host: HTMLElement, state: DiffUiState, thIdx: ThreadIndex, cb: DiffCallbacks): void {
    const doc = host.ownerDocument;
    if (!this.drawerBuilt) {
      this.drawerBuilt = true;
      const top = el(doc, 'div', 'df-drawer-top');
      this.drawerSelectAll = mkButton(doc, 'Address unresolved', {
        variant: 'outline', action: 'select-unresolved', onAction: () => cb.onSelectAllUnresolved(),
      });
      top.appendChild(this.drawerSelectAll);
      this.drawerList = el(doc, 'div', 'df-drawer-list');
      const opts = el(doc, 'div', 'df-drawer-opts');
      this.drawerGroup = mkSelect(doc, 'Task grouping', 'review-grouping', (v) => {
        if (v === 'smart' || v === 'single_task' || v === 'per_comment') cb.onSetGrouping(v as SubmitGrouping);
      });
      this.drawerMode = mkSelect(doc, 'Dispatch mode', 'review-mode', (v) => {
        if (v === 'amend' || v === 'follow_up') cb.onSetSubmitMode(v as SubmitMode);
      });
      opts.append(this.drawerGroup, this.drawerMode);
      this.drawerNote = el(doc, 'p', 'df-muted');
      this.drawerErr = el(doc, 'p', 'df-err-text');
      this.drawerErr.hidden = true;
      const foot = el(doc, 'div', 'df-drawer-foot');
      this.drawerStart = mkButton(doc, 'Start work on 0 comments', {
        variant: 'primary', size: 'md', action: 'start-work', onAction: () => cb.onSubmitReview(),
      });
      foot.append(this.drawerStart);
      host.append(top, this.drawerList, opts, this.drawerNote, this.drawerErr, foot);
    }

    const unrN = thIdx.unresolved.length;
    setHidden(this.drawerSelectAll!, unrN === 0);
    setButtonLabel(this.drawerSelectAll!, `Address unresolved (${unrN})`);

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
      let entry = this.selectedRows.get(cid);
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
        this.intentInputs.set(cid, inp);
        row.append(hd, body, inp);
        entry = { row, body, inp };
        this.selectedRows.set(cid, entry);
      }
      setText(entry.body, th.root.body.slice(0, 240));
      if (entry.inp.value !== intent) entry.inp.value = intent;
      items.push(entry.row);
    }
    for (const k of this.selectedRows.keys()) {
      if (!keepIntents.has(k)) { this.selectedRows.delete(k); this.intentInputs.delete(k); }
    }
    if (!items.length) items.push(el(doc, 'p', 'df-muted', 'No drafts or selected comments yet. Press c on any hunk or select a thread.'));
    syncChildren(this.drawerList!, items);

    const mutable = state.snapshot?.mutable ?? false;
    syncSelect(this.drawerGroup!, GROUP_OPTS, state.grouping);
    syncSelect(this.drawerMode!, [
      { value: 'amend', label: mutable ? 'Amend change' : 'Amend (immutable)', disabled: !mutable },
      { value: 'follow_up', label: 'Follow-up task' },
    ], mutable ? state.submitMode : 'follow_up');

    const total = state.drafts.length + keepIntents.size;
    const actionCount = state.drafts.filter((d) => d.kind === 'action').length + keepIntents.size;
    const est = previewTaskGroupCount(actionCount, state.grouping, mutable ? state.submitMode : 'follow_up');
    setText(
      this.drawerNote!,
      actionCount > 0
        ? `Local action only (never publishes externally). Creates ~${est} linked task${est === 1 ? '' : 's'}.`
        : 'Local action only (never publishes externally). Questions and notes save without spawning tasks.',
    );
    setHidden(this.drawerErr!, !state.submitError);
    setText(this.drawerErr!, state.submitError ?? '');
    setButtonLabel(this.drawerStart!, state.submitting ? 'Starting work\u2026' : `Start work on ${total} comment${total === 1 ? '' : 's'}`);
    setBoolAttr(this.drawerStart!, 'disabled', total === 0 || state.submitting || state.offline);
    setBoolAttr(this.drawerStart!, 'loading', state.submitting);
  }

  prune(liveCommentIds: ReadonlySet<string>, liveDraftIds: ReadonlySet<string>): void {
    for (const k of this.threads.keys()) if (!liveCommentIds.has(k)) this.threads.delete(k);
    for (const k of this.drafts.keys()) if (!liveDraftIds.has(k)) this.drafts.delete(k);
  }
}
