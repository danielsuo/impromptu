const MAX_CAPTURE_DIM = 3840;
const MIN_FEEDBACK_ZOOM = 1;
const MAX_FEEDBACK_ZOOM = 5;
const FEEDBACK_COLORS = ['#e04f44', '#eab308', '#38bdf8', '#4ade80', '#f4f4f5'];
const FEEDBACK_COLOR_NAMES = ['Red', 'Yellow', 'Sky', 'Green', 'White'];

type FeedbackTool = 'box' | 'arrow' | 'pen' | 'redact';

interface FeedbackPt {
  x: number;
  y: number;
}

type FeedbackDrawOp =
  | {kind: 'box'; color: string; x0: number; y0: number; x1: number; y1: number}
  | {
      kind: 'arrow';
      color: string;
      x0: number;
      y0: number;
      x1: number;
      y1: number;
    }
  | {kind: 'pen'; color: string; pts: FeedbackPt[]}
  | {kind: 'redact'; x0: number; y0: number; x1: number; y1: number};

const SVG_NS = 'http://www.w3.org/2000/svg';

type FeedbackIconKind = FeedbackTool | 'color' | 'undo' | 'clear';

/**
 * Build a crisp 16x16 SVG icon for annotation toolbar buttons.
 * @param {string} kind Icon identifier.
 * @param {string=} activeColor Active stroke/fill tint for the color icon.
 * @return {!SVGSVGElement} Configured SVG element.
 */
function createToolbarIconSvg(
  kind: FeedbackIconKind,
  activeColor = FEEDBACK_COLORS[0],
): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', '16');
  svg.setAttribute('height', '16');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '2');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');

  const add = (tag: string, attrs: Record<string, string>) => {
    const el = document.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    svg.appendChild(el);
  };

  if (kind === 'box') {
    add('rect', {x: '4', y: '5', width: '16', height: '14', rx: '2'});
  } else if (kind === 'arrow') {
    add('line', {x1: '5', y1: '19', x2: '19', y2: '5'});
    add('polyline', {points: '9 5 19 5 19 15'});
  } else if (kind === 'pen') {
    add('path', {d: 'M12 20h9'});
    add('path', {d: 'M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z'});
  } else if (kind === 'redact') {
    add('rect', {x: '3', y: '5', width: '18', height: '14', rx: '2'});
    add('path', {d: 'M9 5v14M15 5v14M3 12h18'});
  } else if (kind === 'color') {
    add('circle', {
      cx: '12',
      cy: '12',
      r: '8',
      'stroke-width': '1.8',
      fill: 'none',
    });
    add('circle', {
      cx: '12',
      cy: '12',
      r: '5',
      fill: activeColor,
      stroke: 'none',
    });
  } else if (kind === 'undo') {
    add('path', {d: 'M3 7v6h6'});
    add('path', {d: 'M21 17a9 9 0 0 0-9-9 9 9 0 0 0-6 2.3L3 13'});
  } else if (kind === 'clear') {
    add('path', {d: 'M3 6h18'});
    add('path', {d: 'M8 6V4h8v2'});
    add('path', {d: 'M19 6l-1 14H6L5 6'});
    add('path', {d: 'M10 11v6M14 11v6'});
  }
  return svg;
}

/**
 * Create an SVG-icon button element with non-null attributes and click handler.
 * @param {!SVGSVGElement} iconSvg Inline SVG icon element.
 * @param {!Object} attrs Attribute map.
 * @param {function(!MouseEvent): void} onClick Click handler.
 * @return {!HTMLButtonElement} Configured button element.
 */
function mkFbIconBtn(
  iconSvg: SVGSVGElement,
  attrs: Record<string, string | null | undefined>,
  onClick: (e: MouseEvent) => void,
): HTMLButtonElement {
  const btn = document.createElement('button');
  btn.type = 'button';
  for (const [k, v] of Object.entries(attrs)) {
    if (v != null) btn.setAttribute(k, v);
  }
  btn.appendChild(iconSvg);
  btn.onclick = onClick;
  return btn;
}

/**
 * Create a button element with clean non-null attributes and click handler.
 * @param {string} label Button text label.
 * @param {!Object} attrs Attribute map.
 * @param {function(!MouseEvent): void} onClick Click handler.
 * @return {!HTMLButtonElement} Configured button element.
 */
function mkFbBtn(
  label: string,
  attrs: Record<string, string | null | undefined>,
  onClick: (e: MouseEvent) => void,
): HTMLButtonElement {
  const btn = document.createElement('button');
  btn.type = 'button';
  for (const [k, v] of Object.entries(attrs)) {
    if (v != null) btn.setAttribute(k, v);
  }
  btn.textContent = label;
  btn.onclick = onClick;
  return btn;
}

/**
 * Check whether a DOM element is a text-editing control.
 * @param {?Element} el Active DOM element.
 * @return {boolean} True when element accepts text input.
 */
function isFeedbackTypingEl(el: Element | null): boolean {
  if (!el) return false;
  const tag = el.tagName;
  return (
    tag === 'INPUT' ||
    tag === 'TEXTAREA' ||
    tag === 'SELECT' ||
    (el as HTMLElement).isContentEditable
  );
}

/**
 * Strip CSS `@starting-style { ... }` blocks (including nested rule blocks) so static
 * SVG foreignObject clones never freeze elements at their initial opacity:0 enter state.
 * @param {string} css Raw CSS stylesheet text.
 * @return {string} CSS with `@starting-style` at-rule blocks removed.
 */
function stripStartingStyleRules(css: string): string {
  if (!css || !css.toLowerCase().includes('@starting-style')) return css;
  let out = '';
  let i = 0;
  const n = css.length;
  const lower = css.toLowerCase();
  while (i < n) {
    const ch = css[i];
    if (ch === "'" || ch === '"') {
      const q = ch;
      out += ch;
      i += 1;
      while (i < n) {
        const c = css[i];
        out += c;
        i += 1;
        if (c === '\\' && i < n) {
          out += css[i];
          i += 1;
        } else if (c === q) {
          break;
        }
      }
      continue;
    }
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      const stop = end === -1 ? n : end + 2;
      out += css.slice(i, stop);
      i = stop;
      continue;
    }
    if (ch === '@' && lower.startsWith('@starting-style', i)) {
      const prev = i > 0 ? css[i - 1] : '';
      const next = css[i + 15] || '';
      const prevOk = !prev || !/[a-zA-Z0-9_-]/.test(prev);
      const nextOk = !next || /\s|\{|\/|;/.test(next);
      if (prevOk && nextOk) {
        let j = i + 15;
        while (j < n && css[j] !== '{' && css[j] !== ';') {
          if (css[j] === '/' && css[j + 1] === '*') {
            const cEnd = css.indexOf('*/', j + 2);
            j = cEnd === -1 ? n : cEnd + 2;
          } else {
            j += 1;
          }
        }
        if (j < n && css[j] === ';') {
          i = j + 1;
          continue;
        }
        if (j < n && css[j] === '{') {
          let depth = 1;
          j += 1;
          while (j < n && depth > 0) {
            const c = css[j];
            if (c === "'" || c === '"') {
              const q = c;
              j += 1;
              while (j < n) {
                if (css[j] === '\\') j += 2;
                else if (css[j] === q) {
                  j += 1;
                  break;
                } else j += 1;
              }
            } else if (c === '/' && css[j + 1] === '*') {
              const cEnd = css.indexOf('*/', j + 2);
              j = cEnd === -1 ? n : cEnd + 2;
            } else if (c === '{') {
              depth += 1;
              j += 1;
            } else if (c === '}') {
              depth -= 1;
              j += 1;
            } else {
              j += 1;
            }
          }
          i = j;
          continue;
        }
      }
    }
    out += ch;
    i += 1;
  }
  return out;
}

