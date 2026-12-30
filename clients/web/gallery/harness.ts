// Dev-only Lookbook + 0.25x Slow-Mo / Interrupt Motion Lab harness (clients/web/SPEC.md).
// Strictly excluded from production clients/web/dist/asset_manifest.json (doctor.sh #10h).

import type { ImpSelect, SelectEntry, SelectOption } from '../components/select';
import { DENSITY_PRESETS, type DensityPreset } from '../theme/theme';

export const GALLERY_ALL = 'all' as const;

export const GALLERY_STATES = [
  'rest', 'hover', 'active', 'focus', 'selected', 'disabled', 'loading', 'empty', 'invalid',
] as const;
export type GalleryState = (typeof GALLERY_STATES)[number];
export type GalleryTheme = 'default' | 'warm-paper' | 'terminal' | 'terminal-one-dark';
export type GalleryMode = 'light' | 'dark' | 'system';
export type GalleryContrast = 'normal' | 'more';
export type GalleryMotion = 'full' | 'reduce' | 'slow';
export type GalleryDir = 'ltr' | 'rtl';
export type GalleryPointer = 'fine' | 'coarse';

export type GalleryCategoryId =
  | 'forms-inputs'
  | 'overlays-menus'
  | 'navigation-data'
  | 'charts-status'
  | 'layout-chrome'
  | 'chat-content'
  | 'safety-sandboxing';

export interface GalleryCategory {
  readonly id: GalleryCategoryId;
  readonly title: string;
  readonly summary: string;
  readonly tags: readonly string[];
}

export const GALLERY_CATEGORIES: readonly GalleryCategory[] = Object.freeze([
  {
    id: 'forms-inputs',
    title: 'Forms & Inputs',
    summary: 'Actions, text entry, themed pickers, toggles, fields, and schema-driven forms.',
    tags: [
      'imp-button', 'imp-input', 'imp-textarea', 'imp-select', 'imp-checkbox',
      'imp-switch', 'imp-chip', 'imp-field', 'imp-filter-box', 'imp-form',
    ],
  },
  {
    id: 'overlays-menus',
    title: 'Overlays & Menus',
    summary: 'Top-Layer dialogs, drawers, sheets, anchored popovers, menus, tooltips, toasts, and omnibox.',
    tags: [
      'imp-dialog', 'imp-drawer', 'imp-sheet', 'imp-popover',
      'imp-menu', 'imp-tooltip', 'imp-toast', 'imp-omnibox',
    ],
  },
  {
    id: 'navigation-data',
    title: 'Navigation & Data',
    summary: 'Tabs, hierarchical navigation stacks, selectable lists, structured rows, and virtualized tables.',
    tags: ['imp-tabs', 'imp-nav-stack', 'imp-list', 'imp-row', 'imp-table'],
  },
  {
    id: 'charts-status',
    title: 'Charts & Status',
    summary: 'KPIs, sparklines, plots, gauges, status badges, callouts, loading indicators, and avatars.',
    tags: [
      'imp-kpi', 'imp-sparkline', 'imp-plot', 'imp-meter', 'imp-progress', 'imp-badge',
      'imp-callout', 'imp-avatar', 'imp-spinner', 'imp-skeleton', 'imp-state-card',
    ],
  },
  {
    id: 'layout-chrome',
    title: 'Layout & Chrome',
    summary: 'Workspace shell, resizable splits, panes, stacks, grids, sections, scroll containers, and bars.',
    tags: [
      'imp-toolbar', 'imp-statusbar', 'imp-section', 'imp-stack', 'imp-grid',
      'imp-pane', 'imp-scroll', 'imp-split', 'imp-shell',
    ],
  },
  {
    id: 'chat-content',
    title: 'Chat & Content',
    summary: 'Message streams, rich thread composer, sanitized Markdown, code blocks, keycaps, and icons.',
    tags: [
      'imp-message', 'imp-composer', 'imp-feed', 'imp-markdown',
      'imp-code-block', 'imp-diff-view', 'imp-kbd', 'imp-icon',
    ],
  },
  {
    id: 'safety-sandboxing',
    title: 'Safety & Sandboxing',
    summary: 'One-way confirmation gates, error boundaries, opaque sandbox frames, and canvas annotation.',
    tags: ['imp-confirm-gate', 'imp-error-boundary', 'imp-frame', 'imp-canvas-annotator'],
  },
]);

