import {createBadge, createButton, createField, createToolbar} from '@imp/components';
import type {PaletteHostAdapter} from './types';

/** LocalStorage key persisting per-source/category/plugin omnibox visibility prefs. */
export const OMNIBOX_SOURCES_STORAGE_KEY = 'imp.omnibox.sources.v1';

/** Window CustomEvent dispatched whenever omnibox source visibility preferences change. */
export const OMNIBOX_SOURCES_CHANGED_EVENT = 'imp:omni-sources-changed';

interface StoredSourcePrefs {
  overrides: Record<string, boolean>;
  disabledCategories: Record<string, boolean>;
  disabledPlugins: Record<string, boolean>;
}

const VALID_CATEGORIES = new Set<OmniboxSourceCategory>(['views', 'commands', 'objects']);

function normalizeCategory(raw: unknown, id: string): OmniboxSourceCategory {
  if (typeof raw === 'string' && VALID_CATEGORIES.has(raw as OmniboxSourceCategory)) {
    return raw as OmniboxSourceCategory;
  }
  const low = id.toLowerCase();
  if (low.includes('window') || low.includes('view') || low.includes('pane')) return 'views';
  if (
    low.includes('object') ||
    low.includes('agent') ||
    low.includes('tag') ||
    low.includes('node')
  ) {
    return 'objects';
  }
  return 'commands';
}

function prettyLabel(id: string): string {
  const clean = id
    .replace(/^builtin:/, '')
    .replace(/^bar:/, '')
    .replace(/^plugin:/, '')
    .replace(/[:_-]+/g, ' ')
    .trim();
  if (!clean) return id;
  return clean.replace(/\b[a-z]/g, (ch) => ch.toUpperCase());
}

function loadPrefs(): StoredSourcePrefs {
  const empty: StoredSourcePrefs = {
    overrides: {},
    disabledCategories: {},
    disabledPlugins: {},
  };
  if (typeof window === 'undefined' || !window.localStorage) return empty;
  try {
    const raw = window.localStorage.getItem(OMNIBOX_SOURCES_STORAGE_KEY);
    if (!raw) return empty;
    const parsed = JSON.parse(raw) as Partial<StoredSourcePrefs> | null;
    if (!parsed || typeof parsed !== 'object') return empty;
    const overrides: Record<string, boolean> = {};
    if (parsed.overrides && typeof parsed.overrides === 'object') {
      for (const [k, v] of Object.entries(parsed.overrides)) {
        if (typeof v === 'boolean' && k.trim()) overrides[k] = v;
      }
    }
    const disabledCategories: Record<string, boolean> = {};
    if (parsed.disabledCategories && typeof parsed.disabledCategories === 'object') {
      for (const [k, v] of Object.entries(parsed.disabledCategories)) {
        if (v === true && VALID_CATEGORIES.has(k as OmniboxSourceCategory)) {
          disabledCategories[k] = true;
        }
      }
    }
    const disabledPlugins: Record<string, boolean> = {};
    if (parsed.disabledPlugins && typeof parsed.disabledPlugins === 'object') {
      for (const [k, v] of Object.entries(parsed.disabledPlugins)) {
        if (v === true && k.trim()) disabledPlugins[k] = true;
      }
    }
    return { overrides, disabledCategories, disabledPlugins };
  } catch {
    return empty;
  }
}

function savePrefs(prefs: StoredSourcePrefs): void {
  if (typeof window === 'undefined' || !window.localStorage) return;
  try {
    const hasData =
      Object.keys(prefs.overrides).length > 0 ||
      Object.keys(prefs.disabledCategories).length > 0 ||
      Object.keys(prefs.disabledPlugins).length > 0;
    if (!hasData) {
      window.localStorage.removeItem(OMNIBOX_SOURCES_STORAGE_KEY);
    } else {
      window.localStorage.setItem(OMNIBOX_SOURCES_STORAGE_KEY, JSON.stringify(prefs));
    }
  } catch {
    // Ignore storage quota/privacy mode errors cleanly.
  }
}

function notifyChanged(): void {
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent(OMNIBOX_SOURCES_CHANGED_EVENT));
  }
}

/** Controller interface returned by `createSourcesController` for omnibox source filtering. */
export interface SourcesController {
  api: OmniboxSourcesApi;
  describeProvider: (p: CommandProvider) => OmniboxSourceDescriptor;
  isProviderEnabled: (p: CommandProvider, query?: string) => boolean;
  isItemEnabled: (item: CommandItem) => boolean;
  hiddenCount: () => number;
}

