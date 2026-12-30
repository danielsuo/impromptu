// Dev-only unified interactive Component Gallery index (clients/web/SPEC.md).
// Auto-discovers every shipped v2 <imp-*> component from /custom-elements.json (CEM 2.1.0),
// normalizes its paired ui/gallery/fixtures/<name>.fixture.ts module, and mounts
// ui/gallery/harness.{ts,css} with live theme/scheme/contrast/density/motion/RTL/pointer/text
// switchers. Strictly excluded from production clients/web/dist/asset_manifest.json (doctor.sh #10h).

import {
  type ComponentFixture,
  type FixtureHandle,
  GALLERY_ALL,
  GALLERY_STATES,
  type GalleryEnv,
  type GalleryHarness,
  type GalleryState,
  mountGalleryHarness,
} from './harness';

export interface GalleryCemCustom {
  readonly stylesheet?: string;
  readonly cssLayer?: string | null;
  readonly cssScope?: string | null;
  readonly fixture?: string;
  readonly drivable?: {
    readonly registered?: boolean;
    readonly kind?: string;
    readonly commands?: readonly {
      readonly id: string;
      readonly door?: string;
    }[];
  };
}

export interface GalleryCemDeclaration {
  readonly kind?: string;
  readonly name?: string;
  readonly description?: string;
  readonly tagName?: string;
  readonly customElement?: boolean;
  readonly attributes?: readonly {readonly name: string}[];
  readonly events?: readonly {readonly name: string}[];
  readonly slots?: readonly {readonly name: string}[];
  readonly custom?: GalleryCemCustom;
}

export interface GalleryCemModule {
  readonly kind?: string;
  readonly path: string;
  readonly declarations?: readonly GalleryCemDeclaration[];
}

export interface GalleryCemManifest {
  readonly schemaVersion: string;
  readonly modules: readonly GalleryCemModule[];
}

export interface GalleryComponentEntry {
  readonly stem: string;
  readonly tag: string;
  readonly className: string;
  readonly description: string;
  readonly modulePath: string;
  readonly stylesheetPath: string;
  readonly fixturePath: string;
  readonly attributeNames: readonly string[];
  readonly eventNames: readonly string[];
  readonly commandIds: readonly string[];
}

export interface GalleryScenario {
  readonly id: string;
  readonly label: string;
  render(host: HTMLElement): FixtureHandle;
}

export interface NormalizedComponentFixture extends ComponentFixture {
  readonly stem: string;
  readonly scenarios: readonly GalleryScenario[];
}

export type FixtureModuleImporter = (
  entry: GalleryComponentEntry,
) => Promise<Record<string, unknown>>;

export interface MountGalleryIndexOptions {
  readonly manifest?: GalleryCemManifest;
  readonly loadManifest?: () => Promise<GalleryCemManifest>;
  readonly importFixture?: FixtureModuleImporter;
  readonly resolveStylesheetHref?: (stylesheetPath: string) => string;
  readonly loadStylesheets?: boolean;
  readonly initialFixture?: string;
  readonly initialEnv?: Partial<GalleryEnv>;
  readonly showControls?: boolean;
  readonly showStateGrid?: boolean;
  readonly syncHash?: boolean;
  readonly onEnvChange?: (env: GalleryEnv) => void;
}

export interface GallerySweepResult {
  readonly tag: string;
  readonly stem: string;
  readonly title: string;
  readonly exemplar?: number;
  readonly upgraded: boolean;
  readonly childCount: number;
}

export interface GalleryIndexHandle {
  readonly harness: GalleryHarness;
  readonly entries: readonly GalleryComponentEntry[];
  readonly fixtures: readonly NormalizedComponentFixture[];
  select(tag: string): FixtureHandle | null;
  sweepAll(
    visitor?: (
      fixture: NormalizedComponentFixture,
      entry: GalleryComponentEntry,
      handle: FixtureHandle | null,
      stage: HTMLElement,
    ) => void | Promise<void>,
  ): Promise<readonly GallerySweepResult[]>;
  dispose(): void;
}

interface RawRenderFixture {
  readonly tag?: unknown;
  readonly title?: unknown;
  readonly cohort?: unknown;
  readonly exemplar?: unknown;
  readonly states?: unknown;
  readonly render?: unknown;
  readonly scenarios?: unknown;
  readonly cases?: unknown;
}