interface ClonedScrollChild {
  cloneChild: HTMLElement;
  baseTransform: string;
}

interface ClonedScrollTarget {
  cloneEl: HTMLElement;
  scrollLeft: number;
  scrollTop: number;
  children: ClonedScrollChild[];
}

/**
 * Serialize a CSSRuleList while evaluating `@media` rules against the live viewport
 * (`window.matchMedia`) and stripping `@starting-style` blocks so high-DPI SVG
 * foreignObject rasterization preserves mobile `@media` rules without snapping to desktop.
 * @param {!CSSRuleList} rules Stylesheet or grouping rule list.
 * @return {string} Serialized CSS rules.
 */
function serializeCssRuleList(rules: CSSRuleList): string {
  const out: string[] = [];
  for (const rule of Array.from(rules)) {
    const ctorName = rule.constructor?.name || '';
    if (
      ctorName === 'CSSStartingStyleRule' ||
      rule.cssText.trimStart().toLowerCase().startsWith('@starting-style')
    ) {
      continue;
    }
    // Static SVG foreignObject clones never execute scripts, so upgraded custom
    // elements match `:not(:defined)` and would otherwise be hidden by FOUC CSS.
    if (
      typeof CSSStyleRule !== 'undefined' &&
      rule instanceof CSSStyleRule &&
      rule.selectorText.trim() === ':not(:defined)'
    ) {
      continue;
    }
    if (typeof CSSMediaRule !== 'undefined' && rule instanceof CSSMediaRule) {
      try {
        if (window.matchMedia(rule.conditionText).matches) {
          const inner = serializeCssRuleList(rule.cssRules);
          if (inner) out.push(inner);
        }
      } catch {
        // Ignore invalid/unsupported media queries.
      }
      continue;
    }
    if (
      typeof CSSSupportsRule !== 'undefined' &&
      rule instanceof CSSSupportsRule
    ) {
      const inner = serializeCssRuleList(rule.cssRules);
      if (inner) out.push(`@supports ${rule.conditionText} {\n${inner}\n}`);
      continue;
    }
    if (ctorName === 'CSSLayerBlockRule') {
      const layerRule = rule as unknown as {
        name?: string;
        cssRules?: CSSRuleList;
      };
      if (layerRule.cssRules) {
        const inner = serializeCssRuleList(layerRule.cssRules);
        if (inner) {
          out.push(
            `@layer ${layerRule.name ? `${layerRule.name} ` : ''}{\n${inner}\n}`,
          );
        }
        continue;
      }
    }
    out.push(rule.cssText);
  }
  return out.join('\n');
}

const cssSheetSerializeCache = new WeakMap<CSSStyleSheet, { key: string; css: string }>();

/**
 * Collect CSSOM-serialized rules for every live `<link rel="stylesheet">` and `<style>` node
 * outside feedback overlays, falling back to text stripping when CSSOM is cross-origin restricted.
 * @param {string} overlaySel Selector matching feedback overlay nodes to skip.
 * @return {!Array<?string>} Parallel array of serialized stylesheet texts.
 */
function snapshotDocumentCss(overlaySel: string): Array<string | null> {
  const nodes = Array.from(
    document.querySelectorAll<HTMLLinkElement | HTMLStyleElement>(
      'link[rel="stylesheet"], style',
    ),
  ).filter((el) => !el.closest(overlaySel));
  const vpKey = `${window.innerWidth}x${window.innerHeight}`;
  return nodes.map((el) => {
    try {
      const sheet = el.sheet;
      if (sheet) {
        const rules = sheet.cssRules;
        const cacheKey = `${vpKey}:${rules.length}:${el.tagName === 'STYLE' ? (el.textContent?.length ?? 0) : (el as HTMLLinkElement).href}`;
        const hit = cssSheetSerializeCache.get(sheet);
        if (hit && hit.key === cacheKey) return hit.css;
        const css = serializeCssRuleList(rules);
        cssSheetSerializeCache.set(sheet, { key: cacheKey, css });
        return css;
      }
    } catch {
      // Cross-origin sheets cannot expose cssRules; fall back below.
    }
    return el.tagName === 'STYLE'
      ? stripStartingStyleRules(el.textContent || '')
      : null;
  });
}

/**
 * Pair live scrolled elements with their cloned counterparts before overlay/script removal.
 * @param {!Element} liveRoot Live documentElement.
 * @param {!Element} cloneRoot Cloned documentElement.
 * @param {string} overlaySel Selector matching feedback overlay nodes to skip.
 * @return {!Array<!ClonedScrollTarget>} Scrolled clone elements with live scroll offsets.
 */
function snapshotScrollOffsets(
  liveRoot: Element,
  cloneRoot: Element,
  overlaySel: string,
): ClonedScrollTarget[] {
  const targets: ClonedScrollTarget[] = [];
  const walk = (liveEl: Element, cloneEl: Element) => {
    if (liveEl.matches(overlaySel)) return;
    const lc = liveEl.children;
    const cc = cloneEl.children;
    const n = Math.min(lc.length, cc.length);
    if (
      liveEl instanceof HTMLElement &&
      cloneEl instanceof HTMLElement &&
      (liveEl.scrollTop > 0 || liveEl.scrollLeft > 0)
    ) {
      const children: ClonedScrollChild[] = [];
      for (let i = 0; i < n; i++) {
        const liveChild = lc[i];
        const cloneChild = cc[i];
        if (liveChild.matches(overlaySel)) continue;
        if (
          !(
            liveChild instanceof HTMLElement &&
            cloneChild instanceof HTMLElement
          )
        ) {
          continue;
        }
        const cs = getComputedStyle(liveChild);
        if (cs.position === 'fixed' || cs.position === 'sticky') continue;
        children.push({
          cloneChild,
          baseTransform:
            cs.transform && cs.transform !== 'none' ? cs.transform : '',
        });
      }
      targets.push({
        cloneEl,
        scrollLeft: liveEl.scrollLeft,
        scrollTop: liveEl.scrollTop,
        children,
      });
    }
    for (let i = 0; i < n; i++) {
      walk(lc[i], cc[i]);
    }
  };
  walk(liveRoot, cloneRoot);
  return targets;
}

/**
 * Visually apply captured scroll offsets inside static SVG foreignObject clones via `overflow: hidden`
 * and valid CSS `transform` on non-fixed/non-sticky direct children (since detached SVG clones ignore DOM `scrollTop`).
 * @param {!Array<!ClonedScrollTarget>} targets Recorded scrolled elements in the clone.
 */
function applyClonedScrollOffsets(targets: ClonedScrollTarget[]): void {
  for (const {cloneEl, scrollLeft, scrollTop, children} of targets) {
    cloneEl.style.overflow = 'hidden';
    const shift = `translate(${-scrollLeft}px, ${-scrollTop}px)`;
    for (const {cloneChild, baseTransform} of children) {
      cloneChild.style.transform = baseTransform
        ? `${shift} ${baseTransform}`
        : shift;
    }
  }
}

