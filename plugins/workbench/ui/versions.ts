// Lazy Settings Versions & Updates section (server, UI drift, and generic plugin versions).
import type { ImpClient } from '@imp/core/host/client';
import { MISSING_VALUE } from '@imp/core/format';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpRow, defineRow } from '@imp/components/row';
import { type ImpSection, defineSection } from '@imp/components/section';
import { type WorkingToastScope, createWorkingToasts } from '@imp/components/toast';

export const VERSIONS_SECTION_ID = 'versions' as const;
const MAX_PLUGINS = 256;
const MAX_URL_LEN = 512;
const PLUGIN_ID_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;
const PRIVATE_IP_RE = /^(?:127\.|10\.|0\.|169\.254\.|192\.168\.|172\.(?:1[6-9]|2\d|3[01])\.)/;
const PRIVATE_V6_RE = /^\[?(?:::1|::|f[cd][0-9a-f]{2}:|fe[89ab][0-9a-f]:)/;
const FULL_SECTIONS = new Set(['', 'versions', 'version', 'updates', 'update', 'about', 'general']);
const STATES = new Set<VersionUpdateState>(['unconfigured', 'unknown', 'up_to_date', 'update_available', 'updating', 'error']);
const OFFLINE_MSG = 'Unavailable offline';

export type VersionUpdateState = 'unconfigured' | 'unknown' | 'up_to_date' | 'update_available' | 'updating' | 'error';
export type VersionRowStatus = VersionUpdateState | 'offline';

export interface ServerUpdateView {
  readonly configured: boolean;
  readonly available: boolean;
  readonly status: VersionUpdateState;
  readonly currentVersion: string | null;
  readonly availableVersion: string | null;
  readonly summary: string | null;
  readonly channel: string;
  readonly stage: string | null;
  readonly canCheck: boolean;
  readonly canApply: boolean;
}

export interface PluginVersionEntry {
  readonly name: string;
  readonly label: string | null;
  readonly enabled: boolean;
  readonly source: string;
  readonly version: string | null;
  readonly availableVersion: string | null;
  readonly updateAvailable: boolean;
  readonly status: VersionUpdateState;
  readonly summary: string | null;
  readonly channel: string | null;
  readonly releaseUrl: string | null;
  readonly registered: boolean;
}

export interface VersionSnapshot {
  readonly buildId: string | null;
  readonly serverVersion: string | null;
  readonly serverUpdate: ServerUpdateView | null;
  readonly uiVersion: string | null;
  readonly assetManifestHash: string | null;
  readonly readOnly: boolean;
  readonly plugins: readonly PluginVersionEntry[];
}

export interface VersionBadgeSpec {
  readonly status: VersionRowStatus;
  readonly badge: string;
  readonly tone: BadgeTone;
  readonly dot: boolean;
  readonly subtitle: string;
}

export interface UiVersionRowView extends VersionBadgeSpec {
  readonly candidate: string | null;
  readonly staged: boolean;
  readonly canReload: boolean;
  readonly reloadEnabled: boolean;
}

export interface VersionsView {
  readonly loaded: boolean;
  readonly server: VersionBadgeSpec;
  readonly ui: UiVersionRowView;
  readonly updatedPlugins: readonly PluginVersionEntry[];
  readonly otherPlugins: readonly PluginVersionEntry[];
  readonly totalUpdates: number;
  readonly readOnly: boolean;
}

export interface ComputeVersionsInput {
  readonly snapshot: VersionSnapshot | null;
  readonly snapshotLive?: boolean;
  readonly loadedUiVersion?: string | null;
  readonly loadedManifestHash?: string | null;
  readonly updateAvailable?: string | null;
  readonly swReadyVersion?: string | null;
  readonly iosReadyVersion?: string | null;
  readonly offline: boolean;
  readonly loadError: boolean;
  readonly readOnly: boolean;
}

export interface FilteredVersionsView {
  readonly visible: boolean;
  readonly showServer: boolean;
  readonly showUi: boolean;
  readonly showPlugins: boolean;
  readonly updatedPlugins: readonly PluginVersionEntry[];
  readonly otherPlugins: readonly PluginVersionEntry[];
  readonly autoExpandPlugins: boolean;
}

export interface VersionsApi {
  getVersion(signal?: AbortSignal): Promise<unknown>;
  checkUpdates?(signal?: AbortSignal): Promise<unknown>;
}

export interface WorkbenchVersionsOptions extends Partial<VersionsApi> {
  readonly getLoadedUiVersion?: () => string | null;
  readonly getStagedUiVersion?: () => string | null;
  readonly loadedManifestHash?: string | null;
  readonly updateAvailable?: ReadonlySignal<string | null>;
  readonly swState?: ReadonlySignal<{ readonly phase: string; readonly uiVersion: string | null }>;
  readonly iosShellState?: ReadonlySignal<{ readonly phase: string; readonly warmedUiVersion: string | null }>;
  readonly reloadUi?: () => Promise<boolean | void>;
  readonly peekCached?: () => unknown;
  readonly readCached?: () => Promise<unknown>;
  readonly writeCached?: (raw: unknown) => void;
  readonly onAuthRequired?: () => void;
}

/** Summary counts reported to a host disclosure header. */
export interface VersionsSummary {
  readonly loaded: boolean;
  readonly totalUpdates: number;
  readonly plugins: number;
}

export interface MountVersionsOptions {
  readonly api: VersionsApi;
  readonly config: WorkbenchVersionsOptions;
  readonly getFilter: () => { readonly query: string; readonly modifiedOnly: boolean; readonly section: string };
  readonly isOffline: () => boolean;
  readonly isReadOnly: () => boolean;
  readonly toasts?: WorkingToastScope;
  readonly onVisibilityChange?: () => void;
  readonly container?: HTMLElement;
  readonly isExpanded?: () => boolean;
  readonly onSummaryChange?: (summary: VersionsSummary) => void;
  readonly signal: AbortSignal;
}

export interface MountedVersionsSection {
  sync(): void;
  refresh(force?: boolean): Promise<void>;
  check(): Promise<void>;
}

export interface VersionsModule {
  readonly createHttpVersionsApi: typeof createHttpVersionsApi;
  readonly mountVersionsSection: typeof mountVersionsSection;
}

const STYLES = `@layer widgets{
.imp-wb-ver{gap:var(--imp-space-2);content-visibility:visible}
.imp-wb-ver[data-disc-level]{gap:0}
.imp-wb-ver>.imp-wb-disc-panel{gap:var(--imp-space-1);padding-block-start:var(--imp-space-1)}
.imp-wb-ver>.imp-wb-disc-panel>.imp-wb-ver-head{justify-content:flex-end;margin-block-start:0}
.imp-wb-ver-head{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0;min-block-size:var(--imp-control-sm)}
.imp-wb-ver-head>.imp-wb-settings-cat-title{min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.imp-wb-ver-head>imp-button{flex:0 0 auto}
.imp-wb-ver-list{display:flex;flex-direction:column;min-inline-size:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);overflow:clip}
.imp-wb-ver-updates,.imp-wb-ver-others{display:flex;flex-direction:column;min-inline-size:0}
.imp-wb-ver[hidden],.imp-wb-ver [hidden]{display:none}
.imp-wb-ver-row{min-block-size:var(--imp-control-lg);padding-block:var(--imp-space-0h);padding-inline:var(--imp-space-3);border-width:0;border-radius:0;overflow:visible;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-row[data-first='1'],.imp-wb-ver-disc[data-first='1']{border-block-start-width:0}
.imp-wb-ver-row>[data-part='body']{flex-direction:row;align-items:baseline;justify-content:flex-start;gap:var(--imp-space-2);min-inline-size:0;overflow:hidden}
.imp-wb-ver-row [data-part='title']{flex:0 0 auto;max-inline-size:45%}
.imp-wb-ver-row [data-part='subtitle']{flex:1 1 auto;font-family:var(--imp-font-mono);font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-row>[data-slot='trailing']{max-inline-size:72%;overflow:visible;gap:var(--imp-space-1)}
.imp-wb-ver-row imp-badge,.imp-wb-ver-disc imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box}
.imp-wb-ver-link{display:inline-flex;align-items:center;justify-content:center;padding-inline:var(--imp-space-1);color:var(--imp-accent);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);text-decoration:underline;text-underline-offset:2px;white-space:nowrap;border-radius:var(--imp-radius-sm)}
.imp-wb-ver-list :is(imp-button,button,a):focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
.imp-wb-ver-disc{border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-disc>[data-part='header']{padding-inline-end:var(--imp-space-3)}
.imp-wb-ver-disc>[data-part='header']>[data-part='heading']{font-weight:var(--imp-fw-medium)}
.imp-wb-ver-disc>[data-part='header']>[data-part='heading']>[data-part='trigger']{padding-inline:var(--imp-space-3);min-block-size:var(--imp-control-md);border-radius:0;font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-disc>[data-part='panel']>[data-part='body'],.imp-wb-ver-disc>[data-part='panel']:is([data-state='entering'],[data-state='open'],[data-state='exiting'])>[data-part='body']{padding:0}
@media (max-width:767px){
.imp-wb-ver,.imp-wb-ver>.imp-wb-disc-panel{gap:0;padding-block-start:0}
.imp-wb-ver-head{margin-block-start:calc(-1 * var(--imp-space-2))}
.imp-wb-ver-row{min-block-size:calc(var(--imp-touch-min) + var(--imp-space-1));padding-block:var(--imp-border-width)}
.imp-wb-ver-row>[data-part='body']{flex-direction:column;align-items:stretch;justify-content:center;gap:0}
.imp-wb-ver-row [data-part='title']{max-inline-size:100%}
.imp-wb-ver-row [data-part='subtitle']{flex:0 0 auto;font-size:var(--imp-fs-2xs)}
}
@media (any-pointer:coarse){
.imp-wb-ver{gap:0}
.imp-wb-ver-head{min-block-size:var(--imp-touch-min)}
.imp-wb-ver-row{min-block-size:calc(var(--imp-touch-min) + var(--imp-space-1));padding-block:var(--imp-border-width)}
.imp-wb-ver-link{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-ver-disc>[data-part='header']>[data-part='heading']>[data-part='trigger']{min-block-size:var(--imp-touch-min)}
}
@media (forced-colors:active){.imp-wb-ver-list{border-color:CanvasText}.imp-wb-ver-link{color:LinkText}}
}`;

const styledDocs = new WeakSet<Document>();
function ensureStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sh = new Ctor();
    sh.replaceSync(STYLES);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
    styledDocs.add(doc);
  } catch { /* ignore non-browser DOM shims */ }
}

