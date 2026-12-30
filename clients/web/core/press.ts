/**
 * Unified pointer, touch, pen, keyboard, and assistive-technology click-commit press primitive.
 * Domain-free, zero-dependency headless behavior (`clients/web/SPEC.md` §3.1).
 */

export type InputModality = 'mouse' | 'touch' | 'pen' | 'keyboard' | 'virtual';

export interface PressEvent {
  readonly target: HTMLElement;
  /** `'virtual'` marks assistive-technology synthetic clicks (`detail === 0` with no prior key/pointer press). */
  readonly modality: InputModality;
  readonly shiftKey: boolean;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
}

export interface PressOptions {
  readonly signal: AbortSignal;
  readonly disabled?: () => boolean;
  readonly onPress: (ev: PressEvent) => void;
  /** Fires after 500ms on coarse/stylus pointers unless slop-canceled; never suppresses `contextmenu`. */
  readonly onLongPress?: (ev: PressEvent) => void;
  readonly onPressChange?: (pressed: boolean) => void;
}

type PM = 'mouse' | 'touch' | 'pen';
type Mod = Pick<PressEvent, 'shiftKey' | 'metaKey' | 'ctrlKey' | 'altKey'>;
interface AP { id: number; m: PM; x: number; y: number; c: AbortController; xld: boolean; lp: boolean }

const BTN = new Set(['button', 'submit', 'reset', 'image']),
  SPC = new Set([...BTN, 'checkbox', 'radio']),
  now = (): number => typeof performance !== 'undefined' ? performance.now() : Date.now(),
  pm = (t: string): PM => t === 'touch' || t === 'pen' ? t : 'mouse',
  isLnk = (el: HTMLElement): boolean => (el.tagName === 'A' || el.tagName === 'AREA') && el.hasAttribute('href'),
  isNat = (el: HTMLElement, s: Set<string>, lnk = !1): boolean => {
    let t = el.tagName;
    return t === 'BUTTON' || t === 'SUMMARY' || (lnk && isLnk(el)) || (t === 'INPUT' && s.has((el as HTMLInputElement).type.toLowerCase()));
  },
  nested = (h: HTMLElement, t: EventTarget | null): boolean => {
    if (!(t instanceof Element) || t === h) return !1;
    let k = t.closest('button,input,textarea,select,summary,a[href],area[href],[contenteditable=""],[contenteditable="true"]');
    return !!k && k !== h && h.contains(k);
  },
  inBox = (el: HTMLElement, x: number, y: number): boolean => {
    let r = el.getBoundingClientRect();
    return (!r.width && !r.height) || (x >= r.left && x <= r.right && y >= r.top && y <= r.bottom);
  },
  on = (t: EventTarget, e: string, f: (ev: Event) => void, o: AddEventListenerOptions): void => t.addEventListener(e, f, o),
  isSp = (k: string): boolean => k === ' ' || k === 'Spacebar';

