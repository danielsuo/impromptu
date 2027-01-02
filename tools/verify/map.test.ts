/**
 * Deterministic unit and CLI integration tests for tools/verify/map.*.
 * Zero network, zero Chrome, and zero external dependencies.
 */

import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';
import vm from 'node:vm';

import {
  buildChecklist,
  discoverTscPath,
  evaluateCoverage,
  extractFromPluginToml,
  extractFromTypeScript,
  extractSurface,
  filterAffectedMap,
  formatChecklistMarkdown,
  formatCoverageHolesMarkdown,
  loadTypeScript,
  parseCliArgs,
  resolveChangedFiles,
  stripCommentsAndExtractLiterals,
  type TsCompilerApi,
} from './map.ts';
import {
  attributeFrames,
  buildExploreRoutes,
  buildSiteIndex,
  checkExplore,
  type ExploreReport,
  findingKey,
} from './map_explore.ts';
import './map_cli.test.ts';
import {pageServingProblems} from './map_store_host.ts';
import {replyToCommand} from './map_store_seed.ts';
import {
  DOM_CRAWL_SCRIPT,
  matchLiveElementToStatic,
  parseViewports,
  renderScreenshotGalleryHtml,
} from './map_cdp.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..');
const CLI_PATH = join(HERE, 'map.ts');

function tmpParent(): string {
  const cand = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
  return existsSync(cand) ? cand : tmpdir();
}

function writeFiles(root: string, files: Record<string, string>): void {
  for (const [rel, content] of Object.entries(files)) {
    const full = join(root, rel);
    mkdirSync(dirname(full), {recursive: true});
    writeFileSync(full, content, 'utf8');
  }
}

