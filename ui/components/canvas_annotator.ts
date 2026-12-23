// <imp-canvas-annotator> — Domain-free DPR 2D <canvas> screenshot/image markup with irreversible redact & non-destructive crop (ui/SPEC.md §7.3 #94).
import { type DrivableHandle, type JsonObject, attachDrivable } from '../core/drivable';
import { isElementInert, registerEscapePreemptor } from '../core/focus';
import { isSafeUrl } from '../core/format';
import { isPlainObject } from '../core/mount';
import { attachPress } from '../core/press';
import { type ResolvedTheme, getResolvedTheme, onThemeChange } from '../theme/index';

export const IMP_CANVAS_ANNOTATOR_TAG = 'imp-canvas-annotator';
export const ANNOTATOR_TOOLS = Object.freeze(['box', 'arrow', 'pen', 'text', 'redact', 'crop'] as const);
export type AnnotatorTool = (typeof ANNOTATOR_TOOLS)[number];
export interface AnnotatorRect { readonly x: number; readonly y: number; readonly w: number; readonly h: number; }
export type AnnotatorPoint = readonly [number, number];
export type AnnotatorShape =
  | ({ readonly kind: 'box'; readonly color?: string } & AnnotatorRect)
  | { readonly kind: 'arrow'; readonly x1: number; readonly y1: number; readonly x2: number; readonly y2: number; readonly color?: string }
  | { readonly kind: 'pen'; readonly points: readonly AnnotatorPoint[]; readonly color?: string }
  | { readonly kind: 'text'; readonly x: number; readonly y: number; readonly text: string; readonly color?: string }
  | ({ readonly kind: 'redact' } & AnnotatorRect)
  | ({ readonly kind: 'crop' } & AnnotatorRect);
export interface CanvasAnnotatorProps { readonly src: string; readonly tool: AnnotatorTool; readonly color?: string; }

interface Palette {
  readonly stroke: string; readonly redact: string; readonly crop: string; readonly textBg: string;
  readonly scrim: string; readonly fontSans: string; readonly textScale: number; readonly forced: boolean;
}

const Host: typeof HTMLElement = typeof HTMLElement !== 'undefined' ? HTMLElement : (class {} as unknown as typeof HTMLElement);
const TOOL_LABELS: Readonly<Record<AnnotatorTool, string>> = { box: 'Box', arrow: 'Arrow', pen: 'Pen', text: 'Text', redact: 'Redact', crop: 'Crop' };
const TOOL_SET = new Set<string>(ANNOTATOR_TOOLS), RASTER_DATA_RE = /^data:image\/(?:png|jpeg|jpg|webp|gif|avif|bmp)(?:;[a-z0-9=.-]+)*;base64,[a-z0-9+/=\s]+$/i;
const UPGRADE = ['src', 'tool', 'color'] as const, MAX_HISTORY = 100, MIN_SHAPE_PX = 2, MIN_CROP_PX = 8;
const isSafeImgSrc = (s: string): boolean => RASTER_DATA_RE.test(s) || (isSafeUrl(s) && !/^mailto:/i.test(s));

