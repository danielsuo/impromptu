/**
 * `@imp/components` Live Component Gallery (`ui/widgets/gallery/`).
 *
 * Mounts both standalone at `GET /components` and inside any Impromptu workspace pane via
 * `ui/layouts/components.tmux` (`preset:components`, pane kind `component-gallery`), using only
 * `@imp/components`, `@imp/motion`, and `@imp/tokens.css` with zero external dependencies.
 */
import {
  createFilterBar,
  createStateCard,
  registerPureComponents,
  showToast,
  type FilterBarState,
} from '@imp/components';
import {prefersReducedMotion} from '@imp/motion';
import {CORE_SPECIMENS} from './sections_core';
import {DATA_SPECIMENS} from './sections_data';
import {
  ensureGalleryStyles,
  GALLERY_CATEGORIES,
  type GallerySpecimenDef,
  type GallerySpecimenHooks,
  type GalleryStateMode,
  type GalleryThemeMode,
} from './styles';

/** Combined ordered catalog of all `@imp/components` gallery specimens. */
export const GALLERY_SPECIMENS: readonly GallerySpecimenDef[] = [
  ...CORE_SPECIMENS,
  ...DATA_SPECIMENS,
];

/** All 33 pure `imp-*` custom element tags rendered across the gallery. */
export const GALLERY_COMPONENT_TAGS: readonly string[] = [
  'imp-icon',
  'imp-button',
  'imp-card',
  'imp-banner',
  'imp-menu',
  'imp-composer',
  'imp-badge',
  'imp-dot',
  'imp-row',
  'imp-toolbar',
  'imp-field',
  'imp-tabs',
  'imp-section',
  'imp-kpi-strip',
  'imp-state-card',
  'imp-skeleton',
  'imp-stream',
  'imp-kv',
  'imp-popup',
  'imp-pull-to-refresh',
  'imp-toast',
  'imp-fab',
  'imp-list',
  'imp-feed',
  'imp-feed-composer',
  'imp-message-feed',
  'imp-table',
  'imp-board',
  'imp-sparkline',
  'imp-timeseries-chart',
  'imp-filter-bar',
  'imp-proposal-bar',
  'imp-confirm-gate',
];

/** Configuration options for mounting the `@imp/components` gallery. */
export interface MountGalleryOptions {
  /** True when mounted inside a tmux workspace pane; false for standalone `/components`. */
  embedded?: boolean;
  /** Optional initial theme override (`light` | `dark` | `system`). */
  initialTheme?: GalleryThemeMode;
  /** Optional initial state inspection mode (`default` | `hover` | `focus` | `empty` | `loading`). */
  initialState?: GalleryStateMode;
  /** Optional initial search filter query. */
  initialQuery?: string;
}

/** Imperative controller returned by `mountComponentGallery`. */
export interface ComponentGalleryHandle {
  setTheme: (mode: GalleryThemeMode) => void;
  getTheme: () => GalleryThemeMode;
  setState: (mode: GalleryStateMode) => void;
  getState: () => GalleryStateMode;
  setReducedMotion: (reduced: boolean) => void;
  destroy: () => void;
}

const VALID_THEMES = new Set<GalleryThemeMode>(['light', 'dark', 'system']);
const VALID_STATES = new Set<GalleryStateMode>(['default', 'hover', 'focus', 'empty', 'loading']);
const WIDE_SPECIMEN_IDS = new Set(['icon', 'table', 'board', 'feed', 'message-feed', 'timeseries-chart']);

function readInitialTheme(explicit?: GalleryThemeMode): GalleryThemeMode {
  if (explicit && VALID_THEMES.has(explicit)) return explicit;
  try {
    const q = new URLSearchParams(window.location.search).get('theme') as GalleryThemeMode | null;
    if (q && VALID_THEMES.has(q)) return q;
  } catch {
    // Ignore URL parse errors.
  }
  const attr = document.documentElement.dataset.theme as GalleryThemeMode | undefined;
  if (attr === 'light' || attr === 'dark') return attr;
  try {
    const saved = localStorage.getItem('imp_theme') as GalleryThemeMode | null;
    if (saved && VALID_THEMES.has(saved)) return saved;
  } catch {
    // Ignore storage access errors.
  }
  return 'system';
}

