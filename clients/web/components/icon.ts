// <imp-icon> — Crisp 1.5px round-cap/round-join inline SVG registry via createElementNS (clients/web/SPEC.md).
const SVG_NS = 'http://www.w3.org/2000/svg';
const SIZE_PX = { sm: 14, md: 16, lg: 18 } as const;

export const ICON_GLYPHS = Object.freeze({
  'arrow-left': ['m12 19-7-7 7-7', 'M19 12H5'], 'arrow-right': ['M5 12h14', 'm12 5 7 7-7 7'],
  'arrow-up': ['m5 12 7-7 7 7', 'M12 19V5'], 'arrow-down': ['M12 5v14', 'm19 12-7 7-7-7'],
  'chevron-left': ['m15 18-6-6 6-6'], 'chevron-right': ['m9 18 6-6-6-6'],
  'chevron-up': ['m18 15-6-6-6 6'], 'chevron-down': ['m6 9 6 6 6-6'],
  'chevrons-up-down': ['m7 15 5 5 5-5', 'm7 9 5-5 5 5'],
  'message-circle': ['M7.9 20A9 9 0 1 0 4 16.1L2 22Z'],
  'message-square-warning': ['M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2Z', 'M12 7v4', 'M12 15h.01'],
  settings: ['M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z', 'M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.78 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z'],
  'alert-triangle': ['m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z', 'M12 9v4', 'M12 17h.01'],
  'alert-circle': ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'M12 8v4', 'M12 16h.01'],
  'check-circle': ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'm9 12 2 2 4-4'],
  'check-square': ['M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z', 'm9 12 2 2 4-4'],
  'x-circle': ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'm15 9-6 6', 'm9 9 6 6'],
  'shield-alert': ['M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10Z', 'M12 8v4', 'M12 16h.01'],
  info: ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'M12 16v-4', 'M12 8h.01'],
  gauge: ['m12 14 4-4', 'M3.34 19a10 10 0 1 1 17.32 0'],
  hourglass: ['M5 22h14', 'M5 2h14', 'M17 22v-4.172a2 2 0 0 0-.586-1.414L12 12l-4.414 4.414A2 2 0 0 0 7 17.828V22', 'M7 2v4.172a2 2 0 0 0 .586 1.414L12 12l4.414-4.414A2 2 0 0 0 17 6.172V2'],
  pinwheel: ['M10.827 16.379a6.082 6.082 0 0 1-8.618-7.002l5.412 1.45a6.082 6.082 0 0 1 7.002-8.618l-1.45 5.412a6.082 6.082 0 0 1 8.618 7.002l-5.412-1.45a6.082 6.082 0 0 1-7.002 8.618l1.45-5.412Z', 'M12 12v.01'],
  target: ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'M12 18a6 6 0 1 0 0-12 6 6 0 0 0 0 12Z', 'M12 14a2 2 0 1 0 0-4 2 2 0 0 0 0 4Z'],
  bot: ['M12 8V4H8', 'M6 8h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2Z', 'M2 14h2', 'M20 14h2', 'M9 13v2', 'M15 13v2'],
  cat: ['M12 5c.67 0 1.35.09 2 .26 1.78-2 5.03-2.84 6.42-2.26 1.4.58-.42 7-.42 7 .57 1.07 1 2.24 1 3.44C21 17.9 16.97 21 12 21s-9-3.1-9-7.56c0-1.25.5-2.4 1-3.44 0 0-1.89-6.42-.5-7 1.39-.58 4.72.23 6.5 2.23A9.04 9.04 0 0 1 12 5Z', 'M9 14h.01', 'M15 14h.01', 'M11 16.5c.6.5 1.4.5 2 0'],
  search: ['M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z', 'm21 21-4.3-4.3'],
  plus: ['M5 12h14', 'M12 5v14'], minus: ['M5 12h14'], x: ['M18 6 6 18', 'm6 6 12 12'], check: ['M20 6 9 17l-5-5'],
  copy: ['M10 8h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2V10a2 2 0 0 1 2-2Z', 'M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2'],
  menu: ['M4 6h16', 'M4 12h16', 'M4 18h16'],
  'more-horizontal': ['M12 12.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z', 'M19 12.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z', 'M5 12.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z'],
  'more-vertical': ['M12 12.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z', 'M12 5.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z', 'M12 19.75a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Z'],
  'external-link': ['M15 3h6v6', 'M10 14 21 3', 'M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6'],
  'refresh-cw': ['M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8', 'M21 3v5h-5', 'M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16', 'M8 16H3v5'],
  eye: ['M2.06 12.35a1 1 0 0 1 0-.7C3.42 7.51 7.36 5 12 5s8.57 2.51 9.94 6.65a1 1 0 0 1 0 .7C20.58 16.49 16.64 19 12 19s-8.57-2.51-9.94-6.65Z', 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z'],
  'eye-off': ['M9.88 9.88a3 3 0 1 0 4.24 4.24', 'M10.73 5.08A10.43 10.43 0 0 1 12 5c4.64 0 8.58 2.51 9.94 6.65a1 1 0 0 1 0 .7 10.5 10.5 0 0 1-4.18 5.19', 'M6.61 6.61A10.52 10.52 0 0 0 2.06 11.65a1 1 0 0 0 0 .7C3.42 16.49 7.36 19 12 19a10.4 10.4 0 0 0 5.39-1.61', 'm2 2 20 20'],
  sun: ['M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z', 'M12 2v2', 'M12 20v2', 'm4.93 4.93 1.41 1.41', 'm17.66 17.66 1.41 1.41', 'M2 12h2', 'M20 12h2', 'm6.34 17.66-1.41 1.41', 'm19.07 4.93-1.41 1.41'],
  moon: ['M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z'],
  terminal: ['m4 17 6-6-6-6', 'M12 19h8'], code: ['m16 18 6-6-6-6', 'm8 6-6 6 6 6'],
  file: ['M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z', 'M14 2v4a2 2 0 0 0 2 2h4'],
  folder: ['M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z'],
  trash: ['M3 6h18', 'M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6', 'M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2'],
  edit: ['M12 20h9', 'M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z'],
  send: ['M14.54 21.69a.5.5 0 0 0 .93-.03l6.5-19a.5.5 0 0 0-.63-.63l-19 6.5a.5.5 0 0 0-.03.93l7.93 3.18a2 2 0 0 1 1.11 1.11Z', 'm21.85 2.15-10.94 10.94'],
  slash: ['M22 2 2 22'],
  'wifi-off': ['M12 20h.01', 'M8.5 16.43a5 5 0 0 1 7 0', 'M5 12.86a10 10 0 0 1 5.17-2.69', 'M19 12.86a10 10 0 0 0-2.01-1.52', 'M2 8.82a15 15 0 0 1 4.18-2.65', 'M10.66 5c4.01-.36 8.14.9 11.34 3.76', 'm2 2 20 20'],
  inbox: ['M22 12h-6l-2 3h-4l-2-3H2', 'M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11Z'],
  'at-sign': ['M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0Z', 'M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8'],
  mail: ['M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Z', 'm22 7-8.97 5.7a1.94 1.94 0 0 1-2.06 0L2 7'],
  user: ['M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2', 'M12 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z'],
  lock: ['M5 11h14a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2Z', 'M7 11V7a5 5 0 0 1 10 0v4'],
  link: ['M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71', 'M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71'],
  paperclip: ['m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48'],
  upload: ['M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4', 'm17 8-5-5-5 5', 'M12 3v12'],
  camera: ['M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3Z', 'M12 16a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z'],
  video: ['m16 13 5.223 3.482a.5.5 0 0 0 .777-.416V7.87a.5.5 0 0 0-.752-.432L16 10.5', 'M4 6h10a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2Z'],
  image: ['M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1-2-2Z', 'M9 11a2 2 0 1 0 0-4 2 2 0 0 0 0 4Z', 'm21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21'],
  filter: ['M22 3H2l8 9.46V19l4 2v-8.54Z'],
  mic: ['M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z', 'M19 10v2a7 7 0 0 1-14 0v-2', 'M12 19v3'],
  'mic-off': ['m2 2 20 20', 'M18.89 13.23A7.12 7.12 0 0 0 19 12v-2', 'M5 10v2a7 7 0 0 0 12 5', 'M15 9.34V5a3 3 0 0 0-5.68-1.33', 'M9 9v3a3 3 0 0 0 5.12 2.12', 'M12 19v3'],
  'bell-off': ['M10.268 21a2 2 0 0 0 3.464 0', 'M17 17H4a1 1 0 0 1-.74-1.673C4.59 13.956 6 12.499 6 8a6 6 0 0 1 .258-1.742', 'm2 2 20 20', 'M8.668 3.01A6 6 0 0 1 18 8c0 2.687.77 4.653 1.76 6.093'],
  play: ['M6 4l14 8-14 8V4Z'],
  pause: ['M7 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1Z', 'M15 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1h-2a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1Z'],
  square: ['M7 6h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1Z'],
  pin: ['M12 17v5', 'M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z'],
  'pin-off': ['M12 17v5', 'M15 9.34V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H7.89', 'm2 2 20 20', 'M9 9v1.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h11'],
  sliders: ['M21 4h-7', 'M10 4H3', 'M21 12h-9', 'M8 12H3', 'M21 20h-5', 'M12 20H3', 'M14 2v4', 'M8 10v4', 'M16 18v4'],
  bug: ['M10.2 6.8 8.2 3.8', 'M13.8 6.8 15.8 3.8', 'M9.1 9a2.9 2.9 0 0 1 5.8 0', 'M12 8.8a4.5 4.5 0 0 1 4.5 4.5v2.4a4.5 4.5 0 0 1-9 0v-2.4A4.5 4.5 0 0 1 12 8.8Z', 'M7.9 12.1h8.2', 'M12 12.1v8', 'M8.1 11.4 4.7 9.6', 'M15.9 11.4 19.3 9.6', 'M7.5 14.2H3.9', 'M16.5 14.2h3.6', 'M8.1 16.9 4.8 19', 'M15.9 16.9 19.2 19'],
} as const satisfies Record<string, readonly string[]>);