const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const str = (v: unknown, max = 240): string | null => {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  return t ? (t.length > max ? `${t.slice(0, max - 1)}\u2026` : t) : null;
};
const parseState = (v: unknown): VersionUpdateState =>
  typeof v === 'string' && STATES.has(v as VersionUpdateState) ? (v as VersionUpdateState) : 'unconfigured';
const setTxt = (el: { textContent: string | null }, v: string): void => { if (el.textContent !== v) el.textContent = v; };
const errStatus = (e: unknown): number | null =>
  isRec(e) && typeof e['status'] === 'number' ? e['status'] : null;

/** Returns a normalized public `https://` release URL without credentials, else null. */
export function safeReleaseUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const s = raw.trim();
  if (!s.startsWith('https://') || s.length > MAX_URL_LEN || /[\s\\]/.test(s)) return null;
  try {
    const u = new URL(s);
    const h = u.hostname.toLowerCase().replace(/\.+$/, '');
    if (
      u.protocol !== 'https:' || u.username || u.password || !h ||
      h === 'localhost' || !h.includes('.') ||
      /\.(?:localhost|local|localdomain|internal)$/.test(h) ||
      PRIVATE_IP_RE.test(h) || PRIVATE_V6_RE.test(h)
    ) return null;
    return u.toString();
  } catch {
    return null;
  }
}