/** Creates the persisted omnibox source/category/plugin visibility controller. */
export function createSourcesController(
  getProviders: () => CommandProvider[],
): SourcesController {
  let prefs = loadPrefs();

  function describeProvider(p: CommandProvider): OmniboxSourceDescriptor {
    const id = p.id;
    const category = normalizeCategory(p.category, id);
    const plugin =
      typeof p.plugin === 'string' && p.plugin.trim() ? p.plugin.trim() : undefined;
    const defaultEnabled = p.defaultEnabled !== false;
    const categoryEnabled = !prefs.disabledCategories[category];
    const pluginEnabled = !plugin || !prefs.disabledPlugins[plugin];
    const sourceOverride = Object.prototype.hasOwnProperty.call(prefs.overrides, id)
      ? Boolean(prefs.overrides[id])
      : defaultEnabled;
    const enabled = categoryEnabled && pluginEnabled && sourceOverride;
    return {
      id,
      label: (p.label || '').trim() || prettyLabel(id),
      category,
      plugin,
      description: p.description,
      explicitPrefix: (p.explicitPrefix || '').trim() || undefined,
      defaultEnabled,
      enabled,
      categoryEnabled,
      pluginEnabled,
    };
  }

  function isProviderEnabled(p: CommandProvider, query = ''): boolean {
    const d = describeProvider(p);
    if (d.enabled) return true;
    const prefix = (p.explicitPrefix || '').trim();
    if (
      prefix &&
      query.trim().startsWith(prefix) &&
      d.categoryEnabled &&
      d.pluginEnabled &&
      !Object.prototype.hasOwnProperty.call(prefs.overrides, d.id)
    ) {
      return true;
    }
    return false;
  }

  function isItemEnabled(item: CommandItem): boolean {
    const cat = item.category || (item.kind === 'win' || item.kind === 'view' ? 'views' : 'commands');
    if (prefs.disabledCategories[cat]) return false;
    if (item.plugin && prefs.disabledPlugins[item.plugin]) return false;
    if (item.sourceId && Object.prototype.hasOwnProperty.call(prefs.overrides, item.sourceId)) {
      return Boolean(prefs.overrides[item.sourceId]);
    }
    return true;
  }

  function listSources(): OmniboxSourceDescriptor[] {
    const order: Record<OmniboxSourceCategory, number> = { views: 0, commands: 1, objects: 2 };
    return getProviders()
      .map(describeProvider)
      .sort((a, b) => {
        const ca = order[a.category];
        const cb = order[b.category];
        if (ca !== cb) return ca - cb;
        return a.label.localeCompare(b.label);
      });
  }

  function isSourceEnabled(id: string): boolean {
    const found = getProviders().find((p) => p.id === id);
    if (found) return isProviderEnabled(found);
    if (Object.prototype.hasOwnProperty.call(prefs.overrides, id)) {
      return Boolean(prefs.overrides[id]);
    }
    return true;
  }

  function setSourceEnabled(id: string, enabled: boolean): void {
    const found = getProviders().find((p) => p.id === id);
    const def = found ? found.defaultEnabled !== false : true;
    if (enabled === def) {
      delete prefs.overrides[id];
    } else {
      prefs.overrides[id] = Boolean(enabled);
    }
    if (enabled && found) {
      const cat = normalizeCategory(found.category, found.id);
      delete prefs.disabledCategories[cat];
      if (found.plugin) delete prefs.disabledPlugins[found.plugin];
    }
    savePrefs(prefs);
    notifyChanged();
  }

  function isCategoryEnabled(cat: OmniboxSourceCategory): boolean {
    return !prefs.disabledCategories[cat];
  }

  function setCategoryEnabled(cat: OmniboxSourceCategory, enabled: boolean): void {
    if (!VALID_CATEGORIES.has(cat)) return;
    if (enabled) delete prefs.disabledCategories[cat];
    else prefs.disabledCategories[cat] = true;
    savePrefs(prefs);
    notifyChanged();
  }

  function isPluginEnabled(plugin: string): boolean {
    return !prefs.disabledPlugins[plugin];
  }

  function setPluginEnabled(plugin: string, enabled: boolean): void {
    const key = plugin.trim();
    if (!key) return;
    if (enabled) delete prefs.disabledPlugins[key];
    else prefs.disabledPlugins[key] = true;
    savePrefs(prefs);
    notifyChanged();
  }

  function reset(): void {
    prefs = { overrides: {}, disabledCategories: {}, disabledPlugins: {} };
    savePrefs(prefs);
    notifyChanged();
  }

  function hiddenCount(): number {
    return listSources().filter((s) => !s.enabled).length;
  }

  return {
    api: {
      listSources,
      isSourceEnabled,
      setSourceEnabled,
      isCategoryEnabled,
      setCategoryEnabled,
      isPluginEnabled,
      setPluginEnabled,
      reset,
    },
    describeProvider,
    isProviderEnabled,
    isItemEnabled,
    hiddenCount,
  };
}