export type IconName = keyof typeof ICON_GLYPHS;
export type IconSize = 'sm' | 'md' | 'lg';
export const RTL_FLIP_ICONS: ReadonlySet<string> = new Set<IconName>(['arrow-left', 'arrow-right', 'chevron-left', 'chevron-right', 'external-link', 'send']);
export const hasIcon = (name: string): name is IconName => Object.prototype.hasOwnProperty.call(ICON_GLYPHS, name);
export const listIcons = (): readonly IconName[] => Object.keys(ICON_GLYPHS) as IconName[];

function resolvePx(raw: string | null): number {
  if (!raw || raw === 'md') return SIZE_PX.md;
  if (raw === 'sm' || raw === 'lg') return SIZE_PX[raw];
  const n = Number(raw);
  return Number.isFinite(n) && n > 0 ? Math.min(128, Math.max(10, Math.round(n))) : SIZE_PX.md;
}

export function renderIconSvg(doc: Document, name: string, size: IconSize | number = 'md'): SVGSVGElement {
  const px = String(typeof size === 'number' ? resolvePx(String(size)) : SIZE_PX[size]);
  const svg = doc.createElementNS(SVG_NS, 'svg');
  for (const [k, v] of [['viewBox', '0 0 24 24'], ['width', px], ['height', px], ['fill', 'none'], ['stroke', 'currentColor'], ['stroke-width', '1.5'], ['stroke-linecap', 'round'], ['stroke-linejoin', 'round'], ['aria-hidden', 'true'], ['focusable', 'false']] as const) svg.setAttribute(k, v);
  if (hasIcon(name)) for (const d of ICON_GLYPHS[name]) { const p = doc.createElementNS(SVG_NS, 'path'); p.setAttribute('d', d); svg.appendChild(p); }
  return svg;
}

