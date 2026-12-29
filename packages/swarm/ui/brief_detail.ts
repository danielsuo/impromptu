// swarm.brief_detail — Lazy Brief split-detail pane + shared Brief card/DOM/CSS/route helpers.
// Excluded from index.js static closure; styles attach lazily via adoptedStyleSheets (+0 B cold CSS).

import { MISSING_VALUE, escapeApprovalText, formatDate, formatRelativeTime, isSafeUrl } from '@imp/core/format.js';
import { hasOpenOverlay, isElementInert, isElementVisible } from '@imp/core/focus.js';
import { computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { JsonObject } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory } from '@imp/core/widgets.js';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import {
  armDecisionMenuButton as armMenuBtn, buildDecisionSnoozePresets as buildSnoozePresets,
  createDecisionSnoozeMenu, defineDecisionCard, isCanonicalDecision, isDuplicateDecisionText,
  normalizeDecisionText, renderDecisionPacket, syncCanonicalDecisionHost, toggleDecisionSnoozeMenu,
} from '@imp/components/decision_card.js';
import { type IconName, type ImpIcon, defineIcon } from '@imp/components/icon.js';
import { type ImpMarkdown, defineMarkdown } from '@imp/components/markdown.js';
import '@imp/components/menu.js';
import type { ImpMenu } from '@imp/components/menu.js';
import { parseOptionalSourceView } from '@imp/components/omnibox_helpers.js';
import { attachStickySections, defineSection } from '@imp/components/section.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { createWorkingToasts } from '@imp/components/toast.js';
import type {
  BriefAction, BriefActionUiState, BriefController, BriefDecideItem, BriefDecideKind,
  BriefPlugins, BriefReplyRequest, BriefRouteTarget,
  BriefSnapshot, SwarmBriefMountOptions,
} from './brief.js';
import { focusOmniboxInput, observeParams } from './bus.js';
import { createDelayedLoader, resolveSwarmPartition, singleFlightGet, wipeSwarmAuth } from './channel_mute.js';
import { cleanPreviewText } from './mood.js';

const PROTO = new Set(['__proto__', 'constructor', 'prototype']);
const SRC_LABELS: Readonly<Record<string, string>> = Object.freeze({
  swarm: 'Chat', tasks: 'Tasks', flywheel: 'Flywheel', inbox: 'Inbox', diff: 'Diff', views: 'Views', models: 'Quota',
});

const KIND_META: Readonly<Record<BriefDecideKind, { readonly label: string; readonly tone: BadgeTone; readonly icon: IconName }>> = Object.freeze({
  approval: { label: 'Approve', tone: 'warn', icon: 'shield-alert' },
  decision: { label: 'Decision', tone: 'accent', icon: 'message-circle' },
  blocked: { label: 'Blocked', tone: 'danger', icon: 'alert-circle' },
  review: { label: 'Review', tone: 'info', icon: 'eye' },
  triage: { label: 'Triage', tone: 'neutral', icon: 'inbox' },
});

const isWaitingKind = (k: BriefDecideKind): boolean => k === 'approval' || k === 'decision' || k === 'review';

function partitionBriefDecide(items: readonly BriefDecideItem[]): {
  readonly waiting: readonly BriefDecideItem[];
  readonly attention: readonly BriefDecideItem[];
} {
  const waiting: BriefDecideItem[] = [], attention: BriefDecideItem[] = [];
  for (const it of items) (isWaitingKind(it.kind) ? waiting : attention).push(it);
  return { waiting, attention };
}

function orderBriefDecide(items: readonly BriefDecideItem[]): readonly BriefDecideItem[] {
  const { waiting, attention } = partitionBriefDecide(items);
  return [...waiting, ...attention];
}

const BRIEF_CSS = `@layer widgets{
.sb-root{display:flex;flex-direction:column;block-size:100%;inline-size:100%;min-inline-size:0;min-block-size:0;background:var(--imp-surface-2);color:var(--imp-fg);box-sizing:border-box;overflow:hidden;font-variant-numeric:tabular-nums lining-nums}
.sb-root.swarm-br{background:var(--imp-surface-1)}
.sb-root [hidden]{display:none}
.sb-root imp-badge{min-block-size:1.25rem;max-block-size:calc(1.5rem * var(--imp-text-scale,1));box-sizing:border-box;flex:none;color:var(--_fg)}
.sb-root imp-section>[data-part='panel']{min-inline-size:0}
.sb-root imp-section>[data-part='panel']>[data-part='body']{padding:0}
.sb-root imp-section>[data-part='header'] [data-part='trigger']{min-block-size:var(--imp-control-sm);padding:0 var(--imp-space-1);gap:var(--imp-space-1);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);letter-spacing:var(--imp-track-caps);text-transform:uppercase;color:var(--imp-fg-muted)}
.sb-root imp-section[sticky][open]>[data-part='header'],.sb-root .sb-h.imp-section-sticky-head{--_sticky-bg:var(--imp-surface-2)}
.sb-root.swarm-br imp-section[sticky][open]>[data-part='header']{--_sticky-bg:var(--imp-surface-1)}
.sb-root .sb-h.imp-section-sticky-head{margin-block:0;padding-block:var(--imp-space-1)}
.sb-root :is(imp-section[sticky][open]>[data-part='header'],.sb-h.imp-section-sticky-head)[data-imp-sticky-stuck='true']{border-block-end-color:var(--imp-border-subtle);border-radius:0}
.sb-sw{border-radius:var(--imp-radius-md);min-inline-size:0}
.sb-sw[data-swiping='true']>.sb-row{background-color:var(--imp-surface-2)}
.sb-sw[data-swiping='true']>.sb-row[data-selected='true']{background-color:var(--imp-state-selected)}
@media (forced-colors:active){.sb-root :is(imp-section[sticky][open]>[data-part='header'],.sb-h.imp-section-sticky-head){background-color:Canvas}.sb-root :is(imp-section[sticky][open]>[data-part='header'],.sb-h.imp-section-sticky-head)[data-imp-sticky-stuck='true']{border-block-end-color:CanvasText}.sb-sw[data-swiping='true']>.sb-row,.sb-sw[data-swiping='true']>.sb-row[data-selected='true']{background-color:Canvas}}
.sb-root .swarm-loading{display:flex;flex-direction:column;gap:var(--imp-space-2)}
.sb-root imp-skeleton{block-size:6rem}
.sb-bar{display:flex;align-items:center;gap:var(--imp-space-2);flex:none;min-inline-size:0;min-block-size:calc(2.25rem * var(--imp-density,1));padding:var(--imp-space-1) var(--imp-space-3);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle);box-sizing:border-box}
.sb-bar>imp-button,.sb-rf>imp-button{flex:none}
.sb-ell{min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.sb-scr{flex:1 1 0%;min-block-size:0;padding:var(--imp-space-2) var(--imp-space-3) calc(var(--imp-space-4) + var(--imp-reserve-bottom,0px));scroll-padding-block-start:calc(var(--_sticky-base,0px) + var(--_sticky-stack-h,0px) + var(--imp-space-1));overflow:hidden auto;overscroll-behavior-y:contain;box-sizing:border-box}
.swarm-br>.sb-scr{padding-block-start:var(--imp-space-1)}
.swarm-br>.sb-scr>:not(imp-section){margin-block-start:var(--imp-space-2)}
.sb-col{display:flex;flex-direction:column;min-inline-size:0}
.sb-g1{gap:var(--imp-space-1)}.sb-g2{gap:var(--imp-space-2)}
.sb-wrap{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-1);min-inline-size:0}
.sb-wrap>imp-button{min-inline-size:0;max-inline-size:100%}
.sb-meta{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.sb-ht{flex:1 1 0%;margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.sb-dt{margin:0;font-size:var(--imp-fs-md);font-weight:var(--imp-fw-semibold);line-height:1.35;color:var(--imp-fg);overflow-wrap:anywhere}
.sb-rf{display:flex;align-items:center;gap:var(--imp-space-1);min-inline-size:0}
.sb-sum,.sb-msg p{margin:0;font-size:var(--imp-fs-sm);line-height:1.45;overflow-wrap:anywhere}
.sb-msg{gap:var(--imp-space-1);padding-block:var(--imp-space-2);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle)}
.sb-msg[data-waiting='true']{padding-inline:var(--imp-space-2);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1)}
.sb-msg p{white-space:pre-wrap}
.sb-md{font-size:var(--imp-fs-sm);line-height:1.45}
.sb-dl{display:grid;grid-template-columns:minmax(5rem,auto) minmax(0,1fr);gap:var(--imp-space-1) var(--imp-space-3);margin:0;font-size:var(--imp-fs-xs);min-inline-size:0}
.sb-dl dt{color:var(--imp-fg-muted);font-weight:var(--imp-fw-medium);overflow-wrap:anywhere}
.sb-dl dd{margin:0;min-inline-size:0;overflow-wrap:anywhere}
.sb-code{font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);background:var(--imp-surface-3);padding-inline:var(--imp-space-1);border-radius:var(--imp-radius-xs);white-space:pre-wrap;overflow-wrap:anywhere;display:inline-block;max-inline-size:100%;box-sizing:border-box}
.sb-h{margin:var(--imp-space-1) 0 0;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);color:var(--imp-fg-muted)}
.sb-inp{flex:1 1 0%;min-inline-size:0;min-block-size:var(--imp-control-sm);padding-inline:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);color:var(--imp-fg);font:inherit;font-size:var(--imp-fs-sm);box-sizing:border-box}
.sb-link{color:var(--imp-accent);text-decoration:underline;overflow-wrap:anywhere}
.sb-root :is(.sb-inp,imp-button,[data-part='trigger']):focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
@media (any-pointer:coarse){
.sb-bar{min-block-size:var(--imp-touch-min);padding-block:0}
.sb-inp{min-block-size:var(--imp-touch-min)}
.swarm-br>.sb-scr{padding-block-start:0;gap:var(--imp-space-1)}
.sb-root imp-section>[data-part='header'] [data-part='trigger']{min-block-size:var(--imp-touch-min);padding-block:var(--imp-space-2) 0}
.sb-root imp-section>[data-part='header'][data-imp-sticky-stuck='true'] [data-part='trigger']{padding-block:0}
}
@media (max-width:768px){
.sb-bar,.sb-scr{padding-inline:var(--imp-space-2)}
}}`;