/** Parses an untrusted `/api/version` JSON payload fail-closed. */
export function parseVersionPayload(raw: unknown): VersionSnapshot | null {
  if (!isRec(raw)) return null;
  const buildId = str(raw['build_id'], 128);
  const serverVersion = str(raw['server_version'], 64);
  const assetManifestHash = str(raw['asset_manifest_hash'], 64);
  const uiVersion = str(raw['ui_version'], 64) ?? str(raw['ui_build_id'], 64) ?? assetManifestHash;
  if (!buildId && !serverVersion && !uiVersion) return null;

  let serverUpdate: ServerUpdateView | null = null;
  const su = raw['server_update'];
  if (isRec(su)) {
    const currentVersion = str(su['current_version'], 64);
    const availableVersion = str(su['available_version'], 64);
    let status = parseState(su['status']);
    if (status === 'update_available' && currentVersion && currentVersion === availableVersion) status = 'up_to_date';
    serverUpdate = {
      configured: su['configured'] !== false,
      available: status === 'update_available' || (status === 'updating' && su['available'] === true),
      status,
      currentVersion,
      availableVersion,
      summary: str(su['summary'], 240),
      channel: str(su['channel'], 32) ?? 'default',
      stage: str(su['stage'], 32),
      canCheck: su['can_check'] === true,
      canApply: su['can_apply'] === true,
    };
  }

  const plugins: PluginVersionEntry[] = [];
  if (Array.isArray(raw['plugins'])) {
    const seen = new Set<string>();
    for (const item of raw['plugins']) {
      if (plugins.length >= MAX_PLUGINS) break;
      if (!isRec(item)) continue;
      const name = str(item['name'], 64);
      if (!name || !PLUGIN_ID_RE.test(name) || seen.has(name)) continue;
      seen.add(name);
      const enabled = item['enabled'] !== false;
      const version = str(item['version'], 64);
      const label = str(item['label'], 64);
      const source = str(item['source'], 32) ?? 'external';
      if (!enabled) {
        plugins.push({
          name, label, enabled: false, source, version,
          availableVersion: null, updateAvailable: false, status: 'unconfigured',
          summary: null, channel: null, releaseUrl: null, registered: false,
        });
        continue;
      }
      const availableVersion = str(item['available_version'], 64);
      let status = parseState(item['status']);
      if (status === 'update_available') {
        if (!availableVersion) status = 'unknown';
        else if (version && version === availableVersion) status = 'up_to_date';
      }
      plugins.push({
        name, label, enabled: true, source, version, availableVersion,
        updateAvailable: status === 'update_available',
        status,
        summary: str(item['summary'], 240),
        channel: str(item['channel'], 32),
        releaseUrl: typeof item['release_url'] === 'string' ? safeReleaseUrl(item['release_url']) : null,
        registered: item['registered'] === true,
      });
    }
  }
  return { buildId, serverVersion, serverUpdate, uiVersion, assetManifestHash, readOnly: raw['read_only'] === true, plugins };
}

function badgeForState(status: VersionUpdateState, uncfgLabel: string): { badge: string; tone: BadgeTone; dot: boolean } {
  switch (status) {
    case 'update_available': return { badge: 'Update available', tone: 'warn', dot: true };
    case 'updating': return { badge: 'Updating', tone: 'info', dot: true };
    case 'up_to_date': return { badge: 'Up to date', tone: 'ok', dot: true };
    case 'error': return { badge: 'Check failed', tone: 'danger', dot: true };
    case 'unknown': return { badge: 'Not checked', tone: 'neutral', dot: false };
    default: return { badge: uncfgLabel, tone: 'neutral', dot: false };
  }
}

