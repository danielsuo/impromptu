import {
  createButton,
  createStateCard,
  createTimeseriesChart,
  ensureTimeseriesChartStyles,
  type TimeseriesSeries,
} from '@imp/components';

import type {AuxArtifactDetail} from './types';

const SAFE_BLOB_SHA_RE = /^[a-f0-9]{64}$/i;

function makeLinkChip(label: string, onClick: () => void): HTMLElement {
  return createButton({
    label,
    variant: 'tonal',
    size: 'sm',
    className: 'w-aux-link-chip',
    onClick,
  });
}

function isSafeUrl(raw: string): boolean {
  const s = raw.trim();
  return (
    s.startsWith('https://') ||
    s.startsWith('http://') ||
    s.startsWith('/api/blobs/')
  );
}

function appendInline(
  parent: HTMLElement,
  text: string,
  onOpenAux: (id: string) => void,
  onOpenBlob: (sha: string) => void,
): void {
  const re =
    /(`[^`\n]+`|\*\*[^*\n]+\*\*|\*[^*\n]+\*|\[[^\]\n]+\]\([^)\s]+\)|aux:\/\/[A-Za-z0-9_-]{1,64}|artifact:\/\/[a-fA-F0-9]{64}|https?:\/\/[^\s<>)]+)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) {
      parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    }
    const tok = m[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      const code = document.createElement('code');
      code.textContent = tok.slice(1, -1);
      parent.appendChild(code);
    } else if (tok.startsWith('**') && tok.endsWith('**')) {
      const el = document.createElement('strong');
      appendInline(el, tok.slice(2, -2), onOpenAux, onOpenBlob);
      parent.appendChild(el);
    } else if (tok.startsWith('*') && tok.endsWith('*')) {
      const el = document.createElement('em');
      appendInline(el, tok.slice(1, -1), onOpenAux, onOpenBlob);
      parent.appendChild(el);
    } else if (tok.startsWith('aux://')) {
      const id = tok.slice('aux://'.length);
      parent.appendChild(makeLinkChip(tok, () => onOpenAux(id)));
    } else if (tok.startsWith('artifact://')) {
      const sha = tok.slice('artifact://'.length).toLowerCase();
      parent.appendChild(
        makeLinkChip(`artifact://${sha.slice(0, 10)}…`, () => onOpenBlob(sha)),
      );
    } else if (tok.startsWith('[')) {
      const lm = tok.match(/^\[([^\]\n]+)\]\(([^)\s]+)\)$/);
      if (lm && lm[2].startsWith('aux://')) {
        const id = lm[2].slice('aux://'.length);
        parent.appendChild(makeLinkChip(lm[1], () => onOpenAux(id)));
      } else if (lm && lm[2].startsWith('artifact://')) {
        const sha = lm[2].slice('artifact://'.length).toLowerCase();
        if (SAFE_BLOB_SHA_RE.test(sha)) {
          parent.appendChild(makeLinkChip(lm[1], () => onOpenBlob(sha)));
        } else {
          parent.appendChild(document.createTextNode(tok));
        }
      } else if (lm && isSafeUrl(lm[2])) {
        const a = document.createElement('a');
        a.href = lm[2];
        a.target = '_blank';
        a.rel = 'noopener noreferrer';
        a.textContent = lm[1];
        parent.appendChild(a);
      } else {
        parent.appendChild(document.createTextNode(tok));
      }
    } else if (/^https?:\/\//i.test(tok)) {
      const a = document.createElement('a');
      a.href = tok;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.textContent = tok;
      parent.appendChild(a);
    }
    last = re.lastIndex;
  }
  if (last < text.length) {
    parent.appendChild(document.createTextNode(text.slice(last)));
  }
}