/**
 * Capture the active viewport (or a specific connected target element cropped to its
 * bounding box) into a high-DPI PNG data URL via SVG foreignObject.
 * Strips feedback overlays from the cloned document so the live modal never blinks.
 * @param {?HTMLElement=} targetEl Optional DOM element to crop to instead of full viewport.
 * @return {!Promise<?string>} PNG data URL or null on failure.
 */
async function captureViewportPng(
  targetEl?: HTMLElement | null,
): Promise<string | null> {
  const w = Math.max(
    1,
    window.innerWidth || document.documentElement.clientWidth || 1280,
  );
  const h = Math.max(
    1,
    window.innerHeight || document.documentElement.clientHeight || 720,
  );
  let crop: {left: number; top: number; cw: number; ch: number} | null = null;
  if (targetEl != null) {
    if (!targetEl.isConnected) return null;
    const rect = targetEl.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const left = Math.max(0, Math.floor(rect.left));
    const top = Math.max(0, Math.floor(rect.top));
    const right = Math.min(w, Math.ceil(rect.right));
    const bottom = Math.min(h, Math.ceil(rect.bottom));
    const cw = right - left;
    const ch = bottom - top;
    if (cw < 4 || ch < 4) return null;
    crop = {left, top, cw, ch};
  }
  const overlaySel =
    '.w-fb-float-root, .w-fb-fab, .imp-fb-fab, .w-fb-veil, .w-fb-popup-veil, imp-feedback-fab, imp-feedback-modal';
  try {
    const liveCanvases = Array.from(
      document.querySelectorAll<HTMLCanvasElement>('canvas'),
    ).filter((c) => !c.closest(overlaySel));
    const canvasData = liveCanvases.map((c) => {
      try {
        return c.toDataURL('image/png');
      } catch {
        return null;
      }
    });
    const liveCss = snapshotDocumentCss(overlaySel);
    await new Promise<void>((r) => setTimeout(r, 0));

    const clone = document.documentElement.cloneNode(true) as HTMLElement;
    const scrolledTargets = snapshotScrollOffsets(
      document.documentElement,
      clone,
      overlaySel,
    );
    await new Promise<void>((r) => setTimeout(r, 0));
    clone.setAttribute('xmlns', 'http://www.w3.org/1999/xhtml');
    clone.setAttribute('data-imp-capture', '1');
    clone
      .querySelectorAll(`${overlaySel}, script`)
      .forEach((el) => el.remove());

    const clonedStyleNodes = Array.from(
      clone.querySelectorAll<HTMLLinkElement | HTMLStyleElement>(
        'link[rel="stylesheet"], style',
      ),
    );
    if (clonedStyleNodes.length === liveCss.length) {
      clonedStyleNodes.forEach((node, idx) => {
        const cssText = liveCss[idx];
        if (cssText == null || !node.parentNode) return;
        if (node.tagName === 'LINK') {
          const st = document.createElement('style');
          st.textContent = cssText;
          node.parentNode.replaceChild(st, node);
        } else {
          node.textContent = cssText;
        }
      });
    } else {
      clone.querySelectorAll('style').forEach((st) => {
        if (st.textContent) {
          st.textContent = stripStartingStyleRules(st.textContent);
        }
      });
    }
    const settleStyle = document.createElement('style');
    settleStyle.textContent = [
      'html[data-imp-capture="1"] *,',
      'html[data-imp-capture="1"] *::before,',
      'html[data-imp-capture="1"] *::after {',
      '  transition: none !important;',
      '  transition-duration: 0s !important;',
      '  transition-delay: 0s !important;',
      '  animation: none !important;',
      '  animation-duration: 0s !important;',
      '  animation-delay: 0s !important;',
      '  content-visibility: visible !important;',
      '}',
    ].join('\n');
    (clone.querySelector('head') || clone).appendChild(settleStyle);

    const cs = getComputedStyle(document.documentElement);
    for (const v of [
      '--bg',
      '--imp-surface-canvas',
      '--surface',
      '--soft',
      '--bd',
      '--fg',
      '--muted',
      '--accent',
      '--bad',
    ]) {
      const val = cs.getPropertyValue(v).trim();
      if (val) clone.style.setProperty(v, val);
    }
    clone.style.width = `${w}px`;
    clone.style.height = `${h}px`;
    clone.style.margin = '0';
    const rootBg =
      cs.backgroundColor &&
      cs.backgroundColor !== 'rgba(0, 0, 0, 0)' &&
      cs.backgroundColor !== 'transparent'
        ? cs.backgroundColor
        : getComputedStyle(document.body).backgroundColor;
    if (
      rootBg &&
      rootBg !== 'rgba(0, 0, 0, 0)' &&
      rootBg !== 'transparent'
    ) {
      clone.style.backgroundColor = rootBg;
    }
    const cloneBody = clone.querySelector('body') as HTMLElement | null;
    if (cloneBody) {
      cloneBody.style.height = '100%';
      cloneBody.style.minHeight = '100%';
    }
    applyClonedScrollOffsets(scrolledTargets);

    const clonedCanvases = Array.from(clone.querySelectorAll('canvas'));
    clonedCanvases.forEach((cc, idx) => {
      const src = canvasData[idx];
      if (!src || !cc.parentNode) return;
      const img = document.createElement('img');
      img.src = src;
      img.setAttribute('style', cc.getAttribute('style') || '');
      img.width = cc.width;
      img.height = cc.height;
      cc.parentNode.replaceChild(img, cc);
    });

    // Yield one macrotask after DOM cloning before XML serialization so modal animations stay smooth.
    await new Promise<void>((r) => setTimeout(r, 0));

    const rawDpr = window.devicePixelRatio || 1;
    const rasterScale = Math.max(
      1,
      Math.min(
        Math.max(rawDpr, 2),
        MAX_CAPTURE_DIM / w,
        MAX_CAPTURE_DIM / h,
        3,
      ),
    );
    const svgW = Math.max(1, Math.round(w * rasterScale));
    const svgH = Math.max(1, Math.round(h * rasterScale));
    const xhtml = new XMLSerializer()
      .serializeToString(clone)
      .replace(/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/g, '');
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${svgW}" height="${svgH}" viewBox="0 0 ${w} ${h}"><foreignObject width="${w}" height="${h}">${xhtml}</foreignObject></svg>`;
    const svgUrl = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;

    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () =>
        reject(new Error('SVG foreignObject rasterization failed'));
      el.src = svgUrl;
    });

    const out = document.createElement('canvas');
    const ctx = out.getContext('2d');
    if (!ctx) return null;
    if (crop) {
      const outScale = Math.max(
        rasterScale,
        Math.min(
          Math.max(rawDpr, 2),
          MAX_CAPTURE_DIM / crop.cw,
          MAX_CAPTURE_DIM / crop.ch,
          3,
        ),
      );
      const outW = Math.max(1, Math.round(crop.cw * outScale));
      const outH = Math.max(1, Math.round(crop.ch * outScale));
      out.width = outW;
      out.height = outH;
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = 'high';
      const scaleX = (img.naturalWidth || svgW) / w;
      const scaleY = (img.naturalHeight || svgH) / h;
      ctx.drawImage(
        img,
        crop.left * scaleX,
        crop.top * scaleY,
        crop.cw * scaleX,
        crop.ch * scaleY,
        0,
        0,
        outW,
        outH,
      );
    } else {
      out.width = svgW;
      out.height = svgH;
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = 'high';
      ctx.drawImage(img, 0, 0, svgW, svgH);
    }
    if (typeof out.toBlob === 'function') {
      const blob = await new Promise<Blob | null>((resolve) =>
        out.toBlob((b) => resolve(b), 'image/png'),
      );
      if (blob) {
        return await new Promise<string | null>((resolve) => {
          const fr = new FileReader();
          fr.onload = () =>
            resolve(typeof fr.result === 'string' ? fr.result : null);
          fr.onerror = () => resolve(null);
          fr.readAsDataURL(blob);
        });
      }
    }
    return out.toDataURL('image/png');
  } catch {
    return null;
  }
}

