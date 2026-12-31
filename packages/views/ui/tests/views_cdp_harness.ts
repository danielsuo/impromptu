// Hermetic Direct-Store-backed `/api/views/*` contract harness for `views_cdp.test.ts`.
// OSS `imp` intentionally omits `packages/views` (Option (c)) and W5.3 retired the
// monolithic `/api/views/*` BFF relay; this test-only proxy overlays real
// `packages/views/ui` and `packages/diff/ui` assets onto a live `imp serve ui`
// `StaticUiHost` and delegates `/api/views/*` persistence & `imp.view@1`
// compilation to the real `createDirectViewsBackend` against `/stores/default/api/v1/*`.

import {createHash, randomUUID} from 'node:crypto';
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import type {IncomingMessage, ServerResponse} from 'node:http';
import {registerHooks} from 'node:module';
import {basename, join, relative, resolve, sep} from 'node:path';
import {pathToFileURL} from 'node:url';

import {
  dsCommit,
  dsRead,
  dsReadNode,
  dsSeedReply,
} from '../../../../clients/web/tests/direct_store_seed.ts';
import type {
  MvpManifestDoc,
  OverlayPluginSpec,
  ShortcutDeclLike,
} from '../../../../clients/web/tests/static_plugin_harness.ts';
import {
  buildFirstPartyPluginSpec,
  composeMvpPlugins,
  createSettingsContractBridge,
  readMvpPlugins,
  sendJson,
  startPluginOverlayProxy,
  stripStaticShellMeta,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

type Rec = Record<string, unknown>;
function isRec(v: unknown): v is Rec {
  return Boolean(v) && typeof v === 'object' && !Array.isArray(v);
}
function asStr(v: unknown): string {
  return typeof v === 'string' ? v : '';
}
function sha256(v: unknown): string {
  return createHash('sha256')
    .update(typeof v === 'string' ? v : JSON.stringify(v))
    .digest('hex');
}

const VALID_LIFECYCLES = new Set([
  'active',
  'deprecated',
  'trashed',
  'deleted',
]);
const VALID_SURFACES = new Set([
  'grid',
  'pane',
  'split',
  'page',
  'inline',
  'modal',
  'drawer',
  'tab',
]);
const MAX_VIEW_SOURCES = 8;
const MAX_DECL_SPEC_BYTES = 32 * 1024;
const SKIP_DIRS = new Set(['.trash', 'exports']);

type DirectViewsBackend = Record<
  string,
  (...args: unknown[]) => Promise<unknown>
>;
interface ViewsTypesModule {
  createDirectViewsBackend: (opts: Rec) => DirectViewsBackend;
}

let hooksRegistered = false;
let cachedViewsTypes: ViewsTypesModule | null = null;

async function loadViewsTypes(repoRoot: string): Promise<ViewsTypesModule> {
  if (cachedViewsTypes) return cachedViewsTypes;
  if (!hooksRegistered) {
    hooksRegistered = true;
    const doorsUrl = pathToFileURL(
      join(repoRoot, 'clients/web/core/dist/doors.js'),
    ).href;
    registerHooks({
      resolve(specifier, context, nextResolve) {
        if (
          specifier === '@imp/core/doors.js' ||
          specifier === '@imp/core/doors'
        ) {
          return {url: doorsUrl, shortCircuit: true};
        }
        return nextResolve(specifier, context);
      },
    });
  }
  cachedViewsTypes = await import(
    pathToFileURL(join(repoRoot, 'packages/views/ui/dist/views_types.js')).href
  );
  return cachedViewsTypes;
}

function readRawBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

function hasDuplicateSourcesKey(raw: string): boolean {
  const m = /"sources"\s*:\s*\{/.exec(raw);
  if (!m) return false;
  let i = m.index + m[0].length;
  let depth = 1;
  const keys = new Set<string>();
  const skipWs = (): void => {
    while (i < raw.length && /\s/.test(raw[i]!)) i++;
  };
  const readStr = (): string => {
    i++; // opening quote
    let out = '';
    while (i < raw.length && raw[i] !== '"') {
      if (raw[i] === '\\') {
        i++;
        out += raw[i] ?? '';
      } else {
        out += raw[i]!;
      }
      i++;
    }
    i++;
    return out;
  };
  while (i < raw.length && depth > 0) {
    skipWs();
    const ch = raw[i];
    if (ch === '"') {
      const s = readStr();
      skipWs();
      if (depth === 1 && raw[i] === ':') {
        if (keys.has(s)) return true;
        keys.add(s);
      }
    } else if (ch === '{' || ch === '[') {
      depth++;
      i++;
    } else if (ch === '}' || ch === ']') {
      depth--;
      i++;
    } else {
      i++;
    }
  }
  return false;
}

function readConfinedFile(
  rootDir: string,
  relPath: string,
): {ok: true; text: string} | {ok: false; error: string} {
  const clean = relPath.trim();
  if (!clean || clean.startsWith('/') || clean.includes('\0')) {
    return {ok: false, error: 'invalid relative path'};
  }
  const parts = clean.split('/').filter(Boolean);
  if (parts.some((p) => p === '..' || p === '.')) {
    return {ok: false, error: 'path traversal forbidden'};
  }
  let cur = resolve(rootDir);
  try {
    const rootReal = realpathSync(cur);
    for (const part of parts) {
      cur = join(cur, part);
      const st = lstatSync(cur);
      if (st.isSymbolicLink()) {
        return {ok: false, error: `symlink forbidden: ${relPath}`};
      }
    }
    const st = lstatSync(cur);
    if (!st.isFile()) {
      return {ok: false, error: `not a regular file: ${relPath}`};
    }
    const real = realpathSync(cur);
    const rel = relative(rootReal, real);
    if (rel.startsWith('..') || rel.includes(`${sep}..`)) {
      return {ok: false, error: 'escapes root'};
    }
    return {ok: true, text: readFileSync(real, 'utf8')};
  } catch (err) {
    return {ok: false, error: String(err)};
  }
}

function parseExtraToml(extraToml: string): {
  pluginPaths: string[];
  disabled: Set<string>;
} {
  const pluginPaths: string[] = [];
  const disabled = new Set<string>();
  const pm = /^\s*paths\s*=\s*(\[[^\]]*\])/m.exec(extraToml);
  if (pm) {
    try {
      const arr = JSON.parse(pm[1]!) as unknown;
      if (Array.isArray(arr)) {
        for (const x of arr) if (typeof x === 'string') pluginPaths.push(x);
      }
    } catch {
      /* ignore */
    }
  }
  let sec = '';
  for (const line of extraToml.split(/\r?\n/)) {
    const sm = /^\s*\[([^\]]+)\]\s*$/.exec(line);
    if (sm) {
      sec = sm[1]!.trim();
      continue;
    }
    const em = /^\s*enabled\s*=\s*false\b/.exec(line);
    if (em && sec.startsWith('plugins.')) {
      disabled.add(sec.slice('plugins.'.length));
    }
  }
  return {pluginPaths, disabled};
}

function validateDocSpec(spec: Rec): string | null {
  if (spec['schemaVersion'] !== 1) {
    return 'imp.doc@1 requires schemaVersion: 1 (hint: set schemaVersion to 1)';
  }
  if (isRec(spec['params'])) {
    for (const [k, v] of Object.entries(spec['params'])) {
      if (!isRec(v) || !('default' in v)) {
        return `invalid params.${k}: expected object with default (hint: use { "default": ${JSON.stringify(v)} })`;
      }
    }
  }
  const walk = (node: unknown, path: string): string | null => {
    if (!isRec(node)) return null;
    for (const bad of ['$op', '$query', '$param', '$item']) {
      if (bad in node) {
        return `unsupported expression ${bad} at ${path} (hint: use $fn/$ref)`;
      }
    }
    if (isRec(node['each'])) {
      if ('as' in node['each']) {
        return `unsupported each.as at ${path} (hint: reference item.* directly)`;
      }
      if (
        node['each']['key'] !== undefined &&
        typeof node['each']['key'] !== 'string'
      ) {
        return `invalid each.key at ${path} (hint: pass a string field name)`;
      }
    }
    for (const [k, v] of Object.entries(node)) {
      if (Array.isArray(v)) {
        for (let i = 0; i < v.length; i++) {
          const e = walk(v[i], `${path}.${k}[${i}]`);
          if (e) return e;
        }
      } else if (isRec(v)) {
        const e = walk(v, `${path}.${k}`);
        if (e) return e;
      }
    }
    return null;
  };
  return walk(spec['root'], 'root');
}

function readDeclViewFiles(dir: string): Array<{stem: string; spec: Rec}> {
  if (!existsSync(dir)) return [];
  const out: Array<{stem: string; spec: Rec}> = [];
  for (const name of readdirSync(dir).sort()) {
    if (SKIP_DIRS.has(name) || !name.endsWith('.view.json')) continue;
    const abs = join(dir, name);
    try {
      const st = lstatSync(abs);
      if (
        st.isSymbolicLink() ||
        !st.isFile() ||
        st.size > MAX_DECL_SPEC_BYTES
      ) {
        continue;
      }
      const parsed = JSON.parse(readFileSync(abs, 'utf8')) as unknown;
      if (
        !isRec(parsed) ||
        parsed['v'] !== 1 ||
        !Array.isArray(parsed['atoms'])
      ) {
        continue;
      }
      out.push({stem: name.slice(0, -'.view.json'.length), spec: parsed});
    } catch {
      /* skip malformed */
    }
  }
  return out;
}

function parseExtPlugin(dir: string): {
  name: string;
  hasWidgetsCap: boolean;
  pages: Rec[];
  widgets: Rec[];
  dir: string;
} | null {
  const tomlPath = join(dir, 'plugin.toml');
  if (!existsSync(tomlPath)) return null;
  const raw = readFileSync(tomlPath, 'utf8');
  const name = /^\s*name\s*=\s*"([^"]+)"/m.exec(raw)?.[1] ?? basename(dir);
  const allowLine = /^\s*allow\s*=\s*\[([^\]]*)\]/m.exec(raw)?.[1] ?? '';
  const hasWidgetsCap = /"widgets"/.test(allowLine);
  const pages: Rec[] = [];
  const widgets: Rec[] = [];
  let cur: Rec | null = null;
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    if (t === '[[ui.pages]]') {
      cur = {};
      pages.push(cur);
      continue;
    }
    if (t === '[[widgets]]') {
      cur = {};
      widgets.push(cur);
      continue;
    }
    if (t.startsWith('[')) {
      cur = null;
      continue;
    }
    if (!cur) continue;
    const kv = /^([a-z0-9_]+)\s*=\s*(.+)$/.exec(t);
    if (!kv) continue;
    try {
      cur[kv[1]!] = JSON.parse(kv[2]!);
    } catch {
      cur[kv[1]!] = kv[2]!;
    }
  }
  return {name, hasWidgetsCap, pages, widgets, dir};
}

interface ProjectedEntry {
  record: Rec;
  instance?: Rec;
  isPage: boolean;
  frameRoot?: string;
}

interface TriggerRec {
  trigger_id: string;
  class_id: string;
  name: string;
  every_secs: number;
  cmd: string;
  budget: Rec;
  source_uri?: string;
  sleeping: boolean;
  sleep_reason: string | null;
  attachments: Set<string>;
  created_at_ms: number;
}

/** Options for `startViewsContractHarness`. */
export interface ViewsHarnessOptions {
  readonly repoRoot: string;
  readonly upstreamBase: string;
  readonly configPath: string;
  readonly initialToml: string;
  readonly uiDir: string;
  readonly viewsEnabled: boolean;
  readonly extraToml: string;
}

/** Running hermetic `/api/views/*` proxy handle. */
export interface ViewsHarness {
  readonly url: string;
  readonly close: () => Promise<void>;
}

