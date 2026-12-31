// Shared `StaticUiHost` plugin-manifest (`--ui-dir` `mvp_plugins.json`),
// async process/temp-dir teardown, and optional first-party plugin overlay
// helpers for headless Chrome CDP suites.
//
// Keeps OSS `oss_embedded_plugin_ui_assets()` untouched while letting CDP
// suites:
//   1. Stage sandboxed Ring 2 / Ring 3b plugins and `user-assets/` into a
//      `StaticUiHost` `--ui-dir` alongside a validated `mvp_plugins.json`.
//   2. Overlay optional repo-built packages (`packages/views`, `packages/diff`)
//      in front of a real `imp serve ui` + colocated Store (matching the
//      `settings_instant_theme_cdp.test.ts` proxy pattern) so suites whose
//      subject is `views`/`diff` exercise real compiled UI bundles and real
//      Direct-Store `/stores/default/api/v1/*` persistence.

import assert from 'node:assert/strict';
import type {ChildProcess} from 'node:child_process';
import {execFileSync} from 'node:child_process';
import {createHash, randomUUID} from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import {rm} from 'node:fs/promises';
import type {
  Server as HttpServer,
  IncomingMessage,
  ServerResponse,
} from 'node:http';
import {
  createServer as createHttpServer,
  request as httpRequest,
} from 'node:http';
import {dirname, extname, join, relative, resolve, sep} from 'node:path';

import {
  dsCommit,
  dsRead,
  dsReadNode,
  dsSampleSettingsSections,
  dsSeedTask,
} from './direct_store_seed.ts';

/** Wire shape of a `/api/mvp/plugins` JSON manifest. */
export interface MvpManifestDoc extends Record<string, unknown> {
  enabled: Array<Record<string, unknown>>;
  disabled: string[];
}

/** Optional repo-built plugin package served by `startPluginOverlayProxy`. */
export interface OverlayPluginSpec {
  readonly name: string;
  readonly sha16: string;
  readonly rootDir: string;
  readonly entry: Record<string, unknown>;
}

/** Options for `startPluginOverlayProxy`. */
export interface PluginOverlayProxyOptions {
  readonly upstreamBase: string;
  readonly plugins?: readonly OverlayPluginSpec[];
  readonly transformManifest?: (
    manifest: MvpManifestDoc,
    req: IncomingMessage,
  ) => Promise<MvpManifestDoc> | MvpManifestDoc;
  readonly transformHtml?: (
    html: string,
    pathname: string,
    url: URL,
  ) => Promise<string> | string;
  readonly onRequest?: (
    req: IncomingMessage,
    res: ServerResponse,
    url: URL,
  ) => Promise<boolean> | boolean;
  readonly includePromotedViewPages?: boolean;
}

/** Handle returned by `startPluginOverlayProxy`. */
export interface PluginOverlayProxy {
  readonly server: HttpServer;
  readonly url: string;
  readonly close: () => Promise<void>;
}

/** Input for seeding a Direct-Store `view_class` node. */
export interface SeedViewClassInput {
  readonly slug: string;
  readonly id?: string;
  readonly title: string;
  readonly description?: string;
  readonly icon?: string;
  readonly origin?: 'builtin' | 'plugin' | 'user' | 'workspace_repo';
  readonly plugin?: string;
  readonly paradigm?: string;
  readonly spec: Record<string, unknown>;
  readonly capabilities?: Record<string, unknown>;
  readonly supported_surfaces?: readonly string[];
  readonly ring?: string;
  readonly trust?: string;
  readonly tainted?: boolean;
  readonly lifecycle?: string;
  readonly page?: Record<string, unknown>;
  readonly params_schema?: Record<string, unknown>;
  readonly data_ownership?: Record<string, unknown>;
}

/** Input for seeding a Direct-Store `view_instance` node. */
export interface SeedViewInstanceInput {
  readonly id?: string;
  readonly class_id: string;
  readonly workbench_id?: string;
  readonly surface?: string;
  readonly page_slug?: string;
  readonly page_nav?: 'primary' | 'actions' | 'none';
  readonly order?: number;
  readonly size_slot?: string;
  readonly pinned?: boolean;
  readonly title_override?: string;
  readonly lifecycle?: string;
  readonly param_values?: Record<string, unknown>;
  readonly filter_state?: Record<string, unknown>;
}

/** Direct-Store `view_instance` record wrapper. */
export interface SeededViewInstanceRecord {
  readonly node_version: number;
  readonly instance: {
    readonly id: string;
    readonly class_id: string;
    readonly surface: string;
    readonly lifecycle: string;
    readonly title_override?: string;
    readonly placement: {
      readonly workbench_id: string;
      readonly page_slug?: string;
      readonly page_nav?: string;
      readonly order: number;
      readonly pinned?: boolean;
    };
  } & Record<string, unknown>;
}

const MIME_BY_EXT: Readonly<Record<string, string>> = Object.freeze({
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.txt': 'text/plain; charset=utf-8',
});

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function sha256Hex(val: unknown): string {
  return createHash('sha256').update(JSON.stringify(val), 'utf8').digest('hex');
}

function escapeInlineJson(json: string): string {
  return json
    .replace(/</g, '\\u003c')
    .replace(/>/g, '\\u003e')
    .replace(/&/g, '\\u0026')
    .replace(/\u2028/g, '\\u2028')
    .replace(/\u2029/g, '\\u2029');
}

/** Stops a child process cleanly with SIGTERM, 3s SIGKILL escalation, and a bounded 5s exit wait. */
export async function stopProcAndWait(
  proc: ChildProcess | null | undefined,
): Promise<void> {
  if (!proc || proc.exitCode !== null || proc.signalCode !== null) return;
  await new Promise<void>((done) => {
    let settled = false;
    const finish = (): void => {
      if (settled) return;
      settled = true;
      clearTimeout(killTimer);
      clearTimeout(capTimer);
      done();
    };
    const killTimer = setTimeout(() => {
      if (proc.exitCode === null && proc.signalCode === null) {
        try {
          proc.kill('SIGKILL');
        } catch {
          /* already exited */
        }
      }
    }, 3_000);
    const capTimer = setTimeout(finish, 5_000);
    killTimer.unref();
    capTimer.unref();
    proc.once('exit', finish);
    try {
      proc.kill('SIGTERM');
    } catch {
      finish();
    }
  });
}

/** Removes a directory recursively using async `fs/promises` `rm` to avoid Node 22 `ENOTEMPTY` races. */
export async function rmDirAsync(
  dir: string | null | undefined,
): Promise<void> {
  if (!dir) return;
  await rm(dir, {
    recursive: true,
    force: true,
    maxRetries: 10,
    retryDelay: 100,
  });
}

/** Writes relative asset files beneath `join(uiDir, prefix)` for `StaticUiHost --ui-dir`. */
export function stageUiDirAssets(
  uiDir: string,
  prefix: string,
  files: Readonly<Record<string, string | Buffer>>,
): void {
  for (const [rel, content] of Object.entries(files)) {
    const dest = join(uiDir, prefix, rel);
    mkdirSync(dirname(dest), {recursive: true});
    writeFileSync(dest, content);
  }
}

/** Fetches and parses `GET /api/mvp/plugins` from a running `StaticUiHost`. */
export async function readMvpPlugins(baseUrl: string): Promise<MvpManifestDoc> {
  const res = await fetch(`${baseUrl}/api/mvp/plugins`, {
    headers: {Accept: 'application/json'},
  });
  const text = await res.text();
  assert.ok(res.ok, `GET /api/mvp/plugins failed (${res.status}): ${text}`);
  const parsed = JSON.parse(text) as MvpManifestDoc;
  return {
    ...parsed,
    enabled: Array.isArray(parsed.enabled) ? parsed.enabled : [],
    disabled: Array.isArray(parsed.disabled) ? parsed.disabled : [],
  };
}

/** Builds a derived `mvp_plugins.json` with `extraEntries` appended and `disabledNames` moved to `disabled`. */
export function composeMvpPlugins(
  base: MvpManifestDoc,
  opts: {
    readonly extraEntries?: ReadonlyArray<Record<string, unknown>>;
    readonly disabled?: ReadonlySet<string>;
  } = {},
): MvpManifestDoc {
  const disabled = new Set<string>(opts.disabled ?? base.disabled);
  const all = [...base.enabled, ...(opts.extraEntries ?? [])];
  const enabled: Array<Record<string, unknown>> = [];
  const seen = new Set<string>();
  for (const entry of all) {
    const name = typeof entry['name'] === 'string' ? entry['name'] : '';
    if (!name || disabled.has(name) || seen.has(name)) continue;
    seen.add(name);
    enabled.push(entry);
  }
  return {
    ...base,
    enabled,
    disabled: [...disabled].sort(),
  };
}