/** Projects server, loaded-vs-live/staged UI, and plugin version rows without side effects. */
export function computeVersionsView(inp: ComputeVersionsInput): VersionsView {
  const snap = inp.snapshot;
  const su = snap?.serverUpdate ?? null;
  const sv = snap?.serverVersion ?? null;
  const curSrv = su?.currentVersion && su.currentVersion !== sv
    ? (sv ? `${sv} \u00b7 ${su.currentVersion}` : su.currentVersion)
    : (sv ?? su?.currentVersion ?? null);

  let server: VersionBadgeSpec;
  if (inp.offline) {
    server = { status: 'offline', badge: 'Offline', tone: 'neutral', dot: false, subtitle: curSrv ?? MISSING_VALUE };
  } else if (!snap) {
    server = inp.loadError
      ? { status: 'error', badge: 'Unavailable', tone: 'warn', dot: false, subtitle: MISSING_VALUE }
      : { status: 'unknown', badge: MISSING_VALUE, tone: 'neutral', dot: false, subtitle: MISSING_VALUE };
  } else if (!su) {
    server = { status: 'unconfigured', badge: 'No checker', tone: 'neutral', dot: false, subtitle: curSrv ?? MISSING_VALUE };
  } else {
    let sub = curSrv ?? MISSING_VALUE;
    if ((su.status === 'update_available' || su.status === 'updating') && su.availableVersion && su.availableVersion !== su.currentVersion) {
      sub = `${sub} \u2192 ${su.availableVersion}`;
    }
    const note = su.status === 'updating' ? (su.stage ?? su.summary) : su.summary;
    if (note) sub = `${sub} \u00b7 ${note}`;
    server = { status: su.status, ...badgeForState(su.status, 'No checker'), subtitle: sub };
  }

  const loadedUi = str(inp.loadedUiVersion, 64);
  const loadedMh = str(inp.loadedManifestHash, 64);
  const cachedUi = snap?.uiVersion ?? null;
  const liveUi = inp.snapshotLive === false ? (cachedUi === loadedUi ? cachedUi : null) : cachedUi;
  const sigUi = str(inp.updateAvailable, 64);
  const differs = (v: string | null): boolean => Boolean(v && loadedUi && v !== loadedUi && (!loadedMh || v !== loadedMh));
  const candidate = differs(sigUi) ? sigUi : differs(liveUi) ? liveUi : null;
  const staged = Boolean(candidate && (str(inp.swReadyVersion, 64) === candidate || str(inp.iosReadyVersion, 64) === candidate));
  const canReload = candidate !== null;
  const reloadEnabled = canReload && !inp.offline;

  let uiBase: VersionBadgeSpec;
  if (candidate) {
    uiBase = { status: 'update_available', badge: 'Update available', tone: 'warn', dot: true, subtitle: `${loadedUi} \u2192 ${candidate}` };
  } else if (inp.offline) {
    uiBase = { status: 'offline', badge: 'Offline', tone: 'neutral', dot: false, subtitle: loadedUi ?? cachedUi ?? MISSING_VALUE };
  } else if (liveUi) {
    uiBase = { status: 'up_to_date', badge: 'Up to date', tone: 'ok', dot: true, subtitle: loadedUi ?? liveUi };
  } else if (inp.loadError) {
    uiBase = { status: 'error', badge: 'Unavailable', tone: 'warn', dot: false, subtitle: loadedUi ?? MISSING_VALUE };
  } else {
    uiBase = { status: 'unknown', badge: MISSING_VALUE, tone: 'neutral', dot: false, subtitle: loadedUi ?? MISSING_VALUE };
  }

  const updatedPlugins: PluginVersionEntry[] = [];
  const otherPlugins: PluginVersionEntry[] = [];
  for (const p of snap?.plugins ?? []) (p.enabled && p.updateAvailable ? updatedPlugins : otherPlugins).push(p);

  return {
    loaded: snap !== null,
    server,
    ui: { ...uiBase, candidate, staged, canReload, reloadEnabled },
    updatedPlugins,
    otherPlugins,
    totalUpdates: (server.status === 'update_available' ? 1 : 0) + (uiBase.status === 'update_available' ? 1 : 0) + updatedPlugins.length,
    readOnly: inp.readOnly || snap?.readOnly === true,
  };
}

const matchesPlugin = (p: PluginVersionEntry, q: string): boolean =>
  [p.name, p.label, p.version, p.availableVersion, p.summary, p.channel, p.status, p.enabled ? '' : 'disabled']
    .some((v) => Boolean(v && v.toLowerCase().includes(q)));

