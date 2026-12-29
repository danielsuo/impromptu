// Ring-2 sandboxed Computer Use live watch & zero-leak takeover UI (specs/computer-use.md).
import { isEditableElement } from '@imp/core/focus';
import { escapeApprovalText } from '@imp/core/format';
import { detectPlatform, eventToStroke, expandChord } from '@imp/core/key';
import '@imp/components/badge';
import '@imp/components/button';
import '@imp/components/drawer';
import '@imp/components/icon';
import '@imp/components/kbd';
import '@imp/components/select';
import '@imp/components/state_card';
import '@imp/components/toolbar';
import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import type { ImpDrawer } from '@imp/components/drawer';
import type { IconName, ImpIcon } from '@imp/components/icon';
import type { ImpKbd } from '@imp/components/kbd';
import type { ImpSelect } from '@imp/components/select';
import type { ImpStateCard } from '@imp/components/state_card';
import { clearToasts, createWorkingToasts } from '@imp/components/toast';
import type { ImpToolbar } from '@imp/components/toolbar';

export type CuBackend = 'browser' | 'desktop' | 'host';
export type CuState = 'active' | 'paused' | 'paused_by_user' | 'takeover' | 'closed';
export type CuTone = 'neutral' | 'ok' | 'warn' | 'danger' | 'info';
export type CuMod = 'alt' | 'control' | 'meta' | 'shift';
export type CuButton = 'left' | 'right' | 'middle';
export interface CuPoint { readonly x: number; readonly y: number; }
export interface CuLogEntry { readonly seq: number; readonly kind: string; readonly summary: string; readonly cursor_norm?: CuPoint; }
export interface CuSession {
  readonly session_id: string; readonly backend: CuBackend; readonly mode: string; readonly state: CuState;
  readonly tainted: boolean; readonly cursor_norm?: CuPoint; readonly target: string;
  readonly host_scope: string; readonly action_log: readonly CuLogEntry[]; readonly frame_url?: string;
}
export interface CuApproval { readonly approval_id: string; readonly session_id: string | null; readonly title: string; readonly prompt: string; }
export interface CuA11y { readonly available: boolean; readonly tree_text: string; readonly action_log: readonly CuLogEntry[]; }
export interface CuInputEvent {
  readonly kind: 'pointer_move' | 'pointer_down' | 'pointer_up' | 'scroll' | 'key' | 'type';
  readonly x?: number; readonly y?: number; readonly button?: CuButton;
  readonly delta_x?: number; readonly delta_y?: number; readonly key?: string;
  readonly text?: string; readonly modifiers?: readonly CuMod[];
}
export type CuChords = Partial<Record<'pause' | 'toggle_takeover' | 'stop_session' | 'toggle_a11y_inspector' | 'refresh_frame', string>>;
export interface CuRect { readonly left: number; readonly top: number; readonly width: number; readonly height: number; }
export interface CuKeyLike {
  readonly key: string; readonly code?: string; readonly ctrlKey?: boolean; readonly metaKey?: boolean;
  readonly altKey?: boolean; readonly shiftKey?: boolean; readonly isComposing?: boolean; readonly keyCode?: number;
}
export interface WatchFrameBridge {
  readonly ready?: Promise<unknown>;
  readonly params?: Record<string, unknown> | null;
  readonly availability?: { readonly status?: string; readonly reason?: string } | null;
  notifyReady(): boolean;
  reportError(detail: string): boolean;
  dispatch(command: string, args?: Record<string, unknown>): Promise<unknown>;
  onParams(fn: (params: Record<string, unknown>) => void): () => void;
  onAvailability(fn: (av: { readonly status?: string; readonly reason?: string }) => void): () => void;
}
export interface WatchController { refresh(): Promise<void>; wipe(): void; dispose(): void; }

type Phase = 'loading' | 'ready' | 'empty' | 'error' | 'offline';
export const SID_RE = /^cs-[0-9a-f]{12}$/, MAX_INPUT_BATCH = 16, MOVE_MIN_MS = 50, MAX_SCROLL = 20_000;
const A = Object.assign, iA = Array.isArray, M = Math, F = false, T = true,
  TK = 'takeover', RF = 'refresh_frame', TI = 'toggle_a11y_inspector', TT = 'toggle_takeover',
  PS = { preventScroll: T }, AL = 'aria-label', AH = 'aria-hidden', noop = (): void => {},
  MOD_RE = /^(Control|Shift|Alt(Graph)?|Meta|(Caps|Num|Scroll)Lock|Fn|Hyper|Super|OS|Compose|Dead|Unidentified|Process)$/,
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !iA(v),
  S = (v: unknown): string => typeof v === 'string' ? v.trim() : '',
  fin = Number.isFinite as (v: unknown) => v is number,
  cl = (n: number, lo: number, hi: number): number => M.min(hi, M.max(lo, n)),
  eCode = (e: unknown): string => isO(e) ? S(e['code']) : '',
  eMsg = (e: unknown, fb: string): string => (e instanceof Error && S(e.message).slice(0, 160)) || fb,
  pt = (v: unknown): CuPoint | undefined => isO(v) && fin(v['x']) && fin(v['y']) ? { x: cl(v['x'], 0, 1000), y: cl(v['y'], 0, 1000) } : undefined,
  pLog = (r: unknown): CuLogEntry[] => iA(r) ? r.slice(-20).flatMap((x, i) => {
    if (!isO(x)) return [];
    const kind = S(x['kind']), p = pt(x['cursor_norm']);
    return kind ? [{ seq: fin(x['seq']) ? x['seq'] : i + 1, kind, summary: S(x['summary']) || kind, ...(p && { cursor_norm: p }) }] : [];
  }) : [],
  fit = (b: CuRect, nw: number, nh: number): CuRect => {
    if (b.width <= 0 || b.height <= 0 || nw <= 0 || nh <= 0) return b;
    const sc = M.min(b.width / nw, b.height / nh), width = nw * sc, height = nh * sc;
    return { left: b.left + (b.width - width) / 2, top: b.top + (b.height - height) / 2, width, height };
  },
  mods = (e: Pick<CuKeyLike, 'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey'>): CuMod[] =>
    ([e.altKey && 'alt', e.ctrlKey && 'control', e.metaKey && 'meta', e.shiftKey && 'shift'] as const).filter((x): x is CuMod => !!x),
  cScr = (d: number): number => fin(d) ? cl(M.round(d), -MAX_SCROLL, MAX_SCROLL) : 0,
  pausedOf = (s: CuState): boolean => s === TK || s === 'paused' || s === 'paused_by_user',
  CARD: Record<'offline' | 'error' | 'empty', readonly [string, string, string]> = {
    offline: ['wifi-off', 'Computer view offline', 'Reconnect to watch or take over.'],
    error: ['alert-circle', 'Unable to load sessions', 'Could not reach Computer Use relay.'],
    empty: ['eye', 'No active sessions', 'Start a browser, desktop, or host session.'],
  };