export function attachPress(el: HTMLElement, o: PressOptions): void {
  let sig = o.signal;
  if (sig.aborted) return;
  let doc = el.ownerDocument, win = doc.defaultView, so = { signal: sig }, po = { passive: !0, signal: sig },
    pr = !1, ap: AP | null = null, ht: ReturnType<typeof setTimeout> | null = null, lt: ReturnType<typeof setTimeout> | null = null,
    cp: { m: PM; u: number } | null = null, ku = 0, su = 0, sa = !1, sc = !1, ea = !1,
    dis = (): boolean => !!o.disabled?.() || el.inert || el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true',
    mk = (modality: InputModality, s: Mod): PressEvent => ({ target: el, modality, shiftKey: s.shiftKey, metaKey: s.metaKey, ctrlKey: s.ctrlKey, altKey: s.altKey }),
    setP = (n: boolean): void => { if (pr !== n) { pr = n; el.toggleAttribute('data-pressed', n); o.onPressChange?.(n); } },
    clrT = (): void => { if (ht !== null) { clearTimeout(ht); ht = null; } if (lt !== null) { clearTimeout(lt); lt = null; } },
    rel = (): void => { clrT(); if (ap) { let c = ap.c; ap = null; c.abort(); } },
    sup = (): void => { su = now() + 400; },
    unP = (): void => { if (!sa && !ea) setP(!1); },
    cxl = (): void => { if (ap && !ap.xld) { ap.xld = !0; clrT(); cp = null; unP(); } },
    ab = (s: boolean): void => { if (ap) { ap.xld = !0; rel(); cp = null; if (s) sup(); unP(); } };

  on(el, 'pointerdown', (r) => {
    let e = r as PointerEvent;
    if (dis() || !e.isPrimary || nested(el, e.target) || (e.pointerType === 'mouse' ? e.button !== 0 : e.button > 0)) return;
    rel(); cp = null; ku = su = 0;
    let m = pm(e.pointerType), sl = m === 'touch' ? 10 : 4, c = new AbortController(),
      p: AP = ap = { id: e.pointerId, m, x: e.clientX, y: e.clientY, c, xld: !1, lp: !1 },
      to = { passive: !0, signal: c.signal }, gt: EventTarget = win ?? doc,
      ok = (v: PointerEvent) => ap === p && v.pointerId === p.id,
      dOf = (v: PointerEvent) => Math.hypot(v.clientX - p.x, v.clientY - p.y);
    if (m === 'touch') ht = setTimeout(() => { ht = null; if (ap === p && !p.xld && !p.lp && !dis()) setP(!0); }, 45);
    else setP(!0);
    if (o.onLongPress && m !== 'mouse') {
      let ev = mk(m, e);
      lt = setTimeout(() => {
        lt = null;
        if (ap !== p || p.xld || dis()) return;
        p.lp = !0; sup(); setP(!1); o.onLongPress?.(ev);
      }, 500);
    }
    on(gt, 'pointermove', (v) => { let q = v as PointerEvent; if (ok(q) && !p.xld && (dOf(q) > sl || !inBox(el, q.clientX, q.clientY))) cxl(); }, to);
    on(gt, 'pointerup', (v) => {
      let q = v as PointerEvent;
      if (!ok(q)) return;
      let ins = inBox(el, q.clientX, q.clientY), gd = !p.xld && !p.lp && !dis() && ins && dOf(q) <= sl;
      rel(); unP();
      cp = gd ? { m: p.m, u: now() + 500 } : null;
      if (!gd && ins) sup();
    }, to);
    let onC = (v: Event) => { if (ok(v as PointerEvent)) ab(!0); };
    on(gt, 'pointercancel', onC, to);
    on(el, 'lostpointercapture', onC, to);
    on(gt, 'scroll', (v) => { let t = v.target; if (ap === p && (t === doc || t === win || (t instanceof Node && t.contains(el)))) cxl(); }, { capture: !0, ...to });
    if (win) on(win, 'blur', () => ab(!1), to);
  }, po);

  on(el, 'keydown', (r) => {
    let e = r as KeyboardEvent, k = e.key;
    if (e.isComposing || e.keyCode === 229 || k === 'Process' || k === 'Dead') return;
    if (k === 'Escape' && sa) { sc = !0; ku = 0; sup(); if (!ea && !ap) setP(!1); return; }
    if (e.defaultPrevented || dis() || nested(el, e.target)) return;
    if (k === 'Enter') {
      let nat = isNat(el, BTN, !0);
      if (e.repeat) { nat ? sup() : e.preventDefault(); return; }
      su = 0; cp = null; ea = !0; setP(!0);
      if (nat) ku = now() + 500; else { e.preventDefault(); o.onPress(mk('keyboard', e)); }
    } else if (isSp(k) && !(isLnk(el) && el.getAttribute('role') !== 'button')) {
      if (!isNat(el, SPC)) e.preventDefault();
      if (!e.repeat) { su = 0; cp = null; sa = !0; sc = !1; setP(!0); }
    }
  }, so);

  on(el, 'keyup', (r) => {
    let e = r as KeyboardEvent, k = e.key;
    if (k === 'Enter' && ea) { ea = !1; if (!sa && !ap) setP(!1); }
    else if (isSp(k) && sa) {
      let x = sc, nat = isNat(el, SPC);
      sa = sc = !1; if (!ea && !ap) setP(!1);
      if (x || dis()) { if (nat) { e.preventDefault(); sup(); } }
      else if (nat) ku = now() + 500;
      else { e.preventDefault(); if (!nested(el, e.target)) o.onPress(mk('keyboard', e)); }
    }
  }, so);

  on(el, 'blur', () => { sa = sc = ea = !1; ku = 0; if (!ap) setP(!1); }, po);
  on(el, 'click', (r) => {
    let e = r as MouseEvent, t = now(), d = dis();
    if (d || t < su) { if (!d) su = 0; cp = null; ku = 0; e.preventDefault(); e.stopImmediatePropagation(); return; }
    if (nested(el, e.target)) return;
    let m: InputModality = e.detail === 0 && t <= ku ? 'keyboard' : cp && t <= cp.u ? cp.m : e.detail === 0 ? 'virtual' : pm('pointerType' in e ? String((e as PointerEvent).pointerType) : '');
    cp = null; ku = 0; o.onPress(mk(m, e));
  }, so);
  on(sig, 'abort', () => { rel(); cp = null; ku = su = 0; sa = sc = ea = !1; setP(!1); }, { once: !0 });
}