/**
 * Grab a single frame via navigator.mediaDevices.getDisplayMedia.
 * @return {!Promise<?string>} PNG data URL or null if cancelled/unavailable.
 */
async function captureScreenViaDisplayMedia(): Promise<string | null> {
  const md = navigator.mediaDevices as MediaDevices | undefined;
  if (!md || typeof md.getDisplayMedia !== 'function') return null;
  let stream: MediaStream | null = null;
  try {
    stream = await md.getDisplayMedia({
      video: {displaySurface: 'browser'} as MediaTrackConstraints,
      audio: false,
    });
    const video = document.createElement('video');
    video.srcObject = stream;
    video.muted = true;
    await video.play();
    await new Promise<void>((r) => requestAnimationFrame(() => r()));
    const vw = video.videoWidth || 1280;
    const vh = video.videoHeight || 720;
    const ratio = Math.min(1, MAX_CAPTURE_DIM / vw, MAX_CAPTURE_DIM / vh);
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(vw * ratio));
    canvas.height = Math.max(1, Math.round(vh * ratio));
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
    return canvas.toDataURL('image/png');
  } catch {
    return null;
  } finally {
    stream?.getTracks().forEach((t) => t.stop());
  }
}

/**
 * Read an uploaded/dropped/pasted image File into a data URL.
 * @param {!File} file Browser File object.
 * @return {!Promise<?string>} Data URL or null if non-image or read failure.
 */
function readImageFileAsDataUrl(file: File): Promise<string | null> {
  return new Promise((resolve) => {
    if (!file.type.startsWith('image/')) {
      resolve(null);
      return;
    }
    const reader = new FileReader();
    reader.onload = () =>
      resolve(typeof reader.result === 'string' ? reader.result : null);
    reader.onerror = () => resolve(null);
    reader.readAsDataURL(file);
  });
}

/**
 * Render vector box/pen/pixelate-redact annotation ops onto a 2D canvas context.
 * @param {!CanvasRenderingContext2D} ctx Canvas 2D context scaled to natural image dimensions.
 * @param {!HTMLImageElement} img Base screenshot image.
 * @param {!Array<!Object>} ops Annotation operations.
 */
function paintFeedbackOps(
  ctx: CanvasRenderingContext2D,
  img: HTMLImageElement,
  ops: FeedbackDrawOp[],
): void {
  const w = img.naturalWidth || img.width;
  const h = img.naturalHeight || img.height;
  const strokeW = Math.max(2, Math.round(Math.max(w, h) / 280));

  for (const op of ops) {
    if (op.kind === 'redact') {
      const x = Math.max(0, Math.round(Math.min(op.x0, op.x1) * w));
      const y = Math.max(0, Math.round(Math.min(op.y0, op.y1) * h));
      const rw = Math.min(w - x, Math.round(Math.abs(op.x1 - op.x0) * w));
      const rh = Math.min(h - y, Math.round(Math.abs(op.y1 - op.y0) * h));
      if (rw < 2 || rh < 2) continue;
      const blk = Math.max(10, Math.round(Math.max(w, h) / 80));
      const tw = Math.max(1, Math.ceil(rw / blk));
      const th = Math.max(1, Math.ceil(rh / blk));
      const tiny = document.createElement('canvas');
      tiny.width = tw;
      tiny.height = th;
      const tctx = tiny.getContext('2d');
      if (tctx) {
        tctx.drawImage(img, x, y, rw, rh, 0, 0, tw, th);
        const prevSmooth = ctx.imageSmoothingEnabled;
        ctx.imageSmoothingEnabled = false;
        ctx.drawImage(tiny, 0, 0, tw, th, x, y, rw, rh);
        ctx.imageSmoothingEnabled = prevSmooth;
      }
      ctx.save();
      ctx.strokeStyle = 'rgba(255,255,255,0.6)';
      ctx.lineWidth = Math.max(1, strokeW * 0.5);
      ctx.strokeRect(x, y, rw, rh);
      ctx.restore();
    } else if (op.kind === 'box') {
      const x = Math.min(op.x0, op.x1) * w;
      const y = Math.min(op.y0, op.y1) * h;
      const rw = Math.abs(op.x1 - op.x0) * w;
      const rh = Math.abs(op.y1 - op.y0) * h;
      ctx.save();
      ctx.strokeStyle = op.color;
      ctx.lineWidth = strokeW;
      ctx.strokeRect(x, y, rw, rh);
      ctx.restore();
    } else if (op.kind === 'arrow') {
      const x0 = op.x0 * w;
      const y0 = op.y0 * h;
      const x1 = op.x1 * w;
      const y1 = op.y1 * h;
      const dx = x1 - x0;
      const dy = y1 - y0;
      const len = Math.hypot(dx, dy);
      if (len < 1) continue;
      const angle = Math.atan2(dy, dx);
      const headLen = Math.min(len * 0.45, Math.max(10, strokeW * 4.2));
      const headSpread = Math.PI / 6;
      ctx.save();
      ctx.strokeStyle = op.color;
      ctx.fillStyle = op.color;
      ctx.lineWidth = strokeW;
      ctx.lineCap = 'round';
      ctx.lineJoin = 'round';
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(
        x1 - Math.cos(angle) * headLen * 0.5,
        y1 - Math.sin(angle) * headLen * 0.5,
      );
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(x1, y1);
      ctx.lineTo(
        x1 - headLen * Math.cos(angle - headSpread),
        y1 - headLen * Math.sin(angle - headSpread),
      );
      ctx.lineTo(
        x1 - headLen * Math.cos(angle + headSpread),
        y1 - headLen * Math.sin(angle + headSpread),
      );
      ctx.closePath();
      ctx.fill();
      ctx.restore();
    } else if (op.kind === 'pen' && op.pts.length > 0) {
      ctx.save();
      ctx.strokeStyle = op.color;
      ctx.fillStyle = op.color;
      ctx.lineWidth = strokeW;
      ctx.lineCap = 'round';
      ctx.lineJoin = 'round';
      if (op.pts.length === 1) {
        ctx.beginPath();
        ctx.arc(op.pts[0].x * w, op.pts[0].y * h, strokeW / 2, 0, Math.PI * 2);
        ctx.fill();
      } else {
        ctx.beginPath();
        ctx.moveTo(op.pts[0].x * w, op.pts[0].y * h);
        for (let i = 1; i < op.pts.length; i++) {
          ctx.lineTo(op.pts[i].x * w, op.pts[i].y * h);
        }
        ctx.stroke();
      }
      ctx.restore();
    }
  }
}

/**
 * Export the screenshot composited with all annotation ops as a PNG data URL.
 * @param {!HTMLImageElement} img Base screenshot image.
 * @param {!Array<!Object>} ops Annotation operations.
 * @return {?string} PNG data URL or null if image dimensions are invalid.
 */
function exportAnnotatedPng(
  img: HTMLImageElement,
  ops: FeedbackDrawOp[],
): string | null {
  const w = img.naturalWidth || img.width;
  const h = img.naturalHeight || img.height;
  if (!w || !h) return null;
  const canvas = document.createElement('canvas');
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.drawImage(img, 0, 0, w, h);
  paintFeedbackOps(ctx, img, ops);
  return canvas.toDataURL('image/png');
}