interface RawScenarioItem {
  readonly id?: unknown;
  readonly label?: unknown;
  readonly render?: unknown;
}

interface RawCaseItem {
  readonly id?: unknown;
  readonly title?: unknown;
  readonly mount?: unknown;
}

const VALID_STATE_SET: ReadonlySet<string> = new Set<string>(GALLERY_STATES);
const MODULE_PATH_RE = /^ui\/components\/([a-z][a-z0-9_]*)\.js$/;
const asciiCmp = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}

function isElementInstance(v: unknown): v is HTMLElement {
  return typeof HTMLElement !== 'undefined' && v instanceof HTMLElement;
}

function titleFromStem(stem: string): string {
  return stem
    .split('_')
    .map((w) => (w ? `${w[0]!.toUpperCase()}${w.slice(1)}` : ''))
    .join(' ');
}

function filterGalleryStates(
  raw: unknown,
): readonly GalleryState[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const out: GalleryState[] = [];
  for (const item of raw) {
    if (typeof item === 'string' && VALID_STATE_SET.has(item)) {
      out.push(item as GalleryState);
    }
  }
  return out.length > 0 ? out : undefined;
}

function resolvePrimaryElement(
  host: HTMLElement,
  tag: string,
  candidate: unknown,
): HTMLElement | undefined {
  const upperTag = tag.toUpperCase();
  if (isElementInstance(candidate) && candidate.tagName === upperTag)
    return candidate;
  const byTag = host.querySelector(tag);
  if (isElementInstance(byTag)) return byTag;
  if (isElementInstance(candidate)) {
    const inner = candidate.querySelector(tag);
    if (isElementInstance(inner)) return inner;
    return candidate;
  }
  const first = host.firstElementChild;
  return isElementInstance(first) ? first : undefined;
}

function wrapRenderResult(
  host: HTMLElement,
  tag: string,
  result: unknown,
): FixtureHandle {
  if (isRecord(result) && !isElementInstance(result)) {
    const rawDispose = result['dispose'];
    const rawDestroy = result['destroy'];
    const rawToggle = result['toggle'];
    const element = resolvePrimaryElement(host, tag, result['element']);
    const toggle =
      typeof rawToggle === 'function'
        ? (openOrOn: boolean): void => {
            (rawToggle as (flag: boolean) => void).call(result, openOrOn);
          }
        : undefined;
    return {
      ...(element ? {element} : {}),
      ...(toggle ? {toggle} : {}),
      dispose(): void {
        if (typeof rawDispose === 'function') {
          (rawDispose as () => void).call(result);
        } else if (typeof rawDestroy === 'function') {
          (rawDestroy as () => void).call(result);
        }
        host.replaceChildren();
      },
    };
  }
  const element = resolvePrimaryElement(host, tag, result);
  return {
    ...(element ? {element} : {}),
    dispose(): void {
      host.replaceChildren();
    },
  };
}

function findRawFixtureExport(
  mod: Record<string, unknown>,
  stem: string,
): RawRenderFixture {
  const camel = stem.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());
  const preferred = mod[`${camel}Fixture`];
  if (isRecord(preferred)) return preferred as RawRenderFixture;
  const def = mod['default'];
  if (isRecord(def)) return def as RawRenderFixture;
  for (const [k, v] of Object.entries(mod)) {
    if (k.endsWith('Fixture') && isRecord(v)) return v as RawRenderFixture;
  }
  throw new Error(
    `clients/web/gallery/fixtures/${stem}.fixture.ts: missing exported *Fixture descriptor`,
  );
}