/** Applies Settings `?q=`, `modifiedOnly`, and `?section=` filters to a projected view. */
export function filterVersionsView(view: VersionsView, query: string, modifiedOnly: boolean, sectionFilter = ''): FilteredVersionsView {
  const none: FilteredVersionsView = { visible: false, showServer: false, showUi: false, showPlugins: false, updatedPlugins: [], otherPlugins: [], autoExpandPlugins: false };
  if (modifiedOnly) return none;
  const sec = sectionFilter.trim().toLowerCase();
  const q = query.trim().toLowerCase();
  const isFullSec = FULL_SECTIONS.has(sec);
  const isPluginsSec = sec === 'plugins';
  const pluginSec = !isFullSec && !isPluginsSec ? (sec.startsWith('plugins.') ? sec.slice(8) : sec) : '';

  let upd = view.updatedPlugins;
  let oth = view.otherPlugins;
  if (pluginSec) {
    upd = upd.filter((p) => p.name.toLowerCase() === pluginSec);
    oth = oth.filter((p) => p.name.toLowerCase() === pluginSec);
    if (!upd.length && !oth.length) return none;
  }

  let showServer = isFullSec;
  let showUi = isFullSec;
  let showPlugins = isFullSec || isPluginsSec || Boolean(pluginSec);
  let autoExpandPlugins = Boolean(pluginSec && oth.length);

  if (q) {
    const broad = 'versions & updates version update build release'.includes(q);
    if (!broad) {
      showServer = showServer && `server ${view.server.subtitle} ${view.server.badge}`.toLowerCase().includes(q);
      showUi = showUi && `ui client shell reload ${view.ui.subtitle} ${view.ui.badge}`.toLowerCase().includes(q);
      const plugWord = 'plugins plugin'.includes(q);
      if (!plugWord) {
        upd = upd.filter((p) => matchesPlugin(p, q));
        oth = oth.filter((p) => matchesPlugin(p, q));
        autoExpandPlugins = oth.length > 0;
      }
      showPlugins = showPlugins && (plugWord || upd.length > 0 || oth.length > 0);
    }
  }
  return { visible: showServer || showUi || showPlugins, showServer, showUi, showPlugins, updatedPlugins: upd, otherPlugins: oth, autoExpandPlugins };
}

/** Creates `no-store` HTTP callers for `/api/version` and `/api/update/check`. */
export function createHttpVersionsApi(client: ImpClient): VersionsApi {
  return {
    getVersion: (sig) => client.json<unknown>('/api/version', { method: 'GET', cache: 'no-store', ...(sig ? { signal: sig } : {}) }),
    checkUpdates: (sig) => client.json<unknown>('/api/update/check', {
      method: 'POST',
      cache: 'no-store',
      headers: { 'content-type': 'application/json' },
      body: '{}',
      ...(sig ? { signal: sig } : {}),
    }),
  };
}

interface RowNodes {
  readonly row: ImpRow;
  readonly trail: HTMLElement;
  readonly badge: ImpBadge;
  link?: HTMLAnchorElement;
  readonly btn?: ImpButton;
}

function syncBadge(b: ImpBadge, text: string, tone: BadgeTone, dot: boolean): void {
  if (b.tone !== tone) b.tone = tone;
  if (b.dot !== dot) b.dot = dot;
  setTxt(b, text);
}

function syncRowText(row: ImpRow, title: string, subtitle: string): void {
  if (row.title !== title) row.title = title;
  if (row.subtitle !== subtitle) row.subtitle = subtitle;
  const subEl = row.querySelector?.<HTMLElement>('[data-part="subtitle"]');
  if (subEl && subEl.title !== subtitle) subEl.title = subtitle;
}

function mkRow(doc: Document, opts: { part?: string; badgePart?: string; plugin?: string; btn?: ImpButton }): RowNodes {
  const row = doc.createElement('imp-row') as ImpRow;
  row.className = 'imp-wb-ver-row';
  if (opts.part) row.dataset['part'] = opts.part;
  if (opts.plugin) row.dataset['plugin'] = opts.plugin;
  const trail = doc.createElement('div');
  trail.dataset['slot'] = 'trailing';
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.size = 'sm';
  badge.variant = 'soft';
  if (opts.badgePart) badge.dataset['part'] = opts.badgePart;
  trail.append(badge);
  if (opts.btn) trail.append(opts.btn);
  row.append(trail);
  return { row, trail, badge, ...(opts.btn ? { btn: opts.btn } : {}) };
}

function readMeta(doc: Document, name: string): string | null {
  return str(doc.querySelector?.(`meta[name="${name}"]`)?.getAttribute('content'), 64);
}