/** Builds the stroked multi-part inline SVG bug icon with grouped hover-animated parts. */
export function makeFeedbackBugIcon(doc: Document): SVGSVGElement {
  const el = <K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string>, ...kids: SVGElement[]): SVGElementTagNameMap[K] => { const n = doc.createElementNS(SVG_NS, tag); for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v); if (kids.length) n.append(...kids); return n; };
  const p = (d: string) => el('path', { d }); const dot = (cx: string, cy: string, r: string) => el('circle', { cx, cy, r, fill: 'currentColor', stroke: 'none' }); const g = (cls: string, ...kids: SVGElement[]) => el('g', { class: cls }, ...kids);
  return el('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.5', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true', focusable: 'false', class: 'imp-wb-fb-bug-svg' },
    g('imp-bug-legs-a', p('M8.1 11.4L4.7 9.6'), p('M16.5 14.2H20.1'), p('M8.1 16.9L4.8 19.0')),
    g('imp-bug-legs-b', p('M15.9 11.4L19.3 9.6'), p('M7.5 14.2H3.9'), p('M15.9 16.9L19.2 19.0')),
    g('imp-bug-body', g('imp-bug-ant-l', p('M10.2 6.8L8.2 3.8'), dot('7.9', '3.5', '0.65')), g('imp-bug-ant-r', p('M13.8 6.8L15.8 3.8'), dot('16.1', '3.5', '0.65')), p('M9.1 9.0a2.9 2.9 0 0 1 5.8 0'), el('rect', { x: '7.5', y: '8.8', width: '9', height: '11.4', rx: '4.5' }), p('M7.9 12.1h8.2'), p('M12 12.1v8.0'), dot('10.1', '15.0', '0.55'), dot('13.9', '15.0', '0.55'), dot('10.2', '17.5', '0.45'), dot('13.8', '17.5', '0.45')));
}

