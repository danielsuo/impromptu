const ICON_SVG_NS = 'http://www.w3.org/2000/svg';

/** Unified 1.75px-stroke 24x24 icon path registry. */
export const ICON_PATHS: Record<IconName, readonly string[]> = {
  close: ['M18 6 6 18', 'M6 6l12 12'],
  'chevron-down': ['m6 9 6 6 6-6'],
  'chevron-right': ['m9 18 6-6-6-6'],
  more: ['M12 5h.01', 'M12 12h.01', 'M12 19h.01'],
  plus: ['M12 5v14', 'M5 12h14'],
  refresh: ['M21 12a9 9 0 1 1-2.64-6.36', 'M21 3v6h-6'],
  search: ['M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z', 'm21 21-4.35-4.35'],
  check: ['m5 12 5 5L20 7'],
  warn: ['M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z', 'M12 9v4', 'M12 17h.01'],
  info: ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'M12 16v-4', 'M12 8h.01'],
  error: ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'm15 9-6 6', 'm9 9 6 6'],
  loading: ['M21 12a9 9 0 1 1-6.22-8.56'],
  'split-h': ['M3 5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5Z', 'M12 3v18'],
  'split-v': ['M3 5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5Z', 'M3 12h18'],
  zoom: ['M15 3h6v6', 'M9 21H3v-6', 'M21 3l-7 7', 'M3 21l7-7'],
  unzoom: ['M4 14h6v6', 'M20 10h-6V4', 'M14 10l7-7', 'M3 21l7-7'],
  popout: ['M15 3h6v6', 'M10 14 21 3', 'M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6'],
  drawer: ['M3 5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5Z', 'M15 3v18'],
  settings: ['M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z', 'M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.78 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z'],
  back: ['m15 18-6-6 6-6'],
  update: ['M12 16V8', 'm8.5 11.5 3.5-3.5 3.5 3.5', 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Z'],
  command: ['M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3Z'],
  chat: ['M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z'],
  quota: ['M12 14l4-4', 'M3.34 19a10 10 0 1 1 17.32 0', 'M12 4v2'],
  bug: [
    'M8 2l1.88 1.88',
    'M14.12 3.88L16 2',
    'M9 7.13v-1a3.003 3.003 0 1 1 6 0v1',
    'M12 20c-3.3 0-6-2.7-6-6v-3a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v3c0 3.3-2.7 6-6 6',
    'M12 20v-9',
    'M6.53 9C4.6 8.8 3 7.1 3 5',
    'M6 13H2',
    'M3 21c0-2.1 1.7-3.9 3.8-4',
    'M20.97 5c0 2.1-1.6 3.8-3.5 4',
    'M22 13h-4',
    'M17.2 17c2.1.1 3.8 1.9 3.8 4',
  ],
};

/**
 * Build a crisp 1.75px-stroke SVG icon from raw SVG path strings.
 * @param {!Array<string>} paths SVG path `d` commands.
 * @param {(!Object|string)=} opts Size, stroke width, or class name options.
 * @return {!SVGSVGElement} Constructed SVG element.
 */
export function createIconSvg(
  paths: readonly string[],
  opts?: IconOptions | string,
): SVGSVGElement {
  const options: IconOptions =
    typeof opts === 'string' ? { className: opts } : opts || {};
  const size = Math.max(10, Number(options.size || 16));
  const svg = document.createElementNS(ICON_SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', String(options.strokeWidth || 1.75));
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.classList.add('imp-icon-svg');
  if (options.className) {
    for (const token of options.className.split(/\s+/).filter(Boolean)) {
      svg.classList.add(token);
    }
  }
  for (const d of paths) {
    const p = document.createElementNS(ICON_SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

/**
 * Create a registry icon SVG by canonical name.
 * @param {string} name Canonical icon registry name.
 * @param {number=} size Square pixel size (default `16`).
 * @param {string=} cls Optional extra CSS class names.
 * @return {!SVGSVGElement} Constructed SVG element.
 */
export function createIcon(
  name: IconName,
  size = 16,
  cls?: string,
): SVGSVGElement {
  const paths = ICON_PATHS[name] || ICON_PATHS.info;
  const extra = name === 'loading' ? `imp-icon-spin ${cls || ''}`.trim() : cls;
  return createIconSvg(paths, { size, className: extra });
}

/** Icon custom element (`<imp-icon name="..." size="16">`). */
export class ImpIcon extends HTMLElement {
  static get observedAttributes(): string[] {
    return ['name', 'size'];
  }

  connectedCallback(): void {
    this.classList.add('imp-icon');
    this.render();
  }

  attributeChangedCallback(): void {
    this.render();
  }

  render(): void {
    const name = (this.getAttribute('name') || 'info') as IconName;
    const size = Number(this.getAttribute('size') || 16);
    this.replaceChildren(createIcon(name, Number.isFinite(size) ? size : 16));
  }
}