class FeedbackCanvasEditor {
  shotExpanded = false;
  shotUrl: string | null = null;
  shotImg: HTMLImageElement | null = null;
  tool: FeedbackTool = 'box';
  color = FEEDBACK_COLORS[0];
  ops: FeedbackDrawOp[] = [];
  draft: FeedbackDrawOp | null = null;
  capturing = false;
  captureGen = 0;
  zoom = 1;
  pan = {x: 0, y: 0};
  spaceHeld = false;
  isPanning = false;
  targetEl: HTMLElement | null = null;
  targetResolver: (() => HTMLElement | null) | null = null;
  private canvasEl: HTMLCanvasElement | null = null;
  private zoomHudEl: HTMLButtonElement | null = null;
  private baseCssSize = {w: 1, h: 1};
  private drawRect = {ox: 0, oy: 0, dw: 1, dh: 1};
  private isModal: boolean;
  private onRender: () => void;
  private onError: (msg: string) => void;

  /**
   * @param {boolean} isModal Whether hosted inside modal dialog.
   * @param {function(): void} onRender Re-render callback.
   * @param {function(string): void} onError Error banner callback.
   */
  constructor(
    isModal: boolean,
    onRender: () => void,
    onError: (msg: string) => void,
  ) {
    this.isModal = isModal;
    this.onRender = onRender;
    this.onError = onError;
  }

  /**
   * Whether a scoped target element or resolver is configured.
   * @return {boolean} True when pane-scoped.
   */
  private get hasTarget(): boolean {
    return Boolean(this.targetEl || this.targetResolver);
  }

  /**
   * Return the connected target element, re-resolving via targetResolver if detached.
   * @return {?HTMLElement} Live target element or null.
   */
  private resolveTargetEl(): HTMLElement | null {
    if (this.targetEl && this.targetEl.isConnected) return this.targetEl;
    if (this.targetResolver) {
      const live = this.targetResolver();
      if (live && live.isConnected) {
        this.targetEl = live;
        return live;
      }
    }
    return null;
  }

  /** Reset screenshot, annotation, zoom, and pan state. */
  reset(): void {
    this.shotExpanded = false;
    this.shotUrl = null;
    this.shotImg = null;
    this.tool = 'box';
    this.color = FEEDBACK_COLORS[0];
    this.ops = [];
    this.draft = null;
    this.capturing = false;
    this.captureGen += 1;
    this.zoom = 1;
    this.pan = {x: 0, y: 0};
    this.spaceHeld = false;
    this.isPanning = false;
  }

  /**
   * Update temporary Space-to-pan modifier state.
   * @param {boolean} held Whether Space is currently held.
   */
  setSpaceHeld(held: boolean): void {
    if (this.spaceHeld === held) return;
    this.spaceHeld = held;
    this.redrawCanvas();
  }

  /** Reset zoom and pan back to fit-to-stage `1.0x`. */
  resetZoom(): void {
    if (this.zoom === 1 && this.pan.x === 0 && this.pan.y === 0) return;
    this.zoom = 1;
    this.pan = {x: 0, y: 0};
    this.redrawCanvas();
  }

  /**
   * Undo the most recent annotation op if an image is loaded.
   * @return {boolean} True when an op was removed.
   */
  undoOp(): boolean {
    if (!this.shotImg || this.ops.length === 0) return false;
    this.ops = this.ops.slice(0, -1);
    this.onRender();
    return true;
  }

  /**
   * Export annotated image attachments for feedback submission.
   * @return {!Array<!Object>} List of image attachment objects.
   */
  exportImages(): Array<{name: string; data_url: string}> {
    const name = this.hasTarget ? 'pane-screenshot.png' : 'screenshot.png';
    if (this.shotImg) {
      const png = exportAnnotatedPng(this.shotImg, this.ops);
      return png ? [{name, data_url: png}] : [];
    }
    if (this.shotUrl) {
      return [{name, data_url: this.shotUrl}];
    }
    return [];
  }

  /**
   * Export the annotated screenshot as a PNG data URL.
   * @return {?string} PNG data URL or null if no image is loaded.
   */
  exportPngDataUrl(): string | null {
    return this.shotImg ? exportAnnotatedPng(this.shotImg, this.ops) : null;
  }

  /**
   * Load or clear the screenshot data URL and reset annotation state.
   * @param {?string} url Image data URL or null to clear.
   * @param {boolean=} expand Whether to expand the screenshot section once decoded.
   */
  loadShotUrl(url: string | null, expand = false): void {
    this.captureGen += 1;
    this.capturing = false;
    this.shotUrl = url;
    this.ops = [];
    this.draft = null;
    if (!url) {
      this.shotImg = null;
      this.shotExpanded = false;
      this.onRender();
      return;
    }
    const img = new Image();
    img.onload = () => {
      if (this.shotUrl === url) {
        this.shotImg = img;
        if (expand) this.shotExpanded = true;
        this.onRender();
      }
    };
    img.onerror = () => {
      if (this.shotUrl === url) {
        this.shotImg = null;
        this.onError('Could not decode image attachment.');
      }
    };
    img.src = url;
  }

  /**
   * Capture the current viewport (or targeted pane element) into the screenshot editor.
   * @param {boolean=} expand Whether to expand the screenshot section after capture.
   * @return {!Promise<void>} Resolves once capture settles.
   */
  async runAutoCapture(expand = false): Promise<void> {
    const gen = (this.captureGen += 1);
    this.capturing = true;
    this.onRender();
    const target = this.resolveTargetEl();
    const png =
      this.hasTarget && !target ? null : await captureViewportPng(target);
    if (this.captureGen !== gen) return;
    this.capturing = false;
    if (png) {
      this.loadShotUrl(png, expand);
    } else {
      this.onRender();
    }
  }

  /**
   * Attach an uploaded, pasted, or dropped image File.
   * @param {?File} file Image file to attach.
   * @return {!Promise<void>} Resolves once the file is read.
   */
  async attachFile(file: File | null | undefined): Promise<void> {
    if (!file) return;
    const gen = (this.captureGen += 1);
    this.capturing = false;
    this.onRender();
    const url = await readImageFileAsDataUrl(file);
    if (this.captureGen !== gen) return;
    if (url) {
      this.loadShotUrl(url, true);
    } else {
      this.onError('Unsupported file (please drop or paste an image).');
    }
  }