function readInitialState(explicit?: GalleryStateMode): GalleryStateMode {
  if (explicit && VALID_STATES.has(explicit)) return explicit;
  try {
    const q = new URLSearchParams(window.location.search).get('state') as GalleryStateMode | null;
    if (q && VALID_STATES.has(q)) return q;
  } catch {
    // Ignore URL parse errors.
  }
  return 'default';
}

function readInitialQuery(explicit?: string): string {
  if (typeof explicit === 'string') return explicit;
  try {
    return new URLSearchParams(window.location.search).get('q') || '';
  } catch {
    return '';
  }
}

function applyDocumentTheme(mode: GalleryThemeMode, persist: boolean): void {
  const root = document.documentElement;
  if (mode === 'light' || mode === 'dark') {
    root.dataset.theme = mode;
    root.style.colorScheme = mode;
  } else {
    delete root.dataset.theme;
    root.style.removeProperty('color-scheme');
  }
  if (persist) {
    try {
      if (mode === 'system') localStorage.removeItem('imp_theme');
      else localStorage.setItem('imp_theme', mode);
    } catch {
      // Ignore storage access errors.
    }
  }
}

function createSegmentedControl<T extends string>(
  label: string,
  attrName: string,
  options: ReadonlyArray<{id: T; label: string}>,
  active: T,
  onSelect: (id: T) => void,
): {el: HTMLElement; sync: (next: T) => void} {
  const group = document.createElement('div');
  group.className = 'imp-gal-seg';
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', label);
  const lbl = document.createElement('span');
  lbl.className = 'imp-gal-seg-label';
  lbl.textContent = label;
  group.appendChild(lbl);

  const buttons = new Map<T, HTMLButtonElement>();
  for (const opt of options) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-gal-seg-btn';
    btn.textContent = opt.label;
    btn.setAttribute(attrName, opt.id);
    btn.setAttribute('aria-pressed', String(opt.id === active));
    btn.addEventListener('click', () => onSelect(opt.id));
    buttons.set(opt.id, btn);
    group.appendChild(btn);
  }
  return {
    el: group,
    sync(next: T) {
      for (const [id, btn] of buttons) {
        btn.setAttribute('aria-pressed', String(id === next));
      }
    },
  };
}

function matchesSpecimen(
  spec: GallerySpecimenDef,
  query: string,
  selectedCategories: ReadonlySet<string>,
): boolean {
  if (selectedCategories.size > 0 && !selectedCategories.has(spec.category)) return false;
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const hay = `${spec.id} ${spec.tag} ${spec.title} ${spec.category} ${spec.summary}`.toLowerCase();
  return q.split(/\s+/).every((term) => hay.includes(term));
}

const activeHandles = new WeakMap<HTMLElement, ComponentGalleryHandle>();