const WIDE_SPECIMEN_TAGS: ReadonlySet<string> = new Set<string>([
  'imp-form', 'imp-omnibox', 'imp-table', 'imp-plot', 'imp-toolbar', 'imp-statusbar',
  'imp-split', 'imp-shell', 'imp-feed', 'imp-composer', 'imp-diff-view', 'imp-frame', 'imp-canvas-annotator',
]);

const CATEGORY_INDEX = new Map<string, { readonly category: GalleryCategory; readonly rank: number }>();
for (const cat of GALLERY_CATEGORIES) {
  cat.tags.forEach((tag, rank) => {
    CATEGORY_INDEX.set(tag, { category: cat, rank });
  });
}

const FALLBACK_CATEGORY: GalleryCategory = GALLERY_CATEGORIES[4]!;

export interface GalleryCategoryGroup<F extends ComponentFixture = ComponentFixture> {
  readonly category: GalleryCategory;
  readonly fixtures: readonly F[];
}

export function resolveFixtureCategory(fixture: Pick<ComponentFixture, 'tag' | 'category'>): GalleryCategory {
  if (fixture.category) {
    const explicit = GALLERY_CATEGORIES.find((c) => c.id === fixture.category);
    if (explicit) return explicit;
  }
  return CATEGORY_INDEX.get(fixture.tag)?.category ?? FALLBACK_CATEGORY;
}

export function groupFixturesByCategory<F extends ComponentFixture>(
  fixtures: readonly F[],
): readonly GalleryCategoryGroup<F>[] {
  const buckets = new Map<GalleryCategoryId, F[]>();
  for (const fx of fixtures) {
    const cat = resolveFixtureCategory(fx);
    const list = buckets.get(cat.id);
    if (list) list.push(fx);
    else buckets.set(cat.id, [fx]);
  }
  const out: GalleryCategoryGroup<F>[] = [];
  for (const cat of GALLERY_CATEGORIES) {
    const items = buckets.get(cat.id);
    if (!items || items.length === 0) continue;
    items.sort((a, b) => {
      const ra = CATEGORY_INDEX.get(a.tag)?.rank ?? Number.MAX_SAFE_INTEGER;
      const rb = CATEGORY_INDEX.get(b.tag)?.rank ?? Number.MAX_SAFE_INTEGER;
      if (ra !== rb) return ra - rb;
      return a.tag < b.tag ? -1 : a.tag > b.tag ? 1 : 0;
    });
    out.push({ category: cat, fixtures: items });
  }
  return out;
}

export interface GalleryEnv {
  readonly theme: GalleryTheme;
  readonly mode: GalleryMode;
  readonly contrast: GalleryContrast;
  readonly motion: GalleryMotion;
  readonly dir: GalleryDir;
  readonly density: DensityPreset;
  readonly pointer: GalleryPointer;
  readonly textScale: number;
}

export interface FixtureHandle<E extends HTMLElement = HTMLElement> {
  readonly element?: E;
  readonly toggle?: (openOrOn: boolean) => void;
  dispose(): void;
}

export interface ComponentFixture<E extends HTMLElement = HTMLElement> {
  readonly tag: string;
  readonly title: string;
  readonly description?: string;
  readonly category?: GalleryCategoryId;
  readonly cohort?: string;
  readonly exemplar?: number;
  readonly states?: readonly GalleryState[];
  render(host: HTMLElement): FixtureHandle<E>;
}