/** Atomically writes `mvp_plugins.json` into a `StaticUiHost --ui-dir`. */
export function writeUiDirMvpPlugins(
  uiDir: string,
  manifest: MvpManifestDoc,
): void {
  mkdirSync(uiDir, {recursive: true});
  const dest = join(uiDir, 'mvp_plugins.json');
  const tmp = join(uiDir, `.mvp_plugins.${randomUUID().slice(0, 8)}.tmp`);
  writeFileSync(tmp, JSON.stringify(manifest), 'utf8');
  renameSync(tmp, dest);
}

function snakeToCamelKey(k: string): string {
  return k.replace(/_([a-z])/g, (_, ch: string) => ch.toUpperCase());
}

function camelKeys(val: unknown): unknown {
  if (Array.isArray(val)) return val.map(camelKeys);
  if (!isRecord(val)) return val;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(val)) {
    out[snakeToCamelKey(k)] =
      k === 'param_defaults' || (k === 'params' && !Array.isArray(v))
        ? v
        : camelKeys(v);
  }
  return out;
}

function listPluginAssetRels(rootDir: string): string[] {
  const out: string[] = [];
  const walk = (sub: string): void => {
    const abs = join(rootDir, sub);
    if (!existsSync(abs) || !statSync(abs).isDirectory()) return;
    for (const ent of readdirSync(abs, {withFileTypes: true})) {
      if (ent.name.startsWith('.') || ent.name === 'tests') continue;
      const rel = `${sub}/${ent.name}`;
      if (ent.isDirectory()) {
        walk(rel);
      } else if (
        /\.(?:js|mjs|css|json|svg|png)$/.test(ent.name) &&
        ent.name !== 'tsconfig.json'
      ) {
        out.push(rel);
      }
    }
  };
  walk('ui');
  walk('assets');
  return out.sort();
}

/** Parses a repo `plugin.toml` into JSON using Python 3's stdlib `tomllib`. */
export function parsePluginToml(tomlPath: string): Record<string, unknown> {
  const raw = execFileSync(
    'python3',
    [
      '-c',
      'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1], encoding="utf-8").read())))',
      tomlPath,
    ],
    {encoding: 'utf8'},
  );
  return JSON.parse(raw) as Record<string, unknown>;
}

/** Builds a canonical `mvp_plugins.json` entry and `OverlayPluginSpec` from a repo `plugin.toml`. */
export function buildFirstPartyPluginSpec(
  repoRoot: string,
  pkgRelDir: string,
  sha16?: string,
): OverlayPluginSpec {
  const rootDir = resolve(repoRoot, pkgRelDir);
  const toml = parsePluginToml(join(rootDir, 'plugin.toml'));
  const name = String(toml['name'] ?? '');
  assert.ok(name, `missing name in ${pkgRelDir}/plugin.toml`);
  const hash =
    sha16 ??
    createHash('sha256')
      .update(`cdp-overlay:${name}`)
      .digest('hex')
      .slice(0, 16);
  const pbase = `/plugin-assets/${name}/${hash}`;
  const ui = isRecord(toml['ui']) ? toml['ui'] : {};
  const entryRel =
    typeof ui['entry'] === 'string' ? ui['entry'] : 'ui/dist/index.js';
  const styles = Array.isArray(ui['styles'])
    ? ui['styles'].filter((s): s is string => typeof s === 'string')
    : [];
  const assetRels = listPluginAssetRels(rootDir);
  const rawPages = Array.isArray(ui['pages']) ? ui['pages'] : [];
  const pages = rawPages.filter(isRecord).map((rp) => {
    const cp = camelKeys(rp) as Record<string, unknown>;
    if (typeof cp['frameEntry'] === 'string') {
      cp['frameUrl'] = `${pbase}/${cp['frameEntry']}`;
      delete cp['frameEntry'];
    }
    if (typeof cp['detailFrameEntry'] === 'string') {
      cp['detailFrameUrl'] = `${pbase}/${cp['detailFrameEntry']}`;
      delete cp['detailFrameEntry'];
    }
    cp['nav'] = cp['nav'] ?? 'primary';
    cp['navOrder'] = typeof cp['navOrder'] === 'number' ? cp['navOrder'] : 500;
    cp['defaultPriority'] =
      typeof cp['defaultPriority'] === 'number' ? cp['defaultPriority'] : 500;
    cp['layout'] = cp['layout'] ?? 'pane';
    cp['params'] = Array.isArray(cp['params']) ? cp['params'] : [];
    cp['filterParams'] = Array.isArray(cp['filterParams'])
      ? cp['filterParams']
      : [];
    cp['keepInactiveFilters'] = cp['keepInactiveFilters'] === true;
    cp['omnibox'] = cp['omnibox'] !== false;
    cp['focus'] = cp['focus'] !== false;
    cp['search'] = isRecord(cp['search']) ? cp['search'] : {enabled: false};
    if (Array.isArray(cp['auxViews'])) {
      cp['auxViews'] = cp['auxViews'].filter(isRecord).map((av) => ({
        ...av,
        sizeSlot: av['sizeSlot'] ?? 'sm',
        maxRows: typeof av['maxRows'] === 'number' ? av['maxRows'] : 5,
        ...(typeof av['specRef'] === 'string'
          ? {specUrl: `${pbase}/${av['specRef']}`}
          : {}),
      }));
    }
    return cp;
  });
  const caps =
    isRecord(toml['capabilities']) &&
    Array.isArray(toml['capabilities']['allow'])
      ? toml['capabilities']['allow']
      : [];
  const entry: Record<string, unknown> = {
    name,
    sha16: hash,
    trust: 'first-party',
    ring: 'ring1a',
    entryUrl: `${pbase}/${entryRel}`,
    styleUrls: styles.map((s) => `${pbase}/${s}`),
    assetUrls: assetRels.map((r) => `${pbase}/${r}`),
    omnibox: isRecord(ui['omnibox']) ? ui['omnibox'] : {enabled: true},
    blocks: Array.isArray(ui['blocks']) ? ui['blocks'] : [],
    ...(Array.isArray(ui['layouts']) && ui['layouts'].length > 0
      ? {layouts: ui['layouts']}
      : {}),
    ...(pages.length > 0 ? {pages} : {}),
    ...(Array.isArray(ui['shortcuts']) && ui['shortcuts'].length > 0
      ? {shortcuts: ui['shortcuts']}
      : {}),
    ...(caps.length > 0 ? {capabilities: caps} : {}),
  };
  return {name, sha16: hash, rootDir, entry};
}

/** Seeds a canonical `view_class` node (plus initial `view_revision`) into Direct-Store. */
export async function dsSeedViewClass(
  baseUrl: string,
  input: SeedViewClassInput,
): Promise<{id: string; record: Record<string, unknown>}> {
  const id = input.id ?? `vc_${input.slug}`;
  const now = Date.now();
  const sha = sha256Hex(input.spec);
  const caps = input.capabilities ?? {capabilities: ['ui.read']};
  const ownership = input.data_ownership ?? {shared_reads: []};
  const lifecycle = input.lifecycle ?? 'active';
  const clsBody: Record<string, unknown> = {
    id,
    slug: input.slug,
    title: input.title,
    description: input.description ?? '',
    icon: input.icon ?? 'eye',
    origin: input.origin ?? 'user',
    ...(input.plugin !== undefined ? {plugin: input.plugin} : {}),
    paradigm: input.paradigm ?? 'imp.view@1',
    class_version: 1,
    lkg_version: 1,
    spec: input.spec,
    spec_sha256: sha,
    params_schema: input.params_schema ?? {},
    capabilities: caps,
    granted_manifest: caps,
    data_ownership: ownership,
    ...(input.page ? {page: input.page} : {}),
    supported_surfaces: input.supported_surfaces ?? ['grid', 'pane', 'page'],
    default_size_slot: 'md',
    ring: input.ring ?? 'ring3a',
    trust: input.trust ?? 'sandboxed',
    tainted: input.tainted === true,
    lifecycle,
    updated_at_ms: now,
  };
  const revId = `vrev_${id}_v1`;
  const existing = await dsReadNode(baseUrl, id);
  const expected =
    typeof existing?.['version'] === 'number' ? existing['version'] : 0;
  await dsCommit(
    baseUrl,
    [
      {
        PutNode: {
          id,
          tags: [
            'view_class',
            `view:slug:${input.slug}`,
            `status:${lifecycle}`,
          ],
          body: clsBody,
        },
      },
      {
        PutNode: {
          id: revId,
          tags: ['view_revision', `view:class:${id}`],
          body: {
            id: revId,
            class_id: id,
            slug: input.slug,
            version: 1,
            paradigm: clsBody['paradigm'],
            spec: input.spec,
            spec_sha256: sha,
            params_schema: clsBody['params_schema'],
            capabilities: caps,
            data_ownership: ownership,
            staged: false,
            created_by: 'human:owner',
            created_at_ms: now,
          },
        },
      },
      {PutEdge: {src: revId, dst: `node:${id}`, kind: 'revision_of'}},
      {
        EmitEvent: {
          kind: 'view.class.saved',
          target: id,
          payload: {class_id: id, slug: input.slug},
        },
      },
    ],
    {preconditions: [{NodeVersion: {id, expected}}]},
  );
  return {
    id,
    record: {
      node_version: expected + 1,
      owner: 'human:owner',
      updated_at_ms: now,
      class: clsBody,
    },
  };
}

