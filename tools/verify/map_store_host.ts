// Real `imp serve ui` host for `map.ts --explore --imp-bin`.
//
// The app talks to its Store directly, so a mocked API can show screens the
// product never renders. This host starts the real server on a throwaway
// Store, seeds it once, and hands each explorer worker a private copy. A thin
// proxy swaps bundled UI chunks for source-mapped modules, answers queued
// agent commands from fixtures, and notes every write so the Store can be
// reset between states. Nothing outside the temporary directory is touched.
// Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import {copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync} from 'node:fs';
import {createServer, request as httpRequest, type IncomingMessage, type ServerResponse} from 'node:http';
import {extname, join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

import {allocPort, type SeededHostHooks, type StartedHost} from './map_cdp.ts';
import {applyOwners, replyToCommand, type SeedSource, seedExploreStore} from './map_store_seed.ts';

const isObj = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

/** Explorer host backed by a real server whose Store can be rewound. */
export interface StoreHost extends StartedHost {
  /** True once any write reached the Store since the last reset. */
  dirty(): boolean;
  /** Restores the seeded Store. */
  reset(): Promise<void>;
}

/** Seeded Store file and the instant its relative timestamps refer to. */
export interface GoldenStore {
  readonly file: string;
  readonly now: number;
  readonly dispose: () => void;
}

/** Children and temporary directories to remove if the run is interrupted. */
const live = {procs: new Set<ChildProcess>(), dirs: new Set<string>(), armed: false};

/** Registers a child process or directory for cleanup on exit, Ctrl-C, or SIGTERM. */
export function cleanOnExit(x: {proc?: ChildProcess; dir?: string}): void {
  if (x.proc) {
    const p = x.proc;
    live.procs.add(p);
    p.once('exit', () => live.procs.delete(p));
  }
  if (x.dir) live.dirs.add(x.dir);
  if (live.armed) return;
  live.armed = true;
  process.once('exit', () => {
    for (const p of live.procs) p.kill('SIGKILL');
    for (const d of live.dirs) rmSync(d, {recursive: true, force: true, maxRetries: 5, retryDelay: 50});
  });
  process.once('SIGINT', () => process.exit(130));
  process.once('SIGTERM', () => process.exit(143));
}

interface Server {
  readonly port: number;
  readonly proc: ChildProcess;
  readonly dir: string;
}

const NEVER_INHERIT = /^(?:IMP_|ANTHROPIC_|OPENAI_|GEMINI_|GOOGLE_|GITHUB_|GH_|XDG_)|(?:_TOKEN|_KEY|_SECRET)$/;

async function startServer(repoRoot: string, impBin: string, dir: string, plugins: readonly string[]): Promise<Server> {
  for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(dir, d), {recursive: true});
  const cfg = join(dir, 'xdg', 'config.toml');
  writeFileSync(
    cfg,
    '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n' +
      plugins.map((p) => `\n[plugins.${p}]\nenabled = true\n`).join(''),
    {mode: 0o600},
  );
  const env: NodeJS.ProcessEnv = {};
  for (const [k, v] of Object.entries(process.env)) if (!NEVER_INHERIT.test(k)) env[k] = v;
  Object.assign(env, {
    HOME: join(dir, 'home'),
    XDG_CONFIG_HOME: join(dir, 'xdg'),
    XDG_STATE_HOME: join(dir, 'state'),
    XDG_DATA_HOME: join(dir, 'data'),
    IMP_REPO_ROOT: repoRoot,
    IMP_UI_ASSETS_ROOT: repoRoot,
    IMP_STORE_NO_DAEMON: '1',
  });
  const port = await allocPort();
  const proc = spawn(
    impBin,
    ['serve', 'ui', '--config', cfg, '--state', join(dir, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
    {cwd: repoRoot, env, stdio: ['ignore', 'ignore', 'pipe']},
  );
  cleanOnExit({proc});
  let tail = '';
  proc.stderr?.on('data', (c: Uint8Array) => {
    tail = (tail + Buffer.from(c).toString('utf8')).slice(-600);
  });
  let failed = '';
  proc.on('error', (e: Error) => {
    failed = e.message;
  });
  for (let i = 0; i < 1600; i += 1) {
    if (failed || proc.exitCode !== null) break;
    try {
      if ((await fetch(`http://127.0.0.1:${port}/readyz`)).ok) return {port, proc, dir};
    } catch {
      // Wait for the listener.
    }
    await new Promise((r) => setTimeout(r, 25));
  }
  await stop(proc);
  throw new Error(`'${impBin} serve ui' did not become ready: ${failed || tail.trim()}`);
}

async function stop(proc: ChildProcess): Promise<void> {
  if (proc.exitCode !== null || proc.signalCode !== null || proc.pid === undefined) return;
  const gone = new Promise<void>((r) => proc.once('exit', () => r()));
  // Every server here runs on a throwaway copy of the Store.
  proc.kill('SIGKILL');
  await gone;
}

/** Lists packages that ship UI, so every screen is enabled for the run. */
export function uiPlugins(repoRoot: string): string[] {
  const dir = join(repoRoot, 'packages');
  return readdirSync(dir)
    .filter((p) => existsSync(join(dir, p, 'ui')) && existsSync(join(dir, p, 'plugin.toml')))
    .sort();
}

const OPTIONAL_SHA = '0123456789abcdef';

/**
 * Packages whose UI the `imp` binary does not serve by default (for example
 * Views and Diff). Their pages are added to the plugin list the same way
 * their own browser tests do, so the map covers every page in the tree.
 */
function optionalPlugins(repoRoot: string, served: ReadonlySet<string>): Array<{name: string; pkgDir: string; manifestEntry: unknown}> {
  const out = execFileSync(
    process.env['PYTHON3_BIN']?.trim() || 'python3',
    [join(repoRoot, 'tools', 'verify', '_visual_checks.py'), 'emit-plugins', '--root', repoRoot, '--sha', OPTIONAL_SHA],
    {encoding: 'utf8'},
  );
  return (JSON.parse(out) as Array<{name: string; pkgDir: string; manifestEntry: unknown}>).filter((p) => !served.has(p.name));
}

/** Builds the seeded Store once; workers copy it. */
export async function buildGoldenStore(repoRoot: string, impBin: string, tmpParent: string): Promise<GoldenStore> {
  const dir = mkdtempSync(join(tmpParent, 'imp-map-golden-'));
  cleanOnExit({dir});
  const dispose = (): void => rmSync(dir, {recursive: true, force: true});
  const now = Date.now();
  try {
    const seed = (await import(pathToFileURL(join(repoRoot, 'tools', 'verify', 'visual_matrix_seed.mjs')).href)) as {
      createSeededApi(o: Record<string, unknown>): SeedSource;
    };
    const src = seed.createSeededApi({sha: '0123456789abcdef', mvpManifest: {enabled: []}, now});
    const srv = await startServer(repoRoot, impBin, dir, uiPlugins(repoRoot));
    let owners: Map<string, string>;
    try {
      owners = await seedExploreStore(`http://127.0.0.1:${srv.port}`, src, now);
    } finally {
      await stop(srv.proc);
    }
    const file = join(dir, 'data', 'store.db');
    applyOwners(file, owners);
    return {file, now, dispose};
  } catch (e: unknown) {
    dispose();
    throw e;
  }
}

/** Maps a served UI URL to the built module in the working tree. */
export function distFileForUrl(repoRoot: string, path: string): string | null {
  const plug = /^\/plugin-assets\/([a-z0-9_-]+)\/[0-9a-f]{16}\/(ui\/.+\.js)$/.exec(path);
  const web = join(repoRoot, 'clients', 'web');
  let cands: string[] = [];
  let base = web;
  if (plug) {
    // The `agents` package lives at the repository root.
    base = plug[1] === 'agents' ? join(repoRoot, 'agent') : join(repoRoot, 'packages', plug[1]!);
    cands = [resolve(base, plug[2]!)];
  } else {
    const m = /^\/assets\/[0-9a-f]{16}\/ui\/(theme|core|components|shell)\/(.+)\.js$/.exec(path);
    if (!m) return null;
    const [, dir, sub] = m as unknown as [string, string, string];
    const cut = sub.lastIndexOf('/');
    cands = [resolve(web, dir, 'dist', `${sub}.js`)];
    if (cut >= 0) cands.push(resolve(web, dir, sub.slice(0, cut), 'dist', `${sub.slice(cut + 1)}.js`));
  }
  return cands.find((c) => c.startsWith(`${base}/`) && existsSync(c) && statSync(c).isFile()) ?? null;
}

function readAll(req: IncomingMessage): Promise<Buffer> {
  return new Promise((ok, no) => {
    const parts: Uint8Array[] = [];
    req.on('data', (c: Uint8Array) => parts.push(c));
    req.on('end', () => ok(Buffer.concat(parts)));
    req.on('error', no);
  });
}

/** Starts one rewindable explorer host from a seeded Store. */
export async function startStoreHost(
  repoRoot: string,
  impBin: string,
  tmpParent: string,
  golden: GoldenStore,
  hooks: SeededHostHooks,
  clockScript: string,
): Promise<StoreHost> {
  const dir = mkdtempSync(join(tmpParent, 'imp-map-store-'));
  cleanOnExit({dir});
  const plugins = uiPlugins(repoRoot);
  let slot = 0;
  const load = async (): Promise<Server> => {
    const at = join(dir, `s${(slot += 1)}`);
    mkdirSync(join(at, 'data'), {recursive: true});
    copyFileSync(golden.file, join(at, 'data', 'store.db'));
    return startServer(repoRoot, impBin, at, plugins);
  };
  const drop = async (s: Server): Promise<void> => {
    await stop(s.proc);
    rmSync(s.dir, {recursive: true, force: true});
  };
  let srv = await load();
  let spare: Promise<Server> | null = null;
  let dirty = false;
  const taint = (): void => {
    dirty = true;
    spare ??= load();
    spare.catch(() => {});
  };
  const shipped = (await (await fetch(`http://127.0.0.1:${srv.port}/api/mvp/plugins`)).json()) as {enabled?: Array<{name: string}>};
  const extra = optionalPlugins(repoRoot, new Set((shipped.enabled ?? []).map((p) => p.name)));
  const withExtra = (json: string): string => {
    const m = JSON.parse(json) as {enabled?: unknown[]};
    return JSON.stringify({...m, enabled: [...(m.enabled ?? []), ...extra.map((p) => p.manifestEntry)]}).replace(/</g, '\\u003c');
  };

  const forward = (req: IncomingMessage, res: ServerResponse, body: Buffer, patch?: (raw: Buffer, head: Record<string, unknown>) => Promise<Buffer>): void => {
    const path = new URL(req.url ?? '/', 'http://x').pathname;
    const up = httpRequest(
      {
        host: '127.0.0.1', port: srv.port, path: req.url, method: req.method,
        headers: {
          ...req.headers, host: `127.0.0.1:${srv.port}`, 'accept-encoding': 'identity',
          ...(req.headers.origin ? {origin: `http://127.0.0.1:${srv.port}`} : {}),
        },
      },
      (r) => {
        const head: Record<string, unknown> = {...r.headers};
        if (/\/api\//.test(path)) hooks.onApi?.(req.method ?? 'GET', path, r.statusCode ?? 0, r.statusCode !== 404);
        if (!patch) {
          res.writeHead(r.statusCode ?? 502, r.headers);
          r.pipe(res);
          return;
        }
        void readAll(r)
          .then((raw) => patch(raw, head))
          .then((out) => {
            delete head['transfer-encoding'];
            head['content-length'] = out.length;
            res.writeHead(r.statusCode ?? 502, head as Record<string, string>);
            res.end(out);
          })
          .catch((e: unknown) => {
            process.stderr.write(`explore host: ${String(e)}\n`);
            res.destroy();
          });
      },
    );
    up.on('error', () => res.destroy());
    res.on('close', () => up.destroy());
    up.end(body);
  };

  /** Commits the reply to each queued command, then echoes it to the caller. */
  const answer = async (storePath: string, sent: unknown, raw: Buffer): Promise<Buffer> => {
    const ops = isObj(sent) && Array.isArray(sent['ops']) ? sent['ops'] : [];
    const replies: unknown[] = [];
    for (const op of ops) {
      const put = isObj(op) && isObj(op['PutNode']) ? op['PutNode'] : null;
      const tags = put && Array.isArray(put['tags']) ? (put['tags'] as string[]) : [];
      if (!put || !tags.includes('agent_command') || !isObj(put['body'])) continue;
      const b = put['body'];
      const out = replyToCommand(String(b['op']), isObj(b['params']) ? b['params'] : {}, golden.now);
      const status = out.ok ? 'succeeded' : 'failed';
      replies.push({
        PutNode: {
          id: put['id'],
          tags: [...tags.filter((t) => !t.startsWith('status:')), `status:${status}`],
          body: {...b, status, ...(out.ok ? {result: out.result} : {error: {message: out.error, code: 'E_NO_AGENT_HOST'}})},
        },
      });
    }
    if (replies.length === 0) return raw;
    const res = await fetch(`http://127.0.0.1:${srv.port}${storePath}`, {
      method: 'POST',
      headers: {'content-type': 'application/json', accept: 'application/json', origin: `http://127.0.0.1:${srv.port}`},
      body: JSON.stringify({client_op_id: `map-reply-${String(isObj(sent) ? sent['client_op_id'] : '')}`.slice(0, 120), preconditions: [], ops: replies}),
    });
    if (!res.ok) throw new Error(`Command reply failed (${res.status}): ${await res.text()}`);
    return raw;
  };

  const proxy = createServer((req, res) => {
    void (async () => {
      const path = new URL(req.url ?? '/', 'http://x').pathname;
      const body = req.method === 'GET' || req.method === 'HEAD' ? Buffer.alloc(0) : await readAll(req);
      if (path === '/sw.js') {
        res.writeHead(200, {'content-type': 'text/javascript'});
        res.end('');
        return;
      }
      const fp = path.endsWith('.js') ? distFileForUrl(repoRoot, path) : null;
      const js = fp ? hooks.sourceJs?.(fp, path) : null;
      if (js) {
        res.writeHead(200, {'content-type': 'text/javascript', 'cache-control': 'max-age=86400, immutable'});
        res.end(js);
        return;
      }
      const opt = new RegExp(`^/plugin-assets/([a-z0-9_-]+)/${OPTIONAL_SHA}/(ui/.+)$`).exec(path);
      const owner = opt && extra.find((p) => p.name === opt[1]);
      if (owner) {
        const file = resolve(owner.pkgDir, opt[2]!);
        if (!file.startsWith(`${owner.pkgDir}/`) || !existsSync(file)) {
          res.writeHead(404);
          res.end();
          return;
        }
        const type = {'.js': 'text/javascript', '.css': 'text/css', '.json': 'application/json', '.svg': 'image/svg+xml'}[extname(file)];
        res.writeHead(200, {'content-type': type ?? 'application/octet-stream', 'cache-control': 'max-age=86400, immutable'});
        res.end(readFileSync(file));
        return;
      }
      if (path === '/api/mvp/plugins') {
        forward(req, res, body, async (raw, head) => {
          delete head['etag'];
          return Buffer.from(withExtra(raw.toString('utf8')));
        });
        return;
      }
      if (path === '/' || path === '/index.html') {
        forward(req, res, body, async (raw, head) => {
          // The app's own CSP pins the bundled import map, which is replaced.
          delete head['content-security-policy'];
          const html = raw.toString('utf8');
          const sha = /\/assets\/([0-9a-f]{16})\/ui\//.exec(html)?.[1] ?? '';
          const ui = `/assets/${sha}/ui`;
          const imports = {
            '@imp/theme': `${ui}/theme/index.js`, '@imp/theme/': `${ui}/theme/`,
            '@imp/core/': `${ui}/core/`, '@imp/components/': `${ui}/components/`,
          };
          return Buffer.from(
            html
              .replace(/<link rel="modulepreload"[^>]*>/g, '')
              .replace(/(<script[^>]*id="imp-mvp-plugins"[^>]*>)([\s\S]*?)<\/script>/, (_all, open: string, json: string) => `${open}${withExtra(json)}</script>`)
              // Normally attached by the lazy component chunk.
              .replace(/(<link[^>]*\/ui\/bundle\.css[^>]*>)/, `$1<link rel="stylesheet" href="${ui}/components-extra.css" data-imp-ui-extra-bundle="1">`)
              .replace(/(<script type="importmap"[^>]*>)[\s\S]*?<\/script>/, (_all, open: string) => `${open}${JSON.stringify({imports})}</script>`),
          );
        });
        return;
      }
      if (req.method === 'POST' && /\/api\/(?:v1\/)?commit$/.test(path)) {
        taint();
        let sent: unknown = null;
        try {
          sent = JSON.parse(body.toString('utf8'));
        } catch {
          // The server reports malformed bodies.
        }
        forward(req, res, body, (raw) => answer(path, sent, raw));
        return;
      }
      if (req.method !== 'GET' && !/\/api\/v1\/(?:read|query|table_revs)$/.test(path)) taint();
      forward(req, res, body);
    })().catch(() => res.destroy());
  });
  const port = await allocPort();
  await new Promise<void>((r) => proxy.listen(port, '127.0.0.1', r));
  return {
    mode: 'imp',
    origin: `http://127.0.0.1:${port}`,
    clockScript,
    timezone: 'UTC',
    dirty: () => dirty,
    reset: async () => {
      // The next server starts while the current state is being explored.
      const old = srv;
      proxy.closeAllConnections();
      const next = spare;
      spare = null;
      srv = await (next ? next.catch(load) : load());
      dirty = false;
      void drop(old);
    },
    close: async () => {
      proxy.closeAllConnections();
      await new Promise<void>((r) => proxy.close(() => r()));
      if (spare) await spare.then(drop, () => {});
      await stop(srv.proc);
      rmSync(dir, {recursive: true, force: true});
    },
  };
}