const styledDocs = new WeakSet<Document>();
function ensureBriefCss(doc: Document): void {
  defineBadge(); defineButton(); defineDecisionCard(); defineIcon(); defineMarkdown(); defineSection(); defineStateCard();
  if (styledDocs.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const s = new C(); s.replaceSync(BRIEF_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, s]; styledDocs.add(doc);
  } catch { /* shim */ }
}

const isArr = Array.isArray;
const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !isArr(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const safeApi = (p: string): boolean => p.startsWith('/api/') && !/[\r\n\\]/.test(p);

export function withStoreId(path: string, storeId: string): string {
  const s = storeId.trim();
  return !s || s === 'default' || /[?&]store_id=/.test(path) ? path : `${path}${path.includes('?') ? '&' : '?'}store_id=${encodeURIComponent(s)}`;
}

const VIEW_META: Readonly<Record<string, keyof BriefPlugins>> = Object.freeze({
  chat: 'swarm', brief: 'swarm', agents: 'swarm', tasks: 'tasks',
  flywheel: 'flywheel', diff: 'diff', views: 'views', quota: 'models',
});

export function parseBriefRoute(route: string, plugins?: BriefPlugins): BriefRouteTarget | null {
  if (!isStr(route)) return null;
  const raw = route.trim();
  if (!raw.startsWith('/?') || /[\r\n\\]/.test(raw)) return null;
  const sp = new URLSearchParams(raw.slice(2));
  const view = (sp.get('view') ?? '').trim().toLowerCase();
  if (!/^[a-z][a-z0-9_-]{0,31}$/.test(view) || PROTO.has(view)) return null;
  const pk = Object.hasOwn(VIEW_META, view) ? VIEW_META[view] : undefined;
  if (plugins && !(pk && plugins[pk])) return null;
  const label = view[0]!.toUpperCase() + view.slice(1);
  const params: Record<string, string> = {};
  sp.forEach((v, k) => { if (k !== 'view' && k !== 'replace' && !PROTO.has(k)) params[k] = v; });
  return { view, params, label };
}

export { buildSnoozePresets };

const normAtts = (raw: unknown): JsonObject[] => !isArr(raw) ? [] : raw.flatMap((x) => {
  if (!isRec(x) || !isStr(x['blobId']) || !x['blobId'].trim()) return [];
  const o: Record<string, string | number> = { blobId: x['blobId'].trim(), name: isStr(x['name']) ? x['name'].trim() : '', mime: isStr(x['mime']) ? x['mime'].trim() : '' };
  for (const k of ['size', 'width', 'height']) if (isNum(x[k])) o[k] = x[k];
  return [o];
});

export function buildBriefReplyRequest(
  item: BriefDecideItem,
  rawBody: string,
  opts: { readonly mentions?: readonly string[]; readonly attachments?: unknown; readonly sourceView?: string } = {},
): BriefReplyRequest {
  const body = rawBody.trim(), sv = parseOptionalSourceView(opts.sourceView) ?? 'brief';
  const to = (opts.mentions ?? []).map((m) => m.trim()).filter(Boolean);
  const atts = normAtts(opts.attachments);
  const full = atts.length ? `${body}\n${atts.map((a) => `[${a['name'] || a['blobId']}]`).join(' ')}`.trim() : body;
  const mkRep = (resolves: boolean, th?: string, nid?: string, ch?: string, sendSv = true, method = 'POST'): BriefReplyRequest => ({
    method, path: '/api/reply', resolves,
    body: {
      body, ...(th ? { thread_id: th } : {}), ...(nid ? { node_id: nid } : {}), ...(ch ? { channel: ch } : {}),
      ...(sendSv ? { source_view: sv } : {}), ...(to.length ? { to } : {}), ...(atts.length ? { attachments: atts } : {}),
    },
  });
  const rt = item.reply_target, lk = item.links ?? {};
  if (rt && safeApi(rt.path)) {
    const m = rt.method.toUpperCase();
    if (rt.path === '/api/reply') return mkRep(true, rt.thread_id, rt.node_id, rt.channel, !!rt.source_view, m);
    const cw = rt.path.startsWith('/api/nodes/') && rt.path.endsWith('/reply') ? item.actions.find((a) => a.id === 'clear_wait') : undefined;
    return { method: m, path: rt.path, body: { [rt.field]: full, ...(rt.source_view ? { source_view: sv } : {}) }, resolves: true, ...(cw ? { clearWait: cw } : {}) };
  }
  if (lk.task_id && (!lk.thread_id || item.kind === 'blocked' || item.kind === 'review')) {
    return { method: 'PATCH', path: `/api/tasks/${encodeURIComponent(lk.task_id)}`, body: { reply: full, source_view: sv }, resolves: false };
  }
  if (lk.thread_id) return mkRep(false, lk.thread_id, lk.task_id || lk.inbox_id || lk.node_id, lk.channel);
  return mkRep(false, undefined, lk.node_id || lk.inbox_id || lk.binding_id, lk.channel || 'main');
}

function mkEl<T extends HTMLElement = HTMLDivElement>(doc: Document, tag: string, cls = '', part = '', hid = false): T {
  const e = doc.createElement(tag) as T;
  if (cls) e.className = cls;
  if (part) e.dataset['part'] = part;
  if (hid) e.hidden = true;
  return e;
}
const onAct = (e: EventTarget, fn: () => void, signal: AbortSignal): void => e.addEventListener('imp-action', fn, { signal });
const setText = (e: Node, s: string): void => { if (e.textContent !== s) e.textContent = s; };
const relTime = (ms: number, nowMs: number): string => isNum(ms) && ms > 0 ? formatRelativeTime(ms, { now: nowMs, style: 'narrow' }) : MISSING_VALUE;
const mkBadge = (doc: Document, tone: BadgeTone = 'neutral', slot?: string): ImpBadge => {
  const b = mkEl<ImpBadge>(doc, 'imp-badge'); b.size = 'sm'; b.tone = tone; if (slot) b.dataset['slot'] = slot; return b;
};

function mkBtn(
  doc: Document, variant: ImpButton['variant'], action: string,
  o: { readonly label?: string; readonly icon?: IconName; readonly iconOnly?: boolean; readonly aria?: string; readonly cls?: string } = {},
): { readonly btn: ImpButton; readonly lbl: HTMLSpanElement | null; readonly ic: ImpIcon | null } {
  const btn = mkEl<ImpButton>(doc, 'imp-button', o.cls);
  btn.size = 'sm'; btn.variant = variant; btn.dataset['action'] = action;
  if (o.iconOnly) btn.iconOnly = true;
  if (o.aria) btn.setAttribute('aria-label', o.aria);
  const ic = o.icon ? mkEl<ImpIcon>(doc, 'imp-icon') : null;
  if (ic) { ic.name = o.icon!; ic.size = 'sm'; btn.appendChild(ic); }
  const lbl = o.label !== undefined ? mkEl<HTMLSpanElement>(doc, 'span', 'sb-ell') : null;
  if (lbl) { lbl.textContent = o.label!; btn.appendChild(lbl); }
  return { btn, lbl, ic };
}

const mkSnoozeMenu = (doc: Document, part: string, sig: AbortSignal, aria?: string): ImpMenu =>
  createDecisionSnoozeMenu<ImpMenu>(doc, part, sig, aria);
const toggleSnoozeMenu = (menu: ImpMenu, anchor: HTMLElement, ctl: BriefController, item: BriefDecideItem): void =>
  toggleDecisionSnoozeMenu(menu, anchor, ctl.now(), (u, l) => { void ctl.snooze(item, u, l); });

const navBrief = (ctx: WidgetContext, args: Readonly<Record<string, unknown>>): void => {
  void Promise.resolve(untrack(() => ctx.dispatch('workbench.navigate', args as JsonObject))).catch(() => {});
};
const goRoute = (ctx: WidgetContext, snap: BriefSnapshot | null, route: string, fb?: () => void): void => {
  const rt = snap ? parseBriefRoute(route, snap.plugins) : null;
  if (rt) navBrief(ctx, { view: rt.view, ...rt.params }); else fb?.();
};
export interface BriefLocalActionDone { readonly untilMs: number; readonly rev: string }

export function briefActionResolves(a: BriefAction): boolean {
  return typeof a.resolves === 'boolean' ? a.resolves
    : a.id !== 'nudge' && a.id !== 'ask_question' && a.id !== 'run' && (a.id !== 'kick_train' || (isRec(a.body) && isNum(a.body['override_culprit_rev'])));
}

const mkSt = (state: BriefActionUiState['state'], label: string, disabled = false, busy = false, note = ''): BriefActionUiState =>
  ({ state, label, disabled, busy, note });

function resolveBriefActionUiState(
  item: BriefDecideItem, a: BriefAction, busyLabel: string | undefined, local: BriefLocalActionDone | undefined, nowMs: number,
): BriefActionUiState {
  if (busyLabel) return mkSt('busy', busyLabel, true, true);
  if (briefActionResolves(a)) return mkSt('idle', a.label);
  const det = isRec(item.detail) ? item.detail : null, loc = local && local.untilMs > nowMs ? local : undefined, id = a.id;
  const num = (k: string): number => det && isNum(det[k]) ? det[k] : 0;
  if (id === 'nudge') {
    const u = Math.max(num('nudge_cooldown_until_ms'), loc?.untilMs ?? 0);
    if (u > nowMs) return mkSt('cooldown', 'Pinged', true, false, `Pinged (~${Math.max(1, Math.ceil((u - nowMs) / 60_000))}m).`);
  } else if (id === 'kick_train') {
    if (det?.['active_prep']) return mkSt('queued', 'Checking\u2026', true, true, 'Checking.');
    const k = num('kick_requested_at_ms');
    if ((k > 0 && k >= num('updated_at_ms') && nowMs - k < 120_000) || loc) return mkSt('queued', 'Check queued', true, false, 'Check queued.');
  } else if (id === 'run' && loc?.rev === item.revision) return mkSt('queued', 'Re-running\u2026', true, false, 'Re-run queued.');
  return mkSt('idle', a.label);
}

function applyBriefActionBtnState(
  btn: ImpButton, lbl: HTMLSpanElement, st: BriefActionUiState | null, baseLabel: string, fallbackHint: string,
): string {
  const idle = !st || st.state === 'idle', text = idle ? baseLabel : st.label, h = st?.note || fallbackHint;
  setText(lbl, text); btn.disabled = !!st?.disabled; btn.title = h || text;
  if (h) btn.setAttribute('aria-description', h); else btn.removeAttribute('aria-description');
  if (idle) delete btn.dataset['actionState']; else btn.dataset['actionState'] = st.state;
  return text;
}

function invokeBriefAction(
  ctl: BriefController, ctx: WidgetContext, _doc: Document, snap: BriefSnapshot,
  item: BriefDecideItem, act: BriefAction, openItem: (id: string, fb: boolean) => void,
): void {
  if (act.door === 'read' || act.method.toUpperCase() === 'GET') return goRoute(ctx, snap, act.path || item.route, () => openItem(item.id, false));
  if (act.requires_input) { openItem(item.id, act.id === 'reply'); return; }
  void ctl.runAction(item, act);
}

function syncKeyed<I, E>(
  map: Map<string, E>, parent: HTMLElement, items: readonly I[], keyOf: (x: I) => string,
  mk: (x: I) => E, upd: (e: E, x: I) => HTMLElement, drop?: (e: E) => void,
): void {
  const keep = new Set<string>(), els = items.map((x) => {
    const k = keyOf(x); keep.add(k);
    let e = map.get(k); if (!e) map.set(k, (e = mk(x)));
    return upd(e, x);
  });
  for (const [k, e] of map) if (!keep.has(k)) { drop?.(e); map.delete(k); }
  for (let i = 0; i < els.length; i++) if (parent.children[i] !== els[i]) parent.insertBefore(els[i]!, parent.children[i] ?? null);
  while (parent.children.length > els.length) parent.lastElementChild!.remove();
}

export interface ResolvedBriefCard {
  readonly kindLabel: string;
  readonly kindTone: BadgeTone;
  readonly blocksLanding: boolean;
  readonly sourceLabel: string;
  readonly originTitle: string;
  readonly requestedBy: string;
  readonly title: string;
  readonly why: string;
  readonly question: string;
  readonly recommendation: string;
  readonly downsides: string;
  readonly options: readonly string[];
  readonly promptLabel: 'Decide:' | 'Fix:' | '';
  readonly prompt: string;
  readonly auxLabel: 'Options:' | 'Recommended:' | 'Trade-off:' | '';
  readonly aux: string;
  readonly actionHint: string;
  readonly isApproval: boolean;
}

const DOT = ' \u00b7 ';
const SKIP = new Set('decision,inbox,latest_message,external_url,version,updated_at_ms,kick_requested_at_ms,last_nudged_at_ms,nudge_cooldown_until_ms,active_prep'.split(','));
const TRIAGE_SKIP = new Set([...SKIP, ...'id,action_path,expected_revision,title,ask,context,updated_at'.split(',')]);
const TRIAGE_CTX: readonly (readonly [string, string])[] = [
  ['recommendation', 'Recommendation'], ['downsides', 'Downsides'], ['caveat', 'Caveat'],
  ['scope_label', 'Scope'], ['detail', 'Details'], ['accept_hint', 'If accepted'], ['reject_hint', 'If rejected'],
];
const CODE = new Set(['command', 'target', 'change_ref', 'fingerprint', 'suite_id']);
const str = (v: unknown): string => isStr(v) ? v : '';
const tstr = (r: Readonly<Record<string, unknown>> | null | undefined, k: string): string => r ? str(r[k]).trim() : '';
const normCmp = normalizeDecisionText;
const sameOrSub = (cand: string, shown: string): boolean => isDuplicateDecisionText(cand, shown, false);
const sameExact = (cand: string, shown: string): boolean => isDuplicateDecisionText(cand, shown, true);

function cleanCardText(raw: string, isApproval: boolean): string {
  const t = raw.trim();
  if (!t) return '';
  if (isApproval) return escapeApprovalText(t);
  const noMention = t.replace(/^(?:@[a-z0-9._:-]+[\s,:-]+)+/i, '').trim() || t;
  return cleanPreviewText(noMention, noMention.length + 1) || noMention;
}

export function shouldShowBriefSummary(summary: string, rc: ResolvedBriefCard): boolean {
  const cleanSum = cleanCardText(summary, rc.isApproval);
  if (!cleanSum) return false;
  if (rc.isApproval) return !sameOrSub(cleanSum, rc.title) && !sameOrSub(cleanSum, rc.why);
  const stripped = cleanSum.replace(/(?:\.{3}|\u2026)+\s*$/, '').trim();
  const probe = stripped || cleanSum;
  return !sameOrSub(probe, rc.title) && !sameOrSub(probe, rc.why) && !sameOrSub(probe, rc.question);
}

export function resolveBriefCard(d: BriefDecideItem): ResolvedBriefCard {
  const isApproval = d.kind === 'approval', cc = (s: string): string => cleanCardText(s, isApproval);
  const c = isRec(d.card) ? d.card : null, det = isRec(d.detail) ? d.detail : null;
  const tctx = d.kind === 'triage' && det && isRec(det['context']) ? det['context'] : null;
  const ddec = det && isRec(det['decision']) ? det['decision'] : null;
  const dinb = det && isRec(det['inbox']) ? det['inbox'] : null;
  const gate = tstr(det, 'gate').toLowerCase();
  const blocksLanding = typeof c?.['blocks_landing'] === 'boolean'
    ? c['blocks_landing']
    : (d.kind === 'blocked' ? !(gate === 'triage' || gate === 'advisory') : d.kind === 'triage' ? false : d.blocks_count > 0);
  const km = KIND_META[d.kind] ?? KIND_META.decision;
  const kindLabel = cc(tstr(c, 'kind_label') || tstr(tctx, 'kind_label') || (d.kind === 'blocked' && !blocksLanding ? 'Health check' : km.label)) || km.label;
  const kindTone: BadgeTone = d.kind === 'blocked' ? (blocksLanding ? 'danger' : 'warn') : km.tone;
  const ch = str(d.links?.channel).trim().replace(/^#/, '');
  const sourceLabel = cc(tstr(c, 'source_label') || tstr(tctx, 'source_label') || (ch ? `#${ch}` : (SRC_LABELS[d.source] ?? d.source.trim())));
  const requestedBy = cc(tstr(c, 'requested_by') || tstr(dinb, 'requester') || tstr(dinb, 'author'));
  const title = (isCanonicalDecision(d.decision) && d.decision.headline.trim()) || cc(d.title) || d.id;
  const rawOrigin = cc(tstr(c, 'origin_title')), originTitle = rawOrigin && !sameOrSub(rawOrigin, title) ? rawOrigin : '';
  const rawWhy = cc(tstr(c, 'why_it_matters') || tstr(tctx, 'why_it_matters') || tstr(ddec, 'why_blocked') || tstr(ddec, 'why_it_matters') || tstr(ddec, 'context') || tstr(dinb, 'reason') || d.summary);
  const why = rawWhy && !sameOrSub(rawWhy, title) ? rawWhy : '';
  const rawQ = cc(tstr(c, 'question') || tstr(ddec, 'question') || tstr(ddec, 'prompt') || tstr(dinb, 'prompt') || tstr(dinb, 'question'));
  const question = rawQ && !sameOrSub(rawQ, title) && !sameOrSub(rawQ, why) ? rawQ : '';
  const rawRec = cc(tstr(c, 'recommendation') || tstr(tctx, 'recommendation') || tstr(ddec, 'recommendation') || str(d.default_option));
  const recommendation = rawRec && !sameExact(rawRec, title) && !sameExact(rawRec, why) ? rawRec : '';
  const rawDown = cc(tstr(c, 'downsides') || tstr(tctx, 'downsides'));
  const downsides = rawDown && !sameOrSub(rawDown, title) && !sameOrSub(rawDown, why) ? rawDown : '';
  const cleanOpt = (o: string): string => isApproval ? escapeApprovalText(o.trim()) : o.replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim();
  const options = (d.options ?? []).map(cleanOpt).filter(Boolean);
  const actionHint = cc(tstr(c, 'action_hint'));

  let promptLabel: ResolvedBriefCard['promptLabel'] = '';
  let prompt = '';
  if (question) {
    promptLabel = 'Decide:'; prompt = question;
  } else if (recommendation && (d.kind === 'triage' || d.kind === 'blocked')) {
    promptLabel = 'Fix:'; prompt = recommendation;
  }

  let auxLabel: ResolvedBriefCard['auxLabel'] = '';
  let aux = '';
  if (options.length) {
    auxLabel = 'Options:';
    const recNorm = recommendation ? normCmp(recommendation) : '';
    const rawDef = str(d.default_option), defNorm = normCmp(cleanOpt(rawDef));
    const recIdx = recNorm ? options.findIndex((o) => normCmp(o) === recNorm || normCmp(cleanCardText(o, isApproval)) === recNorm) : -1;
    const defIdx = recIdx < 0 && defNorm ? options.findIndex((o) => normCmp(o) === defNorm) : -1;
    const pickIdx = recIdx >= 0 ? recIdx : defIdx;
    const ordered = pickIdx > 0
      ? [options[pickIdx]!, ...options.slice(0, pickIdx), ...options.slice(pickIdx + 1)]
      : options;
    const shown = ordered.slice(0, 4).map((o, i) => (i === 0 && pickIdx >= 0 && options.length > 1 ? `${o} (rec)` : o));
    const tail = ordered.length > 4 ? ` (+${ordered.length - 4})` : '';
    const recIsDef = defIdx >= 0 && recNorm === normCmp(cleanCardText(rawDef, isApproval));
    const extraRec = recommendation && recIdx < 0 && !recIsDef ? ` \u00b7 rec: ${recommendation}` : '';
    aux = `${shown.join(' / ')}${tail}${extraRec}`;
  } else if (promptLabel !== 'Fix:' && recommendation && !sameExact(recommendation, prompt)) {
    auxLabel = 'Recommended:'; aux = recommendation;
  } else if (downsides && !sameOrSub(downsides, prompt)) {
    auxLabel = 'Trade-off:'; aux = downsides;
  }

  return {
    kindLabel, kindTone, blocksLanding, sourceLabel, originTitle, requestedBy,
    title, why, question, recommendation, downsides, options,
    promptLabel, prompt, auxLabel, aux, actionHint, isApproval,
  };
}

const isOptAct = (a: BriefAction): boolean => a.id.startsWith('option:');

const resolveItem = (s: BriefSnapshot, id: string): BriefDecideItem | null => s.decide.find((x) => x.id === id) ?? null;
const detailKey = (d: BriefDecideItem): string =>
  JSON.stringify([d.id, d.revision, d.card, d.decision, ...(d.kind === 'triage' ? [d.title, d.summary, d.detail?.['context']] : [])]);

export function resolveDetailKey(s: BriefSnapshot, id: string): string {
  const d = resolveItem(s, id);
  return d ? detailKey(d) : '';
}

const fmtVal = (v: unknown): string | null => {
  if (isStr(v)) return v.trim() || null;
  if (isNum(v)) return String(v);
  if (typeof v === 'boolean') return v ? 'Yes' : 'No';
  if (isArr(v)) {
    const p = v.map((x) => isStr(x) ? x.trim() : isNum(x) ? String(x) : '').filter(Boolean);
    return p.length ? p.slice(0, 8).join(', ') : null;
  }
  return null;
};

function addKv(doc: Document, dl: HTMLElement, lbl: string, val: string, code = false): void {
  const dt = mkEl(doc, 'dt'), dd = mkEl(doc, 'dd'); dt.textContent = lbl;
  if (code) { const c = mkEl(doc, 'code', 'sb-code'); c.textContent = val; dd.appendChild(c); } else dd.textContent = val;
  dl.append(dt, dd);
}

function addTriageCtx(doc: Document, dl: HTMLElement, c: Readonly<Record<string, unknown>>, sumText: string): void {
  const meta = ['kind_label', 'source_label', 'severity'].map((k) => tstr(c, k)).filter(Boolean);
  if (meta.length) addKv(doc, dl, 'Type', meta.join(DOT));
  const cSum = tstr(c, 'summary'), why = tstr(c, 'why_it_matters');
  if (cSum && !sameExact(cSum, sumText)) addKv(doc, dl, 'Summary', cSum);
  if (why) addKv(doc, dl, 'Why it matters', why);
  if (isArr(c['findings'])) {
    const fs = c['findings'].flatMap((f) => {
      if (!isRec(f)) return [];
      const sm = tstr(f, 'summary'), lo = tstr(f, 'location'), de = tstr(f, 'detail');
      const ln = [sm, lo && `(${lo})`, de && `\u2014 ${de}`].filter(Boolean).join(' ');
      return ln ? [ln] : [];
    });
    if (fs.length) {
      const shown = fs.slice(0, 8), total = isNum(c['finding_count']) && c['finding_count'] > fs.length ? c['finding_count'] : fs.length;
      const n = total > shown.length ? `${shown.length}/${total}` : String(shown.length);
      const dt = mkEl(doc, 'dt'), dd = mkEl(doc, 'dd'); dt.textContent = `Findings (${n})`;
      for (const ln of shown) { const r = mkEl(doc, 'div'); r.textContent = ln; dd.appendChild(r); }
      dl.append(dt, dd);
    }
  }
  for (const [k, lbl] of TRIAGE_CTX) { const v = tstr(c, k); if (v) addKv(doc, dl, lbl, v); }
}

/** True for non-decision task items delegated directly to the canonical Tasks WorkDrawer. */
export function isBriefTaskOnlyItem(d: BriefDecideItem): boolean {
  const tid = str(d.links?.task_id).trim();
  return !isCanonicalDecision(d.decision) && (d.kind === 'blocked' || d.kind === 'review')
    && (d.source === 'tasks' || d.id.startsWith(`${d.kind}:task:`))
    && !tid.includes('..') && /^[a-z0-9][\w.:@/-]{0,191}$/i.test(tid);
}

export function buildDecideDl(doc: Document, d: BriefDecideItem): HTMLDListElement {
  const dl = mkEl<HTMLDListElement>(doc, 'dl', 'sb-dl'), det = d.detail;
  if (!isRec(det) || isBriefTaskOnlyItem(d) || isCanonicalDecision(d.decision)) return dl;
  if (isRec(det['inbox'])) addRec(doc, dl, det['inbox'], new Set(['id', 'version']));
  if (d.kind === 'triage' && isRec(det['context'])) addTriageCtx(doc, dl, det['context'], d.summary);
  if (d.kind === 'approval' || d.kind === 'triage' || !d.links?.task_id) addRec(doc, dl, det, d.kind === 'triage' ? TRIAGE_SKIP : SKIP);
  return dl;
}

function addRec(doc: Document, dl: HTMLElement, rec: Readonly<Record<string, unknown>>, skip: ReadonlySet<string>): void {
  for (const [k, v] of Object.entries(rec)) {
    if (skip.has(k)) continue;
    const s = fmtVal(v);
    if (s) addKv(doc, dl, k.replace(/_/g, ' ').replace(/^[a-z]/, (c) => c.toUpperCase()), s, CODE.has(k));
  }
  const ext = str(rec['external_url']);
  if (ext.startsWith('https://') && isSafeUrl(ext)) {
    const dt = mkEl(doc, 'dt'), dd = mkEl(doc, 'dd'), a = mkEl<HTMLAnchorElement>(doc, 'a', 'sb-link');
    dt.textContent = 'External link'; a.href = ext; a.target = '_blank'; a.rel = 'noopener noreferrer'; a.textContent = ext;
    dd.appendChild(a); dl.append(dt, dd);
  }
}

interface Msg { readonly id: string; readonly author: string; readonly body: string; readonly atMs: number }

function parseMsg(raw: unknown): Msg | null {
  if (!isRec(raw)) return null;
  const b = isRec(raw['body']) ? raw['body'] : raw;
  const body = (str(b['body']) || str(b['text']) || str(b['message'])).trim();
  if (!body) return null;
  return {
    id: str(raw['id']),
    author: str(raw['owner']) || str(b['author']) || str(b['from']) || 'unknown',
    body,
    atMs: isNum(b['created_at']) ? b['created_at'] : (isNum(raw['updated_at']) ? raw['updated_at'] : 0),
  };
}

/** Parses a `/api/feed?thread_root_id=...` payload into up to 12 most recent messages, newest first. */
export function parseBriefThreadFeed(raw: unknown): readonly Msg[] {
  if (!isRec(raw)) return [];
  const root = parseMsg(raw['root']), out = root ? [root] : [];
  if (isArr(raw['replies'])) for (const r of raw['replies']) { const m = parseMsg(r); if (m && m.id !== root?.id) out.push(m); }
  return out.slice(-12).reverse();
}

const pendingReplyFocus = new WeakMap<Document, { id: string; draft: string; tryFocus?: (id: string, draft: string) => boolean }>();
function requestDetailReplyFocus(doc: Document, id: string, draft = ''): void {
  const slot = pendingReplyFocus.get(doc) ?? { id: '', draft: '' };
  slot.id = id;
  slot.draft = draft.trim() ? draft : '';
  pendingReplyFocus.set(doc, slot);
  if (slot.tryFocus?.(id, slot.draft)) { slot.id = ''; slot.draft = ''; }
}

type CtlAcq = (doc: Document, ctx: WidgetContext, o?: SwarmBriefMountOptions) => BriefController;
let ctlAcq: CtlAcq | null = null;
const setBriefCtlAcquirer = (fn: CtlAcq): void => { ctlAcq = fn; };

const syncCanon = (
  doc: Document, host: HTMLElement, d: BriefDecideItem, ctl: BriefController, menu: ImpMenu,
  sig: AbortSignal, nowMs: number, requestedBy: string, beforeSnooze?: () => void,
): boolean => syncCanonicalDecisionHost(doc, host, d.decision, {
  hideHeadline: true, requestedBy, snoozeMenuId: menu.id, signal: sig,
  actions: d.actions, detail: d.detail,
  formatTime: (ms) => relTime(ms, nowMs),
  onAction: (sp) => ctl.runAction(d, sp),
  onSnooze: (an) => { beforeSnooze?.(); toggleSnoozeMenu(menu, an, ctl, d); },
});

export const _b = [
  KIND_META, isWaitingKind, partitionBriefDecide, orderBriefDecide, resolveBriefCard,
  ensureBriefCss, isRec, isStr, isNum, isArr, safeApi, normAtts, mkEl, onAct, setText, relTime,
  mkBadge, mkBtn, mkSnoozeMenu, armMenuBtn, toggleSnoozeMenu, navBrief, resolveBriefActionUiState,
  applyBriefActionBtnState, invokeBriefAction, syncKeyed, cleanCardText, isOptAct,
  requestDetailReplyFocus, setBriefCtlAcquirer, syncCanon, goRoute, formatDate,
] as const;

export function createSwarmBriefDetailFactory(opts: SwarmBriefMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void | Promise<void> => {
    const sig = ctx.signal; if (sig.aborted) return;
    const doc = root.ownerDocument;
    if (ctlAcq) return mountDetail(root, ctx, ctlAcq(doc, ctx, opts));
    return import('./brief.js').then((m) => { if (!sig.aborted) mountDetail(root, ctx, m.acquireBriefController(doc, ctx, opts)); });
  };
}

function mountDetail(root: HTMLElement, ctx: WidgetContext, ctl: BriefController): void {
  const sig = ctx.signal, doc = root.ownerDocument; ensureBriefCss(doc);
  const params = observeParams(ctx);
  const idSig = computed(() => str(params.value['item']).trim());
  const toasts = createWorkingToasts(doc, sig);

  const wrap = mkEl(doc, 'aside', 'sb-root swarm-brd');
  wrap.dataset['widget'] = 'swarm.brief_detail'; wrap.setAttribute('aria-label', 'Brief item details');
  const head = mkEl(doc, 'header', 'sb-bar', 'detail-header');
  const badge = mkBadge(doc); badge.hidden = true;
  const titleEl = mkEl(doc, 'h2', 'sb-ht sb-ell'); titleEl.textContent = 'Item';
  const openB = mkBtn(doc, 'ghost', 'open-in-view', { label: 'Open', icon: 'external-link' }); openB.btn.hidden = true;
  const closeB = mkBtn(doc, 'ghost', 'close-brief-detail', { icon: 'x', iconOnly: true, aria: 'Close item details' }).btn;
  let curRt: { view: string; params: Readonly<Record<string, string>> } | null = null;
  onAct(openB.btn, () => { if (curRt) navBrief(ctx, { view: curRt.view, ...curRt.params }); }, sig);
  onAct(closeB, () => navBrief(ctx, { view: 'brief', item: '' }), sig);
  head.append(badge, titleEl, openB.btn, closeB);

  const scroll = mkEl(doc, 'div', 'sb-col sb-g2 sb-scr', 'detail-scroll');
  const loader = createDelayedLoader(doc, 3, false, sig, wrap);
  const empty = mkEl<ImpStateCard>(doc, 'imp-state-card', '', 'detail-empty', true); empty.kind = 'empty';
  const body = mkEl(doc, 'div', 'sb-col sb-g2', 'detail-body', true);
  const fullTitle = mkEl(doc, 'h3', 'sb-dt', 'detail-title');
  const meta = mkEl(doc, 'div', 'sb-meta', 'detail-meta');
  const sum = mkEl(doc, 'p', 'sb-sum', 'detail-summary', true);
  const cDec = mkEl(doc, 'div', 'imp-decision-card-body', 'canonical-decision', true);
  cDec.dataset['embedded'] = 'true';
  const pkt = mkEl(doc, 'div', 'imp-decision-card-packet', 'detail-packet', true);
  const acts = mkEl(doc, 'div', 'sb-wrap', 'detail-actions', true);
  const optChips = mkEl(doc, 'div', 'sb-wrap', 'option-chips', true);

  const chForm = mkEl<HTMLFormElement>(doc, 'form', 'sb-wrap', 'changes-form', true);
  const chInp = mkEl<HTMLInputElement>(doc, 'input', 'sb-inp');
  chInp.type = 'text'; chInp.placeholder = 'Describe requested changes\u2026'; chInp.setAttribute('aria-label', 'Change request comment');
  const chSend = mkBtn(doc, 'primary', 'submit-changes', { label: 'Send' }).btn;
  const chCancel = mkBtn(doc, 'ghost', 'cancel-changes', { label: 'Cancel' }).btn;
  chForm.append(chInp, chSend, chCancel);
  const chDrafts = new Map<string, string>();
  let pend: { it: BriefDecideItem; a: BriefAction } | null = null, chOpenId = '', curId = '';
  chInp.addEventListener('input', () => {
    if (!pend) return;
    if (chInp.value) chDrafts.set(pend.it.id, chInp.value); else chDrafts.delete(pend.it.id);
  }, { signal: sig });
  const submitCh = (): void => {
    const comment = chInp.value.trim(); if (!pend || !comment) return;
    const { it, a } = pend, advId = ctl.pickNextId(it.id);
    chDrafts.set(it.id, chInp.value); chForm.hidden = true; chOpenId = '';
    void ctl.runAction(it, { ...a, requires_input: false, body: { ...(a.body ?? {}), comment } }).then((ok) => {
      if (ok) { chDrafts.delete(it.id); if (idSig.peek() === it.id) chInp.value = ''; return; }
      if (sig.aborted || !ctl.projected.peek() || !chDrafts.has(it.id)) return;
      const curNow = idSig.peek();
      if (curNow === it.id) {
        const cur = ctl.projected.peek()?.decide.find((x) => x.id === it.id);
        const rc = cur?.actions.find((x) => x.id === 'request_changes' && x.requires_input);
        if (cur && rc) { pend = { it: cur, a: rc }; chInp.value = chDrafts.get(it.id)!; chForm.hidden = false; chOpenId = it.id; chInp.focus({ preventScroll: true }); }
      } else if (curNow === advId && (!params.peek()['view'] || params.peek()['view'] === 'brief')) {
        navBrief(ctx, { view: 'brief', item: it.id, replace: true });
      }
    });
  };
  chForm.addEventListener('submit', (e) => { e.preventDefault(); submitCh(); }, { signal: sig });
  onAct(chSend, submitCh, sig);
  onAct(chCancel, () => { chForm.hidden = true; chOpenId = ''; chInp.value = ''; if (pend) chDrafts.delete(pend.it.id); }, sig);

  const repForm = mkEl<HTMLFormElement>(doc, 'form', 'sb-rf', 'reply-form', true);
  const repInp = mkEl<HTMLInputElement>(doc, 'input', 'sb-inp', 'reply-input');
  repInp.type = 'text'; repInp.placeholder = 'Write your decision or reply\u2026'; repInp.setAttribute('aria-label', 'Reply to Brief item');
  const repSend = mkBtn(doc, 'primary', 'submit-reply', { label: 'Send' }).btn;
  repForm.append(repInp, repSend);
  const repDrafts = new Map<string, string>();
  let repItem: BriefDecideItem | null = null, repComposing = false, repBusy = false;
  repInp.addEventListener('compositionstart', () => { repComposing = true; }, { signal: sig });
  repInp.addEventListener('compositionend', () => { repComposing = false; }, { signal: sig });
  repInp.addEventListener('input', () => {
    if (!repItem) return;
    if (repInp.value) repDrafts.set(repItem.id, repInp.value); else repDrafts.delete(repItem.id);
  }, { signal: sig });
  repInp.addEventListener('keydown', (e) => {
    const ke = e as KeyboardEvent;
    if (ke.key === 'Enter' && (ke.isComposing || repComposing || ke.keyCode === 229)) ke.preventDefault();
  }, { signal: sig });
  const focusReplyInp = (): boolean => {
    if (sig.aborted || repForm.hidden || !repInp.isConnected || hasOpenOverlay(doc)) return false;
    const tryNow = (): boolean => {
      if (sig.aborted || repForm.hidden || !isElementVisible(repInp) || isElementInert(repInp) || hasOpenOverlay(doc)) return false;
      repInp.focus({ preventScroll: true });
      const n = repInp.value.length;
      try { repInp.setSelectionRange(n, n); } catch { /* ignore */ }
      return doc.activeElement === repInp;
    };
    const w = doc.defaultView;
    if (w?.requestAnimationFrame) w.requestAnimationFrame(() => { if (!tryNow()) w.requestAnimationFrame(() => { tryNow(); }); });
    else queueMicrotask(() => { tryNow(); });
    return true;
  };
  const applyDraft = (id: string, draft: string): void => {
    if (!draft || !repItem || repItem.id !== id || repForm.hidden) return;
    if (repInp.value.trim() || (repDrafts.get(id) ?? '').trim()) return;
    repInp.value = draft;
    repDrafts.set(id, draft);
  };
  const fSlot = pendingReplyFocus.get(doc) ?? { id: '', draft: '' };
  fSlot.tryFocus = (id: string, draft: string) => {
    if (curId !== id) return false;
    applyDraft(id, draft);
    return focusReplyInp() || (focusOmniboxInput(ctx, doc, sig), true);
  };
  pendingReplyFocus.set(doc, fSlot);
  sig.addEventListener('abort', () => { if (pendingReplyFocus.get(doc) === fSlot) delete fSlot.tryFocus; }, { once: true });

  const submitRep = (): void => {
    if (repBusy || repComposing || !repItem) return;
    const text = repInp.value.trim(); if (!text) return;
    const it = repItem, raw = repInp.value, advId = ctl.pickNextId(it.id);
    repDrafts.set(it.id, raw); repBusy = true; repSend.disabled = true;
    void ctl.replyToItem(it.id, text, { sourceView: 'brief' }).then(() => {
      repDrafts.delete(it.id);
      if (idSig.peek() === it.id) repInp.value = '';
    }, (err: unknown) => {
      if (sig.aborted) return;
      const msg = err instanceof Error ? err.message : String(err);
      const off = ctl.isOffline();
      toasts.emit({ title: off ? 'Reply unavailable offline' : 'Reply failed', description: msg, tone: off ? 'warn' : 'danger', durationMs: 5000 });
      const curNow = idSig.peek();
      if (curNow === it.id) {
        repInp.value = repDrafts.get(it.id) ?? raw;
        focusReplyInp();
      } else if (curNow === advId && (!params.peek()['view'] || params.peek()['view'] === 'brief')) {
        navBrief(ctx, { view: 'brief', item: it.id, replace: true });
      }
    }).finally(() => {
      repBusy = false; repSend.disabled = false;
    });
  };
  repForm.addEventListener('submit', (e) => { e.preventDefault(); submitRep(); }, { signal: sig });
  onAct(repSend, submitRep, sig);

  const hint = mkEl(doc, 'div', 'sb-meta', 'reply-hint', true);
  const thSec = mkEl(doc, 'div', 'sb-col sb-g1', 'detail-thread', true);
  thSec.dataset['impStickySection'] = '1';
  const thH = mkEl(doc, 'h3', 'sb-h imp-section-sticky-head');
  thH.dataset['impStickyHead'] = '1';
  thH.dataset['impStickyCollapsed'] = 'false';
  thH.textContent = 'Thread context';
  const thMsgs = mkEl(doc, 'div', 'sb-col'); thSec.append(thH, thMsgs);
  const fields = mkEl(doc, 'div', 'sb-col sb-g2', 'detail-fields');
  body.append(fullTitle, meta, cDec, sum, pkt, acts, optChips, chForm, repForm, hint, thSec, fields);

  const menu = mkSnoozeMenu(doc, 'brief-detail-snooze-menu', sig);
  scroll.append(loader.el, empty, body); wrap.append(head, scroll, menu);
  root.replaceChildren(wrap);
  const sticky = attachStickySections(scroll, { signal: sig });

  const thSig = signal<{ key: string; msgs: readonly Msg[] } | null>(null);
  let thAc: AbortController | null = null, thKey = '', rKey = '', mKey = '', redirId = '';

  const loadTh = (tid: string, sid: string, rev: string): void => {
    const key = `${sid}\0${tid}\0${rev}`;
    if (thKey === key || !ctl.client || ctl.isOffline()) return;
    thKey = key; thAc?.abort();
    const ac = (thAc = new AbortController()), onAb = (): void => ac.abort(), cache = ctl.getCache();
    sig.addEventListener('abort', onAb, { once: true });
    void singleFlightGet(ctl.client, withStoreId(`/api/feed?thread_root_id=${encodeURIComponent(tid)}&limit=20`, sid), {
      partition: resolveSwarmPartition(cache, sid), signal: ac.signal, cache,
    }).then((r) => {
      if (ac.signal.aborted || sig.aborted || thKey !== key) return;
      if (r.status === 401) { thKey = ''; wipeSwarmAuth(cache, sid); thSig.value = null; }
      else if (r.ok) thSig.value = { key: `${sid}\0${tid}`, msgs: parseBriefThreadFeed(r.json) };
      else thKey = '';
    }).catch(() => { if (thKey === key) thKey = ''; }).finally(() => { sig.removeEventListener('abort', onAb); if (thAc === ac) thAc = null; });
  };

  const setDl = (dl: HTMLElement): void => { fields.hidden = !dl.children.length; fields.replaceChildren(...(dl.children.length ? [dl] : [])); };
  const setPkt = (rc: ResolvedBriefCard): void => {
    renderDecisionPacket(doc, {
      why: rc.why,
      question: rc.question,
      ...(!rc.question && rc.promptLabel === 'Fix:' ? { fix: rc.recommendation } : { recommendation: rc.recommendation }),
      downsides: rc.downsides,
    }, { host: pkt });
  };
  let lastCrumbSig = '';
  const emitCrumb = (itemId: string, label: string): void => {
    const cid = itemId.trim(), lbl = label.trim();
    const sk = cid && lbl ? `${cid}\0${lbl}` : '';
    if (sk === lastCrumbSig) return;
    lastCrumbSig = sk;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-detail', {
      bubbles: true,
      detail: sk ? { view: 'brief', keys: [cid], segments: [{ label: lbl }] } : { view: 'brief', segments: [] },
    }));
  };

  let actBtnRefs: Array<readonly [ImpButton, HTMLSpanElement, BriefAction]> = [];
  const syncActStates = (it: BriefDecideItem, rc: ResolvedBriefCard, nowMs: number): void => {
    let liveNote = '';
    for (const [btn, lbl, a] of actBtnRefs) {
      const st = a.door !== 'read' && a.method.toUpperCase() !== 'GET' && !a.requires_input ? ctl.getActionState(it, a, nowMs) : null;
      applyBriefActionBtnState(btn, lbl, st, a.label, a.primary ? rc.actionHint : '');
      if (a.primary && st?.note) liveNote = st.note;
    }
    hint.hidden = !cDec.hidden;
    setText(hint, [liveNote, rc.actionHint].filter(Boolean).join(' ') || (it.reply_target
      ? 'Send a reply above (or in the bottom bar) to answer and resolve this wait.'
      : 'Use the bar below to post a note about this item.'));
  };

  const setActs = (snap: BriefSnapshot, it: BriefDecideItem, rc: ResolvedBriefCard, nowMs: number, canon: boolean): void => {
    if (menu.open) menu.hide();
    const btns: HTMLElement[] = [], nextRefs: Array<readonly [ImpButton, HTMLSpanElement, BriefAction]> = [];
    const hasOptActs = it.actions.some(isOptAct);
    for (const a of it.actions) {
      if (a.id === 'snooze' || a.id === 'dismiss' || (a.id === 'reply' && (it.reply_target || canon)) || (canon && (isOptAct(a) || a.id === 'ask_question'))) continue;
      const { btn: b, lbl } = mkBtn(doc, a.door === 'one_way' ? 'danger' : a.primary ? 'primary' : 'secondary', 'detail-action', { label: a.label });
      b.dataset['actionId'] = a.id; b.dataset['door'] = a.door;
      onAct(b, () => {
        if (a.id === 'request_changes' && a.requires_input) {
          pend = { it, a }; chForm.hidden = !chForm.hidden; chOpenId = chForm.hidden ? '' : it.id;
          if (!chForm.hidden) { chInp.value ||= chDrafts.get(it.id) ?? ''; chInp.focus({ preventScroll: true }); }
          return;
        }
        invokeBriefAction(ctl, ctx, doc, ctl.projected.peek() ?? snap, it, a, (_, fb) => {
          if (fb && !focusReplyInp()) focusOmniboxInput(ctx, doc, sig);
        });
      }, sig);
      btns.push(b);
      if (lbl) nextRefs.push([b, lbl, a]);
    }
    if (!canon) {
      const s = mkBtn(doc, 'ghost', 'snooze', { label: 'Snooze', icon: 'hourglass' }).btn;
      armMenuBtn(s, menu); onAct(s, () => toggleSnoozeMenu(menu, s, ctl, it), sig); btns.push(s);
    }
    actBtnRefs = nextRefs;
    acts.hidden = !btns.length; acts.replaceChildren(...btns);
    syncActStates(it, rc, nowMs);

    if (!canon && rc.options.length && !hasOptActs && it.reply_target) {
      const chips = rc.options.map((opt, idx) => {
        const isRecOpt = !!rc.recommendation && normCmp(opt) === normCmp(rc.recommendation);
        const lbl = isRecOpt ? `${opt} (rec)` : opt;
        const b = mkBtn(doc, 'outline', 'draft-option', { label: lbl }).btn;
        b.title = lbl;
        b.dataset['optionIndex'] = String(idx);
        onAct(b, () => {
          const draft = `Go with ${opt}`;
          repInp.value = draft;
          repDrafts.set(it.id, draft);
          focusReplyInp();
        }, sig);
        return b;
      });
      optChips.hidden = false;
      optChips.replaceChildren(...chips);
    } else {
      optChips.hidden = true;
      if (optChips.firstChild) optChips.replaceChildren();
    }
  };

  const setHead = (lbl: string, tone: BadgeTone, title: string, route: string, snap: BriefSnapshot): void => {
    badge.hidden = false; badge.tone = tone; setText(badge, lbl); setText(titleEl, title); titleEl.title = title;
    const rt = parseBriefRoute(route, snap.plugins);
    curRt = rt; openB.btn.hidden = !rt; if (rt) setText(openB.lbl!, `Open in ${rt.label}`);
  };

  effect(() => {
    void ctl.actionTick.value;
    const id = idSig.value, snap = ctl.projected.value, isLoad = ctl.loading.value, th = thSig.value;
    wrap.dataset['itemId'] = id;
    const d = snap && id ? resolveItem(snap, id) : null;
    const taskOnly = !!d && isBriefTaskOnlyItem(d);
    if (!snap || !d || taskOnly) {
      emitCrumb('', '');
      actBtnRefs = [];
      rKey = thKey = mKey = curId = chOpenId = ''; thAc?.abort();
      if (!taskOnly) redirId = '';
      if (!snap) { chDrafts.clear(); repDrafts.clear(); if (th) untrack(() => { thSig.value = null; }); }
      if (menu.open) menu.hide();
      badge.hidden = openB.btn.hidden = body.hidden = chForm.hidden = repForm.hidden = true;
      curRt = null; pend = null; repItem = null; chInp.value = ''; repInp.value = '';
      setText(titleEl, 'Item'); titleEl.removeAttribute('title'); setText(fullTitle, ''); setText(meta, ''); setText(sum, '');
      for (const el of [cDec, pkt, acts, optChips, fields, thMsgs]) if (el.firstChild) el.replaceChildren();
      cDec.hidden = true;
      const wait = !snap && !!id && isLoad;
      loader.sync(wait, scroll); empty.hidden = wait;
      const setE = (ic: IconName, t: string, ds = ''): void => { empty.icon = ic; empty.title = t; empty.description = ds; };
      if (taskOnly && snap && d) {
        if (snap.plugins.tasks) {
          if (redirId !== d.id) {
            redirId = d.id;
            const rt = parseBriefRoute(d.route, snap.plugins);
            navBrief(ctx, { view: 'tasks', ...(rt?.view === 'tasks' ? rt.params : { task: d.links.task_id!.trim() }), replace: true });
          }
          setE('external-link', 'Open in Tasks');
        } else setE('inbox', 'Open in Tasks', 'Tasks unavailable.');
      } else if (!wait) {
        setE(
          snap && id ? 'check-circle' : 'inbox',
          !id ? 'Select an item' : snap ? 'Item no longer in Brief' : 'Brief item unavailable',
          !id ? 'Pick a Brief card to inspect details.' : snap ? 'It may have been resolved or snoozed.' : 'Reload Brief to inspect this item.',
        );
      }
      return;
    }
    redirId = '';

    loader.sync(false, scroll); empty.hidden = true; body.hidden = false;
    const nowMs = Math.max(snap.now_ms, ctl.now()), sid = ctl.getStoreId(), key = detailKey(d), fresh = rKey !== key;
    if (fresh) rKey = key;

    const rc = resolveBriefCard(d);
    emitCrumb(d.id, rc.title);
    setHead(rc.kindLabel, rc.kindTone, rc.title, d.route, snap);
    setText(fullTitle, rc.title);
    setText(meta, [
      `P${d.priority}`, d.blocks_count && `blocks ${d.blocks_count}`, rc.sourceLabel,
      rc.originTitle && `From: ${rc.originTitle}`, rc.requestedBy && `by ${rc.requestedBy}`, relTime(d.since_ms, nowMs),
    ].filter(Boolean).join(DOT));
    meta.title = formatDate(d.since_ms);

    if (fresh) {
      const same = curId === d.id; curId = d.id;
      const rca = d.actions.find((x) => x.id === 'request_changes' && x.requires_input);
      if (!same) {
        const saved = chDrafts.get(d.id) ?? '';
        chInp.value = saved; pend = rca ? { it: d, a: rca } : null;
        chForm.hidden = !saved || !rca; chOpenId = chForm.hidden ? '' : d.id;
        repInp.value = repDrafts.get(d.id) ?? '';
      } else if (rca) {
        pend = { it: d, a: rca };
        if (chOpenId === d.id) chForm.hidden = false;
      } else { pend = null; chForm.hidden = true; chOpenId = ''; }
      const canon = syncCanon(doc, cDec, d, ctl, menu, sig, nowMs, rc.requestedBy);
      repItem = !canon && d.reply_target ? d : null;
      repForm.hidden = canon || !d.reply_target;

      const showSum = !canon && shouldShowBriefSummary(d.summary, rc);
      sum.hidden = !showSum; setText(sum, showSum ? cleanCardText(d.summary, rc.isApproval) : '');
      if (canon) { pkt.hidden = true; if (pkt.firstChild) pkt.replaceChildren(); } else setPkt(rc);
      setActs(snap, d, rc, nowMs, canon);
      setDl(buildDecideDl(doc, d));

      const pf = pendingReplyFocus.get(doc);
      if (pf && pf.id === d.id) {
        const dr = pf.draft;
        pf.id = ''; pf.draft = '';
        applyDraft(d.id, dr);
        if (!focusReplyInp()) focusOmniboxInput(ctx, doc, sig);
      }
    } else {
      syncActStates(d, rc, nowMs);
    }

    const lk = d.links ?? {}, tid = str(lk.thread_id).trim(), latest = str(d.detail?.['latest_message']).trim();
    if (tid) untrack(() => loadTh(tid, sid, d.revision));
    const msgs = tid && th?.key === `${sid}\0${tid}` && th.msgs.length
      ? th.msgs
      : (latest ? [{ id: 'latest', author: rc.requestedBy || rc.sourceLabel || d.source, body: latest, atMs: d.since_ms }] : []);
    thSec.hidden = !msgs.length;
    const mids = lk.message_ids ?? [], waitSet = new Set(mids);
    const nk = `${rc.isApproval ? 'A' : 'M'}\0${mids.join(',')}\0${msgs.map((m) => `${m.id}:${m.atMs}:${m.body}`).join('\0')}`;
    if (nk !== mKey) {
      mKey = nk;
      thMsgs.replaceChildren(...msgs.map((m) => {
        const isWait = Boolean(m.id && waitSet.has(m.id));
        const e = mkEl(doc, 'div', 'sb-col sb-msg');
        if (isWait) e.dataset['waiting'] = 'true';
        const hd = mkEl(doc, 'div', 'sb-wrap');
        const hm = mkEl(doc, 'span', 'sb-meta');
        hm.textContent = `${m.author}${DOT}${relTime(m.atMs, nowMs)}`;
        hd.appendChild(hm);
        if (isWait) {
          const wb = mkBadge(doc, 'warn');
          wb.textContent = 'Waiting on you';
          hd.appendChild(wb);
        }
        e.appendChild(hd);
        if (rc.isApproval) {
          const p = mkEl(doc, 'p');
          p.textContent = escapeApprovalText(m.body);
          e.appendChild(p);
        } else {
          const md = mkEl<ImpMarkdown>(doc, 'imp-markdown', 'sb-md');
          md.src = m.body;
          e.appendChild(md);
        }
        return e;
      }));
    }
    sticky.measure();
  }, { signal: sig });

  if (!ctl.projected.peek()) { ctl.hydrateFromCache(); if (!ctl.loading.peek()) void ctl.refresh(); }
}