/** Seeds a canonical `view_instance` node into Direct-Store. */
export async function dsSeedViewInstance(
  baseUrl: string,
  input: SeedViewInstanceInput,
): Promise<SeededViewInstanceRecord> {
  const id = input.id ?? `vi_${randomUUID().replace(/-/g, '').slice(0, 12)}`;
  const now = Date.now();
  const lifecycle = input.lifecycle ?? 'active';
  const wb = input.workbench_id ?? 'default';
  const body = {
    id,
    class_id: input.class_id,
    upgrade_policy: 'follow_latest',
    surface: input.surface ?? 'grid',
    placement: {
      workbench_id: wb,
      ...(input.page_slug ? {page_slug: input.page_slug} : {}),
      ...(input.page_nav ? {page_nav: input.page_nav} : {}),
      order: input.order ?? 0,
      size_slot: input.size_slot ?? 'md',
      pinned: input.pinned === true,
    },
    param_values: input.param_values ?? {},
    filter_state: input.filter_state ?? {},
    ...(input.title_override ? {title_override: input.title_override} : {}),
    lifecycle,
    updated_at_ms: now,
  };
  await dsCommit(baseUrl, [
    {
      PutNode: {
        id,
        tags: [
          'view_instance',
          `view:class:${input.class_id}`,
          `view:workbench:${wb}`,
          `status:${lifecycle}`,
        ],
        body,
      },
    },
    {PutEdge: {src: id, dst: `node:${input.class_id}`, kind: 'instance_of'}},
    {
      EmitEvent: {
        kind: 'view.instance.created',
        target: id,
        payload: {
          instance_id: id,
          class_id: input.class_id,
          surface: body.surface,
        },
      },
    },
  ]);
  return {node_version: 1, instance: body};
}

/** Lists `view_instance` records from Direct-Store (excluding closed unless `includeClosed` is true). */
export async function dsListViewInstances(
  baseUrl: string,
  includeClosed = false,
): Promise<SeededViewInstanceRecord[]> {
  const res = await dsRead<{Nodes?: Array<Record<string, unknown>>}>(baseUrl, {
    Nodes: {tags: ['view_instance'], limit: 500},
  });
  const out: SeededViewInstanceRecord[] = [];
  for (const n of res.Nodes ?? []) {
    if (!isRecord(n['body'])) continue;
    const inst = n['body'] as SeededViewInstanceRecord['instance'];
    if (
      !includeClosed &&
      (inst.lifecycle === 'closed' || inst.lifecycle === 'soft_closed')
    ) {
      continue;
    }
    out.push({
      node_version: typeof n['version'] === 'number' ? n['version'] : 1,
      instance: inst,
    });
  }
  return out;
}

/** Seeds projected built-in/plugin `[[ui.pages]]` `view_class` nodes into Direct-Store for `views.catalog`. */
export async function dsSeedProjectedPageViews(
  baseUrl: string,
  manifest: MvpManifestDoc,
): Promise<void> {
  for (const plug of manifest.enabled) {
    const plugin = typeof plug['name'] === 'string' ? plug['name'] : '';
    const pages = Array.isArray(plug['pages']) ? plug['pages'] : [];
    const ring = typeof plug['ring'] === 'string' ? plug['ring'] : 'ring1a';
    const trust =
      typeof plug['trust'] === 'string' ? plug['trust'] : 'first-party';
    for (const p of pages) {
      if (!isRecord(p)) continue;
      const pid = typeof p['id'] === 'string' ? p['id'] : '';
      if (!pid || pid.startsWith('v_')) continue;
      const cid = `${plugin}.${pid}`;
      const isFw = cid === 'flywheel.flywheel';
      const auxViews = Array.isArray(p['auxViews'])
        ? p['auxViews'].filter(isRecord).map((av) => ({
            id: av['id'],
            ...(av['title'] !== undefined ? {title: av['title']} : {}),
            ...(av['description'] !== undefined
              ? {description: av['description']}
              : {}),
            contexts: av['contexts'] ?? [],
            paradigm: av['paradigm'],
            ...(av['block'] !== undefined ? {block: av['block']} : {}),
            ...(av['specRef'] !== undefined ? {spec_ref: av['specRef']} : {}),
            ...(av['specUrl'] !== undefined ? {spec_url: av['specUrl']} : {}),
            size_slot: av['sizeSlot'] ?? 'sm',
            max_rows: av['maxRows'] ?? 5,
            ...(av['tainted'] === true ? {tainted: true} : {}),
          }))
        : undefined;
      await dsSeedViewClass(baseUrl, {
        id: cid,
        slug: cid,
        title: typeof p['title'] === 'string' ? p['title'] : pid,
        description:
          typeof p['description'] === 'string' ? p['description'] : '',
        icon: typeof p['icon'] === 'string' ? p['icon'] : 'eye',
        origin: isFw || trust !== 'first-party' ? 'plugin' : 'builtin',
        plugin,
        paradigm: isFw
          ? 'imp.view@1'
          : p['mode'] === 'frame'
            ? 'imp.frame@1'
            : 'imp.module@1',
        spec: {page_id: pid, plugin},
        ring,
        trust,
        supported_surfaces: ['page'],
        page: {
          page_id: pid,
          nav: p['nav'] ?? 'none',
          nav_order: typeof p['navOrder'] === 'number' ? p['navOrder'] : 500,
          ...(typeof p['navWidget'] === 'string'
            ? {nav_widget: p['navWidget']}
            : {}),
          default_priority:
            typeof p['defaultPriority'] === 'number'
              ? p['defaultPriority']
              : 500,
          layout: p['layout'] ?? 'pane',
          ...(typeof p['widget'] === 'string' ? {widget: p['widget']} : {}),
          ...(typeof p['detailWidget'] === 'string'
            ? {detail_widget: p['detailWidget']}
            : {}),
          ...(typeof p['detailTitle'] === 'string'
            ? {detail_title: p['detailTitle']}
            : {}),
          ...(typeof p['detailParam'] === 'string'
            ? {detail_param: p['detailParam']}
            : {}),
          ...(typeof p['frameUrl'] === 'string'
            ? {frame_url: p['frameUrl']}
            : {}),
          ...(Array.isArray(p['params']) ? {params: p['params']} : {}),
          ...(typeof p['slash'] === 'string' ? {slash: p['slash']} : {}),
          ...(auxViews && auxViews.length > 0 ? {aux_views: auxViews} : {}),
        },
      });
    }
  }
}