describe('map', () => {
  let ts: TsCompilerApi;
  const tempDirs: string[] = [];

  const makeTmp = (prefix: string): string => {
    const d = mkdtempSync(join(tmpParent(), prefix));
    tempDirs.push(d);
    return d;
  };

  before(() => {
    ts = loadTypeScript(REPO_ROOT);
  });

  after(() => {
    for (const d of tempDirs) {
      rmSync(d, {recursive: true, force: true});
    }
  });

  it('extracts plugin.toml views, aliases, aux_views, blocks, commands, shortcuts, and tools with exact lines', () => {
    const toml = [
      'name = "alpha"',
      'description = """',
      '[[ui.pages]]',
      'id = "fake-inside-multiline"',
      '"""',
      '# [[ui.pages]]',
      '[[ui.pages]]',
      'id = "board"',
      'title = "Board"',
      'mode = "module"',
      'widget = "alpha.board"',
      'detail_widget = "alpha.card"',
      'detail_title = "Card"',
      'detail_param = "card"',
      '',
      '[[ui.pages.aliases]]',
      'id = "kanban"',
      'title = "Kanban"',
      'params = { tab = "cols" }',
      '',
      '[[ui.pages.aux_views]]',
      'id = "pulse"',
      'title = "Pulse"',
      'block = "alpha.board"',
      '',
      '[[ui.views]]',
      'id = "board-spec"',
      'page = "board"',
      'title = "Board Spec"',
      '',
      '[[ui.blocks]]',
      'kind = "alpha.settings"',
      'title = "Alpha Settings"',
      '',
      '[[ui.commands]]',
      'id = "alpha.open"',
      'title = "Open Alpha"',
      'door = "read"',
      'target = "?view=board"',
      '',
      '[[ui.shortcuts]]',
      'command = "alpha.open"',
      'chord = "Mod+Shift+a"',
      'title = "Open Alpha"',
      '',
      '[[tools]]',
      'name = "alpha.create"',
      'door = "two_way"',
    ].join('\n');

    const res = extractFromPluginToml('packages/alpha/plugin.toml', 'alpha', toml);
    assert.deepEqual(
      res.views.map((v) => [v.subtype, v.name, v.line]),
      [
        ['page', 'board', 7],
        ['detail_view', 'alpha.card', 12],
        ['alias', 'kanban', 16],
        ['aux_view', 'pulse', 21],
        ['declarative_view', 'board-spec', 26],
        ['block', 'alpha.settings', 31],
      ],
    );
    assert.equal(res.views[2]!.route, '?view=kanban (-> ?view=board&tab=cols)');
    assert.deepEqual(
      res.actions.map((a) => [a.subtype, a.action_name, a.line]),
      [
        ['command', 'alpha.open', 35],
        ['shortcut', 'alpha.open', 41],
      ],
    );
    assert.deepEqual(
      res.endpoints.map((e) => [e.subtype, e.path, e.door, e.line]),
      [['tool', 'alpha.create', 'two_way', 46]],
    );
  });

  it('extracts TS controls, modals, wrapper factories, tabs, commands, and events via real AST', () => {
    const code = [
      "import {helper} from './helper.js';",
      "export const EXTRA_PAGE_ID = 'extra' as const;",
      "export const BOARD_PAGE_ID = 'board' as const;",
      'const VIEW_TABS = Object.freeze([',
      "  { id: 'overview', label: 'Overview' },",
      "  { id: 'history', label: 'History' },",
      ']);',
      'const TUPLE_TABS = [',
      "  ['queued', 'Queued'],",
      "  ['done', 'Done'],",
      '] as const;',
      "// doc.createElement('imp-button') in comment must be ignored",
      'const decoy = "doc.createElement(\'imp-modal\') <button>Fake</button>";',
      'function mkBase(doc: Document, tag: string, cls?: string, text?: string, part?: string) {',
      '  const e = doc.createElement(tag);',
      '  return e;',
      '}',
      'function mkBtn(doc: Document, action: string, label: string) {',
      "  const b = doc.createElement('imp-button');",
      "  b.dataset['action'] = action;",
      '  b.textContent = label;',
      '  return b;',
      '}',
      'export function mountBoard(doc: Document, ctx: any, opts: any) {',
      '  const mkLocal = (tag: string, cls?: string, text?: string, part?: string) => mkBase(doc, tag, cls, text, part);',
      "  const tabs = doc.createElement('imp-tabs') as any;",
      "  tabs.dataset['part'] = 'board-tabs';",
      '  tabs.tabs = VIEW_TABS;',
      "  const save = mkBtn(doc, 'save-board', 'Save board');",
      "  save.addEventListener('imp-action', () => helper(decoy));",
      "  const refresh = mkLocal('button', 'alpha-refresh-btn', 'Refresh board', 'refresh-btn');",
      "  const imported = mkEl(doc, 'button', 'alpha-seg-btn', '24h');",
      "  const hidden = doc.createElement('input');",
      "  hidden.type = 'hidden';",
      "  const bareAnchor = doc.createElement('a');",
      "  const link = doc.createElement('a');",
      "  link.href = '/guide';",
      "  link.textContent = 'Read guide';",
      "  const cancel = doc.createElement('button');",
      "  const gate = opts.gate ?? (doc.createElement('imp-confirm-gate') as any);",
      "  gate.id = 'alpha-delete-gate';",
      "  const dlg = doc.createElement('imp-modal');",
      "  dlg.setAttribute('aria-label', 'Create Board');",
      "  const customDlg = doc.createElement('div');",
      "  customDlg.setAttribute('role', 'dialog');",
      "  customDlg.dataset['testid'] = 'custom-dialog';",
      "  void confirmGate({ title: 'Purge archive', confirmLabel: 'Purge' });",
      "  const forward = (spec: any) => ctx.registerCommand(spec);",
      "  const localCmd = { id: 'alpha.export', title: 'Export CSV' };",
      '  ctx.registerCommand(localCmd);',
      "  ctx.registerCommand({ id: 'alpha.reset', title: 'Reset layout' });",
      "  doc.addEventListener('keydown', (ev: KeyboardEvent) => {",
      "    if (ev.key === 'Escape' || ev.key === 'ArrowDown') forward(null);",
      '  });',
      "  const host = doc.createElement('div');",
      "  host.addEventListener('click', (ev: any) => {",
      "    const action = ev.target.dataset['action'];",
      "    if (action === 'pin-card') return;",
      '  });',
      '  return { tabs, save, refresh, imported, hidden, bareAnchor, link, cancel, gate, dlg, customDlg, host, TUPLE_TABS };',
      '}',
    ].join('\n');

    const res = extractFromTypeScript(
      ts,
      'packages/alpha/ui/board.ts',
      'alpha',
      code,
      'board',
      new Set(['board']),
    );

    assert.deepEqual(res.imports, ['./helper.js']);
    // Route EXTRA_PAGE_ID emitted; known BOARD_PAGE_ID skipped.
    assert.deepEqual(
      res.views.filter((v) => v.subtype === 'route').map((v) => v.name),
      ['extra'],
    );
    // Tab registries (object + tuple) and tab_bar.
    assert.deepEqual(
      res.views.filter((v) => v.subtype === 'tab').map((v) => v.name).sort(),
      ['done', 'history', 'overview', 'queued'],
    );
    const tabBar = res.views.find((v) => v.subtype === 'tab_bar');
    assert.ok(tabBar);
    assert.deepEqual(tabBar.tabs, ['history', 'overview']);
    assert.equal(tabBar.selectors?.part, 'board-tabs');

    // Modals: confirm-gate via ??, imp-modal, role="dialog", confirmGate().
    assert.equal(res.modals.length, 4);
    assert.ok(res.modals.some((m) => m.subtype === 'confirm_gate' && m.selectors?.id === 'alpha-delete-gate'));
    assert.ok(res.modals.some((m) => m.subtype === 'modal' && m.label === 'Create Board'));
    assert.ok(res.modals.some((m) => m.subtype === 'dialog' && m.selectors?.testid === 'custom-dialog'));
    assert.ok(res.modals.some((m) => m.subtype === 'confirm_gate' && m.label === 'Purge archive'));

    // Controls: mkBtn template skipped; save, refresh, imported, tabs, link, cancel kept; hidden & bareAnchor skipped.
    const controls = res.actions.filter((a) => a.subtype === 'control');
    assert.equal(controls.length, 6);
    const save = controls.find((c) => c.action_name === 'save-board');
    assert.ok(save);
    assert.equal(save.label, 'Save board');
    assert.equal(save.scope, 'mountBoard');
    assert.deepEqual(save.events, ['imp-action']);
    assert.ok(controls.some((c) => c.selectors?.part === 'refresh-btn' && c.label === 'Refresh board'));
    assert.ok(controls.some((c) => c.label === '24h' && c.selectors?.classes?.includes('alpha-seg-btn')));
    assert.ok(controls.some((c) => c.tag === 'a' && c.selectors?.href === '/guide'));
    const unlabeled = controls.find((c) => c.label === 'cancel');
    assert.ok(unlabeled);
    assert.equal(unlabeled.explicit_label, false);
    assert.ok(!controls.some((c) => c.tag === 'input'));
    assert.ok(!controls.some((c) => c.label === 'Fake'));

    // Commands: pass-through parameter ignored; local const & inline object extracted.
    assert.deepEqual(
      res.actions.filter((a) => a.subtype === 'command').map((a) => a.action_name).sort(),
      ['alpha.export', 'alpha.reset'],
    );

    // Event bindings: keydown keys + delegated click action (save's imp-action was merged, not duplicated).
    const events = res.actions.filter((a) => a.subtype === 'event_binding');
    assert.equal(events.length, 2);
    assert.deepEqual(events.find((e) => e.events?.[0] === 'keydown')?.keys, ['ArrowDown', 'Escape']);
    assert.deepEqual(events.find((e) => e.events?.[0] === 'click')?.delegated_actions, ['pin-card']);
  });

  it('extracts controls made by aliased factories, interactive rows, and conditional tags', () => {
    const root = makeTmp('imp-map-alias-');
    writeFiles(root, {
      'packages/alpha/plugin.toml': 'name = "alpha"\n',
      'packages/alpha/ui/dom.ts': [
        'export function mkTaskEl(doc: Document, tag: string, cls?: string, text?: string) {',
        '  const e = doc.createElement(tag);',
        '  return e;',
        '}',
      ].join('\n'),
      'packages/alpha/ui/index.ts': [
        "import {mkTaskEl as mkEl} from './dom.js';",
        'export function mount(doc: Document, open: boolean) {',
        "  const go = mkEl(doc, 'button', 'go-btn', 'Go');",
        "  const chip = doc.createElement(open ? 'button' : 'span');",
        "  chip.dataset['action'] = 'open-chip';",
        '  return [go, chip];',
        '}',
      ].join('\n'),
    });
    const controls = extractSurface({repoRoot: root, ts}).map.actions.filter((a) => a.subtype === 'control');
    assert.deepEqual(controls.map((c) => [c.line, c.tag]), [[3, 'button'], [4, 'button']]);
  });

  it('maps every literal data-action assigned in shipped UI sources', () => {
    // Independent of the extractor: a plain text scan of the sources.
    const files = spawnSync('git', ['ls-files', 'agent/ui', 'clients/web', 'packages'], {cwd: REPO_ROOT, encoding: 'utf8'})
      .stdout.split('\n')
      .filter((f) => /\.ts$/.test(f) && /(^|\/)ui\/|components\//.test(f) && !/\.d\.ts$|\/(tests?|dist)\/|\.test\.ts$/.test(f));
    const wanted = new Map<string, string>();
    for (const f of files) {
      const src = existsSync(join(REPO_ROOT, f)) ? readFileSync(join(REPO_ROOT, f), 'utf8') : '';
      for (const m of src.matchAll(/^(?!\s*(?:\/\/|\*)).*?dataset(?:\.action|\[['"]action['"]\])\s*=\s*['"]([\w:.-]+)['"]/gm)) wanted.set(m[1]!, f);
    }
    if (files.length === 0) return; // Exported tree without git metadata.
    assert.ok(wanted.size > 50, `scan found only ${wanted.size} actions`);
    const known = new Set<string>();
    for (const a of extractSurface({repoRoot: REPO_ROOT, ts}).map.actions) {
      for (const n of [a.action_name, a.selectors?.action, ...(a.action_variants ?? []), ...(a.delegated_actions ?? [])]) if (n) known.add(n);
    }
    assert.deepEqual([...wanted].filter(([n]) => !known.has(n)), []);
  });

  it('attributes rendered controls to source and gates on lost reach or new findings', () => {
    const btn = {id: 'a1', kind: 'action', subtype: 'control', file: 'p/ui/a.ts', line: 7, tag: 'button', action_name: 'save'};
    const moved = {...btn, id: 'a2', line: 90, action_name: 'later'};
    const map = {actions: [btn, moved], modals: [], views: []} as unknown as Parameters<typeof buildSiteIndex>[0];
    const sites = buildSiteIndex(map);
    const at = (frames: string[], action: string): string[] =>
      attributeFrames(frames, {tag: 'button', action, modal: false}, sites, map.actions);
    assert.deepEqual(at(['p/ui/x.ts:1', 'p/ui/a.ts:7'], 'save'), ['a1']);
    assert.deepEqual(at(['p/ui/a.ts:12'], 'later'), ['a2']);
    assert.deepEqual(at(['p/ui/b.ts:7'], ''), []);

    const page = (name: string, subtype: string): unknown => ({name, subtype});
    const routes = buildExploreRoutes([page('tasks', 'page'), page('work', 'alias')] as Parameters<typeof buildExploreRoutes>[0], new Map());
    assert.ok(routes.includes('view=tasks') && routes.includes('view=tasks&task=task-1') && routes.includes('view=work'));

    const finding = {code: 'dead_control', route: 'view=tasks&task=task-1', viewport: '1280x800', path: [], detail: 'Row 12', source: 'p/ui/a.ts:7'} as const;
    const key = findingKey(finding);
    assert.equal(key, 'dead_control|tasks|p/ui/a.ts|Row #');
    assert.match(findingKey({...finding, code: 'failed_api', detail: 'POST /api/v1/commit returned 409'}), /v#\/commit returned 409$/);
    const report = {
      viewports: ['1280x800'], items: [{status: 'exercised'}, {status: 'seen'}], unmapped: [], findings: [finding],
    } as unknown as ExploreReport;
    const base = {schema_version: 1, min_operated: {'1280x800': 1}, accepted: {[key]: 'Reviewed.'}} as const;
    assert.deepEqual(checkExplore(report, base), []);
    assert.equal(checkExplore(report, {...base, accepted: {}}).length, 1);
    assert.match(checkExplore(report, {...base, min_operated: {'1280x800': 2}})[0]!, /operated 1 surfaces/);
    assert.match(checkExplore(report, {...base, min_operated: {}})[0]!, /no reach baseline/);
    const lost = {...report, items: [...report.items, {subtype: 'page', label: 'Diff', status: 'seen'}]} as unknown as ExploreReport;
    assert.deepEqual(checkExplore(lost, base), ['page not opened: Diff']);
  });

  it('keeps optional pages off by default and every page available when enabled', () => {
    const all = ['computer', 'cos', 'diff', 'tasks', 'views'];
    assert.deepEqual(pageServingProblems(all, new Set(['tasks']), new Set(all)), []);
    assert.match(pageServingProblems(all, new Set(['tasks', 'diff']), new Set(all))[0]!, /diff must be off/);
    assert.match(pageServingProblems(all, new Set(), new Set(all))[0]!, /tasks is missing/);
    assert.match(pageServingProblems(all, new Set(['tasks']), new Set(['tasks', 'cos', 'diff', 'views']))[0]!, /computer is not served/);
  });

  it('answers agent commands with fixtures and fails visibly for the rest', () => {
    assert.equal(replyToCommand('diff.changes', {}, 0).ok, true);
    const none = replyToCommand('agent.send', {}, 0);
    assert.equal(none.ok, false);
    assert.match(none.error ?? '', /No agent host/);
  });

  it('extracts JSX and html template literals in an external project scope', () => {
    const ext = makeTmp('imp-map-ext-');
    writeFiles(ext, {
      'src/App.tsx': `
        export function App() {
          return (
            <section>
              <imp-button data-testid="launch-btn" onClick={() => {}}>Launch</imp-button>
              <dialog aria-label="About App" />
              <a href="/docs">Docs</a>
            </section>
          );
        }
      `,
      'src/widget.ts': `
        declare function html(s: TemplateStringsArray, ...v: unknown[]): string;
        export function renderWidget() {
          return html\`
            <!-- <button>Commented</button> -->
            <imp-switch data-part="dark-toggle" @change=\${() => {}}>Dark mode</imp-switch>
            <imp-drawer id="nav-drawer" label="Navigation"></imp-drawer>
          \`;
        }
      `,
      'tests/app.test.ts': `
        const sel = '[data-testid="launch-btn"]';
        void sel;
      `,
    });

    const res = extractSurface({repoRoot: REPO_ROOT, scope: ext, ts});
    assert.equal(res.isExternalScope, true);
    assert.deepEqual(res.map.modals.map((m) => m.tag).sort(), ['dialog', 'imp-drawer']);
    assert.deepEqual(
      res.map.actions.map((a) => a.tag).sort(),
      ['a', 'imp-button', 'imp-switch'],
    );
    const cov = evaluateCoverage({root: res.effectiveRoot, map: res.map, isExternalScope: true});
    assert.equal(cov.summary.actions.covered, 1);
    assert.equal(cov.summary.actions.uncovered, 2);
    assert.equal(cov.summary.modals.uncovered, 2);
    // Portable: no absolute temp path embedded in serialized map.
    assert.ok(!JSON.stringify(res.map).includes(ext));
  });

  it('extracts Rust axum routes, nests, consts, RPCs, and skips comments/raw strings/cfg(test)/non-axum calls', () => {
    const repo = makeTmp('imp-map-rs-');
    writeFiles(repo, {
      'core/src/lib.rs': `
        pub const METHOD_SHARED_PING: &str = "core/ping";
        pub const RPC_TIMEOUT_ENV: &str = "IMP_RPC_TIMEOUT";
        pub const RPC_PLAIN_NOISE: &str = "plain";
      `,
      'clients/web/src/lib.rs': `
        // .route("/commented", get(nope))
        /* outer /* nested .route("/nested-comment", get(nope)) */ still comment */
        const RAW: &str = r#".route("/in-raw", post(nope))"#;
        const API_PATH: &str = "/api/v1/mcp";
        pub fn build<'a>(path: &'a str) -> Router {
          let _ch = 'x';
          let v1 = Router::new()
            .route("/items", get(list_items).post(create_item))
            .route("/items/{id}", delete(delete_item));
          let app = Router::new()
            .route("/", get(root)).route("/healthz", get(health))
            .route("/healthz", get(health))
            .route("/doc", get(|s: State<i32>| async move { ok(s, RAW) }))
            .route(API_PATH, post(mcp_post).get(mcp_get))
            .route(path, post(dyn_handler))
            .route_service("/static", serve_dir)
            .nest("/v1", v1);
          dispatcher.route(&ev.kind, ev.turn, true);
          app
        }

        #[cfg(test)]
        mod tests {
          #[test]
          fn hits_inline_route() {
            let _fake = Router::new().route("/test-only", get(noop));
            let _ = client.get("/v1/items");
          }
        }
      `,
      'packages/skills/plugin.toml': `
        name = "skills"
        [[tools]]
        name = "skill.read"
        door = "read"
      `,
      'packages/skills/src/lib.rs': `
        pub const TOOL_SKILL_READ: &str = "skill.read";
        pub const RPC_SKILL_WATCH: &str = "skill/watch";
        pub const METHOD_SKILL_LIST: &str = "skill/list";
        pub fn register(b: Builder) -> Builder {
          b.rpc_method(METHOD_SKILL_LIST, handle_list)
           .rpc_stream_method(RPC_SKILL_WATCH, handle_watch)
           .rpc_notify_method("skill/changed", handle_changed)
           .rpc_method(METHOD_SHARED_PING, handle_ping)
        }
      `,
      'packages/skills/skills/ignored.rs': `
        pub const METHOD_SHOULD_SKIP: &str = "skip/me";
      `,
      'packages/skills/tests/skills_test.rs': `
        #[test]
        fn covers_tool_via_const() {
          let _ = TOOL_SKILL_READ;
        }
      `,
    });

    const res = extractSurface({repoRoot: repo, ts});
    const http = res.map.endpoints.filter((e) => e.subtype === 'http');
    const httpLabels = http.map((e) => `${e.method} ${e.path}`).sort();
    assert.deepEqual(httpLabels, [
      'ANY /static',
      'DELETE /v1/items/{id}',
      'GET /',
      'GET /api/v1/mcp',
      'GET /doc',
      'GET /healthz',
      'GET /v1/items',
      'POST /api/v1/mcp',
      'POST /v1/items',
      'POST <path>',
    ]);
    const health = http.find((e) => e.path === '/healthz')!;
    assert.equal(health.also_at?.length, 1);
    assert.equal(http.find((e) => e.path === '/doc')?.handler, '<closure>');
    assert.equal(http.find((e) => e.path === '<path>')?.dynamic_path, true);

    const rpcs = res.map.endpoints.filter((e) => e.subtype === 'rpc');
    assert.ok(rpcs.some((r) => r.package === 'skills' && r.path === 'skill/list' && r.rpc_kind === 'unary'));
    assert.ok(rpcs.some((r) => r.package === 'skills' && r.path === 'skill/watch' && r.rpc_kind === 'stream'));
    assert.ok(rpcs.some((r) => r.package === 'skills' && r.path === 'skill/changed' && r.rpc_kind === 'notify'));
    assert.ok(rpcs.some((r) => r.package === 'skills' && r.path === 'core/ping' && r.rpc_kind === 'unary'));
    assert.ok(!rpcs.some((r) => r.path === 'IMP_RPC_TIMEOUT' || r.path === 'plain' || r.path === 'skip/me'));

    const cov = evaluateCoverage({
      root: repo,
      map: res.map,
      inlineRustTests: res.inlineRustTests,
    });
    const getItems = cov.items.find((i) => i.id === 'endpoint:http:clients/web:GET:/v1/items')!;
    assert.equal(getItems.status, 'covered');
    assert.deepEqual(getItems.test_files, ['clients/web/src/lib.rs#cfg(test)']);
    // POST /v1/items is NOT covered by a GET-only test.
    const postItems = cov.items.find((i) => i.id === 'endpoint:http:clients/web:POST:/v1/items')!;
    assert.equal(postItems.status, 'uncovered');
    // TOOL_SKILL_READ const covers skill.read.
    const tool = cov.items.find((i) => i.id === 'endpoint:tool:skills:skill.read')!;
    assert.equal(tool.status, 'covered');
    assert.deepEqual(tool.matched_signals, ['const:TOOL_SKILL_READ']);
  });

  it('prevents false-green coverage and tracks added/removed uncovered holes deterministically', () => {
    const repo = makeTmp('imp-map-cov-');
    writeFiles(repo, {
      'core/src/lib.rs': '',
      'clients/web/src/lib.rs': '',
      'packages/alpha/plugin.toml': `
        name = "alpha"
        [[ui.pages]]
        id = "chat"
        title = "Chat"
        widget = "alpha.chat"
        [[ui.commands]]
        id = "alpha.open"
        title = "Open Alpha"
      `,
      'packages/alpha/ui/plugin.toml': `
        name = "alpha"
        [[ui.pages]]
        id = "chat"
        title = "Chat"
        widget = "alpha.chat"
      `,
      'packages/alpha/ui/panel.ts': `
        export function mountPanel(doc: Document, ctx: any) {
          const save = doc.createElement('button');
          save.textContent = 'Save';
          const cancel = doc.createElement('button');
          const unique = doc.createElement('imp-button');
          unique.dataset['action'] = 'archive-thread';
          const modal = doc.createElement('imp-dialog');
          modal.dataset['part'] = 'archive-dialog';
          ctx.registerCommand({ id: 'alpha.open', title: 'Open Alpha' });
          return { save, cancel, unique, modal };
        }
      `,
      'packages/alpha/src/server.rs': `
        pub fn router() -> Router {
          Router::new()
            .route("/healthz", get(alpha_health))
            .route("/api/v1/tokens", get(list_tokens))
            .route("/api/v1/tokens/child", post(mint_child))
            .route("/api/v1/tokens/{token_id}", delete(revoke_token))
            .route("/{op}", post(dispatch_op))
        }
      `,
      'packages/alpha/ui/tests/panel.test.ts': `
        // archive-dialog and archive-thread mentioned only in a comment!
        const route = '?view=chat-thread';
        const word = 'cancel';
        const cmd = 'alpha.open';
        void route; void word; void cmd;
      `,
      'packages/alpha/tests/api_test.rs': `
        #[test]
        fn only_child() {
          // DELETE /api/v1/tokens/tok-1 in comment must not count
          let _ = client.post("/api/v1/tokens/child");
          let _ = Method::DELETE;
        }
      `,
      'packages/beta/src/server.rs': `
        pub fn router() -> Router {
          Router::new().route("/healthz", get(beta_health))
        }
      `,
      'packages/beta/tests/beta_test.rs': `
        #[test]
        fn beta_health_and_foo() {
          let _ = client.get("/healthz");
          let _ = client.post("/foo");
        }
      `,
      'packages/beta/ui/tests/beta.test.ts': `
        const lbl = 'Save';
        void lbl;
      `,
      'tools/verify/visual_matrix.json': JSON.stringify({
        schema_version: 1,
        views: [{id: 'chat', page: 'chat', web: true}],
      }),
    });

    const run1 = extractSurface({repoRoot: repo, ts});
    const run2 = extractSurface({repoRoot: repo, ts});
    assert.equal(JSON.stringify(run1.map), JSON.stringify(run2.map));

    // Mirrored ui/plugin.toml deduplicated, command merged with registerCommand.
    const pages = run1.map.views.filter((v) => v.subtype === 'page');
    assert.equal(pages.length, 1);
    assert.equal(pages[0]!.file, 'packages/alpha/plugin.toml');
    assert.deepEqual(pages[0]!.mirrors, ['packages/alpha/ui/plugin.toml']);
    const cmds = run1.map.actions.filter((a) => a.subtype === 'command');
    assert.equal(cmds.length, 1);
    assert.equal(cmds[0]!.also_at?.length, 1);

    const cov1 = evaluateCoverage({root: repo, map: run1.map});
    const statusOf = (id: string) => cov1.items.find((i) => i.id === id)?.status;

    // Without surface_crawler_cdp.test.ts, visual_matrix alone + ?view=chat-thread do not cover chat.
    assert.equal(statusOf('view:page:alpha:chat'), 'uncovered');
    // Beta's 'Save' does not cover alpha's 'Save'; unlabeled 'cancel' var is not covered by 'cancel' literal.
    assert.equal(cov1.items.find((i) => i.label === 'Save')?.status, 'uncovered');
    const cancelItem = cov1.items.find((i) => i.label === 'cancel')!;
    assert.equal(cancelItem.status, 'uncovered');
    assert.equal(cancelItem.reason, 'no_stable_selector_or_label');
    // Comment-only references stay uncovered.
    assert.equal(cov1.items.find((i) => i.label === 'archive-thread')?.status, 'uncovered');
    assert.equal(cov1.items.find((i) => i.label === 'archive-dialog')?.status, 'uncovered');
    // Command is directly covered.
    assert.equal(statusOf('action:command:alpha:alpha.open'), 'covered');
    // /api/v1/tokens/child covers ONLY itself, not /api/v1/tokens or /api/v1/tokens/{token_id}.
    assert.equal(statusOf('endpoint:http:alpha:POST:/api/v1/tokens/child'), 'covered');
    assert.equal(statusOf('endpoint:http:alpha:GET:/api/v1/tokens'), 'uncovered');
    assert.equal(statusOf('endpoint:http:alpha:DELETE:/api/v1/tokens/{token_id}'), 'uncovered');
    // Beta's /healthz and /foo do not cover alpha's /healthz or /{op}.
    assert.equal(statusOf('endpoint:http:beta:GET:/healthz'), 'covered');
    assert.equal(statusOf('endpoint:http:alpha:GET:/healthz'), 'uncovered');
    assert.equal(statusOf('endpoint:http:alpha:POST:/{op}'), 'uncovered');

    // Add crawler + a brand-new uncovered file, verify new holes appear & chat becomes covered.
    writeFiles(repo, {
      'clients/web/tests/surface_crawler_cdp.test.ts': 'export {};',
      'packages/alpha/ui/extra.ts': `
        export function mountExtra(doc: Document) {
          const b = doc.createElement('imp-button');
          b.dataset['testid'] = 'brand-new-btn';
          const d = doc.createElement('imp-sheet');
          d.dataset['part'] = 'brand-new-sheet';
          return { b, d };
        }
      `,
    });
    const run3 = extractSurface({repoRoot: repo, ts});
    const cov3 = evaluateCoverage({root: repo, map: run3.map});
    assert.equal(cov3.items.find((i) => i.id === 'view:page:alpha:chat')?.status, 'covered');
    assert.ok(cov3.holes.some((h) => h.label === 'brand-new-btn'));
    assert.ok(cov3.holes.some((h) => h.label === 'brand-new-sheet'));

    // Remove the file and verify both holes disappear.
    unlinkSync(join(repo, 'packages/alpha/ui/extra.ts'));
    const run4 = extractSurface({repoRoot: repo, ts});
    const cov4 = evaluateCoverage({root: repo, map: run4.map});
    assert.ok(!cov4.holes.some((h) => h.label === 'brand-new-btn'));
    assert.ok(!cov4.holes.some((h) => h.label === 'brand-new-sheet'));

    // Holes are strictly ordered by priority P0 <= P1 <= P2 <= P3.
    const rank = {P0: 0, P1: 1, P2: 2, P3: 3};
    for (let i = 1; i < cov4.holes.length; i += 1) {
      assert.ok(rank[cov4.holes[i - 1]!.priority] <= rank[cov4.holes[i]!.priority]);
    }

    // Markdown report & checklist render deterministically.
    const md = formatCoverageHolesMarkdown(cov4, 50);
    assert.ok(md.includes('## Overall Coverage'));
    assert.ok(md.includes('## Per-Package Coverage'));
    assert.ok(md.includes('endpoint:http:alpha:DELETE:/api/v1/tokens/{token_id}'));
    const cl = buildChecklist(cov4, 'holes');
    assert.equal(cl.total, cov4.holes.length);
    assert.ok(formatChecklistMarkdown(cl).includes('- [ ] **[P0 · HOLE]**'));

    // --scope narrows to a single package.
    const scoped = extractSurface({repoRoot: repo, scope: 'packages/beta', ts});
    assert.equal(scoped.map.scope, 'packages/beta');
    assert.equal(scoped.map.counts.total, 1);
    assert.equal(scoped.map.endpoints[0]!.id, 'endpoint:http:beta:GET:/healthz');
  });

  it('filters --affected via direct file, mirror, 1-hop reverse import, and git diff', () => {
    const repo = makeTmp('imp-map-aff-');
    writeFiles(repo, {
      'src/shared.ts': 'export const TAG = "v1";',
      'src/consumer.ts': `
        import {TAG} from './shared.js';
        export function render(doc: Document) {
          const b = doc.createElement('button');
          b.dataset['testid'] = 'consumer-btn';
          b.title = TAG;
          return b;
        }
      `,
      'src/unrelated.ts': `
        export function other(doc: Document) {
          const b = doc.createElement('button');
          b.dataset['testid'] = 'unrelated-btn';
          return b;
        }
      `,
    });

    const ext = extractSurface({repoRoot: repo, ts});
    const affected = filterAffectedMap(ext.map, ['src/shared.ts'], ext.importsByFile);
    assert.deepEqual(
      affected.actions.map((a) => a.selectors?.testid),
      ['consumer-btn'],
    );

    // Verify git diff resolution when git is available.
    const init = spawnSync('git', ['init', '-q'], {cwd: repo});
    if (init.status === 0) {
      spawnSync('git', ['config', 'user.email', 'test@example.com'], {cwd: repo});
      spawnSync('git', ['config', 'user.name', 'Test'], {cwd: repo});
      spawnSync('git', ['add', '.'], {cwd: repo});
      spawnSync('git', ['commit', '-q', '-m', 'init'], {cwd: repo});
      writeFileSync(join(repo, 'src/shared.ts'), 'export const TAG = "v2";\n', 'utf8');
      const prevEnv = process.env['IMP_CHANGED_FILES'];
      delete process.env['IMP_CHANGED_FILES'];
      try {
        assert.deepEqual(resolveChangedFiles(repo, [], 'HEAD'), ['src/shared.ts']);
        // Subdir untracked file must not double-strip repeated prefix (foo/foo/bar.ts -> foo/bar.ts).
        writeFiles(repo, {'foo/foo/bar.ts': 'export const X = 1;\n'});
        assert.deepEqual(resolveChangedFiles(join(repo, 'foo'), [], 'HEAD'), ['foo/bar.ts']);
      } finally {
        if (prevEnv !== undefined) process.env['IMP_CHANGED_FILES'] = prevEnv;
      }
    }
  });

  it('rejects false-green selector-bearing keydown, loose single-word data-*, and CSS/alias prefix matches', () => {
    const repo = makeTmp('imp-map-fg-');
    writeFiles(repo, {
      'core/src/lib.rs': '',
      'clients/web/src/lib.rs': '',
      'packages/alpha/plugin.toml': `
        name = "alpha"
        [[ui.pages]]
        id = "main"
        title = "Main"
        [[ui.pages.aliases]]
        id = "slot"
        title = "Slot"
      `,
      'packages/alpha/ui/tabs_host.ts': `
        export function mountTabsHost(doc: Document) {
          const bar = doc.createElement('div');
          bar.className = 'alpha-construct-tabs';
          bar.setAttribute('aria-label', 'Constructed views');
          bar.addEventListener('keydown', (ev: KeyboardEvent) => {
            if (ev.key === 'Escape') return;
          });
          const tab = doc.createElement('button');
          tab.className = 'alpha-drawer-tab';
          const idBtn = doc.createElement('button');
          idBtn.id = 'alpha-btn';
          const toolBtn = doc.createElement('button');
          toolBtn.dataset['part'] = 'tool';
          const clearBtn = doc.createElement('button');
          clearBtn.dataset['action'] = 'clear';
          const closeBtn = doc.createElement('button');
          closeBtn.dataset['part'] = 'close';
          const undoBtn = doc.createElement('button');
          undoBtn.dataset['action'] = 'undo';
          const redoBtn = doc.createElement('button');
          redoBtn.dataset['action'] = 'redo';
          const triggerBtn = doc.createElement('button');
          triggerBtn.dataset['part'] = 'trigger';
          const compoundBtn = doc.createElement('button');
          compoundBtn.dataset['part'] = 'drawer-toggle';
          const crossBtn = doc.createElement('imp-select');
          crossBtn.dataset['part'] = 'alpha-default-select';
          return { bar, tab, idBtn, toolBtn, clearBtn, closeBtn, undoBtn, redoBtn, triggerBtn, compoundBtn, crossBtn };
        }
      `,
      'packages/alpha/ui/tests/unrelated.test.ts': `
        const ev = new KeyboardEvent('keydown', { key: 'Escape' });
        const cls = '.alpha-drawer-tabpanel';
        const idSel = '#alpha-btn-count';
        const aliasUrl = '?view=slots';
        const otherPart = '[data-part="other"]';
        const otherAct = '[data-action="other"]';
        const otherClose = '[data-part="close"]';
        const otherUndo = '[data-action="undo"]';
        const otherRedo = '[data-action="redo"]';
        const otherTrigger = '[data-part="trigger"]';
        const w1 = 'tool';
        const w2 = 'clear';
        const helperPart = 'drawer-toggle';
        void ev; void cls; void idSel; void aliasUrl; void otherPart;
        void otherAct; void otherClose; void otherUndo; void otherRedo;
        void otherTrigger; void w1; void w2; void helperPart;
      `,
      'packages/workbench/ui/tests/host_lazy.test.ts': `
        import {mountTabsHost} from '../../../alpha/ui/tabs_host.ts';
        const sel = '[data-part="alpha-default-select"]';
        void mountTabsHost; void sel;
      `,
    });

    const ext = extractSurface({repoRoot: repo, ts});
    const cov = evaluateCoverage({root: repo, map: ext.map});
    const byLabel = (lbl: string) => cov.items.find((i) => i.label === lbl);

    // Selector-bearing keydown stays uncovered when an unrelated test presses Escape.
    assert.equal(byLabel('Constructed views on keydown')?.status, 'uncovered');
    // Single-word data-part/data-action stay uncovered in an unrelated test; compound matches.
    assert.equal(byLabel('tool')?.status, 'uncovered');
    assert.equal(byLabel('clear')?.status, 'uncovered');
    assert.equal(byLabel('close')?.status, 'uncovered');
    assert.equal(byLabel('undo')?.status, 'uncovered');
    assert.equal(byLabel('redo')?.status, 'uncovered');
    assert.equal(byLabel('trigger')?.status, 'uncovered');
    assert.equal(byLabel('drawer-toggle')?.status, 'covered');
    // CSS .cls / #id and alias view= prefixes do not match longer identifiers.
    assert.equal(byLabel('tab')?.status, 'uncovered');
    assert.equal(byLabel('alpha-btn')?.status, 'uncovered');
    assert.equal(cov.items.find((i) => i.id === 'view:alias:alpha:main:slot')?.status, 'uncovered');
    // Relative cross-package ../alpha/ui/ import covers alpha-default-select.
    const cross = byLabel('alpha-default-select')!;
    assert.equal(cross.status, 'covered');
    assert.deepEqual(cross.test_files, ['packages/workbench/ui/tests/host_lazy.test.ts']);

    // Adding a module-targeting test with exact data-part="close" and selector-matched keydown covers both.
    writeFiles(repo, {
      'packages/alpha/ui/tests/tabs_host.test.ts': `
        const q = '[data-part="close"]';
        const ev = new KeyboardEvent('keydown', { key: 'Escape' });
        void q; void ev;
      `,
    });
    const cov2 = evaluateCoverage({root: repo, map: ext.map});
    assert.equal(cov2.items.find((i) => i.label === 'close')?.status, 'covered');
    assert.equal(cov2.items.find((i) => i.label === 'Constructed views on keydown')?.status, 'covered');
  });

  it('strips comments across TS, Rust (nested + raw), and Python without dropping strings', () => {
    const rs = stripCommentsAndExtractLiterals(
      '/* a /* b */ c */ let s = r#"/api/ok"#; let q = \'\\\'\'; let m = "line1\nline2"; // "/api/skip"\nlet x = "keep";',
      'rs',
    );
    assert.ok(rs.literals.has('/api/ok'));
    assert.ok(rs.literals.has('line1\nline2'));
    assert.ok(rs.literals.has('keep'));
    assert.ok(!rs.literals.has('/api/skip'));
    assert.ok(!rs.code.includes('/api/skip'));

    const py = stripCommentsAndExtractLiterals('# "/no"\nx = "/yes"\n', 'py');
    assert.ok(py.literals.has('/yes'));
    assert.ok(!py.code.includes('/no'));
  });

  it('validates CDP helpers: viewports, Shadow DOM crawl script, live matching, and gallery XSS escaping', () => {
    assert.deepEqual(
      parseViewports(undefined).map((v) => v.name),
      ['1280x800', '390x844'],
    );
    assert.equal(parseViewports('390x844')[0]!.mobile, true);
    assert.throws(() => parseViewports('bad'));
    assert.throws(() => parseViewports('50x50'));

    // Execute DOM_CRAWL_SCRIPT against a minimal fake DOM with an open shadowRoot.
    const mkNode = (
      tag: string,
      attrs: Record<string, string>,
      opts: {text?: string; hidden?: boolean; shadow?: unknown[]} = {},
    ) => ({
      tagName: tag.toUpperCase(),
      id: attrs['id'] ?? '',
      hidden: Boolean(opts.hidden),
      textContent: opts.text ?? '',
      tabIndex: 0,
      classList: (attrs['class'] ?? '').split(/\s+/).filter(Boolean),
      getAttribute: (k: string) => (k in attrs ? attrs[k]! : null),
      hasAttribute: (k: string) => k in attrs,
      getBoundingClientRect: () => ({width: 80, height: 32}),
      shadowRoot: opts.shadow ? {querySelectorAll: () => opts.shadow} : null,
    });
    const shadowBtn = mkNode('button', {'data-action': 'shadow-go'}, {text: 'Go'});
    const hostEl = mkNode('div', {}, {shadow: [shadowBtn]});
    const hiddenBtn = mkNode('button', {'data-action': 'nope'}, {hidden: true});
    const bareA = mkNode('a', {});
    const ctx = vm.createContext({
      scopeRoot: {querySelectorAll: () => [hostEl, hiddenBtn, bareA]},
      getComputedStyle: () => ({display: 'block', visibility: 'visible'}),
    });
    const crawled = vm.runInContext(`(() => { ${DOM_CRAWL_SCRIPT} })()`, ctx) as Array<{
      tag: string;
      action: string;
      in_shadow_dom: boolean;
    }>;
    assert.equal(crawled.length, 1);
    assert.equal(crawled[0]!.action, 'shadow-go');
    assert.equal(crawled[0]!.in_shadow_dom, true);

    const staticAction = {
      id: 'action:control:a.ts:1:button:shadow-go',
      kind: 'action' as const,
      subtype: 'control' as const,
      package: 'alpha',
      file: 'a.ts',
      line: 1,
      label: 'Go',
      tag: 'button',
      selectors: {action: 'shadow-go'},
    };
    const baseLive = {
      view: 'board',
      tag: 'button',
      role: '',
      label: 'Go',
      id: '',
      testid: '',
      imp_id: '',
      action: 'shadow-go',
      part: '',
      aria_label: '',
      href: '',
      classes: [],
      in_shadow_dom: true,
      is_modal: false,
      visible: true,
      focusable: true,
    };
    assert.equal(matchLiveElementToStatic(baseLive, 'alpha', [staticAction], []), staticAction.id);
    assert.equal(
      matchLiveElementToStatic({...baseLive, action: 'dyn-only', label: 'Dynamic'}, 'alpha', [staticAction], []),
      null,
    );

    const html = renderScreenshotGalleryHtml({
      schema_version: 1,
      mode: 'seeded',
      scheme: 'dark',
      viewports: ['1280x800', '390x844'],
      out_dir: '/tmp/out',
      gallery: '/tmp/out/index.html',
      shots: [
        {
          id: 'view:page:a:x',
          kind: 'view',
          name: 'x',
          label: '<script>alert(1)</script>',
          package: 'a',
          viewport: '1280x800',
          width: 1280,
          height: 800,
          scheme: 'dark',
          file: 'view-x__1280x800.png',
          bytes: 123,
          source: 'a/plugin.toml:1',
        },
      ],
    });
    assert.ok(!html.includes('<script>alert(1)</script>'));
    assert.ok(html.includes('&lt;script&gt;alert(1)&lt;/script&gt;'));
  });

  it('runs CLI end-to-end and fails closed on invalid flags or --fail-on-holes', () => {
    assert.throws(() => parseCliArgs(['--unknown-flag']));
    assert.throws(() => parseCliArgs(['--screenshots']));
    assert.throws(() => parseCliArgs(['--max-holes', '-1']));
    assert.throws(() => parseCliArgs(['--max-holes', '']));
    assert.throws(() => parseCliArgs(['--max-holes', '   ']));
    assert.throws(() => parseCliArgs(['--live-mode', 'url']));
    assert.throws(() => parseCliArgs(['--url', 'file:///etc/passwd']));
    assert.throws(() => parseCliArgs(['--url', 'not-a-url']));
    assert.equal(parseCliArgs(['--url', 'http://127.0.0.1:8080']).baseUrl, 'http://127.0.0.1:8080');
    assert.equal(parseCliArgs(['--holes']).command, 'coverage');
    assert.equal(parseCliArgs(['--affected', 'main']).affectedBase, 'main');
    assert.equal(parseCliArgs(['--affected', '--files', 'a.ts,b.ts']).affectedBase, undefined);

    const proj = makeTmp('imp-map-cli-');
    const out = join(proj, 'out');
    writeFiles(proj, {
      'src/a.ts': `
        export function a(doc: Document) {
          const b = doc.createElement('imp-button');
          b.dataset['testid'] = 'ok-btn';
          return b;
        }
      `,
      'src/b.ts': `
        export function b(doc: Document) {
          const btn = doc.createElement('imp-button');
          btn.dataset['testid'] = 'hole-btn';
          return btn;
        }
      `,
      'tests/a.test.ts': `const q = '[data-testid="ok-btn"]'; void q;`,
    });

    const cliEnv = {
      ...process.env,
      TSC_BIN: process.env['TSC_BIN'] || discoverTscPath(REPO_ROOT),
    };
    const failRun = spawnSync(
      process.execPath,
      [
        '--experimental-strip-types',
        '--no-warnings',
        CLI_PATH,
        'coverage',
        '--root',
        proj,
        '--out',
        out,
        '--checklist',
        '--fail-on-holes',
      ],
      {encoding: 'utf8', env: cliEnv},
    );
    assert.equal(failRun.status, 1, failRun.stderr);
    for (const f of ['map.json', 'coverage.json', 'coverage_holes.md', 'checklist.json', 'checklist.md']) {
      assert.ok(existsSync(join(out, f)), `missing ${f}`);
    }
    const cov = JSON.parse(readFileSync(join(out, 'coverage.json'), 'utf8')) as {
      holes: Array<{label: string}>;
    };
    assert.deepEqual(cov.holes.map((h) => h.label), ['hole-btn']);

    const passAffected = spawnSync(
      process.execPath,
      [
        '--experimental-strip-types',
        '--no-warnings',
        CLI_PATH,
        'coverage',
        '--root',
        proj,
        '--affected',
        '--files',
        'tests/a.test.ts',
        '--format',
        'json',
        '--fail-on-holes',
      ],
      {encoding: 'utf8', env: cliEnv},
    );
    assert.equal(passAffected.status, 0, passAffected.stderr);
    const affCov = JSON.parse(passAffected.stdout) as {items: Array<{label: string}>};
    assert.deepEqual(affCov.items.map((i) => i.label), ['ok-btn']);
  });
});