const isTool = (v: unknown): v is AnnotatorTool => typeof v === 'string' && TOOL_SET.has(v);
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const clamp = (v: number, lo: number, hi: number): number => Math.min(hi, Math.max(lo, v));
const normRect = (ax: number, ay: number, bx: number, by: number): AnnotatorRect => ({ x: Math.min(ax, bx), y: Math.min(ay, by), w: Math.abs(bx - ax), h: Math.abs(by - ay) });
const sanitizeColor = (raw: string | undefined): string | undefined => {
  const s = raw?.trim();
  return s && s.length <= 96 && !/[;{}<>\\]|url\s*\(/i.test(s) ? s : undefined;
};
const paletteFromTheme = (t: ResolvedTheme): Palette => ({
  stroke: t.forcedColors ? 'Highlight' : t.colors['--imp-danger'],
  redact: t.forcedColors ? 'CanvasText' : t.scheme === 'dark' ? t.colors['--imp-bg'] : t.colors['--imp-fg'],
  crop: t.forcedColors ? 'Highlight' : t.colors['--imp-accent'],
  textBg: t.forcedColors ? 'Canvas' : t.colors['--imp-surface-1'],
  scrim: t.colors['--imp-scrim'], fontSans: t.fontSans, textScale: t.textScale, forced: t.forcedColors,
});
const isSecurityErr = (e: unknown): boolean =>
  (e instanceof DOMException && e.name === 'SecurityError') || (e instanceof Error && /tainted|cross-origin|security/i.test(e.message));
const taintError = (): DOMException => new DOMException('Canvas export blocked: cross-origin source image is tainted', 'SecurityError');

function parseShape(raw: unknown, maxW: number, maxH: number, fallbackColor: string | undefined): AnnotatorShape | null {
  if (!isPlainObject(raw) || !isTool(raw['kind'])) return null;
  const k = raw['kind'], col = sanitizeColor(typeof raw['color'] === 'string' ? raw['color'] : undefined) ?? fallbackColor;
  const cx = (n: number): number => (maxW > 0 ? clamp(n, 0, maxW) : Math.max(0, n));
  const cy = (n: number): number => (maxH > 0 ? clamp(n, 0, maxH) : Math.max(0, n));
  if (k === 'box' || k === 'redact' || k === 'crop') {
    if (!isNum(raw['x']) || !isNum(raw['y']) || !isNum(raw['w']) || !isNum(raw['h'])) return null;
    const r = normRect(cx(raw['x']), cy(raw['y']), cx(raw['x'] + raw['w']), cy(raw['y'] + raw['h']));
    if (r.w < (k === 'crop' ? MIN_CROP_PX : 1) || r.h < (k === 'crop' ? MIN_CROP_PX : 1)) return null;
    return k === 'box' ? Object.freeze({ kind: 'box', ...r, ...(col ? { color: col } : {}) }) : Object.freeze({ kind: k, ...r });
  }
  if (k === 'arrow') {
    if (!isNum(raw['x1']) || !isNum(raw['y1']) || !isNum(raw['x2']) || !isNum(raw['y2'])) return null;
    const x1 = cx(raw['x1']), y1 = cy(raw['y1']), x2 = cx(raw['x2']), y2 = cy(raw['y2']);
    return Math.hypot(x2 - x1, y2 - y1) >= 1 ? Object.freeze({ kind: 'arrow', x1, y1, x2, y2, ...(col ? { color: col } : {}) }) : null;
  }
  if (k === 'pen') {
    if (!Array.isArray(raw['points']) || raw['points'].length < 2 || raw['points'].length > 8_192) return null;
    const pts: AnnotatorPoint[] = [];
    for (const p of raw['points']) {
      if (!Array.isArray(p) || p.length < 2 || !isNum(p[0]) || !isNum(p[1])) return null;
      pts.push(Object.freeze([cx(p[0]), cy(p[1])] as const));
    }
    return Object.freeze({ kind: 'pen', points: Object.freeze(pts), ...(col ? { color: col } : {}) });
  }
  const text = typeof raw['text'] === 'string' ? raw['text'].replace(/[\x00-\x1f\x7f]/g, ' ').trim().slice(0, 240) : '';
  return isNum(raw['x']) && isNum(raw['y']) && text ? Object.freeze({ kind: 'text', x: cx(raw['x']), y: cy(raw['y']), text, ...(col ? { color: col } : {}) }) : null;
}

export class ImpCanvasAnnotator extends Host {
  static readonly observedAttributes = ['src', 'tool', 'color', 'dir'] as const;
  private _src = ''; private _tool: AnnotatorTool = 'box'; private _color: string | undefined;
  private _img: HTMLImageElement | null = null; private _natW = 0; private _natH = 0; private _loadGen = 0;
  private _items: readonly AnnotatorShape[] = Object.freeze([]);
  private _undo: (readonly AnnotatorShape[])[] = []; private _redo: (readonly AnnotatorShape[])[] = [];
  private _draft: AnnotatorShape | null = null; private _dragStart: AnnotatorPoint | null = null;
  private _penPts: AnnotatorPoint[] = []; private _pointerId: number | null = null;
  private _textPos: AnnotatorPoint | null = null; private _skipBlur = false; private _refl = false;
  private _pal: Palette = paletteFromTheme(getResolvedTheme());
  private _ac: AbortController | null = null; private _dprAc: AbortController | null = null;
  private _ro: ResizeObserver | null = null; private _roRaf = 0; private _drv: DrivableHandle | null = null;
  private _stage: HTMLDivElement | null = null; private _canvas: HTMLCanvasElement | null = null;
  private _placeholder: HTMLDivElement | null = null; private _textInput: HTMLInputElement | null = null;
  private _undoBtn: HTMLButtonElement | null = null; private _redoBtn: HTMLButtonElement | null = null;
  private _resetCropBtn: HTMLButtonElement | null = null; private _clearBtn: HTMLButtonElement | null = null;
  private readonly _toolBtns = new Map<AnnotatorTool, HTMLButtonElement>();

  get src(): string { return this._src; }
  set src(v: string) { const n = v ?? ''; if (this._src !== n) { this._src = n; this._setAttr('src', n || null); if (this._ac) this._loadImage(); } }
  get tool(): AnnotatorTool { return this._tool; }
  set tool(v: AnnotatorTool) { const n: AnnotatorTool = isTool(v) ? v : 'box'; if (this._tool !== n) { this._cancelActive(); this._tool = n; this._setAttr('tool', n); this._syncUi(); this._render(); this._drv?.bumpEpoch(); } }
  get color(): string | undefined { return this._color; }
  set color(v: string | undefined) { const n = sanitizeColor(v); if (this._color !== n) { this._color = n; this._setAttr('color', n ?? null); this._render(); this._drv?.bumpEpoch(); } }
  get annotations(): readonly AnnotatorShape[] { return this._items; }
  get canUndo(): boolean { return this._undo.length > 0; }
  get canRedo(): boolean { return this._redo.length > 0; }
  get naturalWidth(): number { return this._natW; }
  get naturalHeight(): number { return this._natH; }
  get textEditing(): boolean { return this._textPos !== null; }
  get crop(): AnnotatorRect | null {
    for (let i = this._items.length - 1; i >= 0; i--) { const s = this._items[i]!; if (s.kind === 'crop') return { x: s.x, y: s.y, w: s.w, h: s.h }; }
    return null;
  }

  connectedCallback(): void {
    const rec = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(rec, k)) { const v = rec[k]; delete rec[k]; rec[k] = v; }
    if (!this._src && this.hasAttribute('src')) this._src = this.getAttribute('src') ?? '';
    const at = this.getAttribute('tool'); if (isTool(at)) this._tool = at; else this._setAttr('tool', this._tool);
    if (this._color === undefined && this.hasAttribute('color')) this._color = sanitizeColor(this.getAttribute('color') ?? undefined);
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    this._pal = paletteFromTheme(getResolvedTheme());
    this._ensureDom(ac.signal);
    onThemeChange((t) => { this._pal = paletteFromTheme(t); this._render(); }, { signal: ac.signal });
    registerEscapePreemptor(() => !isElementInert(this) && (this._textPos !== null || this._pointerId !== null) && (this._cancelActive(true), true), ac.signal);
    if (typeof ResizeObserver === 'function' && this._stage) {
      this._ro?.disconnect(); this._ro = new ResizeObserver(() => { const w = this.ownerDocument.defaultView; if (!w?.requestAnimationFrame) { this._render(); return; } if (!this._roRaf) this._roRaf = w.requestAnimationFrame(() => { this._roRaf = 0; if (this._ac) this._render(); }); }); this._ro.observe(this._stage);
    }
    this._watchDpr();
    this._drv = attachDrivable(this, {
      kind: 'canvas-annotator', label: () => this.getAttribute('aria-label')?.trim() || 'Image annotator',
      state: (): JsonObject => {
        const c = this.crop;
        return { loaded: this._img !== null, naturalWidth: this._natW, naturalHeight: this._natH, tool: this._tool, ...(this._color ? { color: this._color } : {}), count: this._items.length, kinds: this._items.map((s) => s.kind), canUndo: this.canUndo, canRedo: this.canRedo, textEditing: this.textEditing, crop: c ? { x: c.x, y: c.y, w: c.w, h: c.h } : null };
      },
      commands: [
        { id: 'annotator.set_tool', title: 'Select annotation tool', description: 'Switches the active canvas markup tool', door: 'two-way', capabilities: ['ui.navigate'], argsSchema: { type: 'object', required: ['tool'], properties: { tool: { type: 'string', enum: [...ANNOTATOR_TOOLS] } }, additionalProperties: false }, run: (a) => { if (!isTool(a['tool'])) throw new Error('Invalid tool'); this.tool = a['tool']; return this._tool; } },
        { id: 'annotator.add_shape', title: 'Add annotation shape', description: 'Appends a box, arrow, pen, text, redact, or crop item', door: 'two-way', capabilities: ['ui.navigate'], argsSchema: { type: 'object', required: ['kind'], properties: { kind: { type: 'string', enum: [...ANNOTATOR_TOOLS] } }, additionalProperties: true }, run: (a) => { if (!this.addShape(a as unknown as AnnotatorShape)) throw new Error('Invalid shape'); return this._items.length; } },
        { id: 'annotator.undo', title: 'Undo annotation', description: 'Undoes the last annotation action', door: 'two-way', capabilities: ['ui.navigate'], run: () => this.undo() },
        { id: 'annotator.redo', title: 'Redo annotation', description: 'Redoes the last undone annotation action', door: 'two-way', capabilities: ['ui.navigate'], run: () => this.redo() },
        { id: 'annotator.clear', title: 'Clear annotations', description: 'Clears all annotations and active crop', door: 'two-way', capabilities: ['ui.navigate'], run: () => (this.clear(), true) },
      ],
    }, { signal: ac.signal });
    this._syncUi(); this._loadImage();
  }
  connectedMoveCallback(): void { /* preserve image and undo history across atomic moveBefore() */ }
  disconnectedCallback(): void { this._cancelActive(); this._loadGen++; if (this._roRaf) { this.ownerDocument.defaultView?.cancelAnimationFrame(this._roRaf); this._roRaf = 0; } this._ro?.disconnect(); this._ro = null; this._dprAc?.abort(); this._dprAc = null; this._ac?.abort(); this._ac = null; this._drv = null; }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || this._refl) return;
    if (name === 'src') { this._src = next ?? ''; if (this._ac) this._loadImage(); }
    else if (name === 'tool') { this._cancelActive(); this._tool = isTool(next) ? next : 'box'; this._syncUi(); this._render(); }
    else if (name === 'color') { this._color = sanitizeColor(next ?? undefined); this._render(); }
    else if (name === 'dir') this._render();
    this._drv?.bumpEpoch();
  }

  addShape(shape: AnnotatorShape): boolean {
    const parsed = parseShape(shape, this._natW, this._natH, this._color);
    return parsed ? (this._commit([...this._items, parsed]), true) : false;
  }
  undo(): boolean {
    this._cancelActive(); const prev = this._undo.pop();
    return prev ? (this._redo.push(this._items), this._items = prev, this._afterMutation(), true) : false;
  }
  redo(): boolean {
    this._cancelActive(); const next = this._redo.pop();
    return next ? (this._undo.push(this._items), this._items = next, this._afterMutation(), true) : false;
  }
  resetCrop(): boolean { return this.crop ? (this._cancelActive(), this._commit(this._items.filter((s) => s.kind !== 'crop')), true) : false; }
  clear(): void { this._cancelActive(); if (this._items.length) this._commit([]); }

  exportDataUrl(type = 'image/png', quality?: number): string {
    const out = this._renderExportCanvas();
    try { return out.toDataURL(type, quality); } catch (err) { throw isSecurityErr(err) ? taintError() : err; }
  }
  async exportBlob(type = 'image/png', quality?: number): Promise<Blob> {
    const out = this._renderExportCanvas();
    return new Promise<Blob>((resolve, reject) => {
      try { out.toBlob((blob) => (blob ? resolve(blob) : reject(new Error('Canvas encoding failed'))), type, quality); }
      catch (err) { reject(isSecurityErr(err) ? taintError() : err); }
    });
  }

  private _setAttr(k: string, v: string | null): void { this._refl = true; if (v === null) this.removeAttribute(k); else this.setAttribute(k, v); this._refl = false; }
  private _view(): AnnotatorRect { return this.crop ?? { x: 0, y: 0, w: Math.max(1, this._natW), h: Math.max(1, this._natH) }; }
  private _isRtl(): boolean { return this.closest('[dir]')?.getAttribute('dir') === 'rtl'; }

  private _commit(next: readonly AnnotatorShape[]): void {
    this._undo.push(this._items); if (this._undo.length > MAX_HISTORY) this._undo.shift();
    this._redo.length = 0; this._items = Object.freeze([...next]); this._afterMutation();
  }
  private _afterMutation(): void {
    this._syncUi(); this._render(); this._drv?.bumpEpoch();
    this.dispatchEvent(new CustomEvent('imp-change', {
      bubbles: true, composed: true,
      detail: { annotations: this._items, count: this._items.length, crop: this.crop, canUndo: this.canUndo, canRedo: this.canRedo },
    }));
  }
  private _watchDpr(): void {
    this._dprAc?.abort();
    const win = this.ownerDocument.defaultView;
    if (!win || typeof win.matchMedia !== 'function' || !this._ac) return;
    const dac = (this._dprAc = new AbortController());
    win.matchMedia(`(resolution: ${win.devicePixelRatio || 1}dppx)`).addEventListener('change', () => { this._render(); this._watchDpr(); }, { signal: dac.signal, once: true });
  }

  private _ensureDom(signal: AbortSignal): void {
    if (!this._stage) {
      const doc = this.ownerDocument;
      const bar = doc.createElement('div'); bar.dataset['part'] = 'toolbar'; bar.setAttribute('role', 'toolbar'); bar.setAttribute('aria-label', 'Annotation tools');
      const tg = doc.createElement('div'); tg.dataset['part'] = 'tool-group';
      this._toolBtns.clear();
      for (const t of ANNOTATOR_TOOLS) {
        const b = doc.createElement('button'); b.type = 'button'; b.dataset['part'] = 'tool'; b.dataset['tool'] = t;
        b.textContent = TOOL_LABELS[t]; b.setAttribute('aria-pressed', String(t === this._tool));
        this._toolBtns.set(t, b); tg.append(b);
      }
      const ag = doc.createElement('div'); ag.dataset['part'] = 'action-group';
      const mkAct = (act: string, label: string): HTMLButtonElement => {
        const b = doc.createElement('button'); b.type = 'button'; b.dataset['part'] = 'action'; b.dataset['action'] = act; b.textContent = label; ag.append(b); return b;
      };
      [this._undoBtn, this._redoBtn, this._resetCropBtn, this._clearBtn] = [mkAct('undo', 'Undo'), mkAct('redo', 'Redo'), mkAct('reset-crop', 'Reset crop'), mkAct('clear', 'Clear')];
      this._resetCropBtn.hidden = true;
      bar.append(tg, ag);
      const stage = (this._stage = doc.createElement('div')); stage.dataset['part'] = 'stage';
      const cv = (this._canvas = doc.createElement('canvas')); cv.dataset['part'] = 'canvas'; cv.setAttribute('role', 'img'); cv.setAttribute('aria-label', 'Annotation canvas'); cv.tabIndex = 0; cv.hidden = true;
      const ph = (this._placeholder = doc.createElement('div')); ph.dataset['part'] = 'placeholder'; ph.textContent = 'No image loaded';
      const inp = (this._textInput = doc.createElement('input')); inp.type = 'text'; inp.dataset['part'] = 'text-input'; inp.setAttribute('aria-label', 'Annotation text'); inp.maxLength = 240; inp.hidden = true;
      stage.append(cv, ph, inp);
      this.replaceChildren(bar, stage);
    }
    for (const [t, b] of this._toolBtns) attachPress(b, { onPress: () => { this.tool = t; }, signal });
    attachPress(this._undoBtn!, { onPress: () => { this.undo(); }, disabled: () => !this.canUndo, signal });
    attachPress(this._redoBtn!, { onPress: () => { this.redo(); }, disabled: () => !this.canRedo, signal });
    attachPress(this._resetCropBtn!, { onPress: () => { this.resetCrop(); }, signal });
    attachPress(this._clearBtn!, { onPress: () => { this.clear(); }, disabled: () => !this._items.length, signal });

    const cv = this._canvas!, inp = this._textInput!;
    cv.addEventListener('pointerdown', (e) => this._onDown(e), { signal });
    cv.addEventListener('pointermove', (e) => this._onMove(e), { signal });
    cv.addEventListener('pointerup', (e) => this._onUp(e), { signal });
    cv.addEventListener('pointercancel', (e) => { if (e.pointerId === this._pointerId) this._abortPointer(); }, { signal });
    cv.addEventListener('lostpointercapture', (e) => { if (e.pointerId === this._pointerId) this._abortPointer(); }, { signal });
    inp.addEventListener('keydown', (e) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); this._closeText(false, true); }
      else if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); this._closeText(true, true); }
    }, { signal });
    inp.addEventListener('blur', () => { if (!this._skipBlur && this._textPos) this._closeText(true, false); }, { signal });
    this.addEventListener('keydown', (e) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'Escape' && (this._textPos !== null || this._pointerId !== null)) { e.preventDefault(); e.stopPropagation(); this._cancelActive(true); return; }
      if (e.target === inp || e.altKey || !(e.metaKey || e.ctrlKey)) return;
      const k = e.key.toLowerCase();
      if (k === 'z') { e.preventDefault(); if (e.shiftKey) this.redo(); else this.undo(); }
      else if (k === 'y' && e.ctrlKey && !e.metaKey && !e.shiftKey) { e.preventDefault(); this.redo(); }
    }, { signal });
  }

  private _syncUi(): void {
    for (const [t, b] of this._toolBtns) b.setAttribute('aria-pressed', String(t === this._tool));
    if (this._undoBtn) this._undoBtn.disabled = !this.canUndo;
    if (this._redoBtn) this._redoBtn.disabled = !this.canRedo;
    if (this._resetCropBtn) this._resetCropBtn.hidden = !this.crop;
    if (this._clearBtn) this._clearBtn.disabled = !this._items.length;
  }

  private _loadImage(): void {
    const gen = ++this._loadGen, raw = this._src.trim();
    this._cancelActive(); this._img = null; this._natW = this._natH = 0;
    const setStage = (state: 'empty' | 'loading' | 'ready' | 'error', msg: string): void => {
      this.dataset['state'] = state;
      if (this._canvas) this._canvas.hidden = state !== 'ready';
      if (this._placeholder) { this._placeholder.hidden = state === 'ready'; this._placeholder.textContent = msg; }
      this._drv?.bumpEpoch();
      if (state === 'error') this.dispatchEvent(new CustomEvent('imp-error', { bubbles: true, composed: true, detail: { message: msg } }));
    };
    if (!raw || !isSafeImgSrc(raw)) { setStage(raw ? 'error' : 'empty', raw ? 'Unsupported image source' : 'No image loaded'); return; }
    setStage('loading', 'Loading image…');
    const img = new Image(); img.decoding = 'async';
    img.onload = () => {
      if (gen !== this._loadGen || !this._ac) return;
      [this._img, this._natW, this._natH] = [img, Math.max(1, img.naturalWidth || img.width), Math.max(1, img.naturalHeight || img.height)];
      setStage('ready', ''); this._render();
      this.dispatchEvent(new CustomEvent('imp-load', { bubbles: true, composed: true, detail: { width: this._natW, height: this._natH } }));
    };
    img.onerror = () => { if (gen === this._loadGen && this._ac) setStage('error', 'Failed to load image'); };
    img.src = raw;
  }

  private _toImagePoint(e: PointerEvent): AnnotatorPoint | null {
    if (!this._canvas || !this._img) return null;
    const r = this._canvas.getBoundingClientRect(), v = this._view();
    return r.width > 0 && r.height > 0
      ? [clamp(v.x + ((e.clientX - r.left) / r.width) * v.w, v.x, v.x + v.w), clamp(v.y + ((e.clientY - r.top) / r.height) * v.h, v.y, v.y + v.h)]
      : null;
  }

  private _onDown(e: PointerEvent): void {
    if (!this._img || !this._canvas || (e.pointerType === 'mouse' && e.button !== 0) || this._pointerId !== null) return;
    const pt = this._toImagePoint(e); if (!pt) return;
    e.preventDefault();
    if (this._textPos) this._closeText(true, false);
    if (this._tool === 'text') { this._openText(pt, e.clientX, e.clientY); return; }
    this._canvas.focus({ preventScroll: true });
    [this._pointerId, this._dragStart, this._penPts, this._draft] = [e.pointerId, pt, this._tool === 'pen' ? [pt] : [], null];
    try { this._canvas.setPointerCapture(e.pointerId); } catch { /* synthetic events */ }
  }

  private _onMove(e: PointerEvent): void {
    if (e.pointerId !== this._pointerId || !this._dragStart) return;
    const pt = this._toImagePoint(e); if (!pt) return;
    e.preventDefault();
    const [sx, sy] = this._dragStart, t = this._tool, col = this._color ? { color: this._color } : {};
    if (t === 'pen') {
      const last = this._penPts[this._penPts.length - 1]!;
      if (Math.hypot(pt[0] - last[0], pt[1] - last[1]) >= 0.75 && this._penPts.length < 8_192) this._penPts.push(pt);
      this._draft = this._penPts.length >= 2 ? { kind: 'pen', points: this._penPts, ...col } : null;
    } else if (t === 'arrow') this._draft = { kind: 'arrow', x1: sx, y1: sy, x2: pt[0], y2: pt[1], ...col };
    else if (t === 'box') this._draft = { kind: 'box', ...normRect(sx, sy, pt[0], pt[1]), ...col };
    else if (t === 'redact' || t === 'crop') this._draft = { kind: t, ...normRect(sx, sy, pt[0], pt[1]) };
    this._render();
  }

  private _onUp(e: PointerEvent): void {
    if (e.pointerId !== this._pointerId || !this._dragStart) return;
    this._onMove(e);
    const d = this._draft; this._abortPointer();
    if (!d) return;
    const ok = d.kind === 'pen' ? d.points.length >= 2 : d.kind === 'arrow' ? Math.hypot(d.x2 - d.x1, d.y2 - d.y1) >= MIN_SHAPE_PX
      : d.kind === 'crop' ? d.w >= MIN_CROP_PX && d.h >= MIN_CROP_PX : d.kind !== 'text' && d.w >= MIN_SHAPE_PX && d.h >= MIN_SHAPE_PX;
    if (ok) this.addShape(d);
  }

  private _abortPointer(): void {
    const pid = this._pointerId;
    [this._pointerId, this._dragStart, this._draft, this._penPts] = [null, null, null, []];
    if (pid !== null && this._canvas) { try { if (this._canvas.hasPointerCapture(pid)) this._canvas.releasePointerCapture(pid); } catch { /* ignore */ } }
    this._render();
  }

  private _openText(pt: AnnotatorPoint, clientX: number, clientY: number): void {
    const inp = this._textInput, st = this._stage; if (!inp || !st) return;
    const r = st.getBoundingClientRect(), rawX = this._isRtl() ? r.right - clientX : clientX - r.left;
    inp.style.setProperty('--_text-x', `${clamp(Math.round(rawX), 4, Math.max(4, Math.round(r.width - 136)))}px`);
    inp.style.setProperty('--_text-y', `${clamp(Math.round(clientY - r.top - 14), 4, Math.max(4, Math.round(r.height - 40)))}px`);
    inp.value = ''; inp.hidden = false; this._textPos = pt; inp.focus({ preventScroll: true }); this._drv?.bumpEpoch();
  }

  private _closeText(commit: boolean, focusCanvas: boolean): void {
    const pos = this._textPos, inp = this._textInput; if (!pos || !inp) return;
    const val = inp.value.replace(/[\x00-\x1f\x7f]/g, ' ').trim().slice(0, 240);
    this._textPos = null; this._skipBlur = true;
    try { inp.value = ''; inp.hidden = true; } finally { this._skipBlur = false; }
    if (commit && val) this.addShape({ kind: 'text', x: pos[0], y: pos[1], text: val, ...(this._color ? { color: this._color } : {}) });
    else this._drv?.bumpEpoch();
    if (focusCanvas && this._canvas && !this._canvas.hidden) this._canvas.focus({ preventScroll: true });
  }

  private _cancelActive(focusCanvas = false): void {
    if (this._pointerId !== null) this._abortPointer();
    if (this._textPos !== null) this._closeText(false, focusCanvas);
  }

  private _render(): void {
    const cv = this._canvas, st = this._stage, img = this._img; if (!cv || !st || !img) return;
    const v = this._view(), dpr = clamp(this.ownerDocument.defaultView?.devicePixelRatio || 1, 1, 4);
    const fs = this.hasAttribute('data-fit-stage'); const maxH = fs && st.clientHeight > 0 ? st.clientHeight : 520;
    const fit = Math.min(1, Math.max(fs ? 1 : 64, st.clientWidth || v.w) / v.w, maxH / v.h);
    const cssW = Math.max(1, Math.round(v.w * fit)), cssH = Math.max(1, Math.round(v.h * fit));
    const rs = fs ? Math.min(Math.max(dpr, v.w / cssW, v.h / cssH), Math.max(dpr, 2_560 / Math.max(cssW, cssH))) : dpr; const pxW = Math.max(1, Math.round(cssW * rs)); const pxH = Math.max(1, Math.round(cssH * rs));
    if (cv.width !== pxW) cv.width = pxW;
    if (cv.height !== pxH) cv.height = pxH;
    const sw = `${cssW}px`, sh = `${cssH}px`; if (cv.style.inlineSize !== sw) cv.style.inlineSize = sw; if (cv.style.blockSize !== sh) cv.style.blockSize = sh;
    const ctx = cv.getContext('2d');
    if (ctx) this._paint(ctx, img, v, pxW, pxH, this._draft, false);
  }

  private _renderExportCanvas(): HTMLCanvasElement {
    if (!this._img || this._natW <= 0 || this._natH <= 0) throw new Error('No image loaded');
    const raw = this._view(), x = clamp(Math.round(raw.x), 0, this._natW - 1), y = clamp(Math.round(raw.y), 0, this._natH - 1);
    const w = clamp(Math.round(raw.w), 1, this._natW - x), h = clamp(Math.round(raw.h), 1, this._natH - y);
    const dpr = this.hasAttribute('data-fit-stage') ? 1 : clamp(this.ownerDocument.defaultView?.devicePixelRatio || 1, 1, 4);
    const scale = Math.min(dpr, 8_192 / w, 8_192 / h);
    const out = this.ownerDocument.createElement('canvas');
    out.width = Math.max(1, Math.round(w * scale)); out.height = Math.max(1, Math.round(h * scale));
    const ctx = out.getContext('2d');
    if (!ctx) throw new Error('2D canvas context unavailable');
    this._paint(ctx, this._img, { x, y, w, h }, out.width, out.height, null, true);
    try { ctx.getImageData(0, 0, 1, 1); } catch (err) { throw isSecurityErr(err) ? taintError() : err; }
    return out;
  }

  private _paint(ctx: CanvasRenderingContext2D, img: HTMLImageElement, view: AnnotatorRect, outW: number, outH: number, draft: AnnotatorShape | null, exporting: boolean): void {
    const sx = outW / view.w, sy = outH / view.h, pal = this._pal, rtl = this._isRtl();
    const unit = Math.max(1, Math.min(view.w, view.h) / 320), lineW = Math.max(2, 2.5 * unit);
    const scrub = (t: CanvasRenderingContext2D, r: AnnotatorRect, kx: number, ky: number, mw: number, mh: number): void => {
      const x0 = clamp(Math.floor((r.x - view.x) * kx), 0, mw), y0 = clamp(Math.floor((r.y - view.y) * ky), 0, mh);
      const x1 = clamp(Math.ceil((r.x + r.w - view.x) * kx), 0, mw), y1 = clamp(Math.ceil((r.y + r.h - view.y) * ky), 0, mh);
      if (x1 > x0 && y1 > y0) { t.save(); t.setTransform(1, 0, 0, 1, 0, 0); t.globalAlpha = 1; t.globalCompositeOperation = 'source-over'; t.clearRect(x0, y0, x1 - x0, y1 - y0); t.fillStyle = pal.redact; t.fillRect(x0, y0, x1 - x0, y1 - y0); t.restore(); }
    };
    ctx.save(); ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, outW, outH); ctx.imageSmoothingEnabled = true;
    // Pre-scrub 1:1 source pixels before DPR scaling on export so bilinear filtering cannot bleed redacted edges.
    if (exporting && (outW !== view.w || outH !== view.h) && this._items.some((s) => s.kind === 'redact')) {
      const pre = this.ownerDocument.createElement('canvas'); pre.width = Math.max(1, Math.round(view.w)); pre.height = Math.max(1, Math.round(view.h));
      const pctx = pre.getContext('2d');
      if (pctx) { pctx.drawImage(img, view.x, view.y, view.w, view.h, 0, 0, pre.width, pre.height); for (const s of this._items) if (s.kind === 'redact') scrub(pctx, s, pre.width / view.w, pre.height / view.h, pre.width, pre.height); ctx.drawImage(pre, 0, 0, outW, outH); }
      else ctx.drawImage(img, view.x, view.y, view.w, view.h, 0, 0, outW, outH);
    } else ctx.drawImage(img, view.x, view.y, view.w, view.h, 0, 0, outW, outH);

    const drawOne = (s: AnnotatorShape, isDraft: boolean): void => {
      if (s.kind === 'crop') {
        if (!isDraft || exporting) return;
        ctx.save(); ctx.setTransform(sx, 0, 0, sy, -view.x * sx, -view.y * sy); ctx.fillStyle = pal.scrim;
        ctx.fillRect(view.x, view.y, view.w, Math.max(0, s.y - view.y));
        ctx.fillRect(view.x, s.y + s.h, view.w, Math.max(0, view.y + view.h - s.y - s.h));
        ctx.fillRect(view.x, s.y, Math.max(0, s.x - view.x), s.h);
        ctx.fillRect(s.x + s.w, s.y, Math.max(0, view.x + view.w - s.x - s.w), s.h);
        ctx.strokeStyle = pal.crop; ctx.lineWidth = lineW; ctx.setLineDash([6 * unit, 4 * unit]); ctx.strokeRect(s.x, s.y, s.w, s.h);
        ctx.restore(); return;
      }
      if (s.kind === 'redact') { scrub(ctx, s, sx, sy, outW, outH); return; }
      const col = pal.forced ? pal.stroke : (s.color ?? this._color ?? pal.stroke);
      ctx.save(); ctx.setTransform(sx, 0, 0, sy, -view.x * sx, -view.y * sy);
      ctx.globalAlpha = 1; ctx.strokeStyle = col; ctx.fillStyle = col; ctx.lineWidth = lineW; ctx.lineCap = 'round'; ctx.lineJoin = 'round';
      if (s.kind === 'box') ctx.strokeRect(s.x, s.y, s.w, s.h);
      else if (s.kind === 'arrow') {
        const ang = Math.atan2(s.y2 - s.y1, s.x2 - s.x1), head = Math.max(10, lineW * 4.2);
        ctx.beginPath(); ctx.moveTo(s.x1, s.y1); ctx.lineTo(s.x2, s.y2); ctx.stroke();
        ctx.beginPath(); ctx.moveTo(s.x2, s.y2);
        ctx.lineTo(s.x2 - head * Math.cos(ang - Math.PI / 6), s.y2 - head * Math.sin(ang - Math.PI / 6));
        ctx.lineTo(s.x2 - head * Math.cos(ang + Math.PI / 6), s.y2 - head * Math.sin(ang + Math.PI / 6));
        ctx.closePath(); ctx.fill();
      } else if (s.kind === 'pen' && s.points.length >= 2) {
        ctx.beginPath(); ctx.moveTo(s.points[0]![0], s.points[0]![1]);
        for (let i = 1; i < s.points.length; i++) ctx.lineTo(s.points[i]![0], s.points[i]![1]);
        ctx.stroke();
      } else if (s.kind === 'text') {
        const fs = Math.round(Math.max(13, 14 * unit * pal.textScale)), pad = Math.max(4, Math.round(fs * 0.35));
        ctx.font = `600 ${fs}px ${pal.fontSans}`; ctx.textBaseline = 'top'; ctx.direction = rtl ? 'rtl' : 'ltr'; ctx.textAlign = 'left';
        const bw = ctx.measureText(s.text).width + pad * 2, bh = fs + pad * 1.6;
        ctx.fillStyle = pal.textBg; ctx.fillRect(s.x, s.y, bw, bh);
        ctx.lineWidth = Math.max(1.5, lineW * 0.65); ctx.strokeRect(s.x, s.y, bw, bh);
        ctx.fillStyle = col; ctx.fillText(s.text, s.x + pad, s.y + pad * 0.8);
      }
      ctx.restore();
    };
    for (const s of this._items) drawOne(s, false);
    if (draft) drawOne(draft, true);
    ctx.restore();
  }
}

if (typeof customElements !== 'undefined' && !customElements.get(IMP_CANVAS_ANNOTATOR_TAG)) customElements.define(IMP_CANVAS_ANNOTATOR_TAG, ImpCanvasAnnotator);
declare global { interface HTMLElementTagNameMap { 'imp-canvas-annotator': ImpCanvasAnnotator; } }