function splitTableRow(raw: string): string[] | null {
  const s = raw.trim();
  if (!s.includes('|')) return null;
  let inner = s;
  if (inner.startsWith('|')) inner = inner.slice(1);
  if (inner.endsWith('|') && !inner.endsWith('\\|')) inner = inner.slice(0, -1);
  const cells: string[] = [];
  let cur = '';
  let inCode = false;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (
      ch === '\\' &&
      !inCode &&
      i + 1 < inner.length &&
      inner[i + 1] === '|'
    ) {
      cur += '|';
      i += 1;
      continue;
    }
    if (ch === '`') {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === '|' && !inCode) {
      cells.push(cur.trim());
      cur = '';
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

function parseTableSeparator(
  raw: string,
): Array<'left' | 'center' | 'right' | ''> | null {
  const cells = splitTableRow(raw);
  if (!cells || cells.length === 0) return null;
  const aligns: Array<'left' | 'center' | 'right' | ''> = [];
  for (const c of cells) {
    if (!/^:?-{3,}:?$/.test(c)) return null;
    if (c.startsWith(':') && c.endsWith(':')) aligns.push('center');
    else if (c.endsWith(':')) aligns.push('right');
    else if (c.startsWith(':')) aligns.push('left');
    else aligns.push('');
  }
  return aligns;
}

/** Renders Markdown safely into DOM nodes (zero `innerHTML` on untrusted text). */
export function renderSafeMarkdown(
  raw: string,
  onOpenAux: (id: string) => void,
  onOpenBlob: (sha: string) => void,
  blobUrl: (sha: string) => string = (sha) => `/api/blobs/${sha}`,
): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'w-aux-body';
  const lines = raw.replace(/\r\n/g, '\n').split('\n');
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.trim().startsWith('```')) {
      i += 1;
      const buf: string[] = [];
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        buf.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      code.textContent = buf.join('\n');
      pre.appendChild(code);
      wrap.appendChild(pre);
      continue;
    }
    const headerCells = splitTableRow(line);
    const aligns =
      i + 1 < lines.length ? parseTableSeparator(lines[i + 1]) : null;
    if (headerCells && aligns && headerCells.length === aligns.length) {
      const tableWrap = document.createElement('div');
      tableWrap.className = 'w-aux-table-wrap';
      const tbl = document.createElement('table');
      const thead = document.createElement('thead');
      const htr = document.createElement('tr');
      headerCells.forEach((cell, idx) => {
        const th = document.createElement('th');
        th.scope = 'col';
        if (aligns[idx]) th.style.textAlign = aligns[idx];
        appendInline(th, cell, onOpenAux, onOpenBlob);
        htr.appendChild(th);
      });
      thead.appendChild(htr);
      tbl.appendChild(thead);
      i += 2;
      const tbody = document.createElement('tbody');
      while (i < lines.length) {
        const rowCells = splitTableRow(lines[i]);
        if (!rowCells || !lines[i].trim()) break;
        const tr = document.createElement('tr');
        for (let cIdx = 0; cIdx < headerCells.length; cIdx += 1) {
          const td = document.createElement('td');
          if (aligns[cIdx]) td.style.textAlign = aligns[cIdx];
          appendInline(td, rowCells[cIdx] || '', onOpenAux, onOpenBlob);
          tr.appendChild(td);
        }
        tbody.appendChild(tr);
        i += 1;
      }
      tbl.appendChild(tbody);
      tableWrap.appendChild(tbl);
      wrap.appendChild(tableWrap);
      continue;
    }
    const imgMatch = line
      .trim()
      .match(
        /^!\[([^\]]*)\]\((artifact:\/\/([a-fA-F0-9]{64})|\/api\/blobs\/([a-fA-F0-9]{64}))\)$/,
      );
    if (imgMatch) {
      const sha = (imgMatch[3] || imgMatch[4] || '').toLowerCase();
      const img = document.createElement('img');
      img.className = 'w-aux-blob-img';
      img.alt = imgMatch[1] || 'artifact image';
      img.src = blobUrl(sha);
      img.loading = 'lazy';
      wrap.appendChild(img);
      i += 1;
      continue;
    }
    const heading = line.match(/^(#{1,3})\s+(.+)$/);
    if (heading) {
      const tag =
        heading[1].length === 1 ? 'h1' : heading[1].length === 2 ? 'h2' : 'h3';
      const h = document.createElement(tag);
      appendInline(h, heading[2], onOpenAux, onOpenBlob);
      wrap.appendChild(h);
      i += 1;
      continue;
    }
    if (/^\s*[-*]\s+/.test(line)) {
      const ul = document.createElement('ul');
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        const li = document.createElement('li');
        appendInline(
          li,
          lines[i].replace(/^\s*[-*]\s+/, ''),
          onOpenAux,
          onOpenBlob,
        );
        ul.appendChild(li);
        i += 1;
      }
      wrap.appendChild(ul);
      continue;
    }
    if (!line.trim()) {
      i += 1;
      continue;
    }
    const p = document.createElement('p');
    appendInline(p, line, onOpenAux, onOpenBlob);
    wrap.appendChild(p);
    i += 1;
  }
  return wrap;
}

