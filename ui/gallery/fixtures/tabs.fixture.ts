// Dev-only Lookbook & 0.25x Slow-Mo / Interrupt Motion Lab fixture for <imp-tabs> (ui/SPEC.md §§2.5, 7.3 #82, 8.1).
// Never packed into production ui/dist/asset_manifest.json.

import {
  IMP_TABS_TAG,
  type ImpTabs,
  type TabItem,
  type TabsActivation,
  type TabsOrientation,
  type TabsVariant,
  defineTabs,
} from '../../components/tabs';

export interface TabsFixtureOptions {
  readonly variant?: TabsVariant;
  readonly orientation?: TabsOrientation;
  readonly activation?: TabsActivation;
  readonly keepAlive?: boolean;
  readonly lazy?: boolean;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly overflow?: boolean;
  readonly slowMotion?: boolean;
}

export interface GalleryFixtureCase {
  readonly id: string;
  readonly title: string;
  readonly mount: (container: HTMLElement) => { readonly element: ImpTabs; readonly destroy: () => void };
}

export const SAMPLE_TABS: readonly TabItem[] = [
  { id: 'overview', label: 'Overview', pinned: true },
  { id: 'metrics', label: 'Metrics', badge: 1284 },
  { id: 'logs', label: 'Logs', badge: 12, closable: true },
  { id: 'archived', label: 'Archived', disabled: true },
  { id: 'settings', label: 'Settings', closable: true },
];

export const OVERFLOW_TABS: readonly TabItem[] = Array.from({ length: 14 }, (_, i) => ({
  id: `section-${i + 1}`,
  label: `Section ${i + 1}`,
  ...(i === 0 ? { pinned: true } : {}),
  ...(i === 3 ? { badge: 42 } : {}),
  ...(i === 6 ? { disabled: true } : {}),
  ...(i >= 10 ? { closable: true } : {}),
}));

export function mountTabsFixture(
  container: HTMLElement,
  opts: TabsFixtureOptions = {},
): { readonly element: ImpTabs; readonly destroy: () => void } {
  defineTabs();
  const doc = container.ownerDocument;
  const el = doc.createElement(IMP_TABS_TAG) as ImpTabs;
  el.setAttribute('aria-label', 'Sections');
  el.dataset['key'] = `gallery-tabs-${opts.variant ?? 'line'}-${opts.orientation ?? 'horizontal'}`;
  const items = opts.overflow ? OVERFLOW_TABS : SAMPLE_TABS;
  el.variant = opts.variant ?? 'line';
  el.orientation = opts.orientation ?? 'horizontal';
  el.activation = opts.activation ?? 'automatic';
  el.keepAlive = opts.keepAlive ?? true;
  el.lazy = opts.lazy ?? false;
  el.disabled = opts.disabled ?? false;
  el.loading = opts.loading ?? false;
  el.tabs = items;
  el.value = items[0]!.id;

  for (const item of items) {
    const panel = doc.createElement('div');
    panel.dataset['panel'] = item.id;
    const note = doc.createElement('p');
    note.textContent = `${item.label} panel content`;
    const draft = doc.createElement('input');
    draft.type = 'text';
    draft.setAttribute('aria-label', `${item.label} notes`);
    draft.placeholder = `Filter ${item.label.toLowerCase()}…`;
    panel.append(note, draft);
    el.append(panel);
  }

  if (opts.slowMotion) container.style.setProperty('--imp-motion-scale', '4');
  container.append(el);
  return {
    element: el,
    destroy: () => {
      el.remove();
      if (opts.slowMotion) container.style.removeProperty('--imp-motion-scale');
    },
  };
}

/** Triggers a rapid `A -> B -> C` interrupt at `progress` (0.25 / 0.5 / 0.75) for the Motion Lab. */
export function interruptTabsGlide(
  el: ImpTabs,
  sequence: readonly [string, string, string] = ['overview', 'metrics', 'settings'],
  progress = 0.5,
): void {
  el.value = sequence[0];
  el.value = sequence[1];
  const ind = el.querySelector<HTMLElement>('[data-part="indicator"]');
  const anim = ind?.getAnimations?.()[0];
  const dur = Number(anim?.effect?.getComputedTiming().duration ?? 0);
  if (anim && dur > 0) anim.currentTime = Math.max(0, Math.min(1, progress)) * dur;
  el.value = sequence[2];
}

export const tabsFixture = {
  tag: IMP_TABS_TAG,
  title: 'Tabs',
  exemplar: 9,
  interruptProgressStops: [0.25, 0.5, 0.75] as const,
  cases: [
    { id: 'line-horizontal', title: 'Line · Horizontal (pinned, badge, disabled, closable)', mount: (c) => mountTabsFixture(c) },
    { id: 'pill-horizontal', title: 'Pill · Horizontal (segmented keepAlive)', mount: (c) => mountTabsFixture(c, { variant: 'pill' }) },
    { id: 'line-vertical', title: 'Line · Vertical (rail indicator)', mount: (c) => mountTabsFixture(c, { orientation: 'vertical' }) },
    { id: 'pill-vertical', title: 'Pill · Vertical (manual activation)', mount: (c) => mountTabsFixture(c, { variant: 'pill', orientation: 'vertical', activation: 'manual' }) },
    { id: 'overflow-scroll', title: 'Horizontal Overflow (14 tabs, unclipped focus)', mount: (c) => mountTabsFixture(c, { overflow: true }) },
    { id: 'lazy-unmount', title: 'Lazy & non-keepAlive panels', mount: (c) => mountTabsFixture(c, { keepAlive: false, lazy: true }) },
    { id: 'disabled', title: 'Disabled & Loading states', mount: (c) => mountTabsFixture(c, { disabled: true, loading: true }) },
    { id: 'slow-motion-lab', title: '0.25× Slow-Motion Glide Lab', mount: (c) => mountTabsFixture(c, { slowMotion: true }) },
  ] satisfies readonly GalleryFixtureCase[],
  interrupt: interruptTabsGlide,
} as const;

export default tabsFixture;