const CATEGORY_LABELS: Array<{ id: OmniboxSourceCategory; label: string }> = [
  { id: 'views', label: 'Views' },
  { id: 'commands', label: 'Commands' },
  { id: 'objects', label: 'Objects' },
];

/** Handle returned by `createSourcesPopover` to toggle and re-render the Sources panel. */
export interface SourcesPopoverHandle {
  el: HTMLElement;
  render: () => void;
  isOpen: () => boolean;
  open: () => void;
  close: () => void;
  toggle: () => void;
}

/** Builds the live, zero-layout-shift Sources toggle popover inside `.w-omni`. */
export function createSourcesPopover(
  sourcesApi: OmniboxSourcesApi,
  el: PaletteHostAdapter['el'],
  onChanged: () => void,
  onVisibilityChange?: (open: boolean) => void,
): SourcesPopoverHandle {
  const panel = el('div', {
    class: 'w-omni-sources-panel',
    role: 'region',
    'aria-label': 'Omnibox sources',
    'data-omni-sources-panel': '1',
    hidden: '',
  });
  panel.onmousedown = (ev: MouseEvent) => {
    // Keep focus/open state crisp when tapping switches inside the panel.
    if (!(ev.target instanceof HTMLInputElement)) ev.preventDefault();
  };

  function render(): void {
    panel.innerHTML = '';
    const title = el('span', { class: 'w-omni-sources-title' }, 'Omnibox Sources');
    const resetBtn = createButton({
      label: 'Reset',
      variant: 'ghost',
      size: 'sm',
      onClick: () => {
        sourcesApi.reset();
        render();
        onChanged();
      },
    });
    resetBtn.setAttribute('data-action', 'omni-sources-reset');
    const doneBtn = createButton({
      label: 'Done',
      variant: 'ghost',
      size: 'sm',
      onClick: () => close(),
    });
    doneBtn.setAttribute('data-action', 'omni-sources-done');
    const hdr = createToolbar([title], [resetBtn, doneBtn], {
      ariaLabel: 'Omnibox source filter actions',
    });
    hdr.classList.add('w-omni-sources-hdr');

    const catRow = el('div', {
      class: 'w-omni-sources-cats',
      role: 'group',
      'aria-label': 'Toggle by category',
    });
    for (const cat of CATEGORY_LABELS) {
      const enabled = sourcesApi.isCategoryEnabled(cat.id);
      const chipWrap = createButton({
        label: cat.label,
        variant: 'ghost',
        size: 'sm',
        pressed: enabled,
        className: `w-omni-cat-chip${enabled ? ' is-on' : ''}`,
        onClick: () => {
          sourcesApi.setCategoryEnabled(cat.id, !sourcesApi.isCategoryEnabled(cat.id));
          render();
          onChanged();
        },
      });
      const chipBtn = chipWrap.querySelector('button') || chipWrap;
      chipBtn.setAttribute('data-omni-cat-toggle', cat.id);
      catRow.appendChild(chipWrap);
    }

    const listEl = el('div', { class: 'w-omni-sources-list' });
    const allSources = sourcesApi.listSources();
    for (const src of allSources) {
      const field = createField({
        label: src.label,
        type: 'checkbox',
        checked: src.enabled,
        onChange: () => {
          const chk = field.controlEl as HTMLInputElement | null;
          sourcesApi.setSourceEnabled(src.id, Boolean(chk?.checked));
          render();
          onChanged();
        },
      });
      field.classList.add('w-omni-source-switch');
      const chk = field.controlEl as HTMLInputElement | null;
      if (chk) {
        chk.setAttribute('role', 'switch');
        chk.setAttribute('data-omni-source-toggle', src.id);
        chk.setAttribute('aria-label', `Toggle ${src.label}`);
      }
      const meta = el('span', { class: 'w-omni-source-badges' });
      if (src.plugin) {
        const pBadge = createBadge(src.plugin);
        pBadge.setAttribute('data-omni-source-plugin', src.plugin);
        meta.appendChild(pBadge);
      }
      const cBadge = createBadge(src.category);
      meta.appendChild(cBadge);

      const row = el(
        'div',
        {
          class: `w-omni-source-row${src.enabled ? '' : ' is-off'}`,
          'data-omni-source-id': src.id,
        },
        field,
        meta,
      );
      listEl.appendChild(row);
    }

    panel.append(hdr, catRow, listEl);
  }

  function isOpen(): boolean {
    return !panel.hidden;
  }

  function open(): void {
    render();
    panel.hidden = false;
    onVisibilityChange?.(true);
  }

  function close(): void {
    if (panel.hidden) return;
    panel.hidden = true;
    onVisibilityChange?.(false);
  }

  function toggle(): void {
    if (isOpen()) close();
    else open();
  }

  return { el: panel, render, isOpen, open, close, toggle };
}