/** Mounts the compact Versions & Updates section into `section`. */
export function mountVersionsSection(section: HTMLElement, opts: MountVersionsOptions): MountedVersionsSection {
  const doc = section.ownerDocument;
  defineBadge();
  defineButton();
  defineRow();
  defineSection();
  ensureStyles(doc);

  const toasts = opts.toasts ?? createWorkingToasts(doc, opts.signal);
  section.className = 'imp-wb-settings-cat imp-wb-ver';
  delete section.dataset['category'];
  section.dataset['part'] = 'versions-updates';
  section.dataset['sectionId'] = VERSIONS_SECTION_ID;
  section.dataset['near'] = 'true';

  const head = doc.createElement('div');
  head.className = 'imp-wb-ver-head';
  const checkBtn = doc.createElement('imp-button') as ImpButton;
  checkBtn.size = 'sm';
  checkBtn.variant = 'ghost';
  checkBtn.dataset['action'] = 'check-updates';
  checkBtn.textContent = 'Check for updates';
  if (!opts.container) {
    const title = doc.createElement('h2');
    title.className = 'imp-wb-settings-cat-title';
    title.textContent = 'Versions & Updates';
    head.append(title);
  }
  head.append(checkBtn);

  const reloadBtn = doc.createElement('imp-button') as ImpButton;
  reloadBtn.size = 'sm';
  reloadBtn.variant = 'secondary';
  reloadBtn.dataset['action'] = 'reload-ui-version';
  reloadBtn.textContent = 'Reload';
  reloadBtn.hidden = true;

  const srv = mkRow(doc, { part: 'version-server', badgePart: 'version-server-badge' });
  const ui = mkRow(doc, { part: 'version-ui', badgePart: 'version-ui-badge', btn: reloadBtn });
  const updList = doc.createElement('div');
  updList.className = 'imp-wb-ver-updates';
  updList.dataset['part'] = 'version-plugin-updates';
  updList.hidden = true;

  const othList = doc.createElement('div');
  othList.className = 'imp-wb-ver-others';
  othList.dataset['part'] = 'version-plugins-list';
  const disc = doc.createElement('imp-section') as ImpSection;
  disc.className = 'imp-wb-ver-disc';
  disc.dataset['part'] = 'version-plugins-disclosure';
  disc.lazy = true;
  const discBadge = doc.createElement('imp-badge') as ImpBadge;
  discBadge.size = 'sm';
  discBadge.variant = 'soft';
  discBadge.dataset['slot'] = 'actions';
  discBadge.dataset['part'] = 'version-plugins-badge';
  disc.append(discBadge);

  const list = doc.createElement('div');
  list.className = 'imp-wb-ver-list';
  list.append(srv.row, ui.row, updList, disc);
  (opts.container ?? section).replaceChildren(head, list);

  let snapshot = parseVersionPayload(opts.config.peekCached?.());
  let hasLive = false;
  let loadError = false;
  let authCleared = false;
  let checking = false;
  let reloading = false;
  let userDiscOpen = false;
  let discMounted = false;
  let lastHidden = section.hidden;
  let lastOther: readonly PluginVersionEntry[] = [];
  let inflight: Promise<number | null> | null = null;
  let fetchGen = 0;
  const updRows = new Map<string, RowNodes>();
  const othRows = new Map<string, RowNodes>();
  const metaBuild = readMeta(doc, 'imp-ui-build-id');
  const metaManifest = readMeta(doc, 'imp-asset-manifest');

  const syncPluginList = (host: HTMLElement, pool: Map<string, RowNodes>, items: readonly PluginVersionEntry[]): void => {
    const keep = new Set<string>();
    const ordered: ImpRow[] = [];
    for (const p of items) {
      keep.add(p.name);
      let n = pool.get(p.name);
      if (!n) {
        n = mkRow(doc, { plugin: p.name });
        pool.set(p.name, n);
      }
      n.row.dataset['enabled'] = p.enabled ? 'true' : 'false';
      n.row.dataset['status'] = p.status;
      let sub = p.version ?? MISSING_VALUE;
      if (p.updateAvailable && p.availableVersion) sub = `${sub} \u2192 ${p.availableVersion}`;
      if (p.summary) sub = `${sub} \u00b7 ${p.summary}`;
      syncRowText(n.row, p.label ?? p.name, sub);
      const spec = p.enabled ? badgeForState(p.status, 'Installed') : { badge: 'Disabled', tone: 'neutral' as BadgeTone, dot: false };
      syncBadge(n.badge, spec.badge, spec.tone, spec.dot);
      if (p.releaseUrl) {
        if (!n.link) {
          const a = doc.createElement('a');
          a.className = 'imp-wb-ver-link';
          a.dataset['part'] = 'release-link';
          a.target = '_blank';
          a.rel = 'noopener noreferrer';
          a.textContent = 'Notes';
          n.trail.append(a);
          n.link = a;
        }
        if (n.link.href !== p.releaseUrl) n.link.href = p.releaseUrl;
        n.link.setAttribute('aria-label', `${p.label ?? p.name} release notes`);
      } else if (n.link) {
        n.link.remove();
        delete n.link;
      }
      ordered.push(n.row);
    }
    for (const [k, n] of pool) {
      if (!keep.has(k)) { n.row.remove(); pool.delete(k); }
    }
    for (let i = 0; i < ordered.length; i++) {
      const r = ordered[i]!;
      if (host.children[i] !== r) host.insertBefore(r, host.children[i] ?? null);
    }
  };

  disc.renderBody = () => {
    discMounted = true;
    syncPluginList(othList, othRows, lastOther);
    return othList;
  };
  disc.addEventListener('imp-open-change', (ev: Event) => {
    const open = (ev as CustomEvent<{ open?: boolean }>).detail?.open;
    if (typeof open === 'boolean') userDiscOpen = open;
  }, { signal: opts.signal });

  const project = (): VersionsView => {
    const sw = opts.config.swState?.peek();
    const ios = opts.config.iosShellState?.peek();
    return computeVersionsView({
      snapshot,
      snapshotLive: hasLive,
      loadedUiVersion: opts.config.getLoadedUiVersion?.() ?? metaBuild ?? metaManifest,
      loadedManifestHash: opts.config.loadedManifestHash ?? metaManifest,
      updateAvailable: opts.config.updateAvailable?.peek() ?? null,
      swReadyVersion: opts.config.getStagedUiVersion?.() ?? (sw?.phase === 'ready' ? sw.uiVersion : null),
      iosReadyVersion: ios?.phase === 'ready' ? ios.warmedUiVersion : null,
      offline: opts.isOffline(),
      loadError,
      readOnly: opts.isReadOnly(),
    });
  };

  let lastSumKey = '';
  const emitSummary = (view: VersionsView): void => {
    if (!opts.onSummaryChange) return;
    const plugins = view.updatedPlugins.length + view.otherPlugins.length;
    const k = `${view.loaded ? 1 : 0}:${view.totalUpdates}:${plugins}`;
    if (k === lastSumKey) return;
    lastSumKey = k;
    opts.onSummaryChange({ loaded: view.loaded, totalUpdates: view.totalUpdates, plugins });
  };

  const sync = (): void => {
    if (opts.signal.aborted) return;
    const off = opts.isOffline();
    const view = project();
    const { query, modifiedOnly, section: secFilter } = opts.getFilter();
    const f = filterVersionsView(view, query, modifiedOnly, secFilter);
    section.hidden = !f.visible;
    section.dataset['readOnly'] = view.readOnly ? 'true' : 'false';
    emitSummary(view);
    if (section.hidden !== lastHidden) {
      lastHidden = section.hidden;
      opts.onVisibilityChange?.();
    }
    if (!f.visible || (opts.isExpanded && !opts.isExpanded())) return;

    checkBtn.disabled = off || checking;
    if (checking) checkBtn.setAttribute('aria-busy', 'true');
    else checkBtn.removeAttribute('aria-busy');
    checkBtn.title = off ? OFFLINE_MSG : view.readOnly ? 'Read-only device: refreshes live UI and cached server versions.' : '';
    if (view.readOnly) checkBtn.setAttribute('aria-label', 'Check for updates (read-only refresh)');
    else checkBtn.removeAttribute('aria-label');

    srv.row.hidden = !f.showServer;
    srv.row.dataset['status'] = view.server.status;
    syncRowText(srv.row, 'Server', view.server.subtitle);
    syncBadge(srv.badge, view.server.badge, view.server.tone, view.server.dot);

    ui.row.hidden = !f.showUi;
    ui.row.dataset['status'] = view.ui.status;
    syncRowText(ui.row, 'UI', view.ui.subtitle);
    syncBadge(ui.badge, view.ui.badge, view.ui.tone, view.ui.dot);
    reloadBtn.hidden = !view.ui.canReload;
    reloadBtn.disabled = !view.ui.reloadEnabled || reloading;
    reloadBtn.title = !view.ui.reloadEnabled && off ? (view.ui.staged ? 'Staged; reconnect to reload' : OFFLINE_MSG) : '';
    if (reloading) reloadBtn.setAttribute('aria-busy', 'true');
    else reloadBtn.removeAttribute('aria-busy');

    const showUpd = f.showPlugins && f.updatedPlugins.length > 0;
    updList.hidden = !showUpd;
    syncPluginList(updList, updRows, showUpd ? f.updatedPlugins : []);

    lastOther = f.otherPlugins;
    const showDisc = f.showPlugins && (f.otherPlugins.length > 0 || !showUpd);
    disc.hidden = !showDisc;
    if (showDisc) {
      const n = f.otherPlugins.length;
      const u = f.updatedPlugins.length;
      const nextTitle = !view.loaded ? 'Plugins' : u > 0 ? `Other plugins (${n})` : `Plugins (${n})`;
      if (disc.title !== nextTitle) disc.title = nextTitle;
      disc.disabled = n === 0;
      if (!view.loaded) syncBadge(discBadge, off ? 'Offline' : MISSING_VALUE, 'neutral', false);
      else if (u > 0) syncBadge(discBadge, `${u} update${u === 1 ? '' : 's'} above`, 'warn', true);
      else if (n === 0) syncBadge(discBadge, 'None', 'neutral', false);
      else {
        const allOk = f.otherPlugins.every((p) => !p.enabled || p.status === 'up_to_date') && f.otherPlugins.some((p) => p.enabled);
        syncBadge(discBadge, allOk ? 'Up to date' : `${n} installed`, allOk ? 'ok' : 'neutral', allOk);
      }
      const wantOpen = n > 0 && (userDiscOpen || f.autoExpandPlugins);
      if (disc.open !== wantOpen) disc.open = wantOpen;
      if (discMounted) syncPluginList(othList, othRows, lastOther);
    }

    let seenFirst = false;
    const mark = (el: HTMLElement, vis: boolean): void => {
      if (vis && !seenFirst) { el.dataset['first'] = '1'; seenFirst = true; }
      else delete el.dataset['first'];
    };
    mark(srv.row, f.showServer);
    mark(ui.row, f.showUi);
    for (const ch of Array.from(updList.children)) mark(ch as HTMLElement, showUpd);
    mark(disc, showDisc);
  };

  const fetchOnce = (force = false): Promise<number | null> => {
    if (opts.signal.aborted) return Promise.resolve(0);
    if (inflight && !force) return inflight;
    if (opts.isOffline()) { sync(); return Promise.resolve(0); }
    const gen = ++fetchGen;
    const run = (async (): Promise<number | null> => {
      try {
        const raw = await opts.api.getVersion(opts.signal);
        if (opts.signal.aborted || gen !== fetchGen) return 0;
        const parsed = parseVersionPayload(raw);
        if (!parsed) { loadError = true; return 500; }
        snapshot = parsed;
        hasLive = true;
        loadError = false;
        authCleared = false;
        opts.config.writeCached?.(raw);
        return null;
      } catch (err) {
        if (opts.signal.aborted || gen !== fetchGen) return 0;
        const st = errStatus(err);
        if (st === 401) { snapshot = null; hasLive = false; authCleared = true; opts.config.onAuthRequired?.(); return 401; }
        if (!opts.isOffline()) loadError = true;
        return st ?? 500;
      } finally {
        if (gen === fetchGen) {
          inflight = null;
          sync();
        }
      }
    })();
    inflight = run;
    return run;
  };

  const check = async (): Promise<void> => {
    if (checking || opts.signal.aborted) return;
    if (opts.isOffline()) {
      toasts.emit({ title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 });
      return;
    }
    checking = true;
    sync();
    const wt = toasts.open('Checking for updates\u2026');
    let ro = opts.isReadOnly() || snapshot?.readOnly === true;
    let checkErr: number | null = null;
    try {
      if (!ro && snapshot?.serverUpdate?.canCheck && opts.api.checkUpdates) {
        try {
          await opts.api.checkUpdates(opts.signal);
        } catch (err) {
          const st = errStatus(err);
          if (st === 403) ro = true;
          else if (st === 401) { snapshot = null; hasLive = false; authCleared = true; opts.config.onAuthRequired?.(); checkErr = 401; }
          else checkErr = st ?? 500;
        }
      }
      const getErr = checkErr === 401 || opts.signal.aborted ? checkErr : await fetchOnce(true);
      if (opts.signal.aborted || checkErr === 401 || getErr === 401) {
        toasts.dismiss(wt);
        return;
      }
      if (getErr !== null || checkErr !== null) {
        toasts.settle(wt, { title: 'Could not check for updates', tone: 'danger', durationMs: 4500 });
        return;
      }
      const view = project();
      const roDesc = (ro || view.readOnly) && snapshot?.serverUpdate ? 'Read-only device; skipped upstream server check.' : undefined;
      if (view.totalUpdates > 0) {
        const n = view.totalUpdates;
        toasts.settle(wt, { title: `${n} update${n === 1 ? '' : 's'} available`, ...(roDesc ? { description: roDesc } : {}), tone: 'warn', durationMs: 4000 });
      } else if (view.server.status === 'error') {
        toasts.settle(wt, { title: 'Server update check failed', tone: 'warn', durationMs: 4000 });
      } else {
        const uncfg = view.server.status === 'unconfigured';
        const desc = roDesc ?? (uncfg ? 'No server update checker configured.' : undefined);
        toasts.settle(wt, { title: uncfg ? 'UI is up to date' : 'Everything is up to date', ...(desc ? { description: desc } : {}), tone: 'ok', durationMs: 2800 });
      }
    } finally {
      checking = false;
      sync();
    }
  };

  checkBtn.addEventListener('click', () => { void check(); }, { signal: opts.signal });
  reloadBtn.addEventListener('click', () => {
    if (reloading || opts.signal.aborted || !project().ui.reloadEnabled) return;
    reloading = true;
    sync();
    const wt = toasts.open('Reloading UI\u2026');
    const doReload = opts.config.reloadUi ?? (async () => { doc.defaultView?.location.reload(); });
    void doReload().then(
      (ok) => {
        reloading = false;
        if (ok === false) toasts.settle(wt, { title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 });
        else toasts.dismiss(wt);
        sync();
      },
      () => { reloading = false; toasts.settle(wt, { title: 'Could not reload UI', tone: 'danger', durationMs: 4500 }); sync(); },
    );
  }, { signal: opts.signal });

  let booted = false;
  const stopSig = effect(() => {
    void opts.config.updateAvailable?.value;
    void opts.config.swState?.value;
    void opts.config.iosShellState?.value;
    if (!booted) { booted = true; return; }
    untrack(sync);
  });
  opts.signal.addEventListener('abort', () => { stopSig(); }, { once: true });

  sync();
  if (!snapshot && opts.config.readCached) {
    void opts.config.readCached().then((raw) => {
      if (opts.signal.aborted || hasLive || snapshot || authCleared) return;
      const parsed = parseVersionPayload(raw);
      if (parsed) { snapshot = parsed; sync(); }
    }).catch(() => undefined);
  }
  if (!opts.isOffline()) void fetchOnce(false);

  return {
    sync,
    refresh: async (force) => { await fetchOnce(force); },
    check,
  };
}