function renderPlotJson(raw: string): HTMLElement {
  const wrap = document.createElement('div');
  wrap.className = 'w-aux-body';
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    const pre = document.createElement('pre');
    pre.textContent = raw;
    wrap.appendChild(pre);
    return wrap;
  }
  const obj = (parsed && typeof parsed === 'object' ? parsed : {}) as Record<
    string,
    unknown
  >;
  const rawSeries = Array.isArray(obj.series) ? obj.series : [];
  const palette = [
    'var(--imp-chart-1)',
    'var(--imp-chart-2)',
    'var(--imp-chart-3)',
    'var(--imp-chart-4)',
    'var(--imp-chart-5)',
  ];
  const series: TimeseriesSeries[] = [];
  for (let idx = 0; idx < rawSeries.length; idx += 1) {
    const s = rawSeries[idx] as Record<string, unknown>;
    const pts = Array.isArray(s?.points) ? s.points : [];
    const points: Array<{tsMs: number; value: number}> = [];
    for (let j = 0; j < pts.length; j += 1) {
      const pt = pts[j] as Record<string, unknown>;
      const tVal =
        typeof pt?.tsMs === 'number'
          ? pt.tsMs
          : typeof pt?.t === 'number'
            ? pt.t
            : typeof pt?.x === 'number'
              ? pt.x
              : j;
      const vVal =
        typeof pt?.value === 'number'
          ? pt.value
          : typeof pt?.v === 'number'
            ? pt.v
            : typeof pt?.y === 'number'
              ? pt.y
              : NaN;
      if (Number.isFinite(tVal) && Number.isFinite(vVal)) {
        points.push({tsMs: tVal, value: vVal});
      }
    }
    if (points.length > 0) {
      series.push({
        key: String(s?.key || s?.id || `s-${idx}`),
        label: String(s?.label || s?.name || `Series ${idx + 1}`),
        color:
          typeof s?.color === 'string'
            ? s.color
            : palette[idx % palette.length],
        points,
      });
    }
  }
  if (series.length > 0) {
    ensureTimeseriesChartStyles();
    const chart = createTimeseriesChart({
      series,
      yUnit: typeof obj.unit === 'string' ? obj.unit : '',
      height: 220,
      ariaLabel: typeof obj.title === 'string' ? obj.title : 'Artifact plot',
    });
    wrap.appendChild(chart);
    return wrap;
  }
  const pre = document.createElement('pre');
  pre.textContent = JSON.stringify(parsed, null, 2);
  wrap.appendChild(pre);
  return wrap;
}

const auxHtmlRawMap = new WeakMap<HTMLIFrameElement, string>();
let auxHtmlThemeObserver: MutationObserver | null = null;