export const parseSession = (r: unknown): CuSession | null => {
    if (!isO(r)) return null;
    const session_id = S(r['session_id']), bk = S(r['backend']), st = S(r['state']);
    if (!SID_RE.test(session_id) || !/^(browser|desktop|host)$/.test(bk) || !/^(active|paused(_by_user)?|takeover|closed)$/.test(st)) return null;
    const tg = isO(r['target']) ? r['target'] : {}, p = pt(r['cursor_norm']),
      apps = iA(r['allowed_apps']) ? r['allowed_apps'].map(S).filter(Boolean).join(', ') : '',
      tainted = r['tainted'] === T,
      fu = S(r['frame_url']),
      blobPfx = '/api' + '/v1/blobs/',
      isSafeBlobUrl = (raw: string): boolean => {
        let pathOnly = raw;
        if (/^https?:\/\//i.test(raw)) {
          try {
            const u = new URL(raw);
            const curOrig = typeof globalThis !== 'undefined' && (globalThis as { location?: { origin?: string } }).location?.origin;
            if (!curOrig || u.origin !== curOrig) return F;
            pathOnly = u.pathname;
          } catch { return F; }
        }
        const idx = pathOnly.indexOf(blobPfx);
        if (idx < 0) return F;
        const pfx = pathOnly.slice(0, idx);
        if (pfx !== '' && !/^(?:\/[A-Za-z0-9._-]+)*\/stores\/[^/?#]+$/.test(pfx)) return F;
        return /^[a-f0-9]{64}(?:[?#].*)?$/i.test(pathOnly.slice(idx + blobPfx.length));
      },
      safeFu = !tainted && fu && isSafeBlobUrl(fu) ? fu : (r['frame_url'] === '' ? '' : undefined);
    return {
      session_id, backend: bk as CuBackend, mode: S(r['mode']) || 'isolated', state: st as CuState,
      tainted, ...(p && { cursor_norm: p }),
      target: S(tg['url']) || S(tg['title']) || apps || session_id,
      host_scope: S(r['host_scope']), action_log: pLog(r['action_log']),
      ...(safeFu !== undefined && { frame_url: safeFu }),
    };
  },
  parseApproval = (r: unknown): CuApproval | null => {
    if (!isO(r)) return null;
    const approval_id = S(r['approval_id']), sid = S(r['session_id']);
    return approval_id ? { approval_id, session_id: SID_RE.test(sid) ? sid : null, title: S(r['title']) || 'Confirm action', prompt: S(r['prompt']) } : null;
  },
  parseA11y = (r: unknown): CuA11y | null => {
    const o = isO(r) && isO(r['a11y']) ? r['a11y'] : r;
    return isO(o) ? { available: o['available'] === T, tree_text: typeof o['tree_text'] === 'string' ? o['tree_text'] : '', action_log: pLog(o['action_log']) } : null;
  },
  canForwardInput = (s: CuSession, st: CuState): boolean => st === TK && s.backend !== 'host',
  stateBadge = (s: CuState): { readonly label: string; readonly tone: CuTone } =>
    s === 'active' ? { label: 'Driving', tone: 'ok' }
      : s === TK ? { label: 'Takeover (Paused)', tone: 'warn' }
        : pausedOf(s) ? { label: 'Paused', tone: 'warn' } : { label: 'Closed', tone: 'neutral' },
  scopeLabel = (s: CuSession): string => {
    const sc = s.backend === 'host' ? s.host_scope : s.mode;
    return sc ? `${s.backend}:${sc}` : s.backend;
  },
  liveFrameUrl = (base: string, sid: string, seq: number, fmt: 'png' | 'webp' = 'png'): string => {
    if (!SID_RE.test(sid)) throw new Error('invalid session_id');
    return new URL(`../../live/${sid}/${fin(seq) && seq >= 0 ? M.floor(seq) : 0}.${fmt}`, base).href;
  },
  clientToNorm = (cx: number, cy: number, b: CuRect, nw = 0, nh = 0): CuPoint | null => {
    const r = fit(b, nw, nh);
    return r.width > 0 && r.height > 0 && fin(cx) && fin(cy)
      ? { x: M.round(cl((cx - r.left) / r.width * 1000, 0, 1000) * 10) / 10, y: M.round(cl((cy - r.top) / r.height * 1000, 0, 1000) * 10) / 10 }
      : null;
  },
  normToBoxPct = (p: CuPoint, b: CuRect, nw = 0, nh = 0): CuPoint => {
    if (b.width <= 0 || b.height <= 0) return { x: p.x / 10, y: p.y / 10 };
    const r = fit(b, nw, nh);
    return { x: cl((r.left - b.left + p.x / 1000 * r.width) / b.width * 100, 0, 100), y: cl((r.top - b.top + p.y / 1000 * r.height) / b.height * 100, 0, 100) };
  },
  keyToTakeoverEvent = (e: CuKeyLike): CuInputEvent | null => {
    const k = e.key, cm = !!(e.ctrlKey || e.metaKey), nm = !cm && !e.altKey;
    if (e.isComposing || e.keyCode === 229 || !k || MOD_RE.test(k) || (nm && (k === 'Escape' || k === 'F6')) || (k === '.' && cm && !e.altKey)) return null;
    if (nm && k.length === 1) return { kind: 'type', text: k };
    const modifiers = mods(e);
    return { kind: 'key', key: k === ' ' ? 'Space' : k, ...(modifiers.length && { modifiers }) };
  },
  matchesLocalChord = (e: CuKeyLike, chord: string | undefined, isMac: boolean): boolean => {
    if (!chord || chord.includes(' ')) return F;
    const p = isMac ? 'mac' : 'other', st = eventToStroke(e as KeyboardEvent, p);
    return !!st && st === expandChord(chord, p);
  },
  createInputQueue = () => {
    let mv: CuInputEvent | null = null, sc: CuInputEvent | null = null, last = -Infinity, q: CuInputEvent[] = [];
    return {
      push(ev: CuInputEvent): void {
        if (ev.kind === 'pointer_move') { mv = ev; return; }
        if (ev.kind === 'scroll') {
          const dx = cScr((sc?.delta_x ?? 0) + (ev.delta_x ?? 0)), dy = cScr((sc?.delta_y ?? 0) + (ev.delta_y ?? 0));
          sc = dx || dy ? { ...ev, delta_x: dx, delta_y: dy } : null;
          return;
        }
        if (ev.kind === 'pointer_down' || ev.kind === 'pointer_up') {
          if (mv) { if (q.length < 63) q.push(mv); mv = null; }
          if (sc) { if (q.length < 63) q.push(sc); sc = null; }
        }
        if (q.length < 64) q.push(ev);
      },
      drain(now: number): CuInputEvent[] {
        if ((mv || sc) && now - last >= MOVE_MIN_MS) {
          let sent = F;
          if (mv && q.length < MAX_INPUT_BATCH) { q.push(mv); mv = null; sent = T; }
          if (sc && q.length < MAX_INPUT_BATCH) { q.push(sc); sc = null; sent = T; }
          if (sent) last = now;
        }
        return q.splice(0, MAX_INPUT_BATCH);
      },
      nextDelayMs: (now: number): number | null => q.length ? 0 : mv || sc ? M.max(0, MOVE_MIN_MS - (now - last)) : null,
      clear(): void { mv = sc = null; q = []; },
    };
  };

export function mountWatch(root: HTMLElement, br: WatchFrameBridge | undefined, entryUrl: string): WatchController {
  const doc = root.ownerDocument, win = doc.defaultView, ac = new AbortController(), signal = ac.signal,
    th = doc.querySelector<HTMLLinkElement>('link[href$="/ui/theme.css"]')?.href,
    ts = createWorkingToasts(doc, signal), plat = detectPlatform(), isMac = plat === 'mac',
    on = (t: EventTarget | null | undefined, ev: string, fn: (e: never) => void, passive?: boolean): void =>
      t?.addEventListener(ev, fn as EventListener, passive ? { passive, signal } : { signal }),
    at = (n: Element, k: string, v: string): void => n.setAttribute(k, v),
    el = <E extends HTMLElement = HTMLElement>(t: string, c = '', p = '', pr?: object): E => {
      const n = doc.createElement(t) as E;
      if (c) n.className = c;
      if (p) n.dataset['part'] = p;
      return pr ? A(n, pr) : n;
    },
    bdg = (p: string, pr: object): ImpBadge => el<ImpBadge>('imp-badge', '', p, { size: 'sm', ...pr }),
    btn = (act: string, lbl: string, variant: ImpButton['variant'], name: IconName, fn: () => void, txt?: string): ImpButton => {
      const b = el<ImpButton>('imp-button', '', '', { size: 'sm', variant, ...(txt === undefined && { iconOnly: T }) }),
        i = el<ImpIcon>('imp-icon', '', '', { name, size: 'sm' });
      b.dataset['action'] = act; at(b, AL, lbl); at(i, AH, 'true');
      b.append(i, ...(txt ? [txt] : [])); on(b, 'imp-action', fn);
      return b;
    },
    kbd = (): ImpKbd => el<ImpKbd>('imp-kbd', '', '', { platform: plat, hidden: T }),
    sKbd = (k: ImpKbd, c?: string): void => { const v = S(c); k.hidden = !v; if (v && k.chord !== v) k.chord = v; },
    call = (c: string, a?: Record<string, unknown>): Promise<unknown> => br!.dispatch(`computer.${c}`, a),
    navOff = (): boolean => win?.navigator?.onLine === F,
    ov = new Map<string, CuState>(), pCtl = new Set<string>(), hAp = new Set<string>(), pAp = new Set<string>(), q = createInputQueue();

  if (th) for (const n of 'badge button drawer icon kbd select state_card toast toolbar'.split(' ')) {
    const href = `${th.slice(0, -9)}components/${n}.css`;
    if (!doc.querySelector(`link[href="${href}"]`)) doc.head.append(el('link', '', '', { rel: 'stylesheet', crossOrigin: 'anonymous', href }));
  }

  let dead = F, wiped = F, active = T, off = navOff(), phase: Phase = off ? 'offline' : 'loading',
    err = '', selId = '', fSid = '', logK = '', optK = '', aSid = '',
    fSeq = 0, rev = -1, lastIE = 0, lastFB = 0, raf = 0, snapSeq = 0, aSeq = 0,
    sess: CuSession[] = [], aps: CuApproval[] = [], chords: CuChords = {}, a11y: CuA11y | null = null,
    aBusy = F, imgBusy = F, flushing = F, wantRef = F,
    pTm: ReturnType<typeof setTimeout> | null = null, fTm: ReturnType<typeof setTimeout> | null = null,
    flight: Promise<void> | null = null;

  const ok = (): boolean => !dead && !wiped,
    cur = (): CuSession | null => sess.find((s) => s.session_id === selId) ?? sess[0] ?? null,
    eff = (s: CuSession): CuState => ov.get(s.session_id) ?? s.state,
    curAp = (s: CuSession | null): CuApproval | null => {
      const l = aps.filter((a) => !hAp.has(a.approval_id));
      return (s && l.find((a) => a.session_id === s.session_id)) || l.find((a) => !a.session_id) || l[0] || null;
    },
    stopT = (): void => {
      if (pTm !== null) clearTimeout(pTm);
      if (fTm !== null) clearTimeout(fTm);
      if (raf) win?.cancelAnimationFrame?.(raf);
      pTm = fTm = null; raf = 0;
    },
    clearImg = (): void => { img.removeAttribute('src'); img.hidden = T; fSid = ''; imgBusy = F; },
    putMk = (n: HTMLElement, p: CuPoint | undefined, r: DOMRect): void => {
      if ((n.hidden = !p) || !p) return;
      const c = normToBoxPct(p, r, img.naturalWidth, img.naturalHeight);
      n.style.insetInlineStart = `${c.x.toFixed(2)}%`; n.style.insetBlockStart = `${c.y.toFixed(2)}%`;
      n.dataset['x'] = `${M.round(p.x)}`; n.dataset['y'] = `${M.round(p.y)}`;
    },
    syncMk = (): void => {
      const s = cur();
      if (!s || box.hidden) { curMk.hidden = lastMk.hidden = T; return; }
      const r = img.getBoundingClientRect(), la = [...s.action_log].reverse().find((e) => e.cursor_norm);
      putMk(curMk, s.cursor_norm, r); putMk(lastMk, la?.cursor_norm, r);
      if (la) lastLbl.textContent = la.kind;
    },
    bump = (s: CuSession, force = F): void => {
      const now = Date.now(), id = s.session_id;
      if (!ok() || off || eff(s) === 'closed' || (!force && fSid === id && (imgBusy || now - lastFB < 260))) return;
      if (s.frame_url === '') {
        fSid = id; imgBusy = F; img.hidden = T; img.removeAttribute('src'); return;
      }
      fSid = id; lastFB = now; imgBusy = T; img.hidden = F;
      img.dataset['seq'] = `${++fSeq}`; img.src = s.frame_url ?? liveFrameUrl(entryUrl, id, fSeq);
    },
    setExp = (): void => at(insBtn, 'aria-expanded', `${drw.open}`),
    focIns = (): void => { if (!insBtn.disabled) insBtn.focus(PS); },
    render = (): void => {
      if (dead) return;
      const s = cur(), id = s?.session_id ?? '', st = s ? eff(s) : null, ph: Phase = off && !s ? 'offline' : phase,
        host = s?.backend === 'host', closed = st === 'closed', paused = !!st && pausedOf(st),
        cap = !!s && !!st && canForwardInput(s, st), busy = pCtl.has(id),
        opts = sess.map((x) => ({ value: x.session_id, label: `${x.backend} · ${x.session_id.slice(3, 9)}` })),
        nk = opts.map((o) => o.value).join();
      if (id) selId = id;
      A(shell.dataset, { phase: ph, sessionState: st ?? 'none', backend: s?.backend ?? 'none', offline: `${off}` });
      if (nk !== optK) { optK = nk; sel.options = opts; }
      sel.disabled = !sess.length;
      if (sel.value !== id) sel.value = id;

      meta.hidden = !s;
      if (s && st) {
        const sb = stateBadge(st);
        stB.tone = sb.tone; stB.textContent = sb.label;
        scB.tone = host ? 'info' : 'neutral'; scB.textContent = scopeLabel(s);
        tnB.hidden = !s.tainted; tgEl.textContent = tgEl.title = escapeApprovalText(s.target);
      } else tgEl.textContent = tgEl.title = '';
      takeBtn.hidden = !s || closed || (st !== 'active' && (host || st === TK));
      takeBtn.disabled = resBtn.disabled = busy;
      takePre.textContent = host ? '' : 'Pause / '; takeTxt.textContent = host ? 'Pause' : 'Take over';
      at(takeBtn, AL, host ? 'Pause host session' : 'Pause and take over');
      resBtn.hidden = !s || closed || !paused;
      stopBtn.hidden = !s || closed; stopBtn.disabled = busy || off;
      refBtn.disabled = !br || off || wiped; insBtn.disabled = !s; setExp();
      sKbd(takeKbd, paused ? '' : chords[TT]); sKbd(resKbd, chords[TT]);

      const ap = curAp(s);
      apBar.hidden = !ap;
      if (ap) {
        apBar.dataset['approvalId'] = ap.approval_id;
        apTxt.textContent = escapeApprovalText(ap.title); apTxt.title = escapeApprovalText(ap.prompt || ap.title);
        apOk.disabled = apNo.disabled = pAp.has(ap.approval_id) || off;
      } else { delete apBar.dataset['approvalId']; apTxt.textContent = apTxt.title = ''; }

      const msg = off && s ? 'Offline — reconnect to control session.'
        : cap ? 'You have control. Agent frozen; keystrokes never logged.'
          : s && host && paused ? 'Host paused. Use physical keyboard and pointer, then Resume.' : '';
      notice.hidden = !msg; noticeTxt.textContent = msg;

      const showC = ph === 'ready' && !!s;
      loadEl.hidden = ph !== 'loading'; box.hidden = !showC;
      box.dataset['capture'] = `${cap}`;
      if (cap) box.dataset['focusCapture'] = 'true'; else delete box.dataset['focusCapture'];
      if (!(stWrap.hidden = ph === 'loading' || showC)) {
        const k = ph === 'offline' || ph === 'error' ? ph : 'empty', [icon, title, d] = CARD[k];
        A(card, { kind: k, icon, title, description: k === 'error' && err ? err : d });
      }
      if (!showC || closed) clearImg(); else if (fSid !== id) { clearImg(); bump(s, T); }

      const sa = s && a11y && aSid === id ? a11y : null,
        logs = s ? (sa && sa.action_log.length > s.action_log.length ? sa.action_log : s.action_log) : [],
        lk = logs.map((e) => `${e.seq}:${e.kind}:${e.summary}:${e.cursor_norm?.x},${e.cursor_norm?.y}`).join('|');
      if (lk !== logK) {
        logK = lk; logNote.hidden = !!logs.length; logUl.hidden = !logs.length;
        logUl.replaceChildren(...[...logs].reverse().map((e) => {
          const li = el('li', 'cu-log-row');
          li.append(el('span', 'cu-log-kind', '', { textContent: e.kind }), el('span', 'cu-log-sum', '', { textContent: e.summary, title: e.summary }));
          if (e.cursor_norm) li.append(el('span', 'cu-log-pt', '', { textContent: `${M.round(e.cursor_norm.x)},${M.round(e.cursor_norm.y)}` }));
          return li;
        }));
      }
      const ht = !!sa?.available;
      a11yPre.hidden = !ht; a11yNote.hidden = ht;
      if (ht) a11yPre.textContent = sa.tree_text || '(empty tree)';
      else {
        a11yPre.textContent = '';
        a11yNote.textContent = !s ? 'No active session.' : off && !sa ? 'Offline — accessibility tree unavailable.' : sa && !aBusy ? 'Accessibility tree unavailable.' : 'Loading…';
      }
      syncMk();
    },
    poll = (): void => {
      if (pTm !== null) { clearTimeout(pTm); pTm = null; }
      if (ok() && active && !off && !doc.hidden && br && phase === 'ready' && sess.length) pTm = setTimeout(() => { pTm = null; void refresh(F); }, 500);
    },
    applySnap = (r: unknown, force: boolean): void => {
      if (!isO(r)) return;
      if (iA(r['sessions'])) sess = r['sessions'].map(parseSession).filter((x): x is CuSession => !!x);
      if (iA(r['approvals'])) {
        aps = r['approvals'].map(parseApproval).filter((x): x is CuApproval => !!x);
        for (const i of hAp) if (!aps.some((a) => a.approval_id === i)) hAp.delete(i);
      }
      if (isO(r['chords'])) chords = r['chords'] as CuChords;
      err = ''; phase = sess.length ? 'ready' : 'empty'; render();
      const s = cur();
      if (s) { bump(s, force); if (drw.open && !aBusy && aSid !== s.session_id) void loadA11y(s.session_id); }
    },
    refresh = (force = T): Promise<void> => {
      if (!ok() || !br) return Promise.resolve();
      if (flight) { if (force) wantRef = T; return flight; }
      const sq = ++snapSeq;
      return (flight = call(RF, selId ? { session_id: selId } : {}).then(
        (r) => { if (ok() && sq === snapSeq) applySnap(r, force); },
        (e) => {
          if (!ok() || sq !== snapSeq) return;
          const m = eMsg(e, 'Could not load sessions.');
          if (navOff() || eCode(e) === 'E_OFFLINE_ONE_WAY') { off = T; q.clear(); if (!sess.length) phase = 'offline'; }
          else if (/401|403|unauthorized|forbidden|permission denied|disabled/i.test(m)) {
            sess = []; aps = []; a11y = null; selId = aSid = ''; q.clear(); ov.clear(); clearImg(); phase = 'error'; err = m;
          } else if (!sess.length) { phase = 'error'; err = m; }
          render();
        },
      ).finally(() => {
        flight = null;
        if (wantRef && ok() && !off) { wantRef = F; void refresh(T); } else { wantRef = F; poll(); }
      }));
    },
    loadA11y = async (sid: string): Promise<void> => {
      if (!br || !ok() || off || !SID_RE.test(sid)) return;
      const sq = ++aSeq;
      aBusy = T; render();
      try {
        const p = parseA11y(await call(TI, { session_id: sid, open: T, fetch: T }));
        if (ok() && sq === aSeq && cur()?.session_id === sid) { a11y = p ?? { available: F, tree_text: '', action_log: [] }; aSid = sid; }
      } catch {
        if (ok() && sq === aSeq && cur()?.session_id === sid && aSid !== sid) { a11y = { available: F, tree_text: '', action_log: [] }; aSid = sid; }
      } finally {
        if (sq === aSeq) {
          aBusy = F;
          const c = cur();
          if (c && c.session_id !== sid && drw.open && aSid !== c.session_id) void loadA11y(c.session_id);
        }
        render();
      }
    },
    setInsp = (next: boolean, tell: boolean, foc = F): void => {
      if (drw.open !== next) drw.open = next;
      setExp();
      const s = cur();
      if (next) { if (s && (tell || aSid !== s.session_id)) void loadA11y(s.session_id); }
      else { if (tell && ok() && br) void call(TI, { open: F }).catch(noop); if (foc) focIns(); }
    },
    sched = (): void => {
      const s = cur(), d = q.nextDelayMs(Date.now());
      if (!ok() || flushing || fTm !== null || raf || d === null || !s || !canForwardInput(s, eff(s)) || pCtl.has(s.session_id)) return;
      if (!d && win?.requestAnimationFrame) raf = win.requestAnimationFrame(() => { raf = 0; void flush(); });
      else fTm = setTimeout(() => { fTm = null; void flush(); }, d);
    },
    flush = async (): Promise<void> => {
      const s = cur();
      if (!ok() || flushing || !br) return;
      if (!s || off || !canForwardInput(s, eff(s)) || !canForwardInput(s, s.state) || pCtl.has(s.session_id)) {
        if (!s || off || !canForwardInput(s, eff(s)) || !pCtl.has(s.session_id)) q.clear();
        return;
      }
      const events = q.drain(Date.now());
      if (!events.length) return sched();
      flushing = T;
      try {
        await call('takeover_input', { session_id: s.session_id, events });
        if (ok() && cur()?.session_id === s.session_id) bump(s);
      } catch {
        const now = Date.now();
        if (ok() && now - lastIE > 1500) { lastIE = now; ts.emit({ title: 'Input not delivered', tone: 'warn', durationMs: 3500 }); }
      } finally { flushing = F; sched(); }
    },
    capturing = (): boolean => { const s = cur(); return ok() && !!s && canForwardInput(s, eff(s)) && !off; },
    push = (ev: CuInputEvent): void => { if (capturing()) { q.push(ev); sched(); } },
    ptOf = (e: { clientX: number; clientY: number }): CuPoint | null => clientToNorm(e.clientX, e.clientY, img.getBoundingClientRect(), img.naturalWidth, img.naturalHeight),
    notC = (e: unknown): boolean => !/^E_(CANCELLED|ABORTED)$/.test(eCode(e)),
    runCtl = async (cmd: string, tgt: CuState, work: string, done: string, action?: string): Promise<void> => {
      const s = cur();
      if (!ok() || !s || !br || pCtl.has(s.session_id)) return;
      const id = s.session_id;
      pCtl.add(id); ov.set(id, tgt); if (tgt !== TK) q.clear();
      render();
      if (tgt === TK && s.backend !== 'host') box.focus(PS);
      const w = ts.open(work);
      try {
        const r = await call(cmd, { session_id: id, ...(action && { action }) });
        if (!ok()) return;
        snapSeq++;
        const u = isO(r) ? parseSession(r['session'] ?? r) : null;
        if (u) sess = sess.map((x) => x.session_id === id ? u : x);
        ov.delete(id); pCtl.delete(id);
        ts.settle(w, { title: done, tone: 'ok', durationMs: 3000 });
        render(); const c = cur(); if (c) bump(c, T); sched(); poll();
      } catch (e) {
        ov.delete(id); pCtl.delete(id); q.clear();
        if (!ok()) return;
        const m = eMsg(e, 'Session update failed');
        ts.settle(w, { title: m, tone: /409|conflict|takeover|changed/i.test(m) ? 'warn' : 'danger', durationMs: 4500 });
        render();
      }
    },
    doTake = (): void => {
      const s = cur();
      if (s) void (s.backend === 'host' ? runCtl('pause', 'paused', 'Pausing…', 'Host paused') : runCtl(TT, TK, 'Taking over…', 'Takeover active', TK));
    },
    doRes = (): void => { void runCtl('resume', 'active', 'Resuming…', 'Session resumed'); },
    runStop = async (): Promise<void> => {
      const s = cur();
      if (!ok() || !s || !br || pCtl.has(s.session_id)) return;
      const id = s.session_id; pCtl.add(id); render();
      try {
        await call('stop_session', { session_id: id });
        if (!ok()) return;
        snapSeq++; q.clear(); ov.delete(id); sess = sess.filter((x) => x.session_id !== id);
        if (selId === id) selId = sess[0]?.session_id ?? '';
        if (aSid === id) { a11y = null; aSid = ''; }
        if (fSid === id) clearImg();
        phase = sess.length ? 'ready' : 'empty';
        ts.emit({ title: 'Session stopped', tone: 'ok', durationMs: 3000 });
      } catch (e) {
        if (ok() && notC(e)) ts.emit({ title: eMsg(e, 'Could not stop session'), tone: 'danger', durationMs: 4500 });
      } finally {
        pCtl.delete(id); render();
        const ns = cur(); if (ns && drw.open && !aBusy && aSid !== ns.session_id) void loadA11y(ns.session_id);
        poll();
      }
    },
    runAp = async (yes: boolean): Promise<void> => {
      const ap = curAp(cur());
      if (!ok() || !ap || !br || pAp.has(ap.approval_id)) return;
      const id = ap.approval_id; pAp.add(id);
      const w = yes ? null : (hAp.add(id), ts.open('Denying…'));
      render();
      try {
        await call(yes ? 'approve' : 'deny', { approval_id: id });
        if (!ok()) return;
        snapSeq++; aps = aps.filter((a) => a.approval_id !== id); hAp.delete(id);
        ts.settle(w, { title: yes ? 'Action approved' : 'Action denied', tone: 'ok', durationMs: 3000 });
      } catch (e) {
        hAp.delete(id);
        if (ok()) { if (notC(e)) ts.settle(w, { title: eMsg(e, 'Approval failed'), tone: 'danger', durationMs: 4500 }); else ts.dismiss(w); }
      } finally { pAp.delete(id); render(); }
    },
    wipe = (): void => {
      wiped = T; wantRef = F; aBusy = F; aSeq++; snapSeq++; stopT(); [q, ov, pCtl, hAp, pAp, ts].forEach((x) => x.clear()); clearToasts(doc);
      sess = []; aps = []; a11y = null; selId = aSid = err = ''; logK = optK = '\0';
      clearImg(); sel.options = []; tgEl.textContent = tgEl.title = apTxt.textContent = apTxt.title = lastLbl.textContent = '';
      logUl.replaceChildren(); a11yPre.textContent = ''; if (drw.open) drw.open = F;
      phase = 'empty'; render();
    },
    setOff = (n: boolean): void => {
      if (!ok() || n === off) return;
      if ((off = n)) { q.clear(); if (!sess.length) phase = 'offline'; stopT(); }
      render(); if (!off) void refresh(T);
    },
    applyP = (p: Record<string, unknown>): void => {
      if (!ok()) return;
      if (p['_wipe'] === T) return wipe();
      let woke = F;
      if (typeof p['_active'] === 'boolean' && p['_active'] !== active) {
        active = p['_active'];
        if (!active) { q.clear(); stopT(); } else woke = T;
      }
      if (isO(p['_chords'])) chords = p['_chords'] as CuChords;
      const sid = S(p['session']), r = fin(p['_rev']) ? p['_rev'] : -1,
        sw = SID_RE.test(sid) && sid !== selId, wasO = drw.open;
      if (sw) { q.clear(); selId = sid; }
      if ('inspect' in p || 'view' in p) {
        const w = /^(1|true|a11y)$/.test(S(p['inspect']));
        if (w !== drw.open) setInsp(w, F);
      }
      if (sw && wasO && drw.open) void loadA11y(sid);
      if (isO(p['_snap'])) { snapSeq++; rev = M.max(rev, r); applySnap(p['_snap'], T); return poll(); }
      render();
      if (r > rev) { rev = r; void refresh(T); } else if (woke && !off && !doc.hidden) void refresh(F);
    },
    applyAv = (av: { readonly status?: string; readonly reason?: string }): void =>
      av.status === 'disabled' || av.reason === 'signed_out' ? wipe() : setOff(av.status === 'unavailable' && av.reason === 'offline'),
    // DOM skeleton
    shell = el('div', 'cu-root'),
    bar = el<ImpToolbar>('imp-toolbar', 'cu-bar', '', { label: 'Computer session controls', overflow: F, gap: '1' }),
    sel = el<ImpSelect>('imp-select', '', 'session-select', { size: 'sm', placeholder: 'Session' }),
    meta = el('div', 'cu-meta', 'meta'),
    stB = bdg('status-badge', { dot: T }),
    scB = bdg('scope-badge', { variant: 'outline' }),
    tnB = bdg('taint-badge', { tone: 'warn', textContent: 'Tainted' }),
    tgEl = el('span', 'cu-target', 'target', { dir: 'auto' }),
    acts = el('div', 'cu-actions'),
    takeBtn = btn(TK, 'Pause and take over', 'primary', 'pause', doTake, ''),
    takePre = el('span', 'cu-lbl-long'), takeTxt = el('span'), takeKbd = kbd(),
    resBtn = btn('resume', 'Resume agent', 'primary', 'play', doRes, 'Resume'), resKbd = kbd(),
    stopBtn = btn('stop', 'Stop session', 'danger', 'square', () => { void runStop(); }, ''),
    refBtn = btn('refresh', 'Refresh live frame', 'ghost', 'refresh-cw', () => { void refresh(T); }),
    insBtn = btn('inspect', 'Toggle inspector', 'ghost', 'sliders', () => setInsp(!drw.open, T, drw.open)),
    apBar = el('div', 'cu-approval', 'approval-banner'), apTxt = el('span', 'cu-trunc'), apActs = el('div', 'cu-approval-actions'),
    apOk = btn('approve', 'Approve action', 'primary', 'check', () => { void runAp(T); }, 'Approve'),
    apNo = btn('deny', 'Deny action', 'secondary', 'x', () => { void runAp(F); }, 'Deny'),
    notice = el('div', 'cu-notice', 'notice'), noticeTxt = el('span', 'cu-trunc'),
    body = el('div', 'cu-body'), stage = el('main', 'cu-stage', 'stage'),
    loadEl = el('div', 'cu-loading', 'loading', { textContent: 'Loading sessions…' }),
    stWrap = el('div', 'cu-state-wrap'), card = el<ImpStateCard>('imp-state-card', '', 'state-card'),
    box = el('div', 'cu-canvas-box', 'canvas', { dir: 'ltr', tabIndex: 0 }),
    img = doc.createElement('img'),
    lastMk = el('div', 'cu-last-action', 'last-action'), lastLbl = el('span', 'cu-last-label'), curMk = el('div', 'cu-cursor', 'cursor'),
    drw = el<ImpDrawer>('imp-drawer', 'cu-drawer', '', { id: 'cu-inspector', side: 'end', modal: F, dismissible: T, size: 'md', title: 'Inspector' }),
    dBody = el('div', 'cu-drawer-body'), logUl = el('ul', 'cu-log', 'action-log'),
    logNote = el('p', 'cu-empty-note', '', { textContent: 'No agent actions yet.' }),
    a11yPre = el('pre', 'cu-a11y-tree', 'a11y-tree'), a11yNote = el('p', 'cu-empty-note');

  shell.dataset['widget'] = 'computer.watch';
  img.width = 1280; img.height = 800; img.dataset['part'] = 'frame-img';
  A(img, { className: 'cu-frame-img', alt: 'Live session frame', crossOrigin: 'anonymous', decoding: 'async', draggable: F });
  for (const [n, k, v] of [
    [sel, AL, 'Active session'], [insBtn, 'aria-expanded', 'false'], [insBtn, 'aria-controls', 'cu-inspector'],
    [apBar, 'role', 'region'], [apBar, AL, 'Pending approval'], [notice, 'role', 'status'],
    [loadEl, 'role', 'status'], [loadEl, 'aria-busy', 'true'], [box, 'role', 'application'],
    [box, AL, 'Live computer display'], [lastMk, AH, 'true'], [curMk, AH, 'true'],
  ] as const) at(n, k, v);
  takeBtn.append(takePre, takeTxt, takeKbd); resBtn.append(resKbd);
  stopBtn.append(el('span', 'cu-lbl-long', '', { textContent: 'Stop' }));
  meta.append(stB, scB, tnB, tgEl); acts.append(takeBtn, resBtn, stopBtn, refBtn, insBtn); bar.append(sel, meta, acts);
  apActs.append(apOk, apNo); apBar.append(apTxt, apActs); notice.append(noticeTxt);
  card.append(btn('retry', 'Retry', 'secondary', 'refresh-cw', () => { if (!ok()) return; off = navOff(); phase = 'loading'; render(); void refresh(T); }, 'Retry'));
  stWrap.append(card); lastMk.append(lastLbl); box.append(img, lastMk, curMk); stage.append(loadEl, stWrap, box);
  dBody.append(el('h3', 'cu-sec-head', '', { textContent: 'Action log' }), logUl, logNote, el('h3', 'cu-sec-head', '', { textContent: 'Accessibility tree' }), a11yPre, a11yNote);
  drw.append(dBody); body.append(stage, drw); shell.append(bar, apBar, notice, body); root.replaceChildren(shell);

  on(drw, 'imp-close', () => { setExp(); if (ok() && br) void call(TI, { open: F }).catch(noop); focIns(); });
  on(stage, 'pointerdown', () => { if (drw.open) setInsp(F, T); });
  on(sel, 'imp-change', () => {
    const v = S(sel.value); if (!ok() || !SID_RE.test(v) || v === selId) return;
    q.clear(); selId = v;
    const sq = ++snapSeq;
    if (br) void call(RF, { session_id: v, select: T }).then((r) => { if (ok() && sq === snapSeq) applySnap(r, T); }, noop);
    render(); if (drw.open) void loadA11y(v);
  });
  on(img, 'load', () => { if (!ok()) return; imgBusy = F; if (img.naturalWidth && img.naturalHeight) { img.width = img.naturalWidth; img.height = img.naturalHeight; } syncMk(); });
  on(img, 'error', () => { imgBusy = F; });
  for (const [ev, kind] of [['pointermove', 'pointer_move'], ['pointerdown', 'pointer_down'], ['pointerup', 'pointer_up']] as const) {
    on(box, ev, (e: PointerEvent) => {
      if (!capturing()) return;
      if (ev === 'pointerdown') { e.preventDefault(); box.focus(PS); try { box.setPointerCapture(e.pointerId); } catch { /* synthetic event */ } }
      const p = ptOf(e);
      if (p) push({ kind, ...p, ...(ev !== 'pointermove' && { button: (['left', 'middle', 'right'] as const)[e.button] ?? 'left' }), modifiers: mods(e) });
    }, ev === 'pointermove');
  }
  on(box, 'contextmenu', (e: Event) => { if (capturing()) e.preventDefault(); });
  on(box, 'wheel', (e: WheelEvent) => {
    const dx = cScr(e.deltaX), dy = cScr(e.deltaY);
    if (capturing() && (dx || dy)) push({ kind: 'scroll', ...ptOf(e), delta_x: dx, delta_y: dy, modifiers: mods(e) });
  }, T);
  on(box, 'keydown', (e: KeyboardEvent) => {
    const ev = !e.defaultPrevented && capturing() ? keyToTakeoverEvent(e) : null;
    if (ev) { e.preventDefault(); e.stopPropagation(); push(ev); }
  });
  on(box, 'compositionend', (e: CompositionEvent) => { if (e.data) push({ kind: 'type', text: e.data }); });
  on(doc, 'keydown', (e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || sel.open) return;
    const ic = capturing() && doc.activeElement === box;
    if (e.key === 'Escape') {
      if (drw.open) { e.preventDefault(); setInsp(F, T, T); }
      else if (ic && !resBtn.hidden && !resBtn.disabled) { e.preventDefault(); resBtn.focus(PS); }
      return;
    }
    if (ic || isEditableElement(e.target instanceof Element ? e.target : null)) return;
    for (const [k, fn] of [
      [TI, () => setInsp(!drw.open, T, drw.open)],
      [RF, () => { void refresh(T); }],
      [TT, () => { const s = cur(); if (s && eff(s) !== 'closed') { if (eff(s) === 'active') doTake(); else doRes(); } }],
      ['pause', () => { void runCtl('pause', 'paused', 'Pausing…', 'Paused'); }],
    ] as const) if (matchesLocalChord(e, chords[k], isMac)) { e.preventDefault(); return fn(); }
  });
  on(win, 'resize', syncMk, T);
  on(win, 'pagehide', wipe);
  on(win, 'offline', () => setOff(T));
  on(win, 'online', () => setOff(F));
  on(doc, 'visibilitychange', () => doc.hidden || !active || wiped ? stopT() : void refresh(F));

  const unsubs = br ? [br.onParams(applyP), br.onAvailability(applyAv)] : [];
  if (br?.params) applyP(br.params);
  if (br?.availability) applyAv(br.availability);
  render();
  if (br && !off) void refresh(T);
  br?.notifyReady();
  return { refresh: () => refresh(T), wipe, dispose() { if (!dead) { wipe(); dead = T; unsubs.forEach((u) => u()); ac.abort(); shell.remove(); } } };
}

export const bootWatch = (doc: Document, br: WatchFrameBridge | undefined, entryUrl: string): WatchController => mountWatch(doc.body, br, entryUrl);