/** Auto-discovers every v2 component descriptor from a CEM 2.1.0 manifest with zero hardcoded lists. */
export function extractGalleryEntries(
  manifest: GalleryCemManifest,
): readonly GalleryComponentEntry[] {
  if (manifest.schemaVersion !== '2.1.0' || !Array.isArray(manifest.modules)) {
    throw new Error(
      `Expected Custom Elements Manifest 2.1.0, received ${String(manifest.schemaVersion)}`,
    );
  }
  const out: GalleryComponentEntry[] = [];
  const seenTags = new Set<string>();
  for (const mod of manifest.modules) {
    const pm = MODULE_PATH_RE.exec(mod.path);
    if (!pm?.[1]) continue;
    const stem = pm[1];
    const decl = mod.declarations?.find(
      (d: GalleryCemDeclaration) =>
        d.customElement === true &&
        typeof d.tagName === 'string' &&
        d.tagName.startsWith('imp-'),
    );
    if (!decl?.tagName) continue;
    if (seenTags.has(decl.tagName)) {
      throw new Error(`Duplicate custom element tag in CEM: ${decl.tagName}`);
    }
    seenTags.add(decl.tagName);
    out.push({
      stem,
      tag: decl.tagName,
      className:
        typeof decl.name === 'string'
          ? decl.name
          : `Imp${titleFromStem(stem).replace(/\s+/g, '')}`,
      description: typeof decl.description === 'string' ? decl.description : '',
      modulePath: mod.path,
      stylesheetPath: decl.custom?.stylesheet ?? `ui/components/${stem}.css`,
      fixturePath:
        decl.custom?.fixture ?? `clients/web/gallery/fixtures/${stem}.fixture.ts`,
      attributeNames: decl.attributes
        ? decl.attributes.map((a: {readonly name: string}) => a.name)
        : [],
      eventNames: decl.events
        ? decl.events.map((e: {readonly name: string}) => e.name)
        : [],
      commandIds: decl.custom?.drivable?.commands
        ? decl.custom.drivable.commands.map((c: {readonly id: string}) => c.id)
        : [],
    });
  }
  return out.sort((a, b) => asciiCmp(a.stem, b.stem));
}

/** Adapts render-, scenario-, and case-style fixture modules to the canonical `ComponentFixture` shape. */
export function normalizeFixtureModule(
  mod: Record<string, unknown>,
  entry: Pick<GalleryComponentEntry, 'stem' | 'tag'> & {
    readonly description?: string;
  },
): NormalizedComponentFixture {
  const raw = findRawFixtureExport(mod, entry.stem);
  const tag =
    typeof raw.tag === 'string' && raw.tag.startsWith('imp-')
      ? raw.tag
      : entry.tag;
  const title =
    typeof raw.title === 'string' && raw.title.length > 0
      ? raw.title
      : titleFromStem(entry.stem);
  const cohort = typeof raw.cohort === 'string' ? raw.cohort : undefined;
  const exemplar = typeof raw.exemplar === 'number' ? raw.exemplar : undefined;
  const states = filterGalleryStates(raw.states);

  const scenarios: GalleryScenario[] = [];
  if (typeof raw.render === 'function') {
    const renderFn = raw.render as (host: HTMLElement) => unknown;
    scenarios.push({
      id: 'default',
      label: title,
      render: (host: HTMLElement): FixtureHandle =>
        wrapRenderResult(host, tag, renderFn.call(raw, host)),
    });
  } else if (Array.isArray(raw.scenarios) && raw.scenarios.length > 0) {
    for (const item of raw.scenarios) {
      if (!isRecord(item)) continue;
      const sc = item as RawScenarioItem;
      if (typeof sc.render !== 'function') continue;
      const fn = sc.render as (host: HTMLElement) => unknown;
      const id =
        typeof sc.id === 'string' ? sc.id : `scenario-${scenarios.length + 1}`;
      const label = typeof sc.label === 'string' ? sc.label : id;
      scenarios.push({
        id,
        label,
        render: (host: HTMLElement): FixtureHandle =>
          wrapRenderResult(host, tag, fn.call(sc, host)),
      });
    }
  } else if (Array.isArray(raw.cases) && raw.cases.length > 0) {
    for (const item of raw.cases) {
      if (!isRecord(item)) continue;
      const cs = item as RawCaseItem;
      if (typeof cs.mount !== 'function') continue;
      const fn = cs.mount as (host: HTMLElement) => unknown;
      const id =
        typeof cs.id === 'string' ? cs.id : `case-${scenarios.length + 1}`;
      const label = typeof cs.title === 'string' ? cs.title : id;
      scenarios.push({
        id,
        label,
        render: (host: HTMLElement): FixtureHandle =>
          wrapRenderResult(host, tag, fn.call(cs, host)),
      });
    }
  }

  if (scenarios.length === 0) {
    throw new Error(
      `clients/web/gallery/fixtures/${entry.stem}.fixture.ts: fixture has no runnable render/scenarios/cases`,
    );
  }
  const primary = scenarios[0]!;
  const description =
    typeof entry.description === 'string' && entry.description.length > 0
      ? entry.description
      : undefined;
  return {
    stem: entry.stem,
    tag,
    title,
    ...(description !== undefined ? {description} : {}),
    ...(cohort !== undefined ? {cohort} : {}),
    ...(exemplar !== undefined ? {exemplar} : {}),
    ...(states !== undefined ? {states} : {}),
    scenarios,
    render(host: HTMLElement): FixtureHandle {
      return primary.render(host);
    },
  };
}