/** Projects active `surface === 'page'` `view_instance` nodes from Direct-Store into `views.page` manifest entries. */
export async function dsPromotedViewPages(
  baseUrl: string,
): Promise<Array<Record<string, unknown>>> {
  const insts = await dsListViewInstances(baseUrl, false);
  const pages: Array<Record<string, unknown>> = [];
  const seen = new Set<string>();
  for (const rec of insts) {
    const inst = rec.instance;
    if (inst.surface !== 'page') continue;
    const slug =
      typeof inst.placement?.page_slug === 'string'
        ? inst.placement.page_slug.trim()
        : '';
    if (!slug || !slug.startsWith('v_') || seen.has(slug)) continue;
    seen.add(slug);
    const clsNode = await dsReadNode(baseUrl, inst.class_id);
    const cls = isRecord(clsNode?.['body']) ? clsNode['body'] : {};
    if (cls['lifecycle'] === 'deleted' || cls['lifecycle'] === 'trashed') {
      continue;
    }
    const title = (
      inst.title_override?.trim() ||
      (typeof cls['title'] === 'string' ? cls['title'].trim() : '') ||
      slug
    ).slice(0, 48);
    const desc =
      typeof cls['description'] === 'string' && cls['description'].trim()
        ? cls['description'].trim().slice(0, 160)
        : `Open ${title}.`;
    const icon =
      typeof cls['icon'] === 'string' && cls['icon'].trim()
        ? cls['icon'].trim()
        : 'eye';
    const nav = inst.placement.page_nav === 'primary' ? 'primary' : 'none';
    pages.push({
      id: slug,
      title,
      description: desc,
      icon,
      ariaLabel: title,
      nav,
      navOrder:
        600 +
        (typeof inst.placement.order === 'number' ? inst.placement.order : 0),
      defaultPriority: 950,
      mode: 'module',
      layout: 'pane',
      widget: 'views.page',
      params: ['view_id', 'section', 'workbench', 'q'],
      filterParams: ['q'],
      keepInactiveFilters: false,
      unwindParams: ['section'],
      slash: slug,
      omnibox: true,
      focus: true,
      search: {
        enabled: true,
        label: title,
        placeholder: `Search ${title}…`,
        icon,
      },
    });
  }
  return pages;
}

/**
 * Starts a loopback HTTP overlay proxy in front of a real `imp serve ui`
 * `StaticUiHost`, serving optional repo-built plugin bundles, merging them into
 * `/api/mvp/plugins` and inline `#imp-mvp-plugins`, and streaming all other
 * requests (including SSE and `/stores/default/api/v1/*`) straight upstream.
 */
export async function startPluginOverlayProxy(
  opts: PluginOverlayProxyOptions,
): Promise<PluginOverlayProxy> {
  const upstream = new URL(opts.upstreamBase);
  const plugins = opts.plugins ?? [];

  const applyManifest = async (
    raw: MvpManifestDoc,
    req: IncomingMessage,
  ): Promise<MvpManifestDoc> => {
    let doc: MvpManifestDoc = {
      ...raw,
      enabled: raw.enabled.map((e) => ({...e})),
      disabled: [...raw.disabled],
    };
    const disabledSet = new Set(doc.disabled);
    for (const spec of plugins) {
      if (disabledSet.has(spec.name)) continue;
      if (!doc.enabled.some((e) => e['name'] === spec.name)) {
        doc.enabled.push(structuredClone(spec.entry));
      }
    }
    if (opts.includePromotedViewPages) {
      const viewsEntry = doc.enabled.find((e) => e['name'] === 'views');
      if (viewsEntry) {
        const promoted = await dsPromotedViewPages(opts.upstreamBase).catch(
          () => [],
        );
        const basePages = Array.isArray(viewsEntry['pages'])
          ? viewsEntry['pages']
          : [];
        const baseIds = new Set(
          basePages.filter(isRecord).map((p) => String(p['id'] ?? '')),
        );
        viewsEntry['pages'] = [
          ...basePages,
          ...promoted.filter((p) => !baseIds.has(String(p['id']))),
        ];
      }
    }
    if (opts.transformManifest) {
      doc = await opts.transformManifest(doc, req);
    }
    return doc;
  };

  const tryServePluginAsset = (
    pathname: string,
    res: ServerResponse,
  ): boolean => {
    for (const spec of plugins) {
      const pfx = `/plugin-assets/${spec.name}/${spec.sha16}/`;
      if (!pathname.startsWith(pfx)) continue;
      const rel = decodeURIComponent(pathname.slice(pfx.length));
      const abs = resolve(spec.rootDir, rel);
      const inside = relative(spec.rootDir, abs);
      if (
        !inside ||
        inside.startsWith('..') ||
        inside.includes(`${sep}..`) ||
        !existsSync(abs) ||
        !statSync(abs).isFile()
      ) {
        res.writeHead(404, {'content-type': 'application/json'});
        res.end('{"error":"not found"}');
        return true;
      }
      const buf = readFileSync(abs);
      const mime =
        MIME_BY_EXT[extname(abs).toLowerCase()] ?? 'application/octet-stream';
      res.writeHead(200, {
        'content-type': mime,
        'content-length': String(buf.byteLength),
        'cache-control': 'public, max-age=31536000, immutable',
        'x-content-type-options': 'nosniff',
        'cross-origin-resource-policy': 'same-origin',
      });
      res.end(buf);
      return true;
    }
    return false;
  };

  const server = createHttpServer((req, res) => {
    void (async () => {
      const method = (req.method ?? 'GET').toUpperCase();
      const url = new URL(req.url ?? '/', opts.upstreamBase);
      if (opts.onRequest && (await opts.onRequest(req, res, url))) return;
      if (
        (method === 'GET' || method === 'HEAD') &&
        tryServePluginAsset(url.pathname, res)
      ) {
        return;
      }

      const isMvp =
        url.pathname === '/api/mvp/plugins' &&
        (method === 'GET' || method === 'HEAD');
      const isShell =
        (url.pathname === '/' ||
          url.pathname === '/index.html' ||
          url.pathname === '/shell.html') &&
        (method === 'GET' || method === 'HEAD');

      // Preserve the proxy's Host/Origin on `/api/frame` and `/plugin-assets/` so
      // `StaticUiHost` mints `FrameAssetCap` URLs pointing back through the proxy.
      const keepProxyOrigin =
        url.pathname === '/api/frame' ||
        url.pathname.startsWith('/api/frame/') ||
        url.pathname.startsWith('/plugin-assets/');
      const headers: Record<string, string | string[]> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        if (v === undefined || k === 'connection') continue;
        if (k === 'host') {
          headers['host'] = keepProxyOrigin ? v : upstream.host;
          continue;
        }
        if (k === 'origin' && typeof v === 'string' && v !== 'null') {
          headers['origin'] = keepProxyOrigin ? v : upstream.origin;
          continue;
        }
        if (
          (isMvp || isShell) &&
          (k === 'accept-encoding' ||
            k === 'if-none-match' ||
            k === 'if-modified-since')
        ) {
          continue;
        }
        headers[k] = v;
      }
      if (!headers['host']) headers['host'] = upstream.host;

      const upReq = httpRequest(
        {
          hostname: upstream.hostname,
          port: upstream.port,
          method,
          path: `${url.pathname}${url.search}`,
          headers,
        },
        (upRes) => {
          const status = upRes.statusCode ?? 502;
          const ct = String(upRes.headers['content-type'] ?? '');
          if (
            !(
              (isMvp && status === 200) ||
              (isShell && status === 200 && ct.includes('text/html'))
            )
          ) {
            const out: Record<string, string | string[]> = {};
            for (const [k, v] of Object.entries(upRes.headers)) {
              if (v !== undefined && k !== 'connection') out[k] = v;
            }
            res.writeHead(status, out);
            upRes.pipe(res);
            return;
          }
          const chunks: Buffer[] = [];
          upRes.on('data', (c: Buffer) => chunks.push(c));
          upRes.on('end', () => {
            void (async () => {
              let body = Buffer.concat(chunks).toString('utf8');
              if (isMvp) {
                const merged = await applyManifest(
                  JSON.parse(body) as MvpManifestDoc,
                  req,
                );
                body = JSON.stringify(merged);
              } else {
                const re =
                  /(<script\s+type="application\/json"\s+id="imp-mvp-plugins">)([\s\S]*?)(<\/script>)/;
                const m = re.exec(body);
                if (m) {
                  const merged = await applyManifest(
                    JSON.parse(m[2]!) as MvpManifestDoc,
                    req,
                  );
                  body = `${body.slice(0, m.index)}${m[1]}${escapeInlineJson(JSON.stringify(merged))}${m[3]}${body.slice(m.index + m[0].length)}`;
                }
                if (opts.transformHtml) {
                  body = await opts.transformHtml(body, url.pathname, url);
                }
              }
              const buf = Buffer.from(body, 'utf8');
              const out: Record<string, string | string[]> = {};
              for (const [k, v] of Object.entries(upRes.headers)) {
                if (
                  v === undefined ||
                  k === 'connection' ||
                  k === 'content-encoding' ||
                  k === 'transfer-encoding' ||
                  k === 'content-length' ||
                  k === 'etag'
                ) {
                  continue;
                }
                out[k] = v;
              }
              out['cache-control'] = isMvp ? 'private, no-cache' : 'no-store';
              if (isMvp) {
                const etag = `W/"mvp:${createHash('sha256').update(buf).digest('hex').slice(0, 16)}"`;
                out['etag'] = etag;
                const inm =
                  typeof req.headers['if-none-match'] === 'string'
                    ? req.headers['if-none-match'].trim()
                    : '';
                if (inm && inm === etag) {
                  res.writeHead(304, out);
                  res.end();
                  return;
                }
              }
              out['content-length'] = String(buf.byteLength);
              res.writeHead(status, out);
              res.end(method === 'HEAD' ? undefined : buf);
            })().catch((err: unknown) => {
              if (!res.headersSent) {
                res.writeHead(502, {'content-type': 'text/plain'});
              }
              res.end(String(err));
            });
          });
        },
      );
      upReq.on('error', (err) => {
        if (!res.headersSent) {
          res.writeHead(502, {'content-type': 'text/plain'});
        }
        res.end(String(err));
      });
      res.on('close', () => {
        if (!res.writableEnded) upReq.destroy();
      });
      req.pipe(upReq);
    })().catch((err: unknown) => {
      if (!res.headersSent) res.writeHead(502, {'content-type': 'text/plain'});
      res.end(String(err));
    });
  });

  await new Promise<void>((res, rej) => {
    server.once('error', rej);
    server.listen(0, '127.0.0.1', () => res());
  });
  const addr = server.address();
  assert.ok(addr && typeof addr === 'object');
  return {
    server,
    url: `http://127.0.0.1:${addr.port}`,
    close: async () => {
      server.closeAllConnections?.();
      await new Promise<void>((res) => server.close(() => res()));
    },
  };
}