  /** Redraw the canvas stage at current fit size, zoom, pan, and annotation ops. */
  redrawCanvas(): void {
    const c = this.canvasEl;
    const img = this.shotImg;
    if (!c || !img) return;
    const stage = c.parentElement;
    const stagePad = 16;
    const maxW = Math.max(240, (stage?.clientWidth || 1080) - stagePad);
    const vpW = window.innerWidth || 1280;
    const vpH = window.innerHeight || 860;
    const fallbackMaxH =
      vpW <= 640
        ? Math.max(180, Math.min(324, Math.round(vpH * 0.42) - stagePad))
        : Math.max(360, Math.min(648, Math.round(vpH * 0.56) - stagePad));
    const stageH =
      stage?.clientHeight && stage.clientHeight > 60
        ? stage.clientHeight - stagePad
        : fallbackMaxH;
    const maxH =
      vpW <= 640
        ? Math.max(160, stageH)
        : this.isModal
          ? Math.max(360, stageH)
          : Math.max(240, Math.min(fallbackMaxH, stageH));
    const nw = img.naturalWidth || 640;
    const nh = img.naturalHeight || 360;
    const fit = Math.min(maxW / nw, maxH / nh, 1);
    const baseCssW = Math.max(1, Math.round(nw * fit));
    const baseCssH = Math.max(1, Math.round(nh * fit));
    this.baseCssSize = {w: baseCssW, h: baseCssH};

    const viewW =
      this.zoom > 1
        ? Math.min(maxW, Math.max(baseCssW, Math.round(baseCssW * this.zoom)))
        : baseCssW;
    const viewH =
      this.zoom > 1
        ? Math.min(maxH, Math.max(baseCssH, Math.round(baseCssH * this.zoom)))
        : baseCssH;
    const dw = baseCssW * this.zoom;
    const dh = baseCssH * this.zoom;
    const maxPanX = Math.max(0, (dw - viewW) / 2);
    const maxPanY = Math.max(0, (dh - viewH) / 2);
    this.pan.x =
      this.zoom <= 1 ? 0 : Math.min(Math.max(-maxPanX, this.pan.x), maxPanX);
    this.pan.y =
      this.zoom <= 1 ? 0 : Math.min(Math.max(-maxPanY, this.pan.y), maxPanY);
    const ox = (viewW - dw) / 2 + this.pan.x;
    const oy = (viewH - dh) / 2 + this.pan.y;
    this.drawRect = {ox, oy, dw, dh};

    const dpr = Math.min(
      3,
      Math.max(window.devicePixelRatio || 1, nw * this.zoom > viewW ? 2 : 1),
    );
    c.style.width = `${viewW}px`;
    c.style.height = `${viewH}px`;
    c.width = Math.round(viewW * dpr);
    c.height = Math.round(viewH * dpr);

    const g = c.getContext('2d');
    if (!g) return;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.imageSmoothingEnabled = true;
    g.imageSmoothingQuality = 'high';
    g.clearRect(0, 0, viewW, viewH);

    c.dataset.fbNaturalW = String(nw);
    c.dataset.fbNaturalH = String(nh);
    c.dataset.fbZoom = String(this.zoom);
    c.dataset.fbPanX = String(Math.round(this.pan.x * 100) / 100);
    c.dataset.fbPanY = String(Math.round(this.pan.y * 100) / 100);
    c.dataset.fbOx = String(Math.round(ox * 100) / 100);
    c.dataset.fbOy = String(Math.round(oy * 100) / 100);
    c.dataset.fbDw = String(Math.round(dw * 100) / 100);
    c.dataset.fbDh = String(Math.round(dh * 100) / 100);
    c.style.cursor = this.isPanning
      ? 'grabbing'
      : this.spaceHeld
        ? 'grab'
        : 'crosshair';
    if (this.zoomHudEl) {
      const showHud = this.zoom > 1.01;
      this.zoomHudEl.hidden = !showHud;
      if (showHud) {
        this.zoomHudEl.textContent = `${this.zoom.toFixed(1)}x · Reset`;
      }
    }

    g.save();
    g.translate(ox, oy);
    g.scale(dw / nw, dh / nh);
    g.drawImage(img, 0, 0, nw, nh);
    paintFeedbackOps(g, img, this.draft ? [...this.ops, this.draft] : this.ops);
    g.restore();
  }

  /**
   * Apply a zoom multiplier and optional pan shift while keeping the image point
   * under `fromPt` aligned with `toPt` in client coordinates.
   * @param {number} nextZoomRaw Target zoom multiplier.
   * @param {?FeedbackPt=} fromPt Previous client coordinate anchor.
   * @param {?FeedbackPt=} toPt New client coordinate anchor (defaults to `fromPt`).
   */
  private applyViewportZoom(
    nextZoomRaw: number,
    fromPt?: FeedbackPt | null,
    toPt?: FeedbackPt | null,
  ): void {
    const c = this.canvasEl;
    const prevZoom = this.zoom;
    let nextZoom = Math.min(
      MAX_FEEDBACK_ZOOM,
      Math.max(MIN_FEEDBACK_ZOOM, Math.round(nextZoomRaw * 100) / 100),
    );
    if (nextZoom <= 1.03 && nextZoomRaw <= prevZoom) nextZoom = 1;
    const baseW = this.baseCssSize.w;
    const baseH = this.baseCssSize.h;
    if (nextZoom === 1) {
      this.zoom = 1;
      this.pan = {x: 0, y: 0};
    } else if (c && baseW > 1 && baseH > 1) {
      const r = c.getBoundingClientRect();
      const cx = r.left + r.width / 2;
      const cy = r.top + r.height / 2;
      const anchor0 = fromPt || {x: cx, y: cy};
      const anchor1 = toPt || anchor0;
      const dw0 = baseW * prevZoom;
      const dh0 = baseH * prevZoom;
      const u = 0.5 + (anchor0.x - cx - this.pan.x) / Math.max(1, dw0);
      const v = 0.5 + (anchor0.y - cy - this.pan.y) / Math.max(1, dh0);
      const dw1 = baseW * nextZoom;
      const dh1 = baseH * nextZoom;
      this.zoom = nextZoom;
      this.pan = {
        x: anchor1.x - cx - (u - 0.5) * dw1,
        y: anchor1.y - cy - (v - 0.5) * dh1,
      };
    } else {
      this.zoom = nextZoom;
    }
    this.redrawCanvas();
  }

  /**
   * Begin an annotation draft op at normalized image coordinate `pt`.
   * @param {!FeedbackPt} pt Normalized [0, 1] image coordinate.
   */
  private beginDraftOp(pt: FeedbackPt): void {
    if (this.tool === 'pen') {
      this.draft = {kind: 'pen', color: this.color, pts: [pt]};
    } else if (this.tool === 'redact') {
      this.draft = {kind: 'redact', x0: pt.x, y0: pt.y, x1: pt.x, y1: pt.y};
    } else if (this.tool === 'arrow') {
      this.draft = {
        kind: 'arrow',
        color: this.color,
        x0: pt.x,
        y0: pt.y,
        x1: pt.x,
        y1: pt.y,
      };
    } else {
      this.draft = {
        kind: 'box',
        color: this.color,
        x0: pt.x,
        y0: pt.y,
        x1: pt.x,
        y1: pt.y,
      };
    }
  }

  /**
   * Convert a pointer event into normalized [0, 1] image coordinates under current zoom/pan.
   * @param {!PointerEvent} ev Pointer event on canvas.
   * @return {?Object} Normalized coordinates or null if canvas is unmounted.
   */
  private toNormPt(ev: PointerEvent): FeedbackPt | null {
    if (!this.canvasEl) return null;
    const r = this.canvasEl.getBoundingClientRect();
    return {
      x: Math.min(
        1,
        Math.max(
          0,
          (ev.clientX - r.left - this.drawRect.ox) /
            Math.max(1, this.drawRect.dw),
        ),
      ),
      y: Math.min(
        1,
        Math.max(
          0,
          (ev.clientY - r.top - this.drawRect.oy) /
            Math.max(1, this.drawRect.dh),
        ),
      ),
    };
  }