export interface GalleryOptions {
  readonly fixtures: readonly ComponentFixture[];
  readonly initialFixture?: string;
  readonly initialEnv?: Partial<GalleryEnv>;
  readonly allowAll?: boolean;
  readonly showControls?: boolean;
  readonly showStateGrid?: boolean;
  readonly onEnvChange?: (env: GalleryEnv) => void;
  readonly onFixtureChange?: (tag: string) => void;
}

export interface GalleryHarness {
  readonly root: HTMLElement;
  readonly overview: HTMLElement;
  readonly stage: HTMLElement;
  readonly grid: HTMLElement;
  getEnv(): GalleryEnv;
  setEnv(patch: Partial<GalleryEnv>): GalleryEnv;
  isOverview(): boolean;
  showAll(): void;
  getFixture(): ComponentFixture | null;
  setFixture(tagOrFixture: string | ComponentFixture): FixtureHandle | null;
  applyState(el: HTMLElement, state: GalleryState): void;
  interrupt(delayMs?: number): Promise<void>;
  dispose(): void;
}

export const DEFAULT_GALLERY_ENV: GalleryEnv = Object.freeze({
  theme: 'default', mode: 'light', contrast: 'normal', motion: 'full',
  dir: 'ltr', density: 'default', pointer: 'fine', textScale: 1,
});

interface Choice<T extends string> extends SelectOption {
  readonly value: T;
}

const THEME_CHOICES: readonly Choice<GalleryTheme>[] = [
  { value: 'default', label: 'Default' },
  { value: 'warm-paper', label: 'Warm paper' },
  { value: 'terminal', label: 'Terminal' },
  { value: 'terminal-one-dark', label: 'Terminal One Dark' },
];
const MODE_CHOICES: readonly Choice<GalleryMode>[] = [
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
  { value: 'system', label: 'System' },
];
const CONTRAST_CHOICES: readonly Choice<GalleryContrast>[] = [
  { value: 'normal', label: 'Normal' },
  { value: 'more', label: 'High' },
];
const MOTION_CHOICES: readonly Choice<GalleryMotion>[] = [
  { value: 'full', label: 'Full' },
  { value: 'reduce', label: 'Reduced' },
  { value: 'slow', label: 'Slow 0.25×' },
];
const DIR_CHOICES: readonly Choice<GalleryDir>[] = [
  { value: 'ltr', label: 'LTR' },
  { value: 'rtl', label: 'RTL' },
];
const DENSITY_CHOICES: readonly Choice<DensityPreset>[] = [
  { value: 'compact', label: 'Compact' },
  { value: 'default', label: 'Default' },
  { value: 'comfortable', label: 'Comfortable' },
];
const POINTER_CHOICES: readonly Choice<GalleryPointer>[] = [
  { value: 'fine', label: 'Fine' },
  { value: 'coarse', label: 'Coarse' },
];
const TEXT_CHOICES: readonly Choice<'1' | '2'>[] = [
  { value: '1', label: '100%' },
  { value: '2', label: '200%' },
];

export function applyStateToElement(el: HTMLElement, state: GalleryState): void {
  const tag = el.tagName.toLowerCase();
  switch (state) {
    case 'rest': break;
    case 'hover': el.setAttribute('data-gallery-hover', ''); break;
    case 'active': el.setAttribute('data-pressed', ''); break;
    case 'focus': el.focus({ preventScroll: true }); break;
    case 'selected':
      if (tag === 'imp-checkbox' || tag === 'imp-switch') el.setAttribute('checked', '');
      else if (tag === 'imp-button') el.setAttribute('data-copied', '');
      else el.setAttribute('data-selected', '');
      break;
    case 'disabled': el.setAttribute('disabled', ''); break;
    case 'loading':
      if (tag === 'imp-form') el.setAttribute('busy', '');
      else el.setAttribute('loading', '');
      break;
    case 'empty':
      if (tag === 'imp-input') { (el as HTMLElement & { value?: string }).value = ''; el.setAttribute('data-empty', ''); }
      else el.setAttribute('data-empty', '');
      break;
    case 'invalid':
      if (tag === 'imp-field') el.setAttribute('error', 'Validation error.');
      else if (tag === 'imp-form') {
        const firstField = el.querySelector('imp-field');
        if (firstField) firstField.setAttribute('error', 'Validation error.');
        else el.setAttribute('invalid', '');
      } else el.setAttribute('invalid', '');
      break;
  }
}