/** Mount the live `@imp/components` Gallery into `hostEl` idempotently. */
export function mountComponentGallery(
  hostEl: HTMLElement,
  opts: MountGalleryOptions = {},
): ComponentGalleryHandle {
  const existing = activeHandles.get(hostEl);
  if (existing && hostEl.querySelector(':scope > .imp-gal-shell')) {
    return existing;
  }

  registerPureComponents();
  ensureGalleryStyles();

  const embedded = Boolean(opts.embedded);
  let themeMode = readInitialTheme(opts.initialTheme);
  let stateMode = readInitialState(opts.initialState);
  let reducedMotion = prefersReducedMotion();
  let query = readInitialQuery(opts.initialQuery);
  let selectedCats = new Set<string>();

  if (!embedded || opts.initialTheme) {
    applyDocumentTheme(themeMode, false);
  }

  const shell = document.createElement('div');
  shell.className = `imp-gal-shell ${embedded ? 'is-embedded' : 'is-standalone'}`;
  shell.dataset.galleryState = stateMode;
  shell.dataset.galleryTheme = themeMode;
  shell.classList.toggle('is-reduced-motion', reducedMotion);

  const header = document.createElement('header');
  header.className = 'imp-gal-header';

  const titleRow = document.createElement('div');
  titleRow.className = 'imp-gal-title-row';

  const titleWrap = document.createElement('div');
  titleWrap.className = 'imp-gal-title-wrap';
  const h1 = document.createElement('h1');
  h1.className = 'imp-gal-title';
  h1.textContent = '@imp/components Gallery';
  const subtitle = document.createElement('span');
  subtitle.className = 'imp-gal-subtitle';
  subtitle.dataset.galleryCount = '1';
  titleWrap.append(h1, subtitle);

  const controls = document.createElement('div');
  controls.className = 'imp-gal-controls';

  const themeSeg = createSegmentedControl<GalleryThemeMode>(
    'Theme',
    'data-gallery-theme-btn',
    [
      {id: 'light', label: 'Light'},
      {id: 'dark', label: 'Dark'},
      {id: 'system', label: 'System'},
    ],
    themeMode,
    (next) => handle.setTheme(next),
  );

  const stateSeg = createSegmentedControl<GalleryStateMode>(
    'State',
    'data-gallery-state-btn',
    [
      {id: 'default', label: 'Default'},
      {id: 'hover', label: 'Hover'},
      {id: 'focus', label: 'Focus'},
      {id: 'empty', label: 'Empty'},
      {id: 'loading', label: 'Loading'},
    ],
    stateMode,
    (next) => handle.setState(next),
  );

  const motionSeg = createSegmentedControl<'standard' | 'reduced'>(
    'Motion',
    'data-gallery-motion-btn',
    [
      {id: 'standard', label: 'Standard'},
      {id: 'reduced', label: 'Reduced'},
    ],
    reducedMotion ? 'reduced' : 'standard',
    (next) => handle.setReducedMotion(next === 'reduced'),
  );

  controls.append(themeSeg.el, stateSeg.el, motionSeg.el);
  titleRow.append(titleWrap, controls);

  const filterBar = createFilterBar({
    query,
    placeholder: 'Search primitives (e.g. imp-feed, button, chart, door)…',
    chips: GALLERY_CATEGORIES.map((cat) => ({
      id: cat.id,
      label: cat.label,
    })),
    selectedChips: [],
    resultCount: GALLERY_SPECIMENS.length,
    onChange: (next: FilterBarState) => {
      query = next.query;
      selectedCats = new Set(next.selectedChips);
      renderSections();
    },
    onReset: () => {
      query = '';
      selectedCats = new Set();
      renderSections();
    },
  });
  filterBar.dataset.gallerySearch = '1';

  header.append(titleRow, filterBar);

  const body = document.createElement('div');
  body.className = 'imp-gal-body';
  body.dataset.galleryBody = '1';

  const hooks: GallerySpecimenHooks = {
    isReducedMotion: () => reducedMotion,
    notify: (msg, tone = 'info') => {
      const level = tone === 'bad' ? 'err' : tone;
      showToast(msg, level, 2200);
    },
  };

  function renderSections(): void {
    body.replaceChildren();
    const matched = GALLERY_SPECIMENS.filter((s) => matchesSpecimen(s, query, selectedCats));
    subtitle.textContent = `${GALLERY_COMPONENT_TAGS.length} primitives · ${matched.length}/${GALLERY_SPECIMENS.length} specimens · state: ${stateMode}`;
    filterBar.setResultCount?.(matched.length);

    if (matched.length === 0) {
      body.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No matching components',
          message: 'Clear the search query or category filter to show all @imp/components primitives.',
          actionLabel: 'Show all',
          onAction: () => {
            query = '';
            selectedCats = new Set();
            filterBar.config = {...filterBar.config, query: '', selectedChips: []};
            renderSections();
          },
        }),
      );
      return;
    }

    for (const cat of GALLERY_CATEGORIES) {
      const items = matched.filter((s) => s.category === cat.id);
      if (items.length === 0) continue;

      const sec = document.createElement('section');
      sec.className = 'imp-gal-cat';
      sec.dataset.galleryCategory = cat.id;

      const hdr = document.createElement('div');
      hdr.className = 'imp-gal-cat-hdr';
      const h2 = document.createElement('h2');
      h2.className = 'imp-gal-cat-title';
      h2.textContent = cat.label;
      const desc = document.createElement('span');
      desc.className = 'imp-gal-cat-desc';
      desc.textContent = cat.description;
      hdr.append(h2, desc);

      const grid = document.createElement('div');
      grid.className = 'imp-gal-grid';

      for (const spec of items) {
        const card = document.createElement('article');
        card.className = 'imp-gal-specimen';
        if (WIDE_SPECIMEN_IDS.has(spec.id)) card.classList.add('is-wide');
        card.dataset.specimen = spec.id;
        card.dataset.specimenTag = spec.tag;

        const shdr = document.createElement('div');
        shdr.className = 'imp-gal-spec-hdr';
        const h3 = document.createElement('h3');
        h3.className = 'imp-gal-spec-title';
        h3.textContent = spec.title;
        const tag = document.createElement('code');
        tag.className = 'imp-gal-spec-tag';
        tag.textContent = `<${spec.tag}>`;
        shdr.append(h3, tag);

        const p = document.createElement('p');
        p.className = 'imp-gal-spec-desc';
        p.textContent = spec.summary;

        card.append(shdr, p, spec.render(stateMode, hooks));
        grid.appendChild(card);
      }

      sec.append(hdr, grid);
      body.appendChild(sec);
    }
  }

  const handle: ComponentGalleryHandle = {
    setTheme(mode: GalleryThemeMode) {
      if (!VALID_THEMES.has(mode)) return;
      themeMode = mode;
      shell.dataset.galleryTheme = mode;
      applyDocumentTheme(mode, true);
      themeSeg.sync(mode);
    },
    getTheme: () => themeMode,
    setState(mode: GalleryStateMode) {
      if (!VALID_STATES.has(mode)) return;
      const needsRebuild =
        mode === 'empty' ||
        mode === 'loading' ||
        stateMode === 'empty' ||
        stateMode === 'loading';
      stateMode = mode;
      shell.dataset.galleryState = mode;
      stateSeg.sync(mode);
      if (needsRebuild) {
        renderSections();
      } else {
        const matched = GALLERY_SPECIMENS.filter((s) => matchesSpecimen(s, query, selectedCats));
        subtitle.textContent = `${GALLERY_COMPONENT_TAGS.length} primitives · ${matched.length}/${GALLERY_SPECIMENS.length} specimens · state: ${stateMode}`;
      }
    },
    getState: () => stateMode,
    setReducedMotion(reduced: boolean) {
      reducedMotion = Boolean(reduced);
      shell.classList.toggle('is-reduced-motion', reducedMotion);
      motionSeg.sync(reducedMotion ? 'reduced' : 'standard');
    },
    destroy() {
      activeHandles.delete(hostEl);
      shell.remove();
    },
  };

  renderSections();
  hostEl.replaceChildren(shell);
  shell.append(header, body);
  activeHandles.set(hostEl, handle);
  return handle;
}

/** Auto-mount helper for standalone `/components` page and workspace pane bridge. */
export function renderComponentGalleryPane(paneBody: HTMLElement): ComponentGalleryHandle {
  return mountComponentGallery(paneBody, {embedded: true});
}