export class ImpIcon extends HTMLElement {
  static readonly observedAttributes = ['name', 'size', 'label'] as const;
  private _svg: SVGSVGElement | null = null;
  private _rendered = '';

  get name(): string { return this.getAttribute('name') ?? ''; }
  set name(v: string) { if (v) this.setAttribute('name', v); else this.removeAttribute('name'); }
  get size(): IconSize { const v = this.getAttribute('size'); return v === 'sm' || v === 'lg' ? v : 'md'; }
  set size(v: IconSize) { this.setAttribute('size', v === 'sm' || v === 'lg' ? v : 'md'); }
  get label(): string { return this.getAttribute('label') ?? ''; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }

  connectedCallback(): void {
    for (const k of ['name', 'size', 'label'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { /* pure DOM leaf */ }
  attributeChangedCallback(_n: string, o: string | null, v: string | null): void { if (o !== v && this.isConnected) this._sync(); }

  private _sync(): void {
    const nm = this.name.trim(), px = String(resolvePx(this.getAttribute('size'))), lbl = this.label.trim();
    if (!this._svg || this._rendered !== nm) { this._rendered = nm; this._svg = renderIconSvg(this.ownerDocument, nm, Number(px)); this.replaceChildren(this._svg); }
    else { this._svg.setAttribute('width', px); this._svg.setAttribute('height', px); }
    this.toggleAttribute('data-flip-rtl', RTL_FLIP_ICONS.has(nm));
    this.toggleAttribute('data-missing', nm !== '' && !hasIcon(nm));
    if (lbl) { this.removeAttribute('aria-hidden'); this.setAttribute('role', 'img'); this.setAttribute('aria-label', lbl); }
    else { this.removeAttribute('role'); this.removeAttribute('aria-label'); this.setAttribute('aria-hidden', 'true'); }
  }
}

export function defineIcon(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-icon')) customElements.define('imp-icon', ImpIcon);
}
defineIcon();