export function applyGalleryEnv(doc: Document, env: GalleryEnv): void {
  const html = doc.documentElement;
  html.setAttribute('data-theme', env.theme);
  html.setAttribute('data-contrast', env.contrast);
  html.setAttribute('data-motion', env.motion === 'reduce' ? 'reduce' : 'full');
  html.setAttribute('data-density', env.density);
  html.setAttribute('data-pointer', env.pointer);
  html.setAttribute('dir', env.dir);
  html.style.colorScheme = env.mode === 'system' ? 'light dark' : env.mode;
  html.style.setProperty('--imp-density', String(DENSITY_PRESETS[env.density]));
  html.style.setProperty('--imp-text-scale', String(env.textScale));
  if (env.motion === 'slow') html.style.setProperty('--imp-motion-scale', '4');
  else html.style.removeProperty('--imp-motion-scale');
}

function buildFixtureOptions(
  fixtures: readonly ComponentFixture[],
  groups: readonly GalleryCategoryGroup[],
  includeAll: boolean,
): readonly SelectEntry[] {
  const entries: SelectEntry[] = [];
  if (includeAll) {
    entries.push({ value: GALLERY_ALL, label: `All (${fixtures.length})` });
  }
  for (const grp of groups) {
    entries.push({
      label: grp.category.title,
      options: grp.fixtures.map((fx) => ({ value: fx.tag, label: fx.tag })),
    });
  }
  return entries;
}

function makeChevronSvg(doc: Document, direction: 'back' | 'forward'): SVGSVGElement {
  const svg = doc.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 16 16');
  svg.setAttribute('aria-hidden', 'true');
  svg.classList.add('imp-gallery-chevron');
  const path = doc.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', direction === 'back' ? 'M9.5 4L5.5 8l4 4' : 'M6.5 4l4 4-4 4');
  path.setAttribute('fill', 'none');
  path.setAttribute('stroke', 'currentColor');
  path.setAttribute('stroke-width', '1.5');
  path.setAttribute('stroke-linecap', 'round');
  path.setAttribute('stroke-linejoin', 'round');
  svg.appendChild(path);
  return svg;
}