  /**
   * Attach multi-touch pinch-zoom, pan, wheel zoom, and annotation drawing handlers.
   * @param {!HTMLElement} stage Canvas stage container.
   * @param {!HTMLCanvasElement} c Target canvas element.
   */
  private bindCanvasInteraction(
    stage: HTMLElement,
    c: HTMLCanvasElement,
  ): void {
    const activePtrs = new Map<number, FeedbackPt>();
    let drawPtrId: number | null = null;
    let panPtrId: number | null = null;
    let lastPanPt: FeedbackPt | null = null;
    let prevPinch: {mid: FeedbackPt; dist: number} | null = null;

    const readPinch = (): {mid: FeedbackPt; dist: number} | null => {
      if (activePtrs.size < 2) return null;
      const pts = Array.from(activePtrs.values());
      const a = pts[0];
      const b = pts[1];
      return {
        mid: {x: (a.x + b.x) / 2, y: (a.y + b.y) / 2},
        dist: Math.hypot(b.x - a.x, b.y - a.y),
      };
    };

    c.addEventListener('contextmenu', (ev: MouseEvent) => ev.preventDefault());
    stage.addEventListener('contextmenu', (ev: MouseEvent) =>
      ev.preventDefault(),
    );

    stage.addEventListener('pointerdown', (ev: PointerEvent) => {
      if ((ev.target as Element | null)?.closest?.('.w-fb-zoom-hud')) return;
      const ae = document.activeElement;
      if (ae instanceof HTMLElement && isFeedbackTypingEl(ae)) ae.blur();
      c.focus({preventScroll: true});

      activePtrs.set(ev.pointerId, {x: ev.clientX, y: ev.clientY});
      try {
        stage.setPointerCapture(ev.pointerId);
      } catch {
        // Synthetic pointer events in tests may not map to an active pointerId.
      }

      if (activePtrs.size >= 2) {
        drawPtrId = null;
        panPtrId = null;
        lastPanPt = null;
        this.draft = null;
        this.isPanning = true;
        prevPinch = readPinch();
        this.redrawCanvas();
        return;
      }

      const wantPan =
        this.spaceHeld || ev.altKey || ev.button === 1 || ev.button === 2;
      if (ev.button === 1 || ev.button === 2) ev.preventDefault();
      if (wantPan) {
        panPtrId = ev.pointerId;
        lastPanPt = {x: ev.clientX, y: ev.clientY};
        this.isPanning = true;
        this.redrawCanvas();
        return;
      }
      if (ev.target !== c) return;
      if (ev.button !== 0 && ev.pointerType === 'mouse') return;

      drawPtrId = ev.pointerId;
      const pt = this.toNormPt(ev);
      if (!pt) return;
      this.beginDraftOp(pt);
      this.redrawCanvas();
    });

    stage.addEventListener('pointermove', (ev: PointerEvent) => {
      if (activePtrs.has(ev.pointerId)) {
        activePtrs.set(ev.pointerId, {x: ev.clientX, y: ev.clientY});
      }
      if (activePtrs.size >= 2) {
        const nextPinch = readPinch();
        if (prevPinch && nextPinch) {
          const factor =
            prevPinch.dist > 4 ? nextPinch.dist / prevPinch.dist : 1;
          this.applyViewportZoom(
            this.zoom * factor,
            prevPinch.mid,
            nextPinch.mid,
          );
        }
        prevPinch = nextPinch;
        return;
      }
      if (panPtrId === ev.pointerId && lastPanPt) {
        this.pan = {
          x: this.pan.x + (ev.clientX - lastPanPt.x),
          y: this.pan.y + (ev.clientY - lastPanPt.y),
        };
        lastPanPt = {x: ev.clientX, y: ev.clientY};
        this.redrawCanvas();
        return;
      }
      if (drawPtrId !== ev.pointerId) return;
      const pt = this.toNormPt(ev);
      if (!pt || !this.draft) return;
      if (this.draft.kind === 'pen') {
        this.draft.pts.push(pt);
      } else {
        this.draft.x1 = pt.x;
        this.draft.y1 = pt.y;
      }
      this.redrawCanvas();
    });

    const finishPtr = (ev: PointerEvent) => {
      activePtrs.delete(ev.pointerId);
      if (activePtrs.size < 2) {
        prevPinch = null;
        if (panPtrId === null) this.isPanning = false;
      }
      if (panPtrId === ev.pointerId) {
        panPtrId = null;
        lastPanPt = null;
        this.isPanning = false;
        this.redrawCanvas();
      }
      if (drawPtrId !== ev.pointerId) return;
      drawPtrId = null;
      if (this.draft) {
        const keep =
          this.draft.kind === 'pen'
            ? this.draft.pts.length >= 1
            : Math.abs(this.draft.x1 - this.draft.x0) > 0.004 ||
              Math.abs(this.draft.y1 - this.draft.y0) > 0.004;
        if (keep) this.ops = [...this.ops, this.draft];
        this.draft = null;
        this.onRender();
      }
    };
    stage.addEventListener('pointerup', finishPtr);
    stage.addEventListener('pointercancel', finishPtr);

    stage.addEventListener(
      'wheel',
      (ev: WheelEvent) => {
        if (!this.shotImg) return;
        ev.preventDefault();
        const ae = document.activeElement;
        if (ae instanceof HTMLElement && isFeedbackTypingEl(ae)) ae.blur();
        c.focus({preventScroll: true});
        if (
          !ev.ctrlKey &&
          !ev.metaKey &&
          this.zoom > 1 &&
          (ev.shiftKey || Math.abs(ev.deltaX) > 0.5)
        ) {
          this.pan =
            ev.shiftKey && Math.abs(ev.deltaX) < 0.5
              ? {x: this.pan.x - ev.deltaY, y: this.pan.y}
              : {x: this.pan.x - ev.deltaX, y: this.pan.y - ev.deltaY};
          this.redrawCanvas();
          return;
        }
        const clampedDy = Math.max(-120, Math.min(120, ev.deltaY));
        const factor =
          ev.ctrlKey || ev.metaKey
            ? Math.exp(-clampedDy * 0.01)
            : Math.abs(ev.deltaY) < 40
              ? Math.exp(-clampedDy * 0.006)
              : ev.deltaY < 0
                ? 1.15
                : 1 / 1.15;
        this.applyViewportZoom(this.zoom * factor, {
          x: ev.clientX,
          y: ev.clientY,
        });
      },
      {passive: false},
    );
  }