/** Starts a test-only `/api/views/*` overlay proxy backed by a live `imp serve ui` Store. */
export async function startViewsContractHarness(
  opts: ViewsHarnessOptions,
): Promise<ViewsHarness> {
  const {repoRoot, upstreamBase, uiDir, viewsEnabled, extraToml} = opts;
  const {createDirectViewsBackend} = await loadViewsTypes(repoRoot);
  const parsedExtra = parseExtraToml(extraToml);
  const extPlugins = parsedExtra.pluginPaths
    .map(parseExtPlugin)
    .filter((p): p is NonNullable<typeof p> => p !== null);

  const viewsSpec = buildFirstPartyPluginSpec(repoRoot, 'packages/views');
  const diffSpec = buildFirstPartyPluginSpec(repoRoot, 'packages/diff');
  const overlayPlugins: OverlayPluginSpec[] = [
    ...(viewsEnabled ? [viewsSpec] : []),
    diffSpec,
  ];
  const upMvp = await readMvpPlugins(upstreamBase);
  const allBaseEntries = [
    ...upMvp.enabled,
    ...overlayPlugins
      .filter((sp) => !upMvp.enabled.some((e) => e['name'] === sp.name))
      .map((sp) => sp.entry),
  ];
  const allDecls: ShortcutDeclLike[] = allBaseEntries.flatMap((e) => {
    const plugin = asStr(e['name']);
    const scs = Array.isArray(e['shortcuts']) ? (e['shortcuts'] as Rec[]) : [];
    return scs.map((s) => ({
      plugin,
      command: asStr(s['command']),
      chord: asStr(s['chord']),
      ...(typeof s['when'] === 'string' ? {when: s['when']} : {}),
      ...(typeof s['door'] === 'string' ? {door: s['door']} : {}),
    }));
  });

  const bridge = await createSettingsContractBridge({
    upstreamBase,
    configPath: opts.configPath,
    initialToml: opts.initialToml,
    getShortcutDecls: () => allDecls,
    pluginNames: [
      ...allBaseEntries.map((e) => asStr(e['name'])).filter(Boolean),
      ...extPlugins.map((e) => e.name),
    ],
  });
  for (const d of parsedExtra.disabled) bridge.disabledPlugins.add(d);
  if (!viewsEnabled) bridge.disabledPlugins.add('views');

  const mkErr = (
    code: string,
    message: string,
    status = 400,
  ): Error & {code: string; status: number} =>
    Object.assign(new Error(message), {code, status});

  const makeBackend = (caller: string) => {
    const origin = new URL(upstreamBase).origin;
    const doFetch = (url: string, init?: RequestInit): Promise<Response> => {
      const full = url.startsWith('http')
        ? url
        : `${upstreamBase}${url.startsWith('/') ? '' : '/'}${url}`;
      const headers = new Headers(init?.headers);
      if (!headers.has('origin')) headers.set('origin', origin);
      if (!headers.has('accept')) headers.set('accept', 'application/json');
      return fetch(full, {...init, headers});
    };
    const client = {
      baseUrl: upstreamBase,
      directStore: true,
      fetch: doFetch,
      async json<T>(url: string, init?: RequestInit): Promise<T> {
        const r = await doFetch(url, init);
        const txt = await r.text();
        const data = txt ? (JSON.parse(txt) as Rec) : {};
        if (!r.ok) {
          throw mkErr(
            asStr(data['code']) ||
              (r.status === 409 ? 'E_VERSION_CONFLICT' : 'E_HTTP'),
            asStr(data['error']) || txt,
            r.status,
          );
        }
        return data as T;
      },
    };
    return createDirectViewsBackend({
      client,
      getStoreId: () => 'default',
      isOffline: () => false,
      host: {
        directStore: true,
        directStoreUrl: `${upstreamBase}/stores/default`,
        getViewerUserName: () => caller,
      },
      mkErr,
      normalizeChannel: (ch?: string) => ch?.trim() || 'main',
      parseSourceView: (sv?: string) => sv?.trim() || undefined,
      mintOpId: () => `vw-${randomUUID()}`,
    });
  };

  // Load canonical flywheel declarative specs once.
  const fwSpecPath = join(
    repoRoot,
    'packages/flywheel/ui/views/flywheel.view.json',
  );
  const fwGlancePath = join(repoRoot, 'packages/flywheel/ui/glance.view.json');
  const fwSpec: Rec | null = existsSync(fwSpecPath)
    ? (JSON.parse(readFileSync(fwSpecPath, 'utf8')) as Rec)
    : null;
  if (fwSpec && isRec(fwSpec['sources']) && isRec(fwSpec['sources']['verdict'])) {
    // Mark the projected snapshot source as RPC-backed so `views.host`
    // re-queries `/api/views/render?params=...` on filter changes (matching
    // `renderFlywheel`'s server-side param filtering).
    fwSpec['sources']['verdict'] = {
      ...fwSpec['sources']['verdict'],
      rpc: {method: 'flywheel.verdict'},
    };
  }
  const fwGlance: Rec | null = existsSync(fwGlancePath)
    ? (JSON.parse(readFileSync(fwGlancePath, 'utf8')) as Rec)
    : null;

  const ownerByClass = new Map<string, string>();
  const ownerByInst = new Map<string, string>();
  const pageSlugOwner = new Map<string, string>();
  const RESERVED_PAGE_SLUGS = new Set([
    'v_settings',
    'v_chat',
    'v_brief',
    'v_tasks',
    'v_agents',
    'v_views',
    'v_quota',
    'v_drafts',
    'v_runtimes',
    'v_flywheel',
    'v_diff',
    'v_watch',
    'v_docs',
    'v_notes',
    'v_home',
  ]);
  const isTruthyParam = (v: string | null): boolean =>
    v === 'true' || v === '1';
  const callerOf = (req: IncomingMessage): string => {
    const h = req.headers['x-impromptu-principal'];
    return typeof h === 'string' && h.trim() ? h.trim() : 'human:owner';
  };
  const FW_ACTION_CAPS = [
    'ui.read',
    'ui.select',
    'state.read:flywheel',
    'plugin.action:flywheel.health.run',
    'plugin.action:flywheel.dispatch.pause',
    'plugin.action:flywheel.dispatch.resume',
    'plugin.action:flywheel.breaker.reset',
    'plugin.action:flywheel.triage.accept',
    'plugin.action:flywheel.triage.defer',
    'plugin.action:flywheel.triage.reject',
    'plugin.action:flywheel.triage.reopen',
  ];
  const idemp = new Map<string, {hash: string; status: number; body: Rec}>();
  const triggers = new Map<string, TriggerRec>();
  const sessionInst = new Map<string, string>();
  const projectedInstOverrides = new Map<string, Rec>();
  let viewsRev = 1;
  let recovered = false;

  const isDisabled = (name: string): boolean =>
    bridge.disabledPlugins.has(name) || upMvp.disabled.includes(name);

  const buildProjected = (
    storedIds: ReadonlySet<string>,
  ): Map<string, ProjectedEntry> => {
    const out = new Map<string, ProjectedEntry>();
    const add = (e: ProjectedEntry): void => {
      const id = asStr((e.record['class'] as Rec)['id']);
      if (!storedIds.has(id)) out.set(id, e);
    };
    const mkPage = (
      plugin: string,
      pg: Rec,
      opts2: {
        origin: 'builtin' | 'plugin';
        ring: string;
        trust: string;
        paradigm: string;
        spec: Rec;
        caps?: Rec;
        frameRoot?: string;
      },
    ): ProjectedEntry => {
      const pid = asStr(pg['id']);
      const cid = `${plugin}.${pid}`;
      const nav = asStr(pg['nav']) || 'none';
      const navOrder =
        typeof pg['navOrder'] === 'number'
          ? pg['navOrder']
          : typeof pg['nav_order'] === 'number'
            ? pg['nav_order']
            : 80;
      const detailWidget =
        asStr(pg['detailWidget'] ?? pg['detail_widget']) || undefined;
      const detailParam =
        asStr(pg['detailParam'] ?? pg['detail_param']) || undefined;
      const params = Array.isArray(pg['params']) ? pg['params'] : [];
      const filterParams = Array.isArray(
        pg['filterParams'] ?? pg['filter_params'],
      )
        ? (pg['filterParams'] ?? pg['filter_params'])
        : [];
      const pageMeta: Rec = {
        page_id: pid,
        nav,
        nav_order: navOrder,
        default_priority:
          typeof pg['defaultPriority'] === 'number'
            ? pg['defaultPriority']
            : typeof pg['default_priority'] === 'number'
              ? pg['default_priority']
              : 500,
        layout: asStr(pg['layout']) || 'pane',
        ...(asStr(pg['navWidget'] ?? pg['nav_widget'])
          ? {nav_widget: asStr(pg['navWidget'] ?? pg['nav_widget'])}
          : {}),
        ...(asStr(pg['widget']) ? {widget: asStr(pg['widget'])} : {}),
        ...(detailWidget ? {detail_widget: detailWidget} : {}),
        ...(asStr(pg['detailTitle'] ?? pg['detail_title'])
          ? {detail_title: asStr(pg['detailTitle'] ?? pg['detail_title'])}
          : {}),
        ...(detailParam ? {detail_param: detailParam} : {}),
        ...(asStr(pg['slash']) ? {slash: asStr(pg['slash'])} : {}),
        ...(typeof pg['omnibox'] === 'boolean' ? {omnibox: pg['omnibox']} : {}),
        ...(typeof pg['focus'] === 'boolean' ? {focus: pg['focus']} : {}),
        params,
        filter_params: filterParams,
        ...(isRec(pg['paramDefaults'] ?? pg['param_defaults'])
          ? {param_defaults: pg['paramDefaults'] ?? pg['param_defaults']}
          : {}),
        ...(Array.isArray(pg['unwindParams'] ?? pg['unwind_params'])
          ? {unwind_params: pg['unwindParams'] ?? pg['unwind_params']}
          : {}),
        ...(Array.isArray(pg['aliases'])
          ? {
              aliases: (pg['aliases'] as unknown[]).map((a) =>
                typeof a === 'string' ? {id: a} : a,
              ),
            }
          : {}),
        ...(Array.isArray(pg['auxViews'] ?? pg['aux_views'])
          ? {
              aux_views: ((pg['auxViews'] ?? pg['aux_views']) as unknown[]).map(
                (a) =>
                  isRec(a)
                    ? {
                        ...a,
                        contexts: Array.isArray(a['contexts'])
                          ? a['contexts']
                          : ['page'],
                      }
                    : a,
              ),
            }
          : {}),
      };
      const caps = opts2.caps ?? {capabilities: ['ui.read']};
      const cls: Rec = {
        id: cid,
        slug: cid,
        title: asStr(pg['title']) || pid,
        description: asStr(pg['description']),
        icon: asStr(pg['icon']) || 'box',
        origin: opts2.origin,
        plugin,
        paradigm: opts2.paradigm,
        class_version: 1,
        lkg_version: 1,
        spec: opts2.spec,
        spec_sha256: sha256(opts2.spec),
        params_schema: Object.fromEntries(
          params
            .filter((k): k is string => typeof k === 'string')
            .map((k) => {
              const defs = isRec(pageMeta['param_defaults'])
                ? pageMeta['param_defaults']
                : {};
              return [
                k,
                {
                  type: 'string',
                  ...(typeof defs[k] === 'string' ? {default: defs[k]} : {}),
                },
              ];
            }),
        ),
        capabilities: caps,
        granted_manifest: caps,
        data_ownership: {shared_reads: []},
        supported_surfaces: ['page'],
        default_size_slot: 'lg',
        ring: opts2.ring,
        trust: opts2.trust,
        tainted: false,
        lifecycle: 'active',
        page: pageMeta,
      };
      const instId = `vp_${plugin}_${pid}`;
      const ov = projectedInstOverrides.get(instId) ?? {};
      const instance: Rec = {
        node_version:
          typeof ov['node_version'] === 'number' ? ov['node_version'] : 1,
        owner: `plugin:${plugin}`,
        updated_at_ms: 1,
        instance: {
          id: instId,
          class_id: cid,
          upgrade_policy: 'follow_latest',
          surface: 'page',
          placement: {
            workbench_id: 'default',
            workbench_scope: 'shared',
            order: navOrder,
            size_slot: 'lg',
            pinned: nav !== 'none',
            page_slug: pid,
            page_nav: nav,
            ...(isRec(ov['placement']) ? ov['placement'] : {}),
          },
          param_values: isRec(ov['param_values']) ? ov['param_values'] : {},
          filter_state: isRec(ov['filter_state']) ? ov['filter_state'] : {},
          lifecycle: 'active',
        },
      };
      return {
        record: {
          node_version: 1,
          owner: `plugin:${plugin}`,
          updated_at_ms: 1,
          class: cls,
        },
        instance,
        isPage: true,
        ...(opts2.frameRoot ? {frameRoot: opts2.frameRoot} : {}),
      };
    };

    const mkDecl = (
      id: string,
      slug: string,
      spec: Rec,
      origin: 'builtin' | 'plugin' | 'user',
      owner: string,
      plugin: string | undefined,
      ring: string,
      trust: string,
    ): ProjectedEntry => {
      const caps = deriveViewSpecCaps(spec, undefined, false);
      return {
        record: {
          node_version: 1,
          owner,
          updated_at_ms: 1,
          class: {
            id,
            slug,
            title: asStr(spec['title']) || slug,
            description: asStr(spec['description']),
            icon: asStr(spec['icon']) || 'eye',
            origin,
            ...(plugin ? {plugin} : {}),
            paradigm: 'imp.view@1',
            class_version: 1,
            lkg_version: 1,
            spec,
            spec_sha256: sha256(spec),
            params_schema: {},
            capabilities: caps,
            granted_manifest: caps,
            data_ownership: {shared_reads: []},
            supported_surfaces: ['grid', 'pane', 'split', 'page'],
            default_size_slot: 'md',
            ring,
            trust,
            tainted: false,
            lifecycle: 'active',
          },
        },
        isPage: false,
      };
    };

    for (const entry of allBaseEntries) {
      const plugin = asStr(entry['name']);
      if (!plugin || isDisabled(plugin)) continue;
      const pages = Array.isArray(entry['pages'])
        ? (entry['pages'] as Rec[])
        : [];
      const blocks = Array.isArray(entry['blocks'])
        ? (entry['blocks'] as Rec[])
        : [];
      for (const rawPg of pages) {
        const pid = asStr(rawPg['id']);
        if (!pid) continue;
        const blk = blocks.find(
          (b) => asStr(b['kind']) === asStr(rawPg['widget']),
        );
        const pg =
          blk && asStr(blk['description'])
            ? {...rawPg, description: asStr(blk['description'])}
            : rawPg;
        if (plugin === 'flywheel' && pid === 'flywheel' && fwSpec) {
          add(
            mkPage(plugin, pg, {
              origin: 'plugin',
              ring: 'ring1a',
              trust: 'first-party',
              paradigm: 'imp.view@1',
              spec: fwSpec,
              caps: {
                capabilities: [...FW_ACTION_CAPS],
                reads: ['flywheel'],
                writes: [],
              },
            }),
          );
        } else {
          add(
            mkPage(plugin, pg, {
              origin: 'builtin',
              ring: 'ring1a',
              trust: 'first-party',
              paradigm: 'imp.module@1',
              spec: {widget: asStr(pg['widget']), page_id: pid},
            }),
          );
        }
      }
      if (plugin === 'flywheel' && fwGlance) {
        add(
          mkDecl(
            'flywheel.glance',
            'flywheel.glance',
            fwGlance,
            'builtin',
            'plugin:flywheel',
            'flywheel',
            'ring1a',
            'first-party',
          ),
        );
      }
    }

    for (const ext of extPlugins) {
      if (isDisabled(ext.name) || !ext.hasWidgetsCap) continue;
      for (const pg of ext.pages) {
        if (asStr(pg['mode']) !== 'frame') continue; // G1: strip Ring 2 imp.module@1
        add(
          mkPage(ext.name, pg, {
            origin: 'plugin',
            ring: 'ring2',
            trust: 'sandboxed',
            paradigm: 'imp.frame@1',
            spec: {
              title: asStr(pg['title']) || asStr(pg['id']),
              protocol: 'imp',
              entry: asStr(pg['frame_entry']),
            },
            frameRoot: ext.dir,
          }),
        );
      }
      for (const sub of ['ui/views', 'widgets']) {
        for (const f of readDeclViewFiles(join(ext.dir, sub))) {
          const id = `${ext.name}.${f.stem}`;
          add(
            mkDecl(
              id,
              id,
              f.spec,
              'plugin',
              `plugin:${ext.name}`,
              ext.name,
              'ring2',
              'sandboxed',
            ),
          );
        }
      }
      for (const w of ext.widgets) {
        if (asStr(w['mode']) !== 'iframe') continue;
        const kind = asStr(w['kind']);
        if (!kind) continue;
        const id = `${ext.name}.${kind}`;
        const spec = {
          title: asStr(w['title']) || kind,
          protocol: 'imp',
          entry: asStr(w['entry']),
        };
        add({
          record: {
            node_version: 1,
            owner: `plugin:${ext.name}`,
            updated_at_ms: 1,
            class: {
              id,
              slug: id,
              title: asStr(w['title']) || kind,
              description: '',
              icon: 'box',
              origin: 'plugin',
              plugin: ext.name,
              paradigm: 'imp.frame@1',
              class_version: 1,
              lkg_version: 1,
              spec,
              spec_sha256: sha256(spec),
              params_schema: {},
              capabilities: {capabilities: ['ui.read']},
              granted_manifest: {capabilities: ['ui.read']},
              data_ownership: {shared_reads: []},
              supported_surfaces: ['grid', 'pane', 'split', 'page'],
              default_size_slot: 'md',
              ring: 'ring2',
              trust: 'sandboxed',
              tainted: false,
              lifecycle: 'active',
            },
          },
          isPage: false,
          frameRoot: join(ext.dir, 'assets'),
        });
      }
    }

    for (const f of readDeclViewFiles(join(uiDir, 'widgets'))) {
      const id = `vc_${f.stem}`;
      if (storedIds.has(id) || storedIds.has(`vc_${asStr(f.spec['id'])}`)) {
        continue;
      }
      add(
        mkDecl(
          id,
          f.stem,
          f.spec,
          'plugin',
          'local:widgets',
          undefined,
          'ring3a',
          'sandboxed',
        ),
      );
    }
    return out;
  };

  const ensureRecovered = async (): Promise<void> => {
    if (recovered) return;
    recovered = true;
    const r = await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
      Nodes: {tags: ['view_instance'], limit: 500},
    });
    for (const n of r.Nodes ?? []) {
      const id = asStr(n['id']);
      const tags = Array.isArray(n['tags'])
        ? n['tags'].filter((t): t is string => typeof t === 'string')
        : [];
      const body = isRec(n['body']) ? structuredClone(n['body']) : null;
      const pl = body && isRec(body['placement']) ? body['placement'] : null;
      if (!id || !body || !pl) continue;
      const hasLegacy =
        'workspace_id' in pl ||
        'workspace_scope' in pl ||
        tags.some((t) => t.startsWith('view:workspace:'));
      if (!hasLegacy) continue;
      const wbId =
        asStr(pl['workbench_id']) || asStr(pl['workspace_id']) || 'default';
      const wbScope =
        asStr(pl['workbench_scope']) ||
        asStr(pl['workspace_scope']) ||
        'personal';
      delete pl['workspace_id'];
      delete pl['workspace_scope'];
      pl['workbench_id'] = wbId;
      pl['workbench_scope'] = wbScope;
      const nextTags = [
        ...new Set([
          ...tags.filter(
            (t) =>
              !t.startsWith('view:workspace:') &&
              !t.startsWith('view:workbench:'),
          ),
          `view:workbench:${wbId}`,
        ]),
      ];
      await dsCommit(upstreamBase, [{PutNode: {id, tags: nextTags, body}}]);
    }
  };

  const sendNoStore = (
    res: ServerResponse,
    status: number,
    body: unknown,
  ): void => {
    sendJson(res, status, body, {
      'cache-control': 'private, no-store',
      vary: 'Cookie, Authorization, X-Impromptu-Principal',
    });
  };

  const sendList = (
    req: IncomingMessage,
    res: ServerResponse,
    caller: string,
    scopeKey: string,
    body: unknown,
  ): void => {
    const json = JSON.stringify(body);
    const etag = `W/"views:${sha256(`${caller}\0${scopeKey}\0${viewsRev}\0${json}`).slice(0, 16)}"`;
    const headers: Record<string, string> = {
      'cache-control': 'private, no-cache',
      vary: 'Cookie, Authorization, X-Impromptu-Principal',
      etag,
    };
    const inm =
      typeof req.headers['if-none-match'] === 'string'
        ? req.headers['if-none-match'].trim()
        : '';
    if (inm && inm === etag) {
      res.writeHead(304, headers);
      res.end();
      return;
    }
    res.writeHead(200, {'content-type': 'application/json', ...headers});
    res.end(json);
  };

  const bump = (kind: string, target: string, payload: Rec): void => {
    viewsRev += 1;
    bridge.emitEvent(kind, target, payload);
  };

  const applyOwner = (rec: Rec): Rec => {
    const cid = isRec(rec['class']) ? asStr(rec['class']['id']) : '';
    const ow = ownerByClass.get(cid);
    return ow ? {...rec, owner: ow} : rec;
  };

  const mirrorStateFor = (slug: string, spec: Rec, cls?: Rec): string => {
    if (cls?.['tainted'] === true || cls?.['ring'] === 'ring3b') {
      return 'disabled';
    }
    const mp = join(uiDir, 'widgets', `${slug}.view.json`);
    if (!existsSync(mp)) return 'disabled';
    try {
      const disk = JSON.parse(readFileSync(mp, 'utf8')) as unknown;
      return sha256(disk) === sha256(spec) ? 'in_sync' : 'drifted_on_disk';
    } catch {
      return 'drifted_on_disk';
    }
  };

  const deriveViewSpecCaps = (
    spec: Rec,
    explicit: unknown,
    tainted: boolean,
  ): Rec => {
    const caps = new Set<string>(['ui.read']);
    const reads = new Set<string>();
    const writes = new Set<string>();
    if (isRec(explicit)) {
      if (Array.isArray(explicit['capabilities'])) {
        for (const c of explicit['capabilities']) {
          if (typeof c === 'string') caps.add(c);
        }
      }
      if (Array.isArray(explicit['reads'])) {
        for (const r of explicit['reads']) {
          if (typeof r === 'string') reads.add(r);
        }
      }
      if (Array.isArray(explicit['writes'])) {
        for (const w of explicit['writes']) {
          if (typeof w === 'string') writes.add(w);
        }
      }
    } else if (Array.isArray(spec['capabilities'])) {
      for (const c of spec['capabilities']) {
        if (typeof c !== 'string') continue;
        if (c === 'store.read:nodes' || c === 'store.read') {
          caps.add('state.read');
        } else if (c.startsWith('store.read:')) {
          const s = c.slice('store.read:'.length);
          caps.add(`state.read:${s}`);
          reads.add(s);
        } else if (c.startsWith('store.write:')) {
          const s = c.slice('store.write:'.length);
          caps.add(`state.write:${s}`);
          writes.add(s);
        } else {
          caps.add(c);
        }
      }
    }
    if (isRec(spec['sources'])) {
      for (const src of Object.values(spec['sources'])) {
        if (!isRec(src) || !isRec(src['read'])) continue;
        const rd = src['read'];
        if (isRec(rd['Nodes'])) {
          for (const k of ['tags', 'any_tags']) {
            if (Array.isArray(rd['Nodes'][k])) {
              for (const t of rd['Nodes'][k]) {
                if (typeof t === 'string') {
                  reads.add(t);
                  caps.add(`state.read:${t}`);
                }
              }
            }
          }
        } else if (
          isRec(rd['TableQuery']) &&
          typeof rd['TableQuery']['table'] === 'string'
        ) {
          const tbl = rd['TableQuery']['table'];
          reads.add(tbl);
          caps.add(`state.read:${tbl}`);
        }
      }
    }
    if (tainted) {
      for (const c of [...caps]) {
        if (c.includes('write') || c.startsWith('plugin.action')) {
          caps.delete(c);
        }
      }
      writes.clear();
    }
    return {
      capabilities: [...caps],
      ...(reads.size ? {reads: [...reads]} : {}),
      ...(writes.size ? {writes: [...writes]} : {}),
      ...(tainted ? {tainted: true} : {}),
    };
  };

  // Compile an arbitrary `imp.view@1` spec using a side-effect-free synthetic backend read.
  const compileSpecViaBackend = async (
    clsRec: Rec,
    spec: Rec,
    tainted: boolean,
    mode: string,
    sig: AbortSignal,
  ): Promise<Rec> => {
    const cls = clsRec['class'] as Rec;
    const synthNode = {
      id: asStr(cls['id']),
      tags: ['view_class', 'status:active'],
      owner: asStr(clsRec['owner']) || 'human:owner',
      version: 1,
      updated_at: 1,
      body: {...cls, spec, tainted, ring: tainted ? 'ring3b' : cls['ring']},
    };
    const origin = new URL(upstreamBase).origin;
    const doFetch = async (
      url: string,
      init?: RequestInit,
    ): Promise<Response> => {
      if (url.endsWith('/api/v1/read') && typeof init?.body === 'string') {
        const parsed = JSON.parse(init.body) as Rec;
        const rd = isRec(parsed['read']) ? parsed['read'] : parsed;
        if (isRec(rd['Node']) && rd['Node']['id'] === cls['id']) {
          return new Response(
            JSON.stringify({ok: true, result: {Node: synthNode}}),
            {
              status: 200,
              headers: {'content-type': 'application/json'},
            },
          );
        }
      }
      const full = url.startsWith('http')
        ? url
        : `${upstreamBase}${url.startsWith('/') ? '' : '/'}${url}`;
      const headers = new Headers(init?.headers);
      headers.set('origin', origin);
      return fetch(full, {...init, headers});
    };
    const be = createDirectViewsBackend({
      client: {
        baseUrl: upstreamBase,
        directStore: true,
        fetch: doFetch,
        json: async (u: string, i?: RequestInit) =>
          (await (await doFetch(u, i)).json()) as Rec,
      },
      getStoreId: () => 'default',
      isOffline: () => false,
      host: {
        directStore: true,
        directStoreUrl: `${upstreamBase}/stores/default`,
      },
      mkErr,
      normalizeChannel: (c?: string) => c || 'main',
      parseSourceView: (s?: string) => s,
      mintOpId: () => `vw-r-${randomUUID()}`,
    });
    return (await be.renderView(
      {class_id: asStr(cls['id']), mode},
      sig,
    )) as Rec;
  };

  const isFlywheelSpec = (spec: Rec | null | undefined): boolean =>
    Boolean(
      spec &&
      (asStr(spec['id']) === 'flywheel' ||
        (Array.isArray(spec['atoms']) &&
          spec['atoms'].some(
            (a) => isRec(a) && asStr(a['id']) === 'verdict_banner',
          ))),
    );

  const renderFlywheel = async (
    clsRec: Rec,
    spec: Rec,
    tainted: boolean,
    params: Rec,
    _mode: string,
    _sig: AbortSignal,
  ): Promise<Rec> => {
    const cls = clsRec['class'] as Rec;
    const scope = asStr(params['scope']).trim();
    const scopeLc = scope.toLowerCase();
    const win = asStr(params['window']) || '24h';
    const bindRes = await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
      Nodes: {tags: ['flywheel_binding', 'triage:pending'], limit: 100},
    });
    const triageRows = (bindRes.Nodes ?? [])
      .map((n) => (isRec(n['body']) ? n['body'] : {}))
      .filter(
        (b) =>
          !scopeLc ||
          asStr(b['title']).toLowerCase().includes(scopeLc) ||
          asStr(b['binding_id']).toLowerCase().includes(scopeLc),
      )
      .map((b) => ({
        id: `binding:${asStr(b['binding_id'])}`,
        key: `binding:${asStr(b['binding_id'])}`,
        kind: 'triage',
        binding_id: asStr(b['binding_id']),
        title: asStr(b['title']),
        source: asStr(b['source_name']) || 'health:arch',
        executor: asStr(b['executor_name']) || 'impromptu',
        priority: b['priority'] ?? 1,
        status: isRec(b['triage_state'])
          ? asStr(b['triage_state']['state'])
          : 'pending',
        revision_fingerprint: asStr(b['revision_fingerprint']),
        expected_revision: asStr(b['revision_fingerprint']),
      }));
    const sourceRows = [
      {
        id: 'src:health:arch',
        key: 'src:health:arch',
        name: 'health:arch',
        kind: 'health',
        status: 'ok',
        executor: 'impromptu',
        title: 'Architecture health',
        binding_id: 'src:health:arch',
      },
    ];
    const healthRows = [
      {
        id: 'h:arch',
        key: 'h:arch',
        name: 'arch',
        status: 'ok',
        suite: 'arch',
        title: 'Architecture',
      },
    ];
    const mkCmd = (
      id: string,
      title: string,
      method: string,
      door: 'two-way' | 'one-way',
      args: Rec,
      confirm?: Rec,
    ): Rec => ({
      id: `flywheel.${id}`,
      title,
      description: title,
      door,
      capabilities: [`plugin.action:${method}`],
      op: {call: {method, args}},
      ...(confirm ? {confirm} : {}),
    });
    const commands = tainted
      ? []
      : [
          mkCmd(
            'run_health',
            'Run health',
            'flywheel.health.run',
            'two-way',
            {},
          ),
          mkCmd(
            'pause_dispatch',
            'Pause dispatch',
            'flywheel.dispatch.pause',
            'two-way',
            {},
          ),
          mkCmd(
            'resume_dispatch',
            'Resume dispatch',
            'flywheel.dispatch.resume',
            'two-way',
            {},
          ),
          mkCmd(
            'reset_breaker',
            'Reset breaker',
            'flywheel.breaker.reset',
            'one-way',
            {},
            {
              title: 'Reset circuit breaker?',
              summary: 'Clears the flywheel circuit breaker.',
              actionLabel: 'Reset breaker',
              tone: 'danger',
            },
          ),
          mkCmd('triage_defer', 'Snooze', 'flywheel.triage.defer', 'two-way', {
            binding_id: {$ref: 'form.selected.binding_id'},
            expected_revision: {$ref: 'form.selected.expected_revision'},
          }),
          mkCmd(
            'triage_reopen',
            'Reopen',
            'flywheel.triage.reopen',
            'two-way',
            {
              binding_id: {$ref: 'form.selected.binding_id'},
              expected_revision: {$ref: 'form.selected.expected_revision'},
            },
          ),
          mkCmd(
            'triage_reject',
            'Dismiss',
            'flywheel.triage.reject',
            'two-way',
            {
              binding_id: {$ref: 'form.selected.binding_id'},
              expected_revision: {$ref: 'form.selected.expected_revision'},
            },
          ),
          mkCmd(
            'triage_accept',
            'Accept',
            'flywheel.triage.accept',
            'two-way',
            {
              binding_id: {$ref: 'form.selected.binding_id'},
              expected_revision: {$ref: 'form.selected.expected_revision'},
            },
          ),
        ];
    const mkBtn = (
      id: string,
      actId: string,
      label: string,
      door: 'two-way' | 'one-way' = 'two-way',
    ): Rec => ({
      id,
      tag: 'imp-button',
      props: {
        size: 'sm',
        label,
        'aria-label': label,
        door,
        'data-action-id': actId,
        ...(tainted ? {disabled: true} : {}),
      },
      ...(!tainted ? {on: {'imp-action': {command: `flywheel.${actId}`}}} : {}),
    });
    const mkKpi = (
      id: string,
      label: string,
      value: number | string,
      unit: string,
      explain: string,
    ): Rec => ({
      id,
      tag: 'imp-kpi',
      props: {label, value, unit, explain, 'empty-label': '0'},
    });
    const capabilities = tainted
      ? {
          capabilities: ['state.read:flywheel', 'ui.read'],
          reads: ['flywheel'],
          writes: [],
          tainted: true,
        }
      : {capabilities: [...FW_ACTION_CAPS], reads: ['flywheel'], writes: []};
    const doc: Rec = {
      schemaVersion: 1,
      id: asStr(spec['id']) || 'flywheel',
      title: asStr(cls['title']) || 'Flywheel',
      capabilities,
      params: {
        window: {default: win, url: true},
        scope: {default: scope, url: true},
        band: {default: 'triage', url: true},
      },
      form: {
        src_attention: {default: triageRows},
        src_autofix: {default: []},
        src_health: {default: healthRows},
        src_sources: {default: sourceRows},
        selected: {default: {}},
      },
      commands,
      root: {
        id: 'root',
        tag: 'imp-stack',
        props: {direction: 'column', gap: '3'},
        children: [
          {
            id: 'verdict_banner',
            tag: 'imp-callout',
            props: {
              tone: 'info',
              title: 'Flywheel',
              text: `Flywheel nominal · ${triageRows.length} pending triage`,
            },
          },
          {
            id: 'kpi_strip',
            tag: 'imp-stack',
            props: {direction: 'row', gap: '2', wrap: true},
            children: [
              mkKpi(
                'kpi_triage',
                'Triage',
                triageRows.length,
                'items',
                'Pending triage findings',
              ),
              mkKpi(
                'kpi_autofix',
                'Auto-fix',
                0,
                'runs',
                'Active auto-fix runs',
              ),
              mkKpi(
                'kpi_health',
                'Health',
                healthRows.length,
                'suites',
                'Passing health suites',
              ),
              mkKpi(
                'kpi_sources',
                'Sources',
                sourceRows.length,
                'sources',
                'Configured sources',
              ),
              mkKpi('kpi_merged', 'Merged', 0, 'cls', 'Merged fixes in window'),
              mkKpi(
                'kpi_breaker',
                'Breaker',
                0,
                'trips',
                'Circuit breaker trips',
              ),
            ],
          },
          {
            id: 'filters',
            tag: 'imp-stack',
            props: {direction: 'row', gap: '2', wrap: true, align: 'center'},
            children: [
              {
                id: 'filter_window',
                tag: 'imp-select',
                props: {
                  'aria-label': 'Window',
                  'data-param': 'window',
                  value: win,
                  options: [
                    {value: '24h', label: '24h'},
                    {value: '7d', label: '7d'},
                    {value: '30d', label: '30d'},
                  ],
                },
                bind: {scope: 'param', key: 'window', default: win},
              },
              {
                id: 'filter_scope',
                tag: 'imp-filter-box',
                props: {
                  'aria-label': 'Filter scope',
                  placeholder: 'Filter scope',
                  open: true,
                  'data-param': 'scope',
                  value: scope,
                },
                bind: {
                  scope: 'param',
                  key: 'scope',
                  default: scope,
                  debounceMs: 120,
                },
              },
            ],
          },
          {
            id: 'operator_actions',
            tag: 'imp-stack',
            props: {direction: 'row', gap: '2', wrap: true},
            children: [
              mkBtn('op_run_health', 'run_health', 'Run health'),
              mkBtn('op_pause_dispatch', 'pause_dispatch', 'Pause dispatch'),
              mkBtn('op_resume_dispatch', 'resume_dispatch', 'Resume dispatch'),
              mkBtn(
                'op_reset_breaker',
                'reset_breaker',
                'Reset breaker',
                'one-way',
              ),
            ],
          },
          {
            id: 'bands',
            tag: 'imp-tabs',
            props: {
              tabs: [
                {id: 'triage', label: 'Triaging'},
                {id: 'autofix', label: 'Auto-Fixing'},
                {id: 'health', label: 'Health'},
                {id: 'sources', label: 'Sources'},
              ],
              value: 'triage',
              'data-view-atom': 'tabs',
            },
            children: [
              {
                id: 'bands-tab-triage',
                tag: 'imp-stack',
                props: {
                  direction: 'column',
                  gap: '2',
                  'data-panel': 'triage',
                  'data-label': 'Triaging',
                },
                children: [
                  {
                    id: 'triage_table',
                    tag: 'imp-table',
                    props: {
                      rows: {$ref: 'form.src_attention'},
                      columns: [
                        {id: 'title', header: 'Title', field: 'title', align: 'start', sortable: true},
                        {id: 'status', header: 'Status', field: 'status', align: 'start', sortable: true},
                      ],
                      'row-key': 'id',
                      'empty-label': 'No triage items',
                      selection: 'single',
                      'data-select-as': 'selected',
                      'data-source': 'attention',
                    },
                  },
                ],
              },
              {
                id: 'bands-tab-autofix',
                tag: 'imp-stack',
                props: {
                  direction: 'column',
                  gap: '2',
                  'data-panel': 'autofix',
                  'data-label': 'Auto-Fixing',
                },
                children: [
                  {
                    id: 'autofix_empty',
                    tag: 'imp-state-card',
                    props: {
                      kind: 'empty',
                      title: 'No active runs',
                      description: 'Queue is idle.',
                    },
                  },
                ],
              },
              {
                id: 'bands-tab-health',
                tag: 'imp-stack',
                props: {
                  direction: 'column',
                  gap: '2',
                  'data-panel': 'health',
                  'data-label': 'Health',
                },
                children: [
                  {
                    id: 'health_table',
                    tag: 'imp-table',
                    props: {
                      rows: {$ref: 'form.src_health'},
                      columns: [
                        {id: 'name', header: 'Suite', field: 'name', align: 'start', sortable: true},
                        {id: 'status', header: 'Status', field: 'status', align: 'start', sortable: true},
                      ],
                      'row-key': 'id',
                      'empty-label': 'No health suites',
                      selection: 'none',
                    },
                  },
                ],
              },
              {
                id: 'bands-tab-sources',
                tag: 'imp-stack',
                props: {
                  direction: 'column',
                  gap: '2',
                  'data-panel': 'sources',
                  'data-label': 'Sources',
                },
                children: [
                  {
                    id: 'sources_table',
                    tag: 'imp-table',
                    props: {
                      rows: {$ref: 'form.src_sources'},
                      columns: [
                        {id: 'name', header: 'Source', field: 'name', align: 'start', sortable: true},
                        {id: 'status', header: 'Status', field: 'status', align: 'start', sortable: true},
                      ],
                      'row-key': 'id',
                      'empty-label': 'No sources',
                      selection: 'single',
                      'data-select-as': 'selected',
                      'data-source': 'sources',
                    },
                  },
                ],
              },
            ],
          },
          {
            id: 'selected_detail',
            tag: 'imp-stack',
            props: {direction: 'column', gap: '1'},
            children: [
              {
                id: 'sel_title',
                tag: 'imp-row',
                props: {
                  title: 'Title',
                  subtitle: {
                    $fn: 'coalesce',
                    args: [{$ref: 'form.selected.title'}, '—'],
                  },
                },
              },
              {
                id: 'sel_binding',
                tag: 'imp-row',
                props: {
                  title: 'Binding',
                  subtitle: {
                    $fn: 'coalesce',
                    args: [{$ref: 'form.selected.binding_id'}, '—'],
                  },
                },
              },
              {
                id: 'sel_status',
                tag: 'imp-row',
                props: {
                  title: 'Status',
                  subtitle: {
                    $fn: 'coalesce',
                    args: [{$ref: 'form.selected.status'}, '—'],
                  },
                },
              },
            ],
          },
          {
            id: 'triage_actions',
            tag: 'imp-stack',
            props: {direction: 'row', gap: '2', wrap: true},
            children: [
              mkBtn('tr_defer', 'triage_defer', 'Snooze'),
              mkBtn('tr_reopen', 'triage_reopen', 'Reopen'),
              mkBtn('tr_reject', 'triage_reject', 'Dismiss'),
              mkBtn('tr_accept', 'triage_accept', 'Accept'),
            ],
          },
        ],
      },
    };
    return {
      paradigm: 'imp.view@1',
      spec_sha256: asStr(cls['spec_sha256']) || sha256(spec),
      version: typeof cls['lkg_version'] === 'number' ? cls['lkg_version'] : 1,
      tainted,
      frozen: false,
      ui_document: doc,
      capabilities,
    };
  };

  const scanCrossAppRefs = async (
    realCid: string,
    slug: string,
    instIds: readonly string[],
    pageSlugs: readonly string[],
  ) => {
    const ownedKinds = new Set([
      'view_class',
      'view_instance',
      'view_revision',
      'view_annotation',
      'view_saved_filter',
      'view_record',
      'view_rollup',
    ]);
    const targetTags = new Set<string>([
      `view:${slug}`,
      `view:v_${slug}`,
      `view:slug:${slug}`,
      `view:class:${realCid}`,
      ...instIds.map((id) => `view:instance:${id}`),
      ...pageSlugs.map((ps) => `view:${ps}`),
    ]);
    const instSet = new Set(instIds);
    const taggedNodes = new Map<string, {node: Rec; matched: string[]}>();
    const affectedTags = new Set<string>();
    let tagAttachments = 0;
    const anyRes = await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
      Nodes: {any_tags: [...targetTags], limit: 500},
    });
    for (const n of anyRes.Nodes ?? []) {
      const tags = (Array.isArray(n['tags']) ? n['tags'] : []).filter(
        (t): t is string => typeof t === 'string',
      );
      if (tags.some((t) => ownedKinds.has(t))) continue;
      const matched = tags.filter((t) => targetTags.has(t));
      if (!matched.length) continue;
      taggedNodes.set(asStr(n['id']), {node: n, matched});
      tagAttachments += matched.length;
      for (const m of matched) affectedTags.add(m);
    }
    const be = makeBackend('human:owner');
    const allInsts = (await be.listInstances(
      {includeClosed: true, limit: 500},
      new AbortController().signal,
    )) as {instances: Rec[]};
    let siblingLinkCount = 0;
    const siblingLinks: Array<{
      id: string;
      follows?: string;
      hasBinding: boolean;
    }> = [];
    for (const x of allInsts.instances) {
      const ib = x['instance'] as Rec;
      const sid = asStr(ib['id']);
      if (instSet.has(sid) || asStr(ib['class_id']) === realCid) continue;
      const f =
        asStr(x['follows_selection_of']) || asStr(ib['follows_selection_of']);
      const lbs = Array.isArray(ib['link_bindings'])
        ? (ib['link_bindings'] as unknown[])
        : [];
      const matchCount = lbs.filter(
        (b) => isRec(b) && instSet.has(asStr(b['from_instance'])),
      ).length;
      const hasFollow = Boolean(f && instSet.has(f));
      if (hasFollow || matchCount > 0) {
        siblingLinks.push({
          id: sid,
          ...(hasFollow ? {follows: f} : {}),
          hasBinding: matchCount > 0,
        });
        siblingLinkCount += (hasFollow ? 1 : 0) + matchCount;
      }
    }
    return {
      taggedNodes,
      siblingLinks,
      impact: {
        tagged_node_count: taggedNodes.size,
        tag_attachment_count: tagAttachments,
        affected_tags: [...affectedTags].sort(),
        sibling_link_count: siblingLinkCount,
        overlay_instance_ref_count: 0,
      },
    };
  };

  const validatePageSlug = async (
    be: ReturnType<typeof makeBackend>,
    rawSlug: unknown,
    selfId: string | undefined,
    sig: AbortSignal,
  ): Promise<{status: number; code: string; error: string} | null> => {
    if (typeof rawSlug !== 'string' || !rawSlug) return null;
    if (
      !/^v_[a-z0-9][a-z0-9-]{0,47}$/.test(rawSlug) ||
      RESERVED_PAGE_SLUGS.has(rawSlug)
    ) {
      return {
        status: 400,
        code: 'E_INVALID_PAGE_SLUG',
        error: `invalid or reserved page_slug '${rawSlug}'`,
      };
    }
    const all = (await be.listInstances(
      {includeClosed: false, limit: 500},
      sig,
    )) as {instances: Rec[]};
    for (const x of all.instances) {
      const ib = x['instance'] as Rec;
      if (asStr(ib['id']) === selfId) continue;
      const ps = asStr((ib['placement'] as Rec | undefined)?.['page_slug']);
      if (ib['surface'] === 'page' && ps === rawSlug) {
        return {
          status: 409,
          code: 'E_PAGE_SLUG_CONFLICT',
          error: `page_slug '${rawSlug}' is already in use`,
        };
      }
    }
    return null;
  };

  const handleViews = async (
    req: IncomingMessage,
    res: ServerResponse,
    url: URL,
  ): Promise<boolean> => {
    const method = (req.method ?? 'GET').toUpperCase();
    const p = url.pathname;
    const sig = new AbortController().signal;

    if (p === '/api/diff/changes' && method === 'GET') {
      sendNoStore(res, 200, {changes: []});
      return true;
    }

    // `/api/plugins/:name/toggle`
    const togM = /^\/api\/plugins\/([a-z0-9_-]+)\/toggle$/.exec(p);
    if (togM && method === 'POST') {
      const body = JSON.parse((await readRawBody(req)) || '{}') as Rec;
      const name = togM[1]!;
      if (body['enabled'] === false) {
        bridge.disabledPlugins.add(name);
      } else {
        bridge.disabledPlugins.delete(name);
      }
      bump('plugins.updated', 'plugins', {
        plugin: name,
        enabled: body['enabled'] !== false,
        changed_paths: [`plugins.${name}.enabled`],
      });
      bump('config.updated', 'config', {
        changed_paths: [`plugins.${name}.enabled`],
      });
      bump('view.class.saved', `plugin:${name}`, {
        plugin: name,
        enabled: body['enabled'] !== false,
      });
      sendNoStore(res, 200, {
        ok: true,
        name,
        enabled: body['enabled'] !== false,
      });
      return true;
    }

    // `/api/reply`
    if (p === '/api/reply' && method === 'POST') {
      const body = JSON.parse((await readRawBody(req)) || '{}') as Rec;
      const ch = asStr(body['channel']).trim() || 'main';
      const msg = await dsSeedReply(upstreamBase, {
        body: asStr(body['body']),
        channel: ch,
        author: 'tester',
        ...(asStr(body['client_op_id'])
          ? {clientOpId: asStr(body['client_op_id'])}
          : {}),
      });
      bridge.emitEvent('node.put', msg.id, {
        id: msg.id,
        tags: ['message', `channel:${ch}`],
        body: {body: asStr(body['body']), channel: ch},
      });
      sendNoStore(res, 201, {
        ok: true,
        id: msg.id,
        message_id: msg.id,
        status: 'committed',
        channel: ch,
      });
      return true;
    }

    // `/api/commit` — forward to Store AND emit SSE events so live views stay reactive.
    if (p === '/api/commit' && method === 'POST') {
      const body = JSON.parse((await readRawBody(req)) || '{}') as Rec;
      const ops = Array.isArray(body['ops']) ? (body['ops'] as Rec[]) : [];
      const preconditions = Array.isArray(body['preconditions'])
        ? body['preconditions']
        : [];
      const clientOpId = asStr(body['client_op_id']) || undefined;
      try {
        const out = await dsCommit(upstreamBase, ops, {
          preconditions,
          ...(clientOpId ? {clientOpId} : {}),
        });
        for (const op of ops) {
          if (isRec(op['PutNode'])) {
            const pn = op['PutNode'];
            const id = asStr(pn['id']);
            if (id) {
              const node = await dsReadNode(upstreamBase, id);
              if (node) bridge.emitEvent('node.put', id, node);
            }
          } else if (isRec(op['DeleteNode'])) {
            const id = asStr(op['DeleteNode']['id']);
            if (id) bridge.emitEvent('node.deleted', id, {id});
          } else if (isRec(op['EmitEvent'])) {
            const ee = op['EmitEvent'];
            bridge.emitEvent(
              asStr(ee['kind']),
              asStr(ee['target']),
              isRec(ee['payload']) ? ee['payload'] : {},
            );
          }
        }
        sendNoStore(res, 200, out);
      } catch (err) {
        sendNoStore(res, 400, {ok: false, error: String(err)});
      }
      return true;
    }

    // `/api/ui/construct`
    if (p === '/api/ui/construct' && method === 'POST') {
      const body = JSON.parse((await readRawBody(req)) || '{}') as Rec;
      const sessionId =
        asStr(body['session_id']) || `sess-${randomUUID().slice(0, 8)}`;
      const stage = asStr(body['stage']) || 'shell';
      const title = asStr(body['title']) || sessionId;
      const target = asStr(body['target']) || 'pane';
      const viewSpec = isRec(body['view_spec']) ? body['view_spec'] : null;
      const ssePayload: Rec = {
        session_id: sessionId,
        stage,
        title,
        target,
        ...(viewSpec ? {view_spec: viewSpec} : {}),
      };
      bridge.emitRawSse('ui_construct', ssePayload);
      const resp: Rec = {ok: true, session_id: sessionId, stage};
      if (stage === 'live' && viewSpec) {
        const slug = asStr(viewSpec['id']) || sessionId;
        const tainted =
          viewSpec['tainted'] === true || body['tainted'] === true;
        if (!tainted) {
          mkdirSync(join(uiDir, 'widgets'), {recursive: true});
          const savedPath = join(uiDir, 'widgets', `${slug}.view.json`);
          writeFileSync(savedPath, JSON.stringify(viewSpec, null, 2));
          resp['saved_path'] = savedPath;
        }
        if (viewsEnabled && !isDisabled('views')) {
          const be = makeBackend('human:owner');
          const rawCaps = Array.isArray(viewSpec['capabilities'])
            ? viewSpec['capabilities'].filter(
                (x): x is string => typeof x === 'string',
              )
            : ['ui.read'];
          const cleanCaps = tainted
            ? rawCaps.filter(
                (c) => !c.includes('write') && !c.startsWith('plugin.action'),
              )
            : rawCaps;
          const savedSpec = tainted
            ? {...viewSpec, actions: {}, capabilities: cleanCaps}
            : viewSpec;
          const saved = (await be.saveClass(
            {
              slug,
              title: asStr(viewSpec['title']) || title,
              paradigm: 'imp.view@1',
              tainted,
              spec: savedSpec,
              capabilities: deriveViewSpecCaps(savedSpec, undefined, tainted),
              supported_surfaces: ['grid', 'pane', 'split', 'page'],
              approve_widening: true,
            },
            sig,
          )) as Rec;
          const cls = (saved['record'] as Rec)['class'] as Rec;
          const cid = asStr(cls['id']);
          if (tainted) {
            const n = await dsReadNode(upstreamBase, cid);
            if (n && isRec(n['body'])) {
              await dsCommit(upstreamBase, [
                {
                  PutNode: {
                    id: cid,
                    tags: n['tags'],
                    body: {...n['body'], ring: 'ring3b', tainted: true},
                  },
                },
              ]);
            }
          }
          const surface = target === 'split' ? 'split' : 'pane';
          let instId = sessionInst.get(sessionId);
          if (instId) {
            await be.moveInstance(
              {instance_id: instId, surface, workbench_id: 'default'},
              sig,
            );
          } else {
            const cr = (await be.createInstance(
              {
                class_id: cid,
                surface,
                workbench_id: 'default',
                placement: {
                  workbench_id: 'default',
                  workbench_scope: 'personal',
                },
              },
              sig,
            )) as Rec;
            instId = asStr((cr['instance'] as Rec)['id']);
            sessionInst.set(sessionId, instId);
          }
          bump('view.class.saved', cid, {class_id: cid, slug});
          resp['graduated_view'] = {
            class_id: cid,
            slug,
            class_version: cls['class_version'],
            instance_id: instId,
            surface,
            workbench_id: 'default',
            ring: tainted ? 'ring3b' : 'ring3a',
            tainted,
          };
        }
      }
      sendNoStore(res, 200, resp);
      return true;
    }

    if (!p.startsWith('/api/views/')) return false;

    if (!viewsEnabled || isDisabled('views')) {
      sendNoStore(res, 404, {
        ok: false,
        code: 'E_PLUGIN_DISABLED',
        error: 'views plugin is disabled',
      });
      return true;
    }
    if (url.searchParams.has('store')) {
      sendNoStore(res, 400, {
        ok: false,
        code: 'E_INVALID_PARAM',
        error: 'raw store parameter is forbidden',
      });
      return true;
    }
    const caller =
      asStr(req.headers['x-impromptu-principal']).trim() || 'human:owner';
    if (method !== 'GET' && method !== 'HEAD' && !caller.startsWith('human:')) {
      sendNoStore(res, 403, {
        ok: false,
        code: 'E_FORBIDDEN',
        error: 'human caller required for /api/views mutations',
      });
      return true;
    }

    await ensureRecovered();
    const be = makeBackend(caller);
    const rawBody =
      method === 'GET' || method === 'HEAD' ? '' : await readRawBody(req);
    const idemKey = asStr(req.headers['idempotency-key']).trim();
    const idemScope = idemKey ? `${caller}\0${method}\0${p}\0${idemKey}` : '';
    const idemHash = idemKey ? sha256(rawBody) : '';
    if (idemScope && method === 'POST') {
      const prev = idemp.get(idemScope);
      if (prev) {
        if (prev.hash !== idemHash) {
          sendNoStore(res, 409, {
            ok: false,
            code: 'E_IDEMPOTENCY_MISMATCH',
            error: 'Idempotency-Key payload mismatch',
          });
          return true;
        }
        sendNoStore(res, prev.status, {...prev.body, deduped: true});
        return true;
      }
    }
    const finishPost = (status: number, body: Rec): void => {
      const out = {...body, deduped: false};
      if (idemScope && status < 400) {
        idemp.set(idemScope, {hash: idemHash, status, body: out});
      }
      sendNoStore(res, status, out);
    };

    let body: Rec = {};
    if (rawBody.trim()) {
      try {
        const parsed = JSON.parse(rawBody) as unknown;
        if (isRec(parsed)) body = parsed;
      } catch {
        sendNoStore(res, 400, {
          ok: false,
          code: 'E_INVALID_JSON',
          error: 'invalid JSON body',
        });
        return true;
      }
    }

    const storedList = async (includeTrashed: boolean): Promise<Rec[]> => {
      const r = (await be.listClasses({includeTrashed, limit: 500}, sig)) as {
        classes: Rec[];
      };
      return r.classes.map(applyOwner);
    };
    const getProjected = async (): Promise<Map<string, ProjectedEntry>> => {
      const all = await storedList(true);
      return buildProjected(
        new Set(all.map((r) => asStr((r['class'] as Rec)['id']))),
      );
    };

    try {
      const sub = p.slice('/api/views/'.length);

      // --- Classes ---
      if (sub === 'classes' && method === 'GET') {
        const lc = url.searchParams.get('lifecycle');
        if (lc && !VALID_LIFECYCLES.has(lc)) {
          sendNoStore(res, 400, {
            ok: false,
            code: 'E_INVALID_PARAM',
            error: `invalid lifecycle '${lc}'`,
          });
          return true;
        }
        const incTrashed =
          isTruthyParam(url.searchParams.get('include_trashed')) ||
          lc === 'trashed';
        const limit = Math.min(
          500,
          Math.max(1, Number(url.searchParams.get('limit') ?? 200) || 200),
        );
        const stored = await storedList(incTrashed);
        const proj = buildProjected(
          new Set(
            (await storedList(true)).map((r) =>
              asStr((r['class'] as Rec)['id']),
            ),
          ),
        );
        let classes = [...stored, ...[...proj.values()].map((e) => e.record)];
        if (lc) {
          classes = classes.filter(
            (r) => asStr((r['class'] as Rec)['lifecycle']) === lc,
          );
        }
        classes.sort((a, b) =>
          asStr((a['class'] as Rec)['slug']).localeCompare(
            asStr((b['class'] as Rec)['slug']),
          ),
        );
        sendList(req, res, caller, `classes:${url.search}`, {
          classes: classes.slice(0, limit),
          truncated: classes.length > limit,
        });
        return true;
      }

      if (sub === 'classes' && method === 'POST') {
        const slug = asStr(body['slug']).trim();
        const paradigm = asStr(body['paradigm']) || 'imp.view@1';
        const origin = asStr(body['origin']) || 'user';
        const tainted = body['tainted'] === true || origin === 'workspace_repo';
        if (paradigm === 'imp.module@1') {
          sendNoStore(res, 403, {
            ok: false,
            code: tainted ? 'E_TAINT_BLOCKED' : 'E_CAPABILITY_DENIED',
            error: 'imp.module@1 cannot be saved via API',
          });
          return true;
        }
        if (origin === 'builtin' || origin === 'plugin') {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_VIEW_CLASS_BUILTIN',
            error: 'cannot save builtin/plugin origin class',
          });
          return true;
        }
        const proj = await getProjected();
        if (proj.has(slug) || proj.has(`vc_${slug}`)) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_VIEW_CLASS_BUILTIN',
            error: `cannot overwrite projected class '${slug}'`,
          });
          return true;
        }
        const spec = isRec(body['spec']) ? body['spec'] : {};
        if (paradigm === 'imp.view@1') {
          if (hasDuplicateSourcesKey(rawBody)) {
            sendNoStore(res, 400, {
              ok: false,
              code: 'E_INVALID_SPEC',
              error: 'duplicate_source key in spec.sources',
            });
            return true;
          }
          if ('sources' in spec && isRec(spec['sources'])) {
            const n = Object.keys(spec['sources']).length;
            if (n === 0) {
              sendNoStore(res, 400, {
                ok: false,
                code: 'E_INVALID_SPEC',
                error: 'empty_sources: spec.sources must not be empty',
              });
              return true;
            }
            if (n > MAX_VIEW_SOURCES) {
              sendNoStore(res, 400, {
                ok: false,
                code: 'E_MAX_VIEW_SOURCES',
                error: `too_many_sources: max ${MAX_VIEW_SOURCES}`,
              });
              return true;
            }
          }
        } else if (paradigm === 'imp.doc@1') {
          const docErr = validateDocSpec(spec);
          if (docErr) {
            sendNoStore(res, 400, {
              ok: false,
              code: 'E_INVALID_DOC',
              error: docErr,
            });
            return true;
          }
        }
        const prevNode = await dsReadNode(upstreamBase, `vc_${slug}`);
        const prevLkg =
          prevNode &&
          isRec(prevNode['body']) &&
          typeof prevNode['body']['lkg_version'] === 'number'
            ? prevNode['body']['lkg_version']
            : 1;
        const saveCaps =
          paradigm === 'imp.view@1' && !prevNode
            ? deriveViewSpecCaps(spec, body['capabilities'], tainted)
            : body['capabilities'];
        const saved = (await be.saveClass(
          {
            ...body,
            paradigm,
            tainted,
            ...(saveCaps ? {capabilities: saveCaps} : {}),
          },
          sig,
        )) as Rec;
        const rec = saved['record'] as Rec;
        const cls = rec['class'] as Rec;
        const cid = asStr(cls['id']);
        if (!ownerByClass.has(cid)) ownerByClass.set(cid, caller);
        if (tainted) {
          const n = await dsReadNode(upstreamBase, cid);
          if (n && isRec(n['body']) && n['body']['ring'] !== 'ring3b') {
            await dsCommit(upstreamBase, [
              {
                PutNode: {
                  id: cid,
                  tags: n['tags'],
                  body: {...n['body'], ring: 'ring3b', tainted: true},
                },
              },
            ]);
            cls['ring'] = 'ring3b';
            rec['node_version'] =
              (typeof n['version'] === 'number' ? n['version'] : 1) + 1;
          }
        }
        // Apply `param_migrations` and LKG-pin incompatible instances (M3).
        const migratedIds: string[] = [];
        const pinnedIds: string[] = [];
        const migs = Array.isArray(body['param_migrations'])
          ? (body['param_migrations'] as Rec[])
          : [];
        if (
          migs.length > 0 &&
          isRec(body['params_schema']) &&
          !saved['staged_for_approval']
        ) {
          const schema = body['params_schema'];
          const instRes = await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
            Nodes: {tags: ['view_instance', `view:class:${cid}`], limit: 200},
          });
          for (const n of instRes.Nodes ?? []) {
            if (!isRec(n['body']) || n['body']['lifecycle'] !== 'active') {
              continue;
            }
            const ib = structuredClone(n['body']);
            const pv = isRec(ib['param_values']) ? {...ib['param_values']} : {};
            for (const mg of migs) {
              if (mg['op'] === 'rename' && asStr(mg['param']) in pv) {
                pv[asStr(mg['to_param'])] = pv[asStr(mg['param'])];
                delete pv[asStr(mg['param'])];
              } else if (mg['op'] === 'map_value' && isRec(mg['value_map'])) {
                const pk = asStr(mg['param']);
                const cur = String(pv[pk] ?? '');
                if (pk in pv && cur in mg['value_map']) {
                  pv[pk] = mg['value_map'][cur];
                }
              }
            }
            let ok = true;
            const issues: string[] = [];
            for (const [pk, ps] of Object.entries(schema)) {
              if (!isRec(ps)) continue;
              const val = pv[pk];
              if (ps['required'] === true && val === undefined) {
                ok = false;
                issues.push(pk);
              } else if (
                val !== undefined &&
                Array.isArray(ps['enum']) &&
                !ps['enum'].includes(val)
              ) {
                ok = false;
                issues.push(pk);
              }
            }
            if (ok) {
              ib['param_values'] = pv;
              migratedIds.push(asStr(n['id']));
            } else {
              ib['upgrade_policy'] = 'pin_version';
              ib['pinned_class_version'] = prevLkg;
              ib['migration_notice'] =
                `View updated to v${String(cls['class_version'])}: parameter changes needed (${issues.join(', ')})`;
              pinnedIds.push(asStr(n['id']));
            }
            await dsCommit(upstreamBase, [
              {PutNode: {id: asStr(n['id']), tags: n['tags'], body: ib}},
            ]);
          }
        }
        bump('view.class.saved', cid, {class_id: cid, slug});
        finishPost(200, {
          ...saved,
          record: applyOwner(rec),
          migrated_instance_ids: migratedIds,
          lkg_pinned_instance_ids: pinnedIds,
        });
        return true;
      }

      const clsM = /^classes\/([^/]+)(?:\/(.+))?$/.exec(sub);
      if (clsM) {
        const cid = decodeURIComponent(clsM[1]!);
        const act = clsM[2] ?? '';
        const proj = await getProjected();
        const pe = proj.get(cid);
        if (!act && method === 'GET') {
          if (pe) {
            const c = pe.record['class'] as Rec;
            sendNoStore(res, 200, {
              record: pe.record,
              active_version: 1,
              active_spec: c['spec'],
              active_spec_sha256: c['spec_sha256'],
              revisions: [],
              mirror_state: 'disabled',
            });
            return true;
          }
          const vRaw = url.searchParams.get('version');
          const det = (await be.getClass(
            cid,
            {
              ...(vRaw !== null && vRaw !== '' ? {version: Number(vRaw)} : {}),
              includeRevisions: isTruthyParam(
                url.searchParams.get('include_revisions'),
              ),
            },
            sig,
          )) as Rec;
          const rec = applyOwner(det['record'] as Rec);
          const c = rec['class'] as Rec;
          sendNoStore(res, 200, {
            ...det,
            record: rec,
            mirror_state: mirrorStateFor(
              asStr(c['slug']),
              isRec(c['spec']) ? c['spec'] : {},
              c,
            ),
          });
          return true;
        }
        if (pe) {
          if (act === 'fork' && method === 'POST') {
            const c = pe.record['class'] as Rec;
            if (c['paradigm'] === 'imp.module@1') {
              sendNoStore(res, 403, {
                ok: false,
                code: 'E_CAPABILITY_DENIED',
                error: 'cannot fork imp.module@1',
              });
              return true;
            }
            const newSlug = asStr(body['new_slug'] ?? body['slug']).trim();
            const saved = (await be.saveClass(
              {
                slug: newSlug,
                title: asStr(body['title']) || `${asStr(c['title'])} (copy)`,
                description: asStr(c['description']),
                icon: asStr(c['icon']) || 'eye',
                paradigm: c['paradigm'],
                spec: c['spec'],
                capabilities: c['capabilities'],
                params_schema: c['params_schema'],
                supported_surfaces: ['grid', 'pane', 'split', 'page'],
              },
              sig,
            )) as Rec;
            const ncid = asStr(
              ((saved['record'] as Rec)['class'] as Rec)['id'],
            );
            ownerByClass.set(ncid, caller);
            bump('view.class.saved', ncid, {class_id: ncid, slug: newSlug});
            finishPost(200, {
              ...saved,
              record: applyOwner(saved['record'] as Rec),
              forked_from: cid,
            });
            return true;
          }
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_VIEW_CLASS_BUILTIN',
            error: `projected class '${cid}' is immutable`,
          });
          return true;
        }
        if (act === 'delete-plan' && method === 'GET') {
          const plan = (await be.deletePlan(
            {
              class_id: cid,
              ...(url.searchParams.get('instance_policy')
                ? {instance_policy: url.searchParams.get('instance_policy')}
                : {}),
              ...(url.searchParams.get('data_policy')
                ? {data_policy: url.searchParams.get('data_policy')}
                : {}),
            },
            sig,
          )) as Rec;
          const realCid = asStr(plan['class_id']);
          const slug = asStr(plan['slug']);
          const ownedTrgs = [...triggers.values()]
            .filter((t) => t.class_id === realCid)
            .map((t) => t.trigger_id);
          const clsNode = await dsReadNode(upstreamBase, realCid);
          const eph =
            clsNode &&
            isRec(clsNode['body']) &&
            isRec(clsNode['body']['data_ownership']) &&
            Array.isArray(clsNode['body']['data_ownership']['ephemeral_keys'])
              ? clsNode['body']['data_ownership']['ephemeral_keys']
              : [];
          const instNodes =
            (
              await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
                Nodes: {
                  tags: ['view_instance', `view:class:${realCid}`],
                  limit: 200,
                },
              })
            ).Nodes ?? [];
          const instIds = instNodes.map((n) => asStr(n['id']));
          const pageSlugs = instNodes.flatMap((n) => {
            const ps =
              isRec(n['body']) && isRec(n['body']['placement'])
                ? asStr(n['body']['placement']['page_slug'])
                : '';
            return ps ? [ps] : [];
          });
          const ca = await scanCrossAppRefs(realCid, slug, instIds, pageSlugs);
          sendNoStore(res, 200, {
            ...plan,
            owned_triggers: ownedTrgs,
            ephemeral_keys: eph,
            cross_app_impact: ca.impact,
          });
          return true;
        }
        if (act === 'delete' && method === 'POST') {
          if (body['offline'] === true) {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_OFFLINE_ONE_WAY',
              error: 'delete blocked offline',
            });
            return true;
          }
          const ip = asStr(body['instance_policy']) || 'block_if_active';
          const dp = asStr(body['data_policy']) || 'retain';
          const det = (await be.getClass(
            cid,
            {includeRevisions: true},
            sig,
          )) as Rec;
          const c = (det['record'] as Rec)['class'] as Rec;
          const realCid = asStr(c['id']);
          const slug = asStr(c['slug']);
          const instNodes =
            (
              await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
                Nodes: {
                  tags: ['view_instance', `view:class:${realCid}`],
                  limit: 200,
                },
              })
            ).Nodes ?? [];
          const liveNodes = instNodes.filter(
            (n) => isRec(n['body']) && n['body']['lifecycle'] === 'active',
          );
          if (ip === 'block_if_active' && liveNodes.length > 0) {
            sendNoStore(res, 409, {
              ok: false,
              code: 'E_VIEW_CLASS_IN_USE',
              error: `class '${slug}' has ${liveNodes.length} active instance(s)`,
            });
            return true;
          }
          const delResp = (await be.deleteClass(
            {...body, class_id: realCid, instance_policy: ip, data_policy: dp},
            sig,
          )) as Rec;
          const ops: Rec[] = [];
          const detached: string[] = [];
          const cascaded: string[] = [];
          const purged: string[] = [];
          const trashed: string[] = [];
          if (ip === 'detach_snapshot') {
            for (const n of liveNodes) {
              const ib = structuredClone(n['body'] as Rec);
              ib['detached_snapshot'] = {
                source_class_id: realCid,
                source_class_slug: slug,
                source_class_version: c['lkg_version'] ?? 1,
                frozen_at_ms: Date.now(),
                frozen_document: c['spec'],
                title: c['title'],
                paradigm: c['paradigm'],
              };
              if (ib['surface'] === 'page') ib['surface'] = 'grid';
              if (isRec(ib['placement'])) {
                const oldPs = asStr(ib['placement']['page_slug']);
                if (oldPs) pageSlugOwner.delete(oldPs);
                delete ib['placement']['page_slug'];
                delete ib['placement']['page_nav'];
              }
              const tags = (Array.isArray(n['tags']) ? n['tags'] : []).filter(
                (t): t is string =>
                  typeof t === 'string' && t !== `view:class:${realCid}`,
              );
              ops.push({PutNode: {id: asStr(n['id']), tags, body: ib}});
              detached.push(asStr(n['id']));
            }
          } else if (ip === 'cascade_remove') {
            for (const n of instNodes) {
              ops.push({DeleteNode: {id: asStr(n['id'])}});
              cascaded.push(asStr(n['id']));
            }
          }
          for (const tag of [
            'view_annotation',
            'view_saved_filter',
            'view_record',
            'view_rollup',
          ]) {
            const ovs =
              (
                await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
                  Nodes: {tags: [tag, `view:class:${realCid}`], limit: 500},
                })
              ).Nodes ?? [];
            for (const n of ovs) {
              if (dp === 'purge_now') {
                ops.push({DeleteNode: {id: asStr(n['id'])}});
                purged.push(asStr(n['id']));
              } else if (dp === 'trash_then_purge') {
                const nt = (Array.isArray(n['tags']) ? n['tags'] : []).filter(
                  (t): t is string =>
                    typeof t === 'string' && !t.startsWith('status:'),
                );
                ops.push({
                  PutNode: {
                    id: asStr(n['id']),
                    tags: [...nt, 'status:trashed'],
                    body: n['body'],
                  },
                });
                trashed.push(asStr(n['id']));
              }
            }
          }
          if (dp === 'purge_now') {
            const revs =
              (
                await dsRead<{Nodes?: Rec[]}>(upstreamBase, {
                  Nodes: {
                    tags: ['view_revision', `view:class:${realCid}`],
                    limit: 200,
                  },
                })
              ).Nodes ?? [];
            for (const n of revs) ops.push({DeleteNode: {id: asStr(n['id'])}});
            for (const n of instNodes) {
              if (
                !liveNodes.includes(n) &&
                !cascaded.includes(asStr(n['id']))
              ) {
                ops.push({DeleteNode: {id: asStr(n['id'])}});
              }
            }
            ops.push({DeleteNode: {id: realCid}});
            const mp = join(uiDir, 'widgets', `${slug}.view.json`);
            if (existsSync(mp)) unlinkSync(mp);
          }
          const instIds = instNodes.map((n) => asStr(n['id']));
          const instSet = new Set(instIds);
          const removedPageSlugs = instNodes.flatMap((n) => {
            const ps =
              isRec(n['body']) && isRec(n['body']['placement'])
                ? asStr(n['body']['placement']['page_slug'])
                : '';
            return ps ? [ps] : [];
          });
          for (const ps of removedPageSlugs) pageSlugOwner.delete(ps);
          const ca = await scanCrossAppRefs(
            realCid,
            slug,
            instIds,
            removedPageSlugs,
          );
          for (const [nid, info] of ca.taggedNodes) {
            ops.push({RemoveTags: {id: nid, tags: info.matched}});
          }
          for (const sl of ca.siblingLinks) {
            if (sl.follows) {
              ops.push({
                DeleteEdge: {
                  src: sl.id,
                  dst: `node:${sl.follows}`,
                  kind: 'follows_selection',
                },
              });
            }
            const sn = await dsReadNode(upstreamBase, sl.id);
            if (sn && isRec(sn['body'])) {
              const sb = structuredClone(sn['body']);
              if (sl.follows && sb['follows_selection_of'] === sl.follows) {
                delete sb['follows_selection_of'];
              }
              if (Array.isArray(sb['link_bindings'])) {
                const kept = sb['link_bindings'].filter(
                  (b) => !(isRec(b) && instSet.has(asStr(b['from_instance']))),
                );
                if (kept.length > 0) {
                  sb['link_bindings'] = kept;
                } else {
                  delete sb['link_bindings'];
                }
              }
              ops.push({PutNode: {id: sl.id, tags: sn['tags'], body: sb}});
            }
          }
          if (ops.length) await dsCommit(upstreamBase, ops);
          const reaped: string[] = [];
          for (const [tid, tr] of [...triggers]) {
            if (tr.class_id === realCid) {
              triggers.delete(tid);
              reaped.push(tid);
            }
          }
          const eph =
            isRec(c['data_ownership']) &&
            Array.isArray(c['data_ownership']['ephemeral_keys'])
              ? c['data_ownership']['ephemeral_keys']
              : [];
          if (removedPageSlugs.length) {
            bridge.emitEvent('plugins.updated', 'plugins', {
              reason: 'views.class.deleted',
              removed_page_slugs: removedPageSlugs,
            });
          }
          bump('view.class.deleted', realCid, {
            class_id: realCid,
            slug,
            lifecycle: delResp['lifecycle'],
            removed_page_slugs: removedPageSlugs,
            removed_instance_ids: instIds,
            cascaded_instance_ids: cascaded,
            ephemeral_keys: eph,
          });
          finishPost(200, {
            ...delResp,
            detached_instance_ids: detached,
            cascaded_instance_ids: cascaded,
            purged_owned_node_ids: purged,
            trashed_owned_node_ids: trashed,
            reaped_trigger_ids: reaped,
          });
          return true;
        }
        if (act === 'approve-staged' && method === 'POST') {
          if (body['offline'] === true) {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_OFFLINE_ONE_WAY',
              error: 'approve-staged blocked offline',
            });
            return true;
          }
          const out = (await be.approveStagedClass(
            {...body, class_id: cid},
            sig,
          )) as Rec;
          bump('view.class.saved', cid, {class_id: cid});
          finishPost(200, out);
          return true;
        }
        if (act === 'fork' && method === 'POST') {
          const out = (await be.forkClass(
            {...body, source_class_id: cid},
            sig,
          )) as Rec;
          const ncid = asStr(((out['record'] as Rec)['class'] as Rec)['id']);
          ownerByClass.set(ncid, caller);
          let rebound: Rec | undefined;
          const rebindId = asStr(body['rebind_instance_id']);
          if (rebindId) {
            const rn = await dsReadNode(upstreamBase, rebindId);
            if (rn && isRec(rn['body'])) {
              const rb = {...rn['body'], class_id: ncid};
              const rtags = [
                ...(Array.isArray(rn['tags']) ? rn['tags'] : []).filter(
                  (t): t is string =>
                    typeof t === 'string' && !t.startsWith('view:class:'),
                ),
                `view:class:${ncid}`,
              ];
              await dsCommit(upstreamBase, [
                {PutNode: {id: rebindId, tags: rtags, body: rb}},
              ]);
              rebound = {
                node_version:
                  (typeof rn['version'] === 'number' ? rn['version'] : 1) + 1,
                owner: caller,
                updated_at_ms: Date.now(),
                instance: rb,
              };
            }
          }
          bump('view.class.saved', ncid, {class_id: ncid});
          finishPost(200, {
            ...out,
            record: applyOwner(out['record'] as Rec),
            ...(rebound ? {rebound_instance: rebound} : {}),
          });
          return true;
        }
        if (act === 'revert' && method === 'POST') {
          const out = (await be.revertClass(
            {...body, class_id: cid},
            sig,
          )) as Rec;
          bump('view.class.saved', cid, {class_id: cid});
          finishPost(200, out);
          return true;
        }
        if (act === 'restore' && method === 'POST') {
          const out = (await be.restoreClass(
            cid,
            typeof body['expected_version'] === 'number'
              ? body['expected_version']
              : undefined,
            sig,
          )) as Rec;
          bump('view.class.restored', cid, {class_id: cid});
          finishPost(200, out);
          return true;
        }
      }

      // --- Instances ---
      if (sub === 'instances' && method === 'GET') {
        const surf = url.searchParams.get('surface');
        if (surf && !VALID_SURFACES.has(surf)) {
          sendNoStore(res, 400, {
            ok: false,
            code: 'E_INVALID_PARAM',
            error: `invalid surface '${surf}'`,
          });
          return true;
        }
        const incClosed = isTruthyParam(url.searchParams.get('include_closed'));
        const classFilter = url.searchParams.get('class_id');
        const wbFilter = url.searchParams.get('workbench_id');
        const limit = Math.min(
          500,
          Math.max(1, Number(url.searchParams.get('limit') ?? 200) || 200),
        );
        const r = (await be.listInstances(
          {includeClosed: incClosed, limit: 500},
          sig,
        )) as {instances: Rec[]};
        const proj = await getProjected();
        const visibleStored = r.instances.filter((x) => {
          const ib = x['instance'] as Rec;
          const ow = ownerByInst.get(asStr(ib['id']));
          const scope = asStr(
            (ib['placement'] as Rec | undefined)?.['workbench_scope'],
          );
          return !ow || ow === caller || scope === 'shared';
        });
        let instances = [
          ...visibleStored,
          ...[...proj.values()].flatMap((e) =>
            e.instance ? [e.instance] : [],
          ),
        ];
        if (surf) {
          instances = instances.filter(
            (x) => asStr((x['instance'] as Rec)['surface']) === surf,
          );
        }
        if (classFilter) {
          instances = instances.filter(
            (x) => asStr((x['instance'] as Rec)['class_id']) === classFilter,
          );
        }
        if (wbFilter) {
          instances = instances.filter(
            (x) =>
              asStr(
                ((x['instance'] as Rec)['placement'] as Rec | undefined)?.[
                  'workbench_id'
                ],
              ) === wbFilter,
          );
        }
        sendList(req, res, caller, `instances:${url.search}`, {
          instances: instances.slice(0, limit),
          truncated: instances.length > limit,
        });
        return true;
      }

      if (sub === 'instances' && method === 'POST') {
        if ('workspace_id' in body || 'workspace_scope' in body) {
          sendNoStore(res, 400, {
            ok: false,
            code: 'E_INVALID_PARAM',
            error:
              'legacy workspace_id/workspace_scope rejected; use workbench_id/workbench_scope',
          });
          return true;
        }
        const cid = asStr(body['class_id']);
        const proj = await getProjected();
        const pe = proj.get(cid);
        if (pe?.isPage) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_VIEW_CLASS_BUILTIN',
            error: `cannot instantiate projected page '${cid}'`,
          });
          return true;
        }
        const slugErr = await validatePageSlug(
          be,
          body['page_slug'],
          undefined,
          sig,
        );
        if (slugErr) {
          sendNoStore(res, slugErr.status, {
            ok: false,
            code: slugErr.code,
            error: slugErr.error,
          });
          return true;
        }
        let out: Rec;
        if (pe && !pe.isPage) {
          const id = `vi_${randomUUID().replace(/-/g, '').slice(0, 12)}`;
          const surface = asStr(body['surface']) || 'grid';
          const wbId = asStr(body['workbench_id']) || 'default';
          const wbScope = asStr(body['workbench_scope']) || 'personal';
          const inst: Rec = {
            id,
            class_id: cid,
            upgrade_policy: 'follow_latest',
            surface,
            placement: {
              workbench_id: wbId,
              workbench_scope: wbScope,
              order: 0,
              size_slot: 'md',
              pinned: false,
              ...(isRec(body['placement']) ? body['placement'] : {}),
            },
            param_values: isRec(body['param_values'])
              ? body['param_values']
              : {},
            filter_state: isRec(body['filter_state'])
              ? body['filter_state']
              : {},
            lifecycle: 'active',
          };
          await dsCommit(upstreamBase, [
            {
              PutNode: {
                id,
                tags: [
                  'view_instance',
                  'status:active',
                  `view:class:${cid}`,
                  `view:surface:${surface}`,
                  `view:workbench:${wbId}`,
                ],
                body: inst,
              },
            },
          ]);
          out = {
            node_version: 1,
            owner: caller,
            updated_at_ms: Date.now(),
            instance: inst,
          };
        } else {
          out = (await be.createInstance(body, sig)) as Rec;
          const inst = out['instance'] as Rec;
          const iid = asStr(inst['id']);
          const wbId =
            asStr((inst['placement'] as Rec | undefined)?.['workbench_id']) ||
            asStr(body['workbench_id']) ||
            'default';
          const n = await dsReadNode(upstreamBase, iid);
          if (n) {
            const tags = (Array.isArray(n['tags']) ? n['tags'] : []).filter(
              (t): t is string => typeof t === 'string',
            );
            if (!tags.includes(`view:workbench:${wbId}`)) {
              await dsCommit(upstreamBase, [
                {AddTags: {id: iid, tags: [`view:workbench:${wbId}`]}},
              ]);
              out['node_version'] =
                (typeof n['version'] === 'number' ? n['version'] : 1) + 1;
            }
          }
        }
        const iid = asStr((out['instance'] as Rec)['id']);
        ownerByInst.set(iid, caller);
        const createdPs =
          asStr(
            ((out['instance'] as Rec)['placement'] as Rec | undefined)?.[
              'page_slug'
            ],
          ) || asStr(body['page_slug']);
        if (createdPs && asStr(body['workbench_scope']) !== 'shared') {
          pageSlugOwner.set(createdPs, caller);
        }
        bump('view.instance.created', iid, {instance_id: iid, class_id: cid});
        if (createdPs || body['surface'] === 'page') {
          bridge.emitEvent('plugins.updated', 'plugins', {
            reason: 'views.page.created',
            page_slug: createdPs,
          });
        }
        finishPost(200, out);
        return true;
      }

      const instM = /^instances\/([^/]+)(?:\/(.+))?$/.exec(sub);
      if (instM && method === 'POST') {
        const iid = decodeURIComponent(instM[1]!);
        const act = instM[2] ?? '';
        if (iid.startsWith('vp_')) {
          if (act === 'delete') {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_VIEW_CLASS_BUILTIN',
              error: `cannot delete projected instance '${iid}'`,
            });
            return true;
          }
          const prev = projectedInstOverrides.get(iid) ?? {};
          const next: Rec = {
            ...prev,
            node_version:
              (typeof prev['node_version'] === 'number'
                ? prev['node_version']
                : 1) + 1,
            ...(isRec(body['param_values'])
              ? {param_values: body['param_values']}
              : {}),
            ...(isRec(body['filter_state'])
              ? {filter_state: body['filter_state']}
              : {}),
            ...(isRec(body['placement'])
              ? {
                  placement: {
                    ...(isRec(prev['placement']) ? prev['placement'] : {}),
                    ...body['placement'],
                  },
                }
              : {}),
          };
          projectedInstOverrides.set(iid, next);
          const proj = await getProjected();
          const hit = [...proj.values()].find(
            (e) =>
              asStr((e.instance?.['instance'] as Rec | undefined)?.['id']) ===
              iid,
          );
          bump('view.instance.updated', iid, {instance_id: iid});
          finishPost(200, hit?.instance ?? {ok: true});
          return true;
        }
        const instOwner = ownerByInst.get(iid);
        if (instOwner && instOwner !== caller) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_FORBIDDEN',
            error: `instance '${iid}' belongs to another principal`,
          });
          return true;
        }
        if (!act) {
          if (
            typeof body['follows_selection_of'] === 'string' &&
            body['follows_selection_of']
          ) {
            const all = (await be.listInstances(
              {includeClosed: false, limit: 500},
              sig,
            )) as {instances: Rec[]};
            const map = new Map<string, string>();
            for (const x of all.instances) {
              const ib = x['instance'] as Rec;
              const f =
                asStr(x['follows_selection_of']) ||
                asStr(ib['follows_selection_of']);
              if (f) map.set(asStr(ib['id']), f);
            }
            let cur: string | undefined = body['follows_selection_of'];
            const seen = new Set<string>([iid]);
            while (cur) {
              if (seen.has(cur)) {
                sendNoStore(res, 400, {
                  ok: false,
                  code: 'E_VIEW_LINK_CYCLE',
                  error: 'selection link cycle detected',
                });
                return true;
              }
              seen.add(cur);
              cur = map.get(cur);
            }
          }
          const out = (await be.updateInstance(
            {...body, instance_id: iid},
            sig,
          )) as Rec;
          bump('view.instance.updated', iid, {instance_id: iid});
          finishPost(200, out);
          return true;
        }
        if (act === 'select') {
          const out = (await be.selectInstance(
            {...body, instance_id: iid},
            sig,
          )) as Rec;
          const all = (await be.listInstances(
            {includeClosed: false, limit: 500},
            sig,
          )) as {instances: Rec[]};
          const followers = all.instances
            .filter((x) => {
              const ib = x['instance'] as Rec;
              return (
                (asStr(x['follows_selection_of']) ||
                  asStr(ib['follows_selection_of'])) === iid
              );
            })
            .map((x) => asStr((x['instance'] as Rec)['id']));
          bump('view.instance.updated', iid, {instance_id: iid});
          finishPost(200, {...out, follower_instance_ids: followers});
          return true;
        }
        if (act === 'move') {
          if (body['surface'] === 'page') {
            const curNode = await dsReadNode(upstreamBase, iid);
            if (
              curNode &&
              isRec(curNode['body']) &&
              isRec(curNode['body']['detached_snapshot'])
            ) {
              sendNoStore(res, 409, {
                ok: false,
                code: 'E_VIEW_DETACHED',
                error: 'cannot promote detached snapshot instance',
              });
              return true;
            }
          }
          const slugErr = await validatePageSlug(
            be,
            body['page_slug'],
            iid,
            sig,
          );
          if (slugErr) {
            sendNoStore(res, slugErr.status, {
              ok: false,
              code: slugErr.code,
              error: slugErr.error,
            });
            return true;
          }
          const out = (await be.moveInstance(
            {...body, instance_id: iid},
            sig,
          )) as Rec;
          const movedPs = asStr(body['page_slug']);
          if (movedPs) pageSlugOwner.set(movedPs, caller);
          bump('view.instance.moved', iid, {instance_id: iid});
          if (movedPs || 'surface' in body || 'page_nav' in body) {
            bridge.emitEvent('plugins.updated', 'plugins', {
              reason: 'views.page.moved',
            });
          }
          finishPost(200, out);
          return true;
        }
        if (act === 'delete') {
          const out = (await be.deleteInstance(
            {...body, instance_id: iid},
            sig,
          )) as Rec;
          if (body['force_close'] === true) {
            await dsCommit(upstreamBase, [{DeleteNode: {id: iid}}]);
          }
          bump('view.instance.deleted', iid, {instance_id: iid});
          bridge.emitEvent('plugins.updated', 'plugins', {
            reason: 'views.page.deleted',
          });
          finishPost(200, out);
          return true;
        }
      }

      // --- Overlays ---
      const qObj: Rec = Object.fromEntries(url.searchParams.entries());
      if (typeof qObj['limit'] === 'string' && qObj['limit'] !== '') {
        qObj['limit'] = Number(qObj['limit']);
      }
      if (typeof qObj['starred_only'] === 'string') {
        qObj['starred_only'] = isTruthyParam(qObj['starred_only']);
      }
      if (typeof qObj['include_trashed'] === 'string') {
        qObj['include_trashed'] = isTruthyParam(qObj['include_trashed']);
      }
      if (sub === 'annotations' && method === 'GET') {
        sendList(
          req,
          res,
          caller,
          `ann:${url.search}`,
          await be.listAnnotations(qObj, sig),
        );
        return true;
      }
      if (sub === 'annotations' && method === 'POST') {
        const o = (await be.saveAnnotation(body, sig)) as Rec;
        bump('view.overlay.saved', 'ann', {});
        finishPost(200, o);
        return true;
      }
      const annD = /^annotations\/([^/]+)\/delete$/.exec(sub);
      if (annD && method === 'POST') {
        const o = (await be.deleteAnnotation(
          {...body, annotation_id: decodeURIComponent(annD[1]!)},
          sig,
        )) as Rec;
        bump('view.overlay.deleted', 'ann', {});
        finishPost(200, o);
        return true;
      }

      if (sub === 'saved-filters' && method === 'GET') {
        sendList(
          req,
          res,
          caller,
          `sf:${url.search}`,
          await be.listSavedFilters(qObj, sig),
        );
        return true;
      }
      if (sub === 'saved-filters' && method === 'POST') {
        const o = (await be.saveSavedFilter(body, sig)) as Rec;
        bump('view.overlay.saved', 'sf', {});
        finishPost(200, o);
        return true;
      }
      const sfD = /^saved-filters\/([^/]+)\/delete$/.exec(sub);
      if (sfD && method === 'POST') {
        const o = (await be.deleteSavedFilter(
          {...body, filter_id: decodeURIComponent(sfD[1]!)},
          sig,
        )) as Rec;
        bump('view.overlay.deleted', 'sf', {});
        finishPost(200, o);
        return true;
      }

      if (sub === 'records' && method === 'GET') {
        sendList(
          req,
          res,
          caller,
          `rec:${url.search}`,
          await be.listRecords(qObj, sig),
        );
        return true;
      }
      if (sub === 'records' && method === 'POST') {
        const o = (await be.saveRecord(body, sig)) as Rec;
        bump('view.overlay.saved', 'rec', {});
        finishPost(200, o);
        return true;
      }
      const recD = /^records\/([^/]+)\/delete$/.exec(sub);
      if (recD && method === 'POST') {
        const o = (await be.deleteRecord(
          {...body, record_id: decodeURIComponent(recD[1]!)},
          sig,
        )) as Rec;
        bump('view.overlay.deleted', 'rec', {});
        finishPost(200, o);
        return true;
      }

      if (sub === 'rollups' && method === 'GET') {
        sendList(
          req,
          res,
          caller,
          `rol:${url.search}`,
          await be.listRollups(qObj, sig),
        );
        return true;
      }
      if (sub === 'rollups' && method === 'POST') {
        const cid = asStr(body['class_id']);
        const id = `vrol_${randomUUID().replace(/-/g, '').slice(0, 12)}`;
        const now = Date.now();
        const rb: Rec = {
          id,
          class_id: cid,
          name: asStr(body['name']),
          grain: asStr(body['grain']),
          source_query: body['source_query'] ?? {},
          rows: [],
          row_count: 0,
          lifecycle: 'active',
          computed_at_ms: now,
        };
        await dsCommit(upstreamBase, [
          {
            PutNode: {
              id,
              tags: ['view_rollup', `view:class:${cid}`, 'status:active'],
              body: rb,
            },
          },
        ]);
        bump('view.overlay.saved', id, {class_id: cid});
        finishPost(200, {
          created: true,
          record: {
            node_version: 1,
            owner: caller,
            updated_at_ms: now,
            rollup: rb,
          },
        });
        return true;
      }

      // --- Triggers ---
      const serTrg = (t: TriggerRec): Rec => ({
        trigger_id: t.trigger_id,
        class_id: t.class_id,
        name: t.name,
        every_secs: t.every_secs,
        cmd: t.cmd,
        budget: t.budget,
        ...(t.source_uri ? {source_uri: t.source_uri} : {}),
        sleeping: t.sleeping,
        sleep_reason: t.sleep_reason,
        attachment_count: t.attachments.size,
        active_attachments: t.attachments.size,
        created_at_ms: t.created_at_ms,
      });
      if (sub === 'triggers' && method === 'GET') {
        const cf = url.searchParams.get('class_id');
        const list = [...triggers.values()]
          .filter((t) => !cf || t.class_id === cf)
          .map(serTrg);
        sendList(req, res, caller, `trg:${url.search}`, {
          triggers: list,
          truncated: false,
        });
        return true;
      }
      if (sub === 'triggers' && method === 'POST') {
        const cid = asStr(body['class_id']);
        const det = (await be.getClass(cid, {}, sig)) as Rec;
        const c = (det['record'] as Rec)['class'] as Rec;
        if (c['tainted'] === true || c['ring'] === 'ring3b') {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_TAINT_BLOCKED',
            error: 'tainted class cannot own triggers',
          });
          return true;
        }
        const tr: TriggerRec = {
          trigger_id: `vtrg_${randomUUID().replace(/-/g, '').slice(0, 12)}`,
          class_id: asStr(c['id']),
          name: asStr(body['name']),
          every_secs: Number(body['every_secs'] ?? 60),
          cmd: asStr(body['cmd']),
          budget: isRec(body['budget']) ? body['budget'] : {},
          ...(asStr(body['source_uri'])
            ? {source_uri: asStr(body['source_uri'])}
            : {}),
          sleeping: true,
          sleep_reason: 'idle_no_attachments',
          attachments: new Set(),
          created_at_ms: Date.now(),
        };
        triggers.set(tr.trigger_id, tr);
        bump('view.trigger.saved', tr.trigger_id, {class_id: tr.class_id});
        finishPost(200, {created: true, trigger: serTrg(tr), item: serTrg(tr)});
        return true;
      }
      if (sub === 'triggers/presence' && method === 'POST') {
        const iid = asStr(body['instance_id']);
        const clientId = asStr(body['client_id']) || 'default';
        const subscribed = body['subscribed'] === true;
        const n = iid ? await dsReadNode(upstreamBase, iid) : null;
        const cid =
          n && isRec(n['body'])
            ? asStr(n['body']['class_id'])
            : asStr(body['class_id']);
        const key = `${iid}:${clientId}`;
        const woke: string[] = [];
        const slept: string[] = [];
        for (const tr of triggers.values()) {
          if (cid && tr.class_id !== cid) continue;
          if (subscribed) {
            tr.attachments.add(key);
            if (tr.sleeping) {
              tr.sleeping = false;
              tr.sleep_reason = null;
              woke.push(tr.trigger_id);
            }
          } else {
            tr.attachments.delete(key);
            if (!tr.sleeping && tr.attachments.size === 0) {
              tr.sleeping = true;
              tr.sleep_reason = 'idle_no_attachments';
              slept.push(tr.trigger_id);
            }
          }
        }
        finishPost(200, {
          ok: true,
          woke_trigger_ids: woke,
          slept_trigger_ids: slept,
        });
        return true;
      }
      const trgD = /^triggers\/([^/]+)\/delete$/.exec(sub);
      if (trgD && method === 'POST') {
        const tid = decodeURIComponent(trgD[1]!);
        triggers.delete(tid);
        bump('view.trigger.deleted', tid, {});
        finishPost(200, {ok: true, deleted: true, trigger_id: tid});
        return true;
      }

      // --- Render ---
      if (sub === 'render' && method === 'GET') {
        const cid = url.searchParams.get('class_id') ?? '';
        const iid = url.searchParams.get('instance_id') ?? '';
        const vRaw = url.searchParams.get('version');
        const mode = url.searchParams.get('mode') ?? 'widget';
        const forceTaint = isTruthyParam(url.searchParams.get('tainted'));
        if (iid) {
          const ow = ownerByInst.get(iid);
          if (ow && ow !== caller) {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_FORBIDDEN',
              error: `instance '${iid}' belongs to another principal`,
            });
            return true;
          }
        }
        let params: Rec = {};
        const pRaw = url.searchParams.get('params');
        if (pRaw) {
          try {
            const parsed = JSON.parse(pRaw);
            if (isRec(parsed)) params = parsed;
          } catch {
            /* ignore */
          }
        }
        const proj = await getProjected();
        let pe = cid ? proj.get(cid) : undefined;
        if (!pe && iid) {
          const n = await dsReadNode(upstreamBase, iid);
          if (n && isRec(n['body'])) {
            pe = proj.get(asStr(n['body']['class_id']));
          }
        }
        if (pe) {
          const c = pe.record['class'] as Rec;
          const spec = c['spec'] as Rec;
          if (c['paradigm'] === 'imp.frame@1') {
            if (forceTaint) {
              sendNoStore(res, 403, {
                ok: false,
                code: 'E_TAINT_BLOCKED',
                error: 'tainted frame forbidden',
              });
              return true;
            }
            const entry = asStr(spec['entry']);
            const cf = readConfinedFile(pe.frameRoot ?? uiDir, entry);
            if (!cf.ok) {
              sendNoStore(res, 403, {
                ok: false,
                code: 'E_UNSAFE_PATH',
                error: cf.error,
              });
              return true;
            }
            sendNoStore(res, 200, {
              paradigm: 'imp.frame@1',
              spec_sha256: c['spec_sha256'],
              version: 1,
              tainted: false,
              frozen: false,
              protocol: 'imp',
              title: c['title'],
              src_module: cf.text,
            });
            return true;
          }
          if (c['id'] === 'flywheel.flywheel') {
            sendNoStore(
              res,
              200,
              await renderFlywheel(
                pe.record,
                spec,
                forceTaint,
                params,
                mode,
                sig,
              ),
            );
            return true;
          }
          if (c['paradigm'] === 'imp.view@1') {
            sendNoStore(
              res,
              200,
              await compileSpecViaBackend(
                pe.record,
                spec,
                forceTaint,
                mode,
                sig,
              ),
            );
            return true;
          }
          sendNoStore(res, 200, {
            paradigm: c['paradigm'],
            spec_sha256: c['spec_sha256'],
            version: 1,
            tainted: false,
            frozen: false,
            page: c['page'],
          });
          return true;
        }
        const ren = (await be.renderView(
          {
            ...(cid ? {class_id: cid} : {}),
            ...(iid ? {instance_id: iid} : {}),
            ...(vRaw !== null && vRaw !== '' ? {version: Number(vRaw)} : {}),
            mode,
          },
          sig,
        )) as Rec;
        const det = cid
          ? ((await be.getClass(cid, {}, sig).catch(() => null)) as Rec | null)
          : null;
        const activeSpec =
          det && isRec(det['active_spec']) ? det['active_spec'] : null;
        if (ren['paradigm'] === 'imp.frame@1') {
          if (forceTaint || ren['tainted'] === true) {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_TAINT_BLOCKED',
              error: 'tainted frame forbidden',
            });
            return true;
          }
          const entry = asStr(activeSpec?.['entry'] ?? ren['src_url']);
          if (entry && !ren['src_module'] && !entry.startsWith('/')) {
            const cf = readConfinedFile(uiDir, entry);
            if (!cf.ok) {
              sendNoStore(res, 403, {
                ok: false,
                code: 'E_UNSAFE_PATH',
                error: cf.error,
              });
              return true;
            }
            delete ren['src_url'];
            ren['src_module'] = cf.text;
          }
        } else if (
          ren['paradigm'] === 'imp.markdown@1' &&
          activeSpec &&
          asStr(activeSpec['path'])
        ) {
          const cf = readConfinedFile(uiDir, asStr(activeSpec['path']));
          if (!cf.ok) {
            sendNoStore(res, 403, {
              ok: false,
              code: 'E_UNSAFE_PATH',
              error: cf.error,
            });
            return true;
          }
          ren['markdown'] = cf.text;
        } else if (
          ren['paradigm'] === 'imp.view@1' &&
          det &&
          isFlywheelSpec(activeSpec)
        ) {
          sendNoStore(
            res,
            200,
            await renderFlywheel(
              det['record'] as Rec,
              activeSpec!,
              forceTaint || ren['tainted'] === true,
              params,
              mode,
              sig,
            ),
          );
          return true;
        } else if (ren['paradigm'] === 'imp.view@1' && forceTaint && det) {
          sendNoStore(
            res,
            200,
            await compileSpecViaBackend(
              det['record'] as Rec,
              activeSpec ?? {},
              true,
              mode,
              sig,
            ),
          );
          return true;
        }
        sendNoStore(res, 200, ren);
        return true;
      }

      // --- Action ---
      if (sub === 'action' && method === 'POST') {
        const cid = asStr(body['class_id']);
        const proj = await getProjected();
        const pe = proj.get(cid);
        const det = pe
          ? null
          : ((await be.getClass(cid, {}, sig).catch(() => null)) as Rec | null);
        if (!pe && !det) {
          sendNoStore(res, 404, {
            ok: false,
            code: 'E_NOT_FOUND',
            error: `view class '${cid}' not found`,
          });
          return true;
        }
        const cls = (
          pe ? pe.record['class'] : (det!['record'] as Rec)['class']
        ) as Rec;
        const door = asStr(body['door']) || 'two-way';
        if (
          (body['tainted'] === true || cls['tainted'] === true) &&
          door !== 'read'
        ) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_TAINT_BLOCKED',
            error: 'tainted view cannot run mutating action',
          });
          return true;
        }
        if (door === 'one-way' && body['offline'] === true) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_OFFLINE_ONE_WAY',
            error: 'one-way action blocked offline',
          });
          return true;
        }
        if (door === 'one-way' && body['confirmed'] !== true) {
          sendNoStore(res, 403, {
            ok: false,
            code: 'E_CAPABILITY_DENIED',
            error: 'one-way action requires confirmed=true',
          });
          return true;
        }
        const actMethod = asStr(body['method']);
        const args = isRec(body['args']) ? body['args'] : {};
        const tm = /^flywheel\.triage\.(accept|defer|reject|reopen)$/.exec(
          actMethod,
        );
        if (tm) {
          const bid = asStr(args['binding_id']);
          const node = bid ? await dsReadNode(upstreamBase, bid) : null;
          if (!node || !isRec(node['body'])) {
            sendNoStore(res, 404, {
              ok: false,
              code: 'E_NOT_FOUND',
              error: `binding '${bid}' not found`,
            });
            return true;
          }
          const curRev = asStr(node['body']['revision_fingerprint']);
          const expRev = asStr(args['expected_revision']);
          if (curRev && expRev && expRev !== curRev) {
            sendNoStore(res, 409, {
              ok: false,
              code: 'revision_conflict',
              error: `expected ${curRev}, got ${expRev}`,
            });
            return true;
          }
          const nextState =
            tm[1] === 'accept'
              ? 'accepted'
              : tm[1] === 'defer'
                ? 'deferred'
                : tm[1] === 'reject'
                  ? 'rejected'
                  : 'pending';
          const nextTags = [
            ...(Array.isArray(node['tags']) ? node['tags'] : []).filter(
              (t): t is string =>
                typeof t === 'string' && !t.startsWith('triage:'),
            ),
            `triage:${nextState}`,
          ];
          const nextBody = {
            ...node['body'],
            triage_state: {state: nextState},
            updated_at_ms: Date.now(),
          };
          await dsCommit(upstreamBase, [
            {PutNode: {id: bid, tags: nextTags, body: nextBody}},
          ]);
          bump('flywheel.triage.updated', bid, {
            binding_id: bid,
            state: nextState,
          });
          finishPost(200, {
            ok: true,
            state: {binding_id: bid, triage_state: nextState},
          });
          return true;
        }
        finishPost(200, {ok: true, state: {method: actMethod}});
        return true;
      }

      sendNoStore(res, 404, {
        ok: false,
        code: 'E_NOT_FOUND',
        error: `unknown /api/views route: ${method} ${p}`,
      });
      return true;
    } catch (err) {
      const e = err as {code?: string; status?: number; message?: string};
      const code = e.code || 'E_INTERNAL';
      const status =
        typeof e.status === 'number'
          ? e.status
          : code === 'E_NOT_FOUND'
            ? 404
            : code === 'E_VERSION_CONFLICT'
              ? 409
              : 400;
      sendNoStore(res, status, {
        ok: false,
        code,
        error: e.message || String(err),
      });
      return true;
    }
  };

  const proxy = await startPluginOverlayProxy({
    upstreamBase,
    plugins: overlayPlugins,
    includePromotedViewPages: viewsEnabled,
    transformHtml: (html, _pathname, url) => {
      let out = stripStaticShellMeta(html);
      if (
        viewsEnabled &&
        url.searchParams.get('view') === 'views' &&
        typeof viewsSpec.entry['entryUrl'] === 'string'
      ) {
        out = out.replace(
          '</head>',
          `<link rel="modulepreload" href="${viewsSpec.entry['entryUrl']}">\n</head>`,
        );
      }
      return out;
    },
    transformManifest: (doc: MvpManifestDoc, req: IncomingMessage) => {
      const caller = callerOf(req);
      const composed = composeMvpPlugins(doc, {
        disabled: new Set([...doc.disabled, ...bridge.disabledPlugins]),
      });
      const ve = composed.enabled.find((e) => e['name'] === 'views');
      if (ve && Array.isArray(ve['pages'])) {
        ve['pages'] = ve['pages'].filter((pg) => {
          if (!isRec(pg)) return true;
          const ow = pageSlugOwner.get(asStr(pg['id']));
          return !ow || ow === caller;
        });
      }
      return composed;
    },
    onRequest: async (req, res, url) => {
      if (await handleViews(req, res, url)) return true;
      return bridge.handleRequest(req, res, url);
    },
  });

  return {
    url: proxy.url,
    close: async () => {
      bridge.close();
      await proxy.close();
    },
  };
}