export function ensureComponentStylesheets(
  doc: Document,
  entries: readonly GalleryComponentEntry[],
  resolveHref: (stylesheetPath: string) => string = (p) => `/${p}`,
): readonly HTMLLinkElement[] {
  const created: HTMLLinkElement[] = [];
  for (const entry of entries) {
    if (doc.head.querySelector(`link[data-imp-gallery-css="${entry.stem}"]`))
      continue;
    const link = doc.createElement('link');
    link.rel = 'stylesheet';
    link.href = resolveHref(entry.stylesheetPath);
    link.setAttribute('data-imp-gallery-css', entry.stem);
    doc.head.appendChild(link);
    created.push(link);
  }
  return created;
}

const defaultImportFixture: FixtureModuleImporter = (entry) =>
  import(`./fixtures/${entry.stem}.fixture.js`) as Promise<
    Record<string, unknown>
  >;

export async function loadGalleryFixtures(
  entries: readonly GalleryComponentEntry[],
  importFixture: FixtureModuleImporter = defaultImportFixture,
): Promise<readonly NormalizedComponentFixture[]> {
  const mods = await Promise.all(
    entries.map(async (entry) =>
      normalizeFixtureModule(await importFixture(entry), entry),
    ),
  );
  return mods;
}

function readUrlSelection(
  doc: Document,
  fixtures: readonly NormalizedComponentFixture[],
): string | undefined {
  const loc = doc.defaultView?.location;
  if (!loc) return undefined;
  const match = (raw: string | null | undefined): string | undefined => {
    const val = raw?.trim() ?? '';
    if (!val) return undefined;
    if (val === GALLERY_ALL) return GALLERY_ALL;
    return fixtures.some((f) => f.tag === val) ? val : undefined;
  };
  const params = new URLSearchParams(loc.search);
  return (
    match(params.get('c')) ??
    match(params.get('component')) ??
    match(loc.hash.replace(/^#/, ''))
  );
}

function writeUrlSelection(win: Window, tag: string): void {
  if (win.location.protocol !== 'http:' && win.location.protocol !== 'https:') {
    return;
  }
  const url = new URL(win.location.href);
  url.searchParams.delete('component');
  url.hash = '';
  if (tag === GALLERY_ALL) {
    url.searchParams.delete('c');
  } else if (tag.startsWith('imp-')) {
    url.searchParams.set('c', tag);
  }
  win.history.replaceState(null, '', `${url.pathname}${url.search}`);
}

/** Mounts the interactive Lookbook + Motion Lab explorer across all discovered v2 component fixtures. */
export async function mountGalleryIndex(
  root: HTMLElement,
  options: MountGalleryIndexOptions = {},
): Promise<GalleryIndexHandle> {
  const doc = root.ownerDocument;
  const manifest =
    options.manifest ??
    (options.loadManifest
      ? await options.loadManifest()
      : await (async (): Promise<GalleryCemManifest> => {
          throw new Error(
            'mountGalleryIndex requires options.manifest or options.loadManifest',
          );
        })());
  const entries = extractGalleryEntries(manifest);
  const addedLinks =
    options.loadStylesheets === false
      ? []
      : ensureComponentStylesheets(doc, entries, options.resolveStylesheetHref);
  // Wait for newly injected component stylesheets in parallel with fixture imports so hosts that
  // don't pre-bundle `ui/all.css` in `<head>` still paint every component styled on frame 1.
  const cssReady =
    addedLinks.length === 0 || !doc.defaultView
      ? Promise.resolve()
      : Promise.all(
          addedLinks.map((link) =>
            link.sheet
              ? Promise.resolve()
              : new Promise<void>((resolve) => {
                  let settled = false;
                  const done = (): void => {
                    if (settled) return;
                    settled = true;
                    clearTimeout(timer);
                    link.removeEventListener('load', done);
                    link.removeEventListener('error', done);
                    resolve();
                  };
                  const timer = setTimeout(done, 2500);
                  link.addEventListener('load', done, {once: true});
                  link.addEventListener('error', done, {once: true});
                }),
          ),
        );
  const [fixtures] = await Promise.all([
    loadGalleryFixtures(entries, options.importFixture),
    cssReady,
  ]);
  const entryByTag = new Map(entries.map((e) => [e.tag, e] as const));

  const ac = new AbortController();
  const win = doc.defaultView;
  const syncUrl = options.syncHash !== false && win !== null;
  const initialFixture =
    options.initialFixture ??
    readUrlSelection(doc, fixtures) ??
    (fixtures.length > 0 ? GALLERY_ALL : undefined);
  const harness = mountGalleryHarness(root, {
    fixtures,
    allowAll: true,
    ...(initialFixture !== undefined ? {initialFixture} : {}),
    ...(options.initialEnv !== undefined
      ? {initialEnv: options.initialEnv}
      : {}),
    ...(options.showControls !== undefined
      ? {showControls: options.showControls}
      : {}),
    ...(options.showStateGrid !== undefined
      ? {showStateGrid: options.showStateGrid}
      : {}),
    ...(options.onEnvChange !== undefined
      ? {onEnvChange: options.onEnvChange}
      : {}),
    ...(syncUrl && win
      ? {
          onFixtureChange: (tag: string): void => {
            writeUrlSelection(win, tag);
          },
        }
      : {}),
  });

  if (syncUrl && win) {
    const applyFromLocation = (): void => {
      const next = readUrlSelection(doc, fixtures) ?? GALLERY_ALL;
      if (next === GALLERY_ALL) {
        if (!harness.isOverview()) harness.showAll();
      } else if (harness.getFixture()?.tag !== next) {
        harness.setFixture(next);
      }
    };
    win.addEventListener('popstate', applyFromLocation, {signal: ac.signal});
    win.addEventListener('hashchange', applyFromLocation, {signal: ac.signal});
  }

  return {
    harness,
    entries,
    fixtures,
    select(tag: string): FixtureHandle | null {
      return harness.setFixture(tag);
    },
    async sweepAll(visitor): Promise<readonly GallerySweepResult[]> {
      const results: GallerySweepResult[] = [];
      for (const fx of fixtures) {
        const entry = entryByTag.get(fx.tag);
        if (!entry) continue;
        const handle = harness.setFixture(fx);
        if (visitor) await visitor(fx, entry, handle, harness.stage);
        const ctor = win?.customElements.get(fx.tag);
        const mounted =
          handle?.element ??
          harness.stage.querySelector(fx.tag) ??
          doc.querySelector(fx.tag);
        const upgraded = typeof ctor === 'function' && mounted instanceof ctor;
        results.push({
          tag: fx.tag,
          stem: fx.stem,
          title: fx.title,
          ...(fx.exemplar !== undefined ? {exemplar: fx.exemplar} : {}),
          upgraded,
          childCount: harness.stage.childElementCount,
        });
      }
      return results;
    },
    dispose(): void {
      ac.abort();
      harness.dispose();
      for (const link of addedLinks) link.remove();
    },
  };
}

export {
  applyGalleryEnv,
  applyStateToElement,
  DEFAULT_GALLERY_ENV,
  GALLERY_ALL,
  GALLERY_CATEGORIES,
  GALLERY_STATES,
  groupFixturesByCategory,
  mountGalleryHarness,
  resolveFixtureCategory,
  type ComponentFixture,
  type FixtureHandle,
  type GalleryCategory,
  type GalleryCategoryGroup,
  type GalleryCategoryId,
  type GalleryContrast,
  type GalleryDir,
  type GalleryEnv,
  type GalleryHarness,
  type GalleryMode,
  type GalleryMotion,
  type GalleryOptions,
  type GalleryPointer,
  type GalleryState,
  type GalleryTheme,
} from './harness';