  /**
   * Build the single-line SVG-icon annotation toolbar (Box, Arrow, Pen, Redact, Color, Undo, Clear).
   * @param {boolean} disabled Whether toolbar buttons are disabled during capture.
   * @return {!HTMLElement} Rendered toolbar element.
   */
  private renderToolbar(disabled: boolean): HTMLElement {
    const toolbar = document.createElement('div');
    toolbar.className = 'w-fb-toolbar';
    const toolGrp = document.createElement('div');
    toolGrp.className = 'w-fb-group';
    for (const [id, label] of [
      ['box', 'Box'],
      ['arrow', 'Arrow'],
      ['pen', 'Pen'],
      ['redact', 'Redact'],
    ] as Array<[FeedbackTool, string]>) {
      toolGrp.appendChild(
        mkFbIconBtn(
          createToolbarIconSvg(id),
          {
            class: `w-fb-tool-btn w-fb-icon-btn${this.tool === id ? ' active' : ''}`,
            'data-fb-tool': id,
            title: label,
            'aria-label': label,
            'aria-pressed': this.tool === id ? 'true' : 'false',
            disabled: disabled ? 'disabled' : null,
          },
          () => {
            this.tool = id;
            this.onRender();
          },
        ),
      );
    }
    toolbar.appendChild(toolGrp);

    const colorIdx = Math.max(0, FEEDBACK_COLORS.indexOf(this.color));
    const colorName = FEEDBACK_COLOR_NAMES[colorIdx] || this.color;
    const colorGrp = document.createElement('div');
    colorGrp.className = 'w-fb-group';
    colorGrp.appendChild(
      mkFbIconBtn(
        createToolbarIconSvg('color', this.color),
        {
          class: 'w-fb-tool-btn w-fb-icon-btn',
          'data-fb-action': 'color',
          'data-fb-color': this.color,
          title: `Color: ${colorName} (click to cycle)`,
          'aria-label': `Color: ${colorName}`,
          disabled: disabled ? 'disabled' : null,
        },
        () => {
          this.color = FEEDBACK_COLORS[(colorIdx + 1) % FEEDBACK_COLORS.length];
          if (this.tool === 'redact') this.tool = 'box';
          this.onRender();
        },
      ),
    );
    toolbar.appendChild(colorGrp);

    const spacer = document.createElement('span');
    spacer.className = 'spacer';
    toolbar.appendChild(spacer);

    const actGrp = document.createElement('div');
    actGrp.className = 'w-fb-group';
    actGrp.appendChild(
      mkFbIconBtn(
        createToolbarIconSvg('undo'),
        {
          class: 'w-fb-tool-btn w-fb-icon-btn',
          'data-fb-undo': '1',
          'data-fb-action': 'undo',
          title: 'Undo (Cmd/Ctrl+Z)',
          'aria-label': 'Undo',
          disabled: disabled || this.ops.length === 0 ? 'disabled' : null,
        },
        () => {
          this.ops = this.ops.slice(0, -1);
          this.onRender();
        },
      ),
    );
    actGrp.appendChild(
      mkFbIconBtn(
        createToolbarIconSvg('clear'),
        {
          class: 'w-fb-tool-btn w-fb-icon-btn',
          'data-fb-clear-ops': '1',
          'data-fb-action': 'clear',
          title: 'Clear Marks',
          'aria-label': 'Clear Marks',
          disabled: disabled || this.ops.length === 0 ? 'disabled' : null,
        },
        () => {
          this.ops = [];
          this.onRender();
        },
      ),
    );
    toolbar.appendChild(actGrp);
    return toolbar;
  }

  /**
   * Build the collapsible screenshot header, toolbar, and annotation canvas stage.
   * @return {!HTMLElement} Screenshot box element.
   */
  renderShotBox(): HTMLElement {
    const shotBox = document.createElement('div');
    shotBox.className = 'w-fb-shot-box';
    shotBox.setAttribute(
      'data-fb-shot-expanded',
      this.shotExpanded ? '1' : '0',
    );
    const shotHdr = document.createElement('div');
    shotHdr.className = 'w-fb-shot-hdr';
    shotHdr.appendChild(
      mkFbBtn(
        `${this.shotExpanded ? '▾' : '▸'} Screenshot${this.shotImg ? ` (${this.ops.length} mark${this.ops.length === 1 ? '' : 's'})` : ''}`,
        {
          class: 'w-fb-shot-toggle',
          'data-fb-shot-toggle': '1',
          'aria-expanded': this.shotExpanded ? 'true' : 'false',
        },
        () => {
          this.shotExpanded = !this.shotExpanded;
          this.onRender();
        },
      ),
    );
    const shotActions = document.createElement('div');
    shotActions.className = 'w-fb-shot-actions';
    const scopeLabel = this.hasTarget ? 'Pane' : 'Viewport';
    shotActions.appendChild(
      mkFbBtn(
        this.capturing
          ? 'Capturing…'
          : this.shotImg
            ? `Retake ${scopeLabel}`
            : `Capture ${scopeLabel}`,
        {class: 'w-fb-tool-btn', 'data-fb-capture': '1'},
        () => void this.runAutoCapture(true),
      ),
    );
    const md =
      typeof navigator !== 'undefined'
        ? (navigator.mediaDevices as MediaDevices | undefined)
        : undefined;
    if (md && typeof md.getDisplayMedia === 'function') {
      shotActions.appendChild(
        mkFbBtn(
          'Grab Screen',
          {class: 'w-fb-tool-btn', 'data-fb-screen': '1'},
          async () => {
            const png = await captureScreenViaDisplayMedia();
            if (png) this.loadShotUrl(png, true);
          },
        ),
      );
    }
    const fileInp = document.createElement('input');
    fileInp.type = 'file';
    fileInp.accept = 'image/png,image/jpeg,image/gif,image/webp,image/*';
    fileInp.style.display = 'none';
    fileInp.setAttribute('data-fb-file-input', '1');
    fileInp.onchange = () => {
      void this.attachFile(fileInp.files?.[0]);
      fileInp.value = '';
    };
    shotHdr.appendChild(fileInp);
    shotActions.appendChild(
      mkFbBtn(
        'Attach Image',
        {class: 'w-fb-tool-btn', 'data-fb-upload': '1'},
        () => fileInp.click(),
      ),
    );
    if (this.shotImg || this.shotUrl) {
      shotActions.appendChild(
        mkFbBtn(
          'Remove',
          {class: 'w-fb-tool-btn danger', 'data-fb-clear-shot': '1'},
          () => this.loadShotUrl(null),
        ),
      );
    }
    shotHdr.appendChild(shotActions);
    shotBox.appendChild(shotHdr);

    if (this.shotExpanded) {
      if (this.shotImg) {
        shotBox.appendChild(this.renderToolbar(false));
        const stage = document.createElement('div');
        stage.className = 'w-fb-canvas-stage';
        const c = document.createElement('canvas');
        c.setAttribute('data-fb-canvas', '1');
        c.setAttribute('data-fb-focus', 'canvas');
        c.tabIndex = -1;
        this.canvasEl = c;
        const zoomHud = mkFbBtn(
          `${this.zoom.toFixed(1)}x · Reset`,
          {
            class: 'w-fb-zoom-hud',
            'data-fb-zoom-reset': '1',
            title: 'Reset zoom & pan (2-finger pinch/drag or wheel)',
            'aria-label': 'Reset zoom and pan',
          },
          () => this.resetZoom(),
        );
        zoomHud.hidden = this.zoom <= 1.01;
        this.zoomHudEl = zoomHud;
        this.bindCanvasInteraction(stage, c);
        stage.appendChild(c);
        stage.appendChild(zoomHud);
        shotBox.appendChild(stage);
        this.redrawCanvas();
        requestAnimationFrame(() => this.redrawCanvas());
      } else {
        this.canvasEl = null;
        this.zoomHudEl = null;
        if (this.capturing) {
          shotBox.appendChild(this.renderToolbar(true));
          const stage = document.createElement('div');
          stage.className = 'w-fb-canvas-stage';
          const hint = document.createElement('div');
          hint.className = 'w-fb-drop-hint';
          hint.setAttribute('data-fb-dropzone', '1');
          hint.textContent = this.hasTarget
            ? 'Capturing pane…'
            : 'Capturing viewport…';
          stage.appendChild(hint);
          shotBox.appendChild(stage);
        } else {
          const hint = document.createElement('div');
          hint.className = 'w-fb-drop-hint';
          hint.setAttribute('data-fb-dropzone', '1');
          hint.textContent = `No screenshot attached yet. Click Capture ${scopeLabel}, paste (Ctrl+V), or drag & drop an image.`;
          shotBox.appendChild(hint);
        }
      }
    }
    return shotBox;
  }
}