/** Strips `<meta name="imp-static-shell">` so Workbench uses legacy `/api/*` contract routes (matching `settings_instant_theme_cdp.test.ts`). */
export function stripStaticShellMeta(html: string): string {
  return html.replace(/<meta\s+name="imp-static-shell"[^>]*>\s*/i, '');
}

/** Reads and parses a JSON request body from an `IncomingMessage`. */
export async function readJsonBody(
  req: IncomingMessage,
): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const c of req) {
    chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  }
  const raw = Buffer.concat(chunks).toString('utf8').trim();
  return raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
}

/** Writes a `no-store` JSON HTTP response. */
export function sendJson(
  res: ServerResponse,
  status: number,
  body: unknown,
  extraHeaders?: Record<string, string>,
): void {
  res.writeHead(status, {
    'content-type': 'application/json',
    'cache-control': 'no-store',
    ...extraHeaders,
  });
  res.end(JSON.stringify(body));
}

/** Minimal plugin shortcut declaration consumed by the settings contract bridge. */
export interface ShortcutDeclLike {
  readonly plugin: string;
  readonly command: string;
  readonly chord: string;
  readonly when?: string;
  readonly door?: string;
}

/** Configuration for `createSettingsContractBridge`. */
export interface SettingsContractBridgeOptions {
  readonly upstreamBase: string;
  readonly configPath: string;
  readonly initialToml: string;
  readonly getShortcutDecls: () => readonly ShortcutDeclLike[];
  readonly pluginNames: readonly string[];
  readonly onLogout?: () => void;
  readonly getInboxItems?: () => ReadonlyArray<Record<string, unknown>>;
}

/** Handle returned by `createSettingsContractBridge` for routing requests and emitting SSE. */
export interface SettingsContractBridge {
  readonly disabledPlugins: Set<string>;
  readonly emitEvent: (
    kind: string,
    target: string,
    payload: Record<string, unknown>,
  ) => number;
  readonly emitRawSse: (event: string, data: unknown) => void;
  readonly transformManifest: (doc: MvpManifestDoc) => MvpManifestDoc;
  readonly handleRequest: (
    req: IncomingMessage,
    res: ServerResponse,
    url: URL,
  ) => Promise<boolean>;
  readonly close: () => void;
}

function unquoteTomlKey(raw: string): string {
  const t = raw.trim();
  if (t.startsWith('"') && t.endsWith('"') && t.length >= 2) {
    try {
      return JSON.parse(t) as string;
    } catch {
      return t.slice(1, -1);
    }
  }
  return t;
}

function mkBridgeField(
  path: string,
  control: string,
  defaultValue: unknown,
  userValue?: unknown,
  extra?: Record<string, unknown>,
): Record<string, unknown> {
  const modified = userValue !== undefined;
  const key = path.split('.').at(-1) ?? path;
  return {
    path,
    key,
    title: key,
    description: `Controls ${path} for this workbench.`,
    control,
    schema:
      control === 'record_map'
        ? {type: 'object', additionalProperties: {type: 'string'}}
        : control === 'boolean'
          ? {type: 'boolean'}
          : control === 'integer'
            ? {type: 'integer'}
            : {type: 'string'},
    defaultValue,
    effectiveValue: modified ? userValue : defaultValue,
    ...(modified ? {userValue} : {}),
    source: modified ? 'user' : 'default',
    locked: false,
    modified,
    reload: 'hot',
    pendingRestart: false,
    door: 'two-way',
    owner: {kind: 'core', id: 'ui'},
    ...extra,
  };
}

/**
 * Stateful `config.toml`-backed `/api/settings` + `/api/events` + Store-proxy
 * bridge for CDP suites testing the retired W5.3 HTTP `/api/settings` contract
 * (CAS `baseHash`, sparse byte-identical `config.toml` round-trip, real
 * `validateBindings` `validateOnly` diagnostics, and live `config.updated` /
 * `plugins.updated` SSE), reusing the `settings_instant_theme_cdp.test.ts` pattern.
 */