export function mountGalleryHarness(root: HTMLElement, options: GalleryOptions): GalleryHarness {
  const doc = root.ownerDocument, html = doc.documentElement, ac = new AbortController();
  const savedAttrs = new Map<string, string | null>();
  for (const a of ['data-theme', 'data-contrast', 'data-motion', 'data-density', 'data-pointer', 'dir']) savedAttrs.set(a, html.getAttribute(a));
  const savedScheme = html.style.colorScheme;
  const savedProps = new Map<string, string>();
  for (const p of ['--imp-density', '--imp-text-scale', '--imp-motion-scale']) savedProps.set(p, html.style.getPropertyValue(p));

  const allowAll = options.allowAll ?? options.fixtures.length > 1;
  const groups = groupFixturesByCategory(options.fixtures);
  const totalCount = options.fixtures.length;

  const osReduce = options.initialEnv?.motion === undefined && Boolean(doc.defaultView?.matchMedia?.('(prefers-reduced-motion: reduce)').matches);
  let env: GalleryEnv = { ...DEFAULT_GALLERY_ENV, ...(osReduce ? { motion: 'reduce' } : {}), ...options.initialEnv };
  let activeFixture: ComponentFixture | null = null;
  let overviewActive = false;
  let stageMount: FixtureHandle | null = null;
  const gridMounts: FixtureHandle[] = [];
  const overviewMounts: FixtureHandle[] = [];
  const selectByKey = new Map<string, ImpSelect>();

  const shell = doc.createElement('div');
  shell.className = 'imp-gallery';
  // Scope resolveSafeWorkRect() to the gallery viewport so inline <imp-shell> specimens do not clamp toolbar/card popups.
  shell.setAttribute('data-safe-work-rect', '');
  const bar = doc.createElement('header');
  bar.className = 'imp-gallery-bar';
  bar.setAttribute('role', 'toolbar');
  bar.setAttribute('aria-label', 'Gallery environment controls');

  const overview = doc.createElement('div');
  overview.className = 'imp-gallery-overview';
  overview.setAttribute('data-gallery-part', 'overview');
  overview.hidden = true;

  const detailHead = doc.createElement('div');
  detailHead.className = 'imp-gallery-detail-head';
  detailHead.setAttribute('data-gallery-part', 'detail-head');
  detailHead.hidden = true;

  const stage = doc.createElement('section');
  stage.className = 'imp-gallery-stage';
  stage.setAttribute('data-gallery-part', 'stage');
  stage.setAttribute('aria-label', 'Component showcase');

  const grid = doc.createElement('section');
  grid.className = 'imp-gallery-grid';
  grid.setAttribute('data-gallery-part', 'state-grid');
  grid.setAttribute('aria-label', 'State matrix');

  const addPicker = <T extends string>(
    key: string,
    label: string,
    entries: readonly SelectEntry[],
    current: T,
    onPick: (v: T) => void,
  ): ImpSelect => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-gallery-ctl';
    wrap.setAttribute('data-gallery-ctl', key);
    const cap = doc.createElement('span');
    cap.className = 'imp-gallery-ctl-label';
    cap.textContent = label;
    const sel = doc.createElement('imp-select') as ImpSelect;
    sel.setAttribute('size', 'sm');
    sel.setAttribute('data-gallery-toggle', key);
    sel.setAttribute('aria-label', label);
    sel.options = entries;
    sel.value = current;
    sel.addEventListener(
      'imp-change',
      (ev: Event) => {
        const detail = (ev as CustomEvent<{ readonly value?: string }>).detail;
        onPick((detail?.value ?? sel.value) as T);
      },
      { signal: ac.signal },
    );
    wrap.append(cap, sel);
    bar.appendChild(wrap);
    selectByKey.set(key, sel);
    return sel;
  };

  const initialChoice =
    options.initialFixture ?? (allowAll && totalCount > 0 ? GALLERY_ALL : options.fixtures[0]?.tag);

  const pickFixtureFromUi = (next: string): void => {
    if (next === GALLERY_ALL) {
      showAll();
      options.onFixtureChange?.(GALLERY_ALL);
    } else if (setFixture(next)) {
      options.onFixtureChange?.(next);
      doc.defaultView?.scrollTo?.({ top: 0, behavior: 'instant' as ScrollBehavior });
    }
  };

  if (options.showControls !== false) {
    if (
      typeof customElements !== 'undefined' &&
      !customElements.get('imp-select')
    ) {
      void import('../components/select');
    }
    if (totalCount > 0) {
      addPicker(
        'fixture',
        'Component',
        buildFixtureOptions(options.fixtures, groups, allowAll),
        initialChoice ?? options.fixtures[0]!.tag,
        pickFixtureFromUi,
      );
      const sep = doc.createElement('span');
      sep.className = 'imp-gallery-bar-sep';
      sep.setAttribute('aria-hidden', 'true');
      bar.appendChild(sep);
    }
    addPicker('theme', 'Theme', THEME_CHOICES, env.theme, (theme) => { setEnv({ theme }); });
    addPicker('mode', 'Mode', MODE_CHOICES, env.mode, (mode) => { setEnv({ mode }); });
    addPicker('contrast', 'Contrast', CONTRAST_CHOICES, env.contrast, (contrast) => { setEnv({ contrast }); });
    addPicker('motion', 'Motion', MOTION_CHOICES, env.motion, (motion) => { setEnv({ motion }); });
    addPicker('dir', 'Dir', DIR_CHOICES, env.dir, (dir) => { setEnv({ dir }); });
    addPicker('density', 'Density', DENSITY_CHOICES, env.density, (density) => { setEnv({ density }); });
    addPicker('pointer', 'Pointer', POINTER_CHOICES, env.pointer, (pointer) => { setEnv({ pointer }); });
    addPicker('textScale', 'Text', TEXT_CHOICES, String(env.textScale) as '1' | '2', (v) => { setEnv({ textScale: Number(v) }); });
    shell.appendChild(bar);
  }
  shell.append(overview, detailHead, stage);
  if (options.showStateGrid !== false) shell.appendChild(grid);
  root.replaceChildren(shell);

  let viewAc = new AbortController();

  const clearMounts = (): void => {
    viewAc.abort();
    viewAc = new AbortController();
    if (stageMount) { stageMount.dispose(); stageMount = null; }
    while (gridMounts.length > 0) gridMounts.pop()!.dispose();
    while (overviewMounts.length > 0) overviewMounts.pop()!.dispose();
    overview.replaceChildren();
    detailHead.replaceChildren();
    stage.replaceChildren();
    grid.replaceChildren();
  };

  const syncControls = (): void => {
    const entries: ReadonlyArray<readonly [string, string]> = [
      ['theme', env.theme], ['mode', env.mode], ['contrast', env.contrast], ['motion', env.motion],
      ['dir', env.dir], ['density', env.density], ['pointer', env.pointer], ['textScale', String(env.textScale)],
    ];
    for (const [k, v] of entries) { const s = selectByKey.get(k); if (s && s.value !== v) s.value = v; }
  };

  const setEnv = (patch: Partial<GalleryEnv>): GalleryEnv => {
    env = { ...env, ...patch };
    applyGalleryEnv(doc, env);
    syncControls();
    options.onEnvChange?.(env);
    return env;
  };

  const showAll = (): void => {
    clearMounts();
    activeFixture = null;
    overviewActive = true;
    const fSel = selectByKey.get('fixture');
    if (fSel && fSel.value !== GALLERY_ALL) fSel.value = GALLERY_ALL;
    shell.setAttribute('data-gallery-fixture', GALLERY_ALL);
    shell.setAttribute('data-gallery-view', 'overview');
    overview.hidden = false;
    detailHead.hidden = true;
    stage.hidden = true;
    grid.hidden = true;

    const intro = doc.createElement('header');
    intro.className = 'imp-gallery-overview-head';
    const titleRow = doc.createElement('div');
    titleRow.className = 'imp-gallery-overview-title-row';
    const h1 = doc.createElement('h1');
    h1.className = 'imp-gallery-title';
    h1.textContent = `All components (${totalCount})`;
    const sub = doc.createElement('p');
    sub.className = 'imp-gallery-subtitle';
    sub.textContent = 'Interact with any live specimen inline or select a card header to inspect its full state matrix.';
    titleRow.append(h1, sub);

    const jump = doc.createElement('nav');
    jump.className = 'imp-gallery-jump';
    jump.setAttribute('aria-label', 'Component categories');
    for (const grp of groups) {
      const sectionId = `gallery-cat-${grp.category.id}`;
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-gallery-jump-pill';
      btn.setAttribute('data-gallery-jump', grp.category.id);
      const name = doc.createElement('span');
      name.textContent = grp.category.title;
      const count = doc.createElement('span');
      count.className = 'imp-gallery-count';
      count.textContent = String(grp.fixtures.length);
      btn.append(name, count);
      btn.addEventListener(
        'click',
        () => {
          doc.getElementById(sectionId)?.scrollIntoView({
            behavior: env.motion === 'reduce' ? 'instant' as ScrollBehavior : 'smooth',
            block: 'start',
          });
        },
        { signal: viewAc.signal },
      );
      jump.appendChild(btn);
    }
    intro.append(titleRow, jump);
    overview.appendChild(intro);

    for (const grp of groups) {
      const sec = doc.createElement('section');
      sec.className = 'imp-gallery-category';
      sec.id = `gallery-cat-${grp.category.id}`;
      sec.setAttribute('data-gallery-category', grp.category.id);
      const head = doc.createElement('div');
      head.className = 'imp-gallery-category-head';
      const titleWrap = doc.createElement('div');
      titleWrap.className = 'imp-gallery-category-title-wrap';
      const h2 = doc.createElement('h2');
      h2.className = 'imp-gallery-category-title';
      h2.textContent = grp.category.title;
      const count = doc.createElement('span');
      count.className = 'imp-gallery-count';
      count.textContent = String(grp.fixtures.length);
      titleWrap.append(h2, count);
      const desc = doc.createElement('p');
      desc.className = 'imp-gallery-category-summary';
      desc.textContent = grp.category.summary;
      head.append(titleWrap, desc);

      const catGrid = doc.createElement('div');
      catGrid.className = 'imp-gallery-category-grid';
      sec.append(head, catGrid);
      overview.appendChild(sec);
      for (const fx of grp.fixtures) {
        const card = doc.createElement('article');
        card.className = 'imp-gallery-card';
        card.setAttribute('data-gallery-card', fx.tag);
        if (WIDE_SPECIMEN_TAGS.has(fx.tag)) {
          card.setAttribute('data-gallery-span', 'wide');
        }

        const cardHead = doc.createElement('button');
        cardHead.type = 'button';
        cardHead.className = 'imp-gallery-card-head';
        cardHead.setAttribute('data-gallery-inspect', fx.tag);
        cardHead.setAttribute('aria-label', `Inspect ${fx.title} (${fx.tag}) state matrix`);

        const idGroup = doc.createElement('span');
        idGroup.className = 'imp-gallery-card-id';
        const cardTitle = doc.createElement('span');
        cardTitle.className = 'imp-gallery-card-title';
        cardTitle.textContent = fx.title;
        const cardTag = doc.createElement('code');
        cardTag.className = 'imp-gallery-card-tag';
        cardTag.textContent = `<${fx.tag}>`;
        idGroup.append(cardTitle, cardTag);

        const stateCount = (fx.states ?? GALLERY_STATES).length;
        const meta = doc.createElement('span');
        meta.className = 'imp-gallery-card-action';
        const metaLabel = doc.createElement('span');
        metaLabel.textContent = `${stateCount} ${stateCount === 1 ? 'state' : 'states'}`;
        meta.append(metaLabel, makeChevronSvg(doc, 'forward'));

        cardHead.append(idGroup, meta);
        cardHead.addEventListener('click', () => { pickFixtureFromUi(fx.tag); }, { signal: viewAc.signal });

        const body = doc.createElement('div');
        body.className = 'imp-gallery-card-body';
        body.addEventListener(
          'click',
          (ev: MouseEvent) => {
            if (ev.target === body) pickFixtureFromUi(fx.tag);
          },
          { signal: viewAc.signal },
        );

        card.append(cardHead, body);
        catGrid.appendChild(card);
        overviewMounts.push(fx.render(body));
      }
    }
  };

  const renderDetailHeader = (fx: ComponentFixture): void => {
    const cat = resolveFixtureCategory(fx);
    if (allowAll && totalCount > 1) {
      const back = doc.createElement('button');
      back.type = 'button';
      back.className = 'imp-gallery-back';
      back.setAttribute('data-gallery-back', '');
      const backLbl = doc.createElement('span');
      backLbl.textContent = `All (${totalCount})`;
      back.append(makeChevronSvg(doc, 'back'), backLbl);
      back.addEventListener('click', () => { pickFixtureFromUi(GALLERY_ALL); }, { signal: viewAc.signal });
      detailHead.appendChild(back);
    }
    const info = doc.createElement('div');
    info.className = 'imp-gallery-detail-info';
    const titleLine = doc.createElement('div');
    titleLine.className = 'imp-gallery-detail-title-line';
    const h1 = doc.createElement('h1');
    h1.className = 'imp-gallery-detail-title';
    h1.textContent = fx.title;
    const tagEl = doc.createElement('code');
    tagEl.className = 'imp-gallery-card-tag';
    tagEl.textContent = `<${fx.tag}>`;
    const catEl = doc.createElement('span');
    catEl.className = 'imp-gallery-detail-cat';
    catEl.textContent = cat.title;
    titleLine.append(h1, tagEl, catEl);
    info.appendChild(titleLine);
    if (fx.description) {
      const p = doc.createElement('p');
      p.className = 'imp-gallery-detail-desc';
      p.textContent = fx.description;
      info.appendChild(p);
    }
    detailHead.appendChild(info);
    detailHead.hidden = false;
  };

  const setFixture = (tagOrFixture: string | ComponentFixture): FixtureHandle | null => {
    if (tagOrFixture === GALLERY_ALL) {
      showAll();
      return null;
    }
    const fx = typeof tagOrFixture === 'string' ? (options.fixtures.find((f) => f.tag === tagOrFixture) ?? null) : tagOrFixture;
    clearMounts();
    overviewActive = false;
    activeFixture = fx;
    overview.hidden = true;
    if (!fx) {
      detailHead.hidden = true;
      return null;
    }
    stage.hidden = false;
    grid.hidden = options.showStateGrid === false;
    const fSel = selectByKey.get('fixture');
    if (fSel && fSel.value !== fx.tag) fSel.value = fx.tag;
    shell.setAttribute('data-gallery-fixture', fx.tag);
    shell.setAttribute('data-gallery-view', 'detail');
    renderDetailHeader(fx);
    stageMount = fx.render(stage);
    if (options.showStateGrid !== false) {
      const states = fx.states ?? GALLERY_STATES;
      for (const st of states) {
        const cell = doc.createElement('div');
        cell.className = 'imp-gallery-cell';
        cell.setAttribute('data-gallery-state', st);
        const cap = doc.createElement('div');
        cap.className = 'imp-gallery-state-label';
        cap.textContent = st;
        const body = doc.createElement('div');
        body.className = 'imp-gallery-cell-body';
        cell.append(cap, body);
        grid.appendChild(cell);
        const m = fx.render(body);
        gridMounts.push(m);
        const target = m.element ?? (body.firstElementChild as HTMLElement | null);
        if (target && st !== 'focus') applyStateToElement(target, st);
      }
    }
    return stageMount;
  };

  const interrupt = async (delayMs = 60): Promise<void> => {
    const fn = stageMount?.toggle;
    if (!fn) return;
    fn(true);
    await new Promise<void>((r) => {
      const id = setTimeout(r, delayMs);
      ac.signal.addEventListener('abort', () => { clearTimeout(id); r(); }, { once: true });
    });
    if (!ac.signal.aborted) fn(false);
  };

  applyGalleryEnv(doc, env);
  if (initialChoice === GALLERY_ALL && totalCount > 0) showAll();
  else if (initialChoice) setFixture(initialChoice);

  return {
    root, overview, stage, grid,
    getEnv: () => ({ ...env }),
    setEnv,
    isOverview: () => overviewActive,
    showAll,
    getFixture: () => activeFixture,
    setFixture,
    applyState: applyStateToElement,
    interrupt,
    dispose(): void {
      ac.abort();
      clearMounts();
      viewAc.abort();
      activeFixture = null;
      overviewActive = false;
      root.replaceChildren();
      for (const [a, v] of savedAttrs) { if (v === null) html.removeAttribute(a); else html.setAttribute(a, v); }
      html.style.colorScheme = savedScheme;
      for (const [p, v] of savedProps) { if (v) html.style.setProperty(p, v); else html.style.removeProperty(p); }
    },
  };
}