function ensureAuxHtmlThemeSync(): void {
  if (
    auxHtmlThemeObserver ||
    typeof MutationObserver !== 'function' ||
    typeof document === 'undefined'
  ) {
    return;
  }
  auxHtmlThemeObserver = new MutationObserver(() => {
    document
      .querySelectorAll<HTMLIFrameElement>('iframe.w-aux-html-frame')
      .forEach((frame) => {
        const raw = auxHtmlRawMap.get(frame);
        if (raw !== undefined) {
          frame.srcdoc = prepareAuxHtmlSrcdoc(raw);
        }
      });
  });
  auxHtmlThemeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['data-theme'],
  });
}

function prepareAuxHtmlSrcdoc(rawBody: string): string {
  const isDark =
    typeof document !== 'undefined' &&
    document.documentElement?.getAttribute('data-theme') === 'dark';
  // Unconditionally prepend the strictest CSP immediately after <!doctype ...> so multiple CSPs
  // intersect and an HTML comment like <!--<head>--> cannot swallow or bypass it.
  const cspMeta =
    "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data: blob: 'self'; font-src data: 'self'; script-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'\">";
  const viewportMeta = !/name=["']?viewport/i.test(rawBody)
    ? '<meta name="viewport" content="width=device-width, initial-scale=1">'
    : '';
  const hasExplicitLightBg =
    /(?:html|body|:root)\s*\{[^}]*background(?:-color)?\s*:\s*(?!transparent\b)[^;}]+/i.test(
      rawBody,
    );
  const tailTags: string[] = [];
  if (isDark && !hasExplicitLightBg) {
    if (!/name=["']?color-scheme/i.test(rawBody)) {
      tailTags.push('<meta name="color-scheme" content="dark">');
    }
    tailTags.push(
      '<style data-imp-aux-theme="dark">:root{color-scheme:dark}html,body{color:CanvasText;background:transparent}</style>',
    );
  }
  const headPrefix = `${cspMeta}${viewportMeta}`;
  let out = rawBody;
  if (/^\s*<!doctype[^>]*>/i.test(out)) {
    out = out.replace(/^\s*<!doctype[^>]*>/i, (m) => `${m}${headPrefix}`);
  } else {
    out = `${headPrefix}${out}`;
  }
  if (tailTags.length) {
    const tailSuffix = tailTags.join('');
    if (/<\/head>/i.test(out)) {
      out = out.replace(/<\/head>/i, `${tailSuffix}</head>`);
    } else {
      out = `${tailSuffix}${out}`;
    }
  }
  return out;
}

/** Renders an artifact detail body safely according to its typed `format`. */
export function renderArtifactContent(
  detail: AuxArtifactDetail,
  onOpenAux: (id: string) => void,
  onOpenBlob: (sha: string) => void,
  blobUrl: (sha: string) => string = (sha) => `/api/blobs/${sha}`,
): HTMLElement {
  const host = document.createElement('div');
  host.className = 'w-aux-body';

  if (detail.blob_id && SAFE_BLOB_SHA_RE.test(detail.blob_id)) {
    const url = blobUrl(detail.blob_id.toLowerCase());
    const img = document.createElement('img');
    img.className = 'w-aux-blob-img';
    img.src = url;
    img.alt = detail.title;
    img.onerror = () => img.remove();
    host.appendChild(img);
    const dl = document.createElement('a');
    dl.href = url;
    dl.target = '_blank';
    dl.rel = 'noopener noreferrer';
    dl.className = 'w-aux-link-chip';
    dl.textContent = `Download blob ${detail.blob_id.slice(0, 12)}…`;
    host.appendChild(dl);
  }

  const fmt = String(detail.format || 'markdown').toLowerCase();
  if (!detail.body) {
    if (!detail.blob_id) {
      host.appendChild(
        createStateCard({
          state: 'empty',
          title: 'Empty artifact body',
          message: 'Use "New Version" to publish content for this artifact.',
        }),
      );
    }
    return host;
  }
  if (fmt === 'html') {
    // Sandboxed iframe without allow-scripts (CSP script-src 'none' enforces zero script execution;
    // allow-same-origin keeps srcdoc in the same Blink frame tree so DPR=2 layouts never halve).
    const frame = document.createElement('iframe');
    frame.className = 'w-aux-html-frame';
    frame.setAttribute('sandbox', 'allow-same-origin');
    frame.setAttribute('referrerpolicy', 'no-referrer');
    frame.title = detail.title;
    auxHtmlRawMap.set(frame, detail.body);
    ensureAuxHtmlThemeSync();
    frame.srcdoc = prepareAuxHtmlSrcdoc(detail.body);
    try {
      const doc = new DOMParser().parseFromString(detail.body, 'text/html');
      const hasTallMedia = Boolean(
        doc.body?.querySelector('table, svg, canvas, pre, iframe'),
      );
      const textLen = (doc.body?.textContent || '').trim().length;
      if (!hasTallMedia && textLen > 0 && textLen < 220) {
        let syncingShortHeight = false;
        const syncShortHeight = () => {
          if (syncingShortHeight) return;
          syncingShortHeight = true;
          let measured = 0;
          try {
            const doc = frame.contentDocument;
            const docEl = doc?.documentElement;
            const bodyEl = doc?.body;
            if (docEl) {
              const prevH = frame.style.height;
              const prevMin = frame.style.minHeight;
              frame.style.minHeight = '0px';
              frame.style.height = '1px';
              measured = Math.max(docEl.scrollHeight, bodyEl?.scrollHeight || 0);
              frame.style.height = prevH;
              frame.style.minHeight = prevMin;
            }
          } catch {
            measured = 0;
          } finally {
            syncingShortHeight = false;
          }
          if (measured > 0) {
            const clamped = Math.max(72, Math.min(360, measured + 2));
            const nextH = `${clamped}px`;
            const nextMin = `${Math.min(72, clamped)}px`;
            if (frame.style.height !== nextH) {
              frame.style.height = nextH;
            }
            if (frame.style.minHeight !== nextMin) {
              frame.style.minHeight = nextMin;
            }
            return;
          }
          const w =
            frame.clientWidth ||
            frame.parentElement?.clientWidth ||
            (typeof window !== 'undefined' ? window.innerWidth : 600);
          if (w > 0 && w < 360) {
            frame.style.height = '224px';
            frame.style.minHeight = '200px';
          } else if (w > 0 && w < 540) {
            frame.style.height = '184px';
            frame.style.minHeight = '164px';
          } else {
            frame.style.height = '164px';
            frame.style.minHeight = '140px';
          }
        };
        frame.addEventListener('load', syncShortHeight);
        syncShortHeight();
        if (typeof ResizeObserver === 'function') {
          const ro = new ResizeObserver(() => {
            if (!frame.isConnected) {
              ro.disconnect();
              return;
            }
            syncShortHeight();
          });
          ro.observe(frame);
        }
      }
    } catch {
      // Keep CSS default height when DOMParser is unavailable.
    }
    host.appendChild(frame);
    return host;
  }
  if (fmt === 'plot-json') {
    host.appendChild(renderPlotJson(detail.body));
    return host;
  }
  if (fmt === 'json') {
    const pre = document.createElement('pre');
    try {
      pre.textContent = JSON.stringify(JSON.parse(detail.body), null, 2);
    } catch {
      pre.textContent = detail.body;
    }
    host.appendChild(pre);
    return host;
  }
  if (fmt === 'text') {
    const pre = document.createElement('pre');
    pre.textContent = detail.body;
    host.appendChild(pre);
    return host;
  }
  host.appendChild(
    renderSafeMarkdown(detail.body, onOpenAux, onOpenBlob, blobUrl),
  );
  return host;
}