export async function createSettingsContractBridge(
  opts: SettingsContractBridgeOptions,
): Promise<SettingsContractBridge> {
  const keyMod = (await import('../core/dist/key.js')) as unknown as {
    validateBindings: (
      bindings: ReadonlyArray<{
        chord: string;
        command: string | null;
        when?: string;
        layer?: string;
      }>,
      o?: {getDoor?: (cmd: string) => string; platforms?: readonly string[]},
    ) => ReadonlyArray<{
      code: string;
      chord: string;
      message: string;
      platform?: string;
      binding: {
        chord: string;
        command: string | null;
        when?: string;
        layer?: string;
      };
      existing?: {
        chord: string;
        command: string | null;
        when?: string;
        layer?: string;
      };
    }>;
  };

  interface BridgeState {
    scalars: Record<string, unknown>;
    bindings: Record<string, string>;
    plugins: Record<string, Record<string, unknown>>;
    disabled: Set<string>;
  }
  const state: BridgeState = {
    scalars: {},
    bindings: {},
    plugins: {},
    disabled: new Set(),
  };
  const cloneState = (s: BridgeState): BridgeState => ({
    scalars: {...s.scalars},
    bindings: {...s.bindings},
    plugins: Object.fromEntries(
      Object.entries(s.plugins).map(([k, v]) => [k, {...v}]),
    ),
    disabled: new Set(s.disabled),
  });

  const renderToml = (s: BridgeState): string => {
    const blocks: string[] = [];
    const scKeys = Object.keys(s.scalars).sort();
    if (scKeys.length) {
      blocks.push(
        `[ui.shortcuts]\n${scKeys.map((k) => `${k} = ${JSON.stringify(s.scalars[k])}`).join('\n')}`,
      );
    }
    const bKeys = Object.keys(s.bindings).sort();
    if (bKeys.length) {
      blocks.push(
        `[ui.shortcuts.bindings]\n${bKeys.map((k) => `${JSON.stringify(k)} = ${JSON.stringify(s.bindings[k])}`).join('\n')}`,
      );
    }
    for (const p of Object.keys(s.plugins).sort()) {
      const tbl = s.plugins[p]!;
      const ks = Object.keys(tbl).sort();
      if (ks.length) {
        blocks.push(
          `[ui.shortcuts.plugins.${p}]\n${ks.map((k) => `${JSON.stringify(k)} = ${JSON.stringify(tbl[k])}`).join('\n')}`,
        );
      }
    }
    for (const p of [...s.disabled].sort()) {
      blocks.push(`[plugins.${p}]\nenabled = false`);
    }
    if (blocks.length === 0) return opts.initialToml;
    const base = opts.initialToml.endsWith('\n')
      ? opts.initialToml
      : `${opts.initialToml}\n`;
    return `${base}\n${blocks.join('\n\n')}\n`;
  };

  const evaluateShortcuts = (
    s: BridgeState,
  ): {
    errors: Array<Record<string, unknown>>;
    warnings: Array<Record<string, unknown>>;
  } => {
    const decls = opts
      .getShortcutDecls()
      .filter((d) => !s.disabled.has(d.plugin));
    const byCmd = new Map<string, ShortcutDeclLike>();
    for (const d of decls) byCmd.set(d.command, d);
    const getDoor = (cmd: string): string => byCmd.get(cmd)?.door ?? 'read';
    const userBindings: Array<{
      chord: string;
      command: string;
      when?: string;
      layer: 'user';
      plugin: string;
      path: string;
    }> = [];
    const pluginBindings: Array<{
      chord: string;
      command: string;
      when?: string;
      layer: 'plugin';
      plugin: string;
    }> = [];
    const overriddenCmds = new Set<string>();
    for (const [plugin, tbl] of Object.entries(s.plugins)) {
      if (s.disabled.has(plugin)) continue;
      for (const [cmd, rawVal] of Object.entries(tbl)) {
        const chord =
          typeof rawVal === 'string'
            ? rawVal.trim()
            : isRecord(rawVal) && typeof rawVal['chord'] === 'string'
              ? rawVal['chord'].trim()
              : '';
        if (cmd === 'views.switch_slot' && chord === '') continue;
        overriddenCmds.add(cmd);
        if (!chord) continue;
        const decl = byCmd.get(cmd);
        userBindings.push({
          chord,
          command: cmd,
          ...(decl?.when ? {when: decl.when} : {}),
          layer: 'user',
          plugin,
          path: `ui.shortcuts.plugins.${plugin}.${JSON.stringify(cmd)}`,
        });
      }
    }
    const wholesaleViewsOff = s.plugins['views']?.['views.switch_slot'] === '';
    for (const d of decls) {
      if (!d.chord || overriddenCmds.has(d.command)) continue;
      if (wholesaleViewsOff && d.command.startsWith('views.switch_slot_')) {
        continue;
      }
      pluginBindings.push({
        chord: d.chord,
        command: d.command,
        ...(d.when ? {when: d.when} : {}),
        layer: 'plugin',
        plugin: d.plugin,
      });
    }
    const conflicts = keyMod.validateBindings(
      [...pluginBindings, ...userBindings],
      {getDoor, platforms: ['other']},
    );
    const errors: Array<Record<string, unknown>> = [];
    for (const c of conflicts) {
      if (c.binding.layer !== 'user') continue;
      const ub = userBindings.find(
        (u) => u.command === c.binding.command && u.chord === c.binding.chord,
      );
      const path = ub?.path ?? 'ui.shortcuts';
      const exCmd = c.existing?.command ?? undefined;
      const exPlugin = exCmd
        ? (byCmd.get(exCmd)?.plugin ??
          userBindings.find((u) => u.command === exCmd)?.plugin)
        : undefined;
      const shortcut: Record<string, unknown> = {
        code: c.code,
        severity: 'error',
        path,
        ...(ub ? {plugin: ub.plugin, command: ub.command} : {}),
        chord: c.chord,
        ...(exPlugin ? {existingPlugin: exPlugin} : {}),
        ...(exCmd
          ? {existingCommand: exCmd, existingChord: c.existing?.chord}
          : {}),
        message: `${c.code}: ${c.chord}${exCmd ? ` conflicts with ${exCmd}` : ''}`,
      };
      errors.push({
        path,
        code: c.code,
        detailCode: c.code,
        severity: 'error',
        message: shortcut['message'],
        shortcut,
      });
    }
    const warnings: Array<Record<string, unknown>> = [];
    for (const ub of userBindings) {
      for (const pb of pluginBindings) {
        if (pb.command === ub.command) continue;
        const dup = keyMod
          .validateBindings(
            [
              {
                chord: pb.chord,
                command: pb.command,
                ...(pb.when ? {when: pb.when} : {}),
                layer: 'user',
              },
              ub,
            ],
            {getDoor, platforms: ['other']},
          )
          .find((c) => c.code === 'E_DUPLICATE_CHORD');
        if (dup) {
          warnings.push({
            code: 'W_USER_SHADOWED_DEFAULT',
            severity: 'warning',
            path: ub.path,
            plugin: ub.plugin,
            command: ub.command,
            chord: ub.chord,
            existingPlugin: pb.plugin,
            existingCommand: pb.command,
            existingChord: pb.chord,
            message: `W_USER_SHADOWED_DEFAULT: ${ub.chord} shadows ${pb.command}`,
          });
        }
      }
    }
    return {errors, warnings};
  };

  const buildSnapshot = (
    s: BridgeState,
    warnings?: Array<Record<string, unknown>>,
  ): {baseHash: string; snapshot: Record<string, unknown>} => {
    const raw = existsSync(opts.configPath)
      ? readFileSync(opts.configPath, 'utf8')
      : opts.initialToml;
    const baseHash = createHash('sha256')
      .update(raw)
      .digest('hex')
      .slice(0, 16);
    const scFields: Array<Record<string, unknown>> = [
      mkBridgeField(
        'ui.shortcuts.preset',
        'enum',
        'minimal',
        s.scalars['preset'],
        {
          title: 'Keymap preset',
          schema: {
            type: 'string',
            enum: ['minimal', 'standard', 'vim', 'emacs'],
          },
        },
      ),
      mkBridgeField(
        'ui.shortcuts.chord_timeout_ms',
        'integer',
        1000,
        s.scalars['chord_timeout_ms'],
        {title: 'Chord timeout (ms)'},
      ),
      mkBridgeField(
        'ui.shortcuts.open_settings',
        'string',
        'Mod+Comma',
        s.scalars['open_settings'],
      ),
      mkBridgeField(
        'ui.shortcuts.focus_omni',
        'string',
        'Mod+k',
        s.scalars['focus_omni'],
      ),
      mkBridgeField(
        'ui.shortcuts.open_feedback',
        'string',
        'Mod+Shift+f',
        s.scalars['open_feedback'],
      ),
      mkBridgeField(
        'ui.shortcuts.bindings',
        'record_map',
        {},
        Object.keys(s.bindings).length ? {...s.bindings} : undefined,
      ),
      mkBridgeField('ui.shortcuts.custom', 'record_map', {}),
    ];
    const allPlugins = [
      ...new Set([...opts.pluginNames, ...Object.keys(s.plugins)]),
    ].sort();
    const pluginScFields: Array<Record<string, unknown>> = [];
    const inactiveShortcutOverrides: Array<Record<string, unknown>> = [];
    let overrideCount =
      Object.keys(s.scalars).length +
      Object.keys(s.bindings).length +
      s.disabled.size;
    for (const p of allPlugins) {
      const tbl = s.plugins[p];
      const hasTbl = tbl && Object.keys(tbl).length > 0;
      if (hasTbl) overrideCount += Object.keys(tbl).length;
      if (s.disabled.has(p)) {
        if (hasTbl) {
          inactiveShortcutOverrides.push({
            plugin: p,
            path: `ui.shortcuts.plugins.${p}`,
            reason: 'disabled',
            overrides: {...tbl},
          });
        }
        continue;
      }
      const legacyEff: Record<string, unknown> = {};
      if (p === 'views') {
        for (const [bk, bv] of Object.entries(s.bindings)) {
          const sm = /^layout\.switch_view_([1-9]|10)$/.exec(bk);
          if (sm) legacyEff[`views.switch_slot_${sm[1]}`] = bv;
        }
      } else if (
        p === 'workbench' &&
        typeof s.scalars['open_settings'] === 'string'
      ) {
        legacyEff['workbench.view.settings'] = s.scalars['open_settings'];
      }
      const eff = {...legacyEff, ...(hasTbl ? tbl : {})};
      const hasEff = Object.keys(eff).length > 0;
      pluginScFields.push(
        mkBridgeField(
          `ui.shortcuts.plugins.${p}`,
          'record_map',
          {},
          hasTbl ? {...tbl} : undefined,
          {
            title: p,
            ...(hasEff
              ? {effectiveValue: eff, modified: true, source: 'user'}
              : {}),
          },
        ),
      );
    }
    const pluginSections = allPlugins.map((p, idx) => ({
      id: `plugins.${p}`,
      category: p === 'workbench' ? 'appearance' : 'plugins',
      plugin: p,
      title: p,
      description: `${p} plugin settings.`,
      order: 50 + idx,
      fields: [
        mkBridgeField(
          `plugins.${p}.enabled`,
          'boolean',
          true,
          s.disabled.has(p) ? false : undefined,
          {
            title: 'Enabled',
            owner: {kind: 'plugin', id: p},
          },
        ),
      ],
    }));
    const sections = [
      ...dsSampleSettingsSections(),
      {
        id: 'ui.shortcuts',
        category: 'appearance',
        title: 'Keyboard Shortcuts',
        description: 'Keyboard shortcut bindings.',
        order: 1,
        fields: scFields,
      },
      {
        id: 'ui.shortcuts.plugins',
        category: 'appearance',
        title: 'Plugin Shortcuts',
        description: 'Per-plugin shortcut overrides.',
        order: 2,
        fields: pluginScFields,
      },
      ...pluginSections,
    ];
    const ws = warnings ?? evaluateShortcuts(s).warnings;
    return {
      baseHash,
      snapshot: {
        file: {
          path: opts.configPath,
          exists: true,
          writable: true,
          baseHash,
          overrideCount,
        },
        pendingRestartKeys: [],
        allowRestart: false,
        sections,
        unmodeledSections: [],
        warnings: ws,
        inactiveShortcutOverrides,
      },
    };
  };

  const applyOp = (
    s: BridgeState,
    op: {op?: string; path?: string; value?: unknown},
  ): void => {
    const path = typeof op.path === 'string' ? op.path.trim() : '';
    if (!path) return;
    const unset =
      op.op === 'unset' || op.value === undefined || op.value === null;
    const pm = /^plugins\.([a-z0-9_-]+)\.enabled$/.exec(path);
    if (pm) {
      if (!unset && op.value === false) {
        s.disabled.add(pm[1]!);
      } else {
        s.disabled.delete(pm[1]!);
      }
      return;
    }
    if (path.startsWith('ui.shortcuts.plugins.')) {
      const rest = path.slice('ui.shortcuts.plugins.'.length);
      const dot = rest.indexOf('.');
      if (dot < 0) {
        if (
          unset ||
          (isRecord(op.value) && Object.keys(op.value).length === 0)
        ) {
          delete s.plugins[rest];
        } else if (isRecord(op.value)) s.plugins[rest] = {...op.value};
        return;
      }
      const plugin = rest.slice(0, dot);
      const cmd = unquoteTomlKey(rest.slice(dot + 1));
      const tbl = {...(s.plugins[plugin] ?? {})};
      if (unset) {
        delete tbl[cmd];
      } else {
        tbl[cmd] = op.value;
      }
      if (Object.keys(tbl).length === 0) {
        delete s.plugins[plugin];
      } else {
        s.plugins[plugin] = tbl;
      }
      return;
    }
    if (path.startsWith('ui.shortcuts.bindings.')) {
      const cmd = unquoteTomlKey(path.slice('ui.shortcuts.bindings.'.length));
      if (unset) {
        delete s.bindings[cmd];
      } else {
        s.bindings[cmd] = String(op.value);
      }
      return;
    }
    if (path === 'ui.shortcuts.bindings') {
      s.bindings =
        !unset && isRecord(op.value)
          ? Object.fromEntries(
              Object.entries(op.value).map(([k, v]) => [k, String(v)]),
            )
          : {};
      return;
    }
    if (path.startsWith('ui.shortcuts.')) {
      const k = path.slice('ui.shortcuts.'.length);
      if (unset) {
        delete s.scalars[k];
      } else {
        s.scalars[k] = op.value;
      }
    }
  };

  const storeUid = `cdp-${randomUUID().slice(0, 8)}`;
  let seq = 0;
  const sseClients = new Set<ServerResponse>();
  const eventLog: Array<{seq: number; frame: string}> = [];
  const emitEvent = (
    kind: string,
    target: string,
    payload: Record<string, unknown>,
    sseEvent = 'store_event',
  ): number => {
    seq += 1;
    const frame = `id: ${seq}\nevent: ${sseEvent}\ndata: ${JSON.stringify({
      store_id: 'default',
      seq,
      kind,
      actor: 'human:owner',
      target,
      payload,
      created_at: Date.now(),
    })}\n\n`;
    eventLog.push({seq, frame});
    if (eventLog.length > 500) eventLog.shift();
    for (const c of sseClients) {
      if (!c.writableEnded && !c.destroyed) c.write(frame);
    }
    return seq;
  };

  const emitRawSse = (event: string, data: unknown): void => {
    const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
    for (const c of sseClients) {
      if (!c.writableEnded && !c.destroyed) c.write(frame);
    }
  };

  const transformManifest = (doc: MvpManifestDoc): MvpManifestDoc =>
    composeMvpPlugins(doc, {
      disabled: new Set([...doc.disabled, ...state.disabled]),
    });

  const handleRequest = async (
    req: IncomingMessage,
    res: ServerResponse,
    url: URL,
  ): Promise<boolean> => {
    const method = (req.method ?? 'GET').toUpperCase();
    const p = url.pathname;
    if (p === '/config.json') {
      res.writeHead(204, {'cache-control': 'no-store'});
      res.end();
      return true;
    }
    if (p === '/api/settings') {
      const cur = buildSnapshot(state);
      if (method === 'GET' || method === 'HEAD') {
        sendJson(res, 200, cur.snapshot);
        return true;
      }
      if (method === 'PATCH') {
        const body = await readJsonBody(req);
        const baseHash =
          typeof body['baseHash'] === 'string' ? body['baseHash'] : undefined;
        const validateOnly = body['validateOnly'] === true;
        if (
          !validateOnly &&
          baseHash !== undefined &&
          baseHash !== cur.baseHash
        ) {
          sendJson(res, 409, {
            ok: false,
            code: 'E_CONFIG_CHANGED',
            error: 'config.toml changed on disk',
            currentBaseHash: cur.baseHash,
            snapshot: cur.snapshot,
            diagnostics: [],
          });
          return true;
        }
        const next = cloneState(state);
        const ops = Array.isArray(body['ops'])
          ? (body['ops'] as Array<{
              op?: string;
              path?: string;
              value?: unknown;
            }>)
          : [];
        const changedPaths: string[] = [];
        for (const op of ops) {
          if (typeof op.path === 'string') changedPaths.push(op.path);
          applyOp(next, op);
        }
        const check = evaluateShortcuts(next);
        if (check.errors.length > 0) {
          const first = check.errors[0]!;
          sendJson(res, 422, {
            ok: false,
            code: first['code'],
            error: first['message'],
            diagnostics: check.errors,
          });
          return true;
        }
        if (!validateOnly) {
          state.scalars = next.scalars;
          state.bindings = next.bindings;
          state.plugins = next.plugins;
          state.disabled.clear();
          for (const d of next.disabled) state.disabled.add(d);
          writeFileSync(opts.configPath, renderToml(state), {
            encoding: 'utf8',
            mode: 0o600,
          });
        }
        const after = buildSnapshot(
          validateOnly ? next : state,
          check.warnings,
        );
        if (!validateOnly) {
          emitEvent('config.updated', 'config', {
            changed_paths: changedPaths,
            base_hash: after.baseHash,
          });
          if (changedPaths.some((cp) => cp.startsWith('plugins.'))) {
            emitEvent('plugins.updated', 'plugins', {
              changed_paths: changedPaths,
            });
          }
        }
        sendJson(res, 200, {
          ok: true,
          changedPaths,
          wrote: !validateOnly,
          snapshot: after.snapshot,
        });
        return true;
      }
    }
    if (p === '/api/events') {
      req.socket.setNoDelay(true);
      req.socket.setTimeout(0);
      res.writeHead(200, {
        'content-type': 'text/event-stream',
        'cache-control': 'no-store',
        connection: 'keep-alive',
      });
      res.flushHeaders();
      const meta = {
        store_id: 'default',
        store_uid: storeUid,
        schema_version: 1,
        head_seq: seq,
        events_floor_seq: 0,
      };
      res.write(
        `event: hello\ndata: ${JSON.stringify({...meta, stores: [meta]})}\n\n`,
      );
      let since = seq;
      const rawSince = url.searchParams.get('since');
      const rawCursors = url.searchParams.get('cursors');
      const lastId =
        typeof req.headers['last-event-id'] === 'string'
          ? req.headers['last-event-id']
          : '';
      if (rawCursors) {
        const cm = /^default\.[^.]+\.(\d+)(?:@\d+)?$/.exec(
          rawCursors.split(',')[0]?.trim() ?? '',
        );
        if (cm) since = Number(cm[1]);
      } else if (rawSince !== null && /^\d+$/.test(rawSince)) {
        since = Number(rawSince);
      } else if (/^\d+$/.test(lastId.trim())) {
        since = Number(lastId.trim());
      }
      for (const ev of eventLog) {
        if (ev.seq > since) res.write(ev.frame);
      }
      sseClients.add(res);
      res.on('close', () => sseClients.delete(res));
      return true;
    }
    if (p === '/api/read' && method === 'POST') {
      const read = await readJsonBody(req);
      // Snapshot seq before the upstream read so concurrent emitEvent calls
      // cannot stamp a pre-commit response with a post-commit watermark.
      const readSeq = seq;
      const up = await fetch(
        `${opts.upstreamBase}/stores/default/api/v1/read`,
        {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            accept: 'application/json',
            origin: new URL(opts.upstreamBase).origin,
          },
          body: JSON.stringify({op: 'read', read}),
        },
      );
      const data = (await up.json().catch(() => ({}))) as Record<
        string,
        unknown
      >;
      if (!up.ok) {
        sendJson(res, up.status, data);
        return true;
      }
      sendJson(res, 200, data['result'] ?? data, {
        'x-imp-store-uid': storeUid,
        'x-imp-store-schema-version': '1',
        'x-imp-store-seq': String(readSeq),
        'x-imp-store-floor-seq': '0',
      });
      return true;
    }
    if (p === '/api/commit' && method === 'POST') {
      const body = await readJsonBody(req);
      const ops = Array.isArray(body['ops']) ? body['ops'] : [];
      const preconditions = Array.isArray(body['preconditions'])
        ? body['preconditions']
        : [];
      const clientOpId =
        typeof body['client_op_id'] === 'string'
          ? body['client_op_id']
          : undefined;
      try {
        const out = await dsCommit(opts.upstreamBase, ops, {
          preconditions,
          ...(clientOpId ? {clientOpId} : {}),
        });
        sendJson(res, 200, {...out, head_seq: seq});
      } catch (err) {
        sendJson(res, 400, {ok: false, error: String(err)});
      }
      return true;
    }
    if (p === '/api/tasks/summary' || p === '/api/tasks/pipeline') {
      const r = await dsRead<{Nodes?: Array<Record<string, unknown>>}>(
        opts.upstreamBase,
        {Nodes: {tags: ['task'], limit: 200}},
      );
      const tasks = (r.Nodes ?? []).map((n) => ({
        id: n['id'],
        tags: n['tags'] ?? [],
        ...(isRecord(n['body']) ? n['body'] : {}),
      }));
      sendJson(res, 200, {
        ok: true,
        seq,
        total: tasks.length,
        active: tasks.length,
        counts: {
          queued: 0,
          ready: 0,
          dag_waiting: 0,
          blocked: 0,
          working: tasks.length,
          in_review: 0,
          approved: 0,
          landed: 0,
          landed_today: 0,
          landed_last_1h: 0,
        },
        items: tasks,
        tasks,
        proposals: [],
        inbox: [],
        window: '24h',
      });
      return true;
    }
    if (p.startsWith('/api/tasks/') && method === 'GET') {
      const tid = decodeURIComponent(
        p.slice('/api/tasks/'.length).split('/')[0] ?? '',
      );
      const n = await dsReadNode(opts.upstreamBase, tid);
      if (!n) {
        sendJson(res, 404, {ok: false, error: 'not found'});
        return true;
      }
      const task = {
        id: n['id'],
        tags: n['tags'] ?? [],
        ...(isRecord(n['body']) ? n['body'] : {}),
      };
      sendJson(res, 200, {ok: true, task, ...task});
      return true;
    }
    if (p === '/api/tasks') {
      if (method === 'POST') {
        const body = await readJsonBody(req);
        const created = await dsSeedTask(opts.upstreamBase, {
          title: String(body['title'] ?? 'Task'),
          status: typeof body['status'] === 'string' ? body['status'] : 'todo',
        });
        sendJson(res, 200, {
          ok: true,
          id: created.id,
          task: {
            id: created.id,
            title: body['title'],
            status: body['status'] ?? 'todo',
          },
        });
        return true;
      }
      const r = await dsRead<{Nodes?: Array<Record<string, unknown>>}>(
        opts.upstreamBase,
        {Nodes: {tags: ['task'], limit: 200}},
      );
      const tasks = (r.Nodes ?? []).map((n) => ({
        id: n['id'],
        tags: n['tags'] ?? [],
        ...(isRecord(n['body']) ? n['body'] : {}),
      }));
      sendJson(res, 200, {ok: true, tasks, items: tasks});
      return true;
    }
    if (p === '/api/auth/logout' && method === 'POST') {
      opts.onLogout?.();
      sendJson(res, 200, {ok: true});
      return true;
    }
    if (p === '/api/auth/status') {
      sendJson(res, 200, {
        ok: true,
        authenticated: true,
        auth_required: false,
        principal: 'human:owner',
        user_name: 'tester',
      });
      return true;
    }
    if (p === '/api/inbox') {
      const items = opts.getInboxItems?.() ?? [];
      sendJson(res, 200, {
        ok: true,
        items,
        total: items.length,
        pending: items.length,
      });
      return true;
    }
    if (p === '/api/boot' || p === '/api/state' || p === '/api/stores') {
      sendJson(res, 200, {
        ok: true,
        nodes: [],
        edges: [],
        stores: [{id: 'default', label: 'Default', active: true}],
        head_seq: seq,
        store_uid: storeUid,
        schema_version: 1,
      });
      return true;
    }
    if (p.startsWith('/api/flywheel/') || p === '/api/flywheel') {
      sendJson(res, 200, {
        ok: true,
        now_ms: Date.now(),
        window: '24h',
        executor: 'all',
        source: 'all',
        summary: {
          active_wip: 0,
          queued: 0,
          oldest_ready_age_ms: null,
          pending_triage_count: 0,
          blocking_count: 0,
          action_needed_count: 0,
          auto_fixing_count: 0,
          approved: 0,
          submitted: 0,
          landed_in_window: 0,
          changes_per_hr: 0,
          rolling_changes_per_hr: 0,
          bottleneck_stage: null,
          bottleneck_reason: null,
          median_cycle_ms: null,
          p90_cycle_ms: null,
          live_promoted_rev: null,
          last_promoted_binary_rev: null,
        },
        executors: [],
        sources: [],
        stages: [],
        pressure_series: {bucket_ms: 3_600_000, buckets: []},
        throughput_series: {bucket_ms: 3_600_000, buckets: []},
        items_total: 0,
        items_truncated: false,
        items: [],
        attention_items_total: 0,
        attention_items: [],
        auto_fixing_total: 0,
        auto_fixing: [],
        suites: [],
        findings: [],
        runs: [],
        signals: [],
        events: [],
        enabled: true,
        available: true,
      });
      return true;
    }
    if (
      p === '/api/approvals' ||
      p === '/api/approvals/pending' ||
      p === '/api/channels' ||
      p === '/api/agents' ||
      p === '/api/models' ||
      p === '/api/quota' ||
      p === '/api/attachments/sources' ||
      p === '/api/tags' ||
      p === '/api/settings/versions' ||
      p === '/api/settings/providers' ||
      p === '/api/settings/devices' ||
      p === '/api/providers' ||
      p === '/api/devices' ||
      p === '/api/spaces' ||
      p === '/api/workbenches' ||
      p === '/api/updates' ||
      p === '/api/updates/status' ||
      p === '/api/feed' ||
      p === '/api/messages' ||
      p === '/api/goals' ||
      p === '/api/roles/pools' ||
      p === '/api/speech2text/status' ||
      p === '/api/brief' ||
      p.startsWith('/api/brief/') ||
      p.startsWith('/api/models/') ||
      p.startsWith('/api/quota/') ||
      p.startsWith('/api/agents/') ||
      p.startsWith('/api/push/')
    ) {
      sendJson(res, 200, {
        ok: true,
        items: [],
        channels: [{id: 'main', name: 'main'}],
        agents: [],
        agent_types: [],
        models: [],
        profiles: [],
        snapshots: [],
        sources: [],
        tags: [],
        providers: [],
        devices: [],
        spaces: [],
        workbenches: [],
        messages: [],
        goals: [],
        pools: [],
        runs: [],
        proposals: [],
        findings: [],
        signals: [],
        events: [],
        entries: [],
        versions: {},
        enabled: true,
        available: true,
      });
      return true;
    }
    return false;
  };

  return {
    disabledPlugins: state.disabled,
    emitEvent,
    emitRawSse,
    transformManifest,
    handleRequest,
    close: () => {
      for (const c of sseClients) c.end();
      sseClients.clear();
    },
  };
}
