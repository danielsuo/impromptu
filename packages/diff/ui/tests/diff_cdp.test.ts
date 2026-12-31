// Headless Chrome CDP tests for Diff Mode (`packages/diff/ui`) mounted inside Workbench:
// - Bare `/?view=diff` picker (Needs my review, Authored, CC, Recent local) + zero new bottom-nav slots
// - Lazy `diff_view.{js,css}` loading (not fetched until a change opens)
// - 100%-coverage `Tour` (rationale, callouts, symbol_links, <imp-meter>, Remaining expanded, Mechanical collapsed)
// - Physical `Files` (tree, status glyphs, tabular-nums, filter/search, split >= 1024px, context expand, blame,
//   auto-collapse exceptions incl. orphan_dist_only & unresolved comments, safe image/binary/SVG)
// - Shared `diff_progress` reviewed tracking + lossless 1-tap/`m` `Tour <-> Files` pivot preserving open draft DOM
// - Stack, revision/interdiff (`base=last_seen`, honest InterdiffKind badge), and `Worktree|Staged|Unstaged` scope
// - Multi-party review bar & mobile `<imp-sheet>`, stale verdict, drift badges, suggested fix, comment-to-task
//   round-trip (`Fix with task` & `Start work on N comments`), SSE task/@agent update, `Addressed — view delta`,
//   `Resolve`/`Reopen`, hidden outbound `Publish` when write caps are false, disabled-plugin omission
// - Keyboard shortcuts, ARIA, 4 themes + `data-contrast="more"`, 0px overflow & >= 44px touch targets at
//   `375x812`, `443x862`, and `1440x900`.
import assert from 'node:assert/strict';
import { type ChildProcess, execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');
const DIFF_SHORTCUTS = JSON.parse(
  execFileSync(
    'python3',
    ['-c', 'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1]).read()).get("ui",{}).get("shortcuts",[])))', resolve(REPO_ROOT, 'packages/diff/plugin.toml')],
    { encoding: 'utf8' },
  ),
) as Array<Record<string, unknown>>;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const HASH = '0123456789abcdef';
const ONE_PX_PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBASc4220AAAAASUVORK5CYII=',
  'base64',
);

const MIME: Readonly<Record<string, string>> = Object.freeze({
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.png': 'image/png',
});

function findChromeBin(): string | null {
  for (const c of [process.env['IMP_CHROME_BIN'], process.env['CHROME_BIN'], '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser']) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const CHROME = findChromeBin();

function resolveAssetPath(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === `/assets/${HASH}/ui/bundle.css`) return resolve(REPO_ROOT, 'clients/web/dist/theme.css');
  if (clean.startsWith(`/assets/${HASH}/ui/components/`)) {
    const rest = clean.slice(`/assets/${HASH}/ui/components/`.length);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'clients/web/components', rest)
      : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'clients/web/dist/theme.css');
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice(13).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/components', rest) : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/theme', rest) : resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice(11);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/workbench/ui', rest) : resolve(REPO_ROOT, 'packages/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith(`/plugin-assets/diff/${HASH}/`)) {
    return resolve(REPO_ROOT, 'packages/diff', clean.slice(`/plugin-assets/diff/${HASH}/`.length));
  }
  return null;
}

const COMP_CSS = [
  'shell', 'pane', 'split', 'tabs', 'button', 'badge', 'icon', 'avatar', 'callout', 'checkbox',
  'chip', 'drawer', 'filter_box', 'input', 'markdown', 'meter', 'popover', 'select', 'sheet',
  'skeleton', 'state_card', 'textarea', 'omnibox', 'toolbar', 'code_block', 'section',
].map((n) => `<link rel="stylesheet" href="/components/${n}.css" />`).join('\n  ');

const HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <meta name="imp-asset-manifest" content="${HASH}" />
  <title>Diff Mode CDP</title>
  <script type="importmap">
  { "imports": { "@imp/core/": "/core/", "@imp/components/": "/components/", "@imp/theme": "/theme/index.js", "@imp/theme/": "/theme/" } }
  </script>
  <link rel="stylesheet" data-imp-ui-bundle href="/assets/${HASH}/ui/bundle.css" />
  <link rel="stylesheet" href="/theme/themes/warm-paper.css" />
  <link rel="stylesheet" href="/theme/themes/terminal.css" />
  <link rel="stylesheet" href="/theme/themes/terminal-one-dark.css" />
  <link rel="stylesheet" href="/workbench/shell.css" />
  <link rel="stylesheet" href="/workbench/topbar.css" />
  <link rel="stylesheet" href="/workbench/bottombar.css" />
  <link rel="stylesheet" href="/workbench/omnibox.css" />
  <link rel="stylesheet" href="/workbench/settings.css" />
  <link rel="stylesheet" href="/workbench/feedback.css" />
  ${COMP_CSS}
  <style>html, body, #app { margin: 0; padding: 0; height: 100%; overflow: hidden; }</style>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    window.__errors = [];
    window.addEventListener('error', (e) => window.__errors.push('err:' + e.message));
    window.addEventListener('unhandledrejection', (e) => window.__errors.push('rej:' + String(e.reason)));
    import * as clientMod from '/core/host/client.js';
    import * as themeMod from '/theme/theme.js';
    import * as wb from '/workbench/shell.js';
    themeMod.bootstrapTheme();
    const client = clientMod.createImpClient({ baseUrl: location.origin, mode: 'cookie' });
    const mounted = wb.mountWorkbench(document.getElementById('app'), {
      client,
      connectEvents: false,
      loadPlugins: true,
    });
    window.__cdp = { mounted, themeMod };
  </script>
</body>
</html>`;

const FILES = [
  { path: 'src/kernel/eval.lean', status: 'modified', category: 'source', added: 2, deleted: 1, file_hash: 'fh-eval', is_file_only: false, hunk_ids: ['h1', 'h2'] },
  { path: 'src/kernel/abi.c', status: 'added', category: 'source', added: 2, deleted: 0, file_hash: 'fh-abi', is_file_only: false, hunk_ids: ['h3'] },
  { path: 'ui/dist/gen.js', status: 'modified', category: 'generated', added: 1, deleted: 1, file_hash: 'fh-gen', is_file_only: false, hunk_ids: ['h4'] },
  { path: 'Cargo.lock', status: 'modified', category: 'lockfile', added: 1, deleted: 1, file_hash: 'fh-lock', is_file_only: false, hunk_ids: ['h5'] },
  { path: 'assets/icon.svg', status: 'modified', category: 'image', added: 1, deleted: 0, file_hash: 'fh-svg', is_file_only: false, hunk_ids: ['h6'] },
  { path: 'assets/shot.png', status: 'modified', category: 'image', added: 0, deleted: 0, file_hash: 'fh-png', is_file_only: true, size_bytes: 68, hunk_ids: [] },
  { path: 'assets/blob.bin', status: 'added', category: 'binary', added: 0, deleted: 0, file_hash: 'fh-bin', is_file_only: true, size_bytes: 1024, hunk_ids: [] },
];

const FILE_DIFFS: Record<string, Record<string, unknown>> = {
  'src/kernel/eval.lean': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'src/kernel/eval.lean', language: 'lean',
    hunks: [
      {
        hunk_id: 'h1', old_start: 10, old_count: 3, new_start: 10, new_count: 3, header_symbol: 'theorem step_sound',
        content_hash: 'c1', context_before_hash: 'b1', context_after_hash: 'a1',
        lines: [
          { kind: 'context', old_line: 10, new_line: 10, text: 'theorem step_sound (s : State) : Valid s := by' },
          { kind: 'del', old_line: 11, text: '  exact old_proof s' },
          { kind: 'add', new_line: 11, text: '  exact checked_proof s -- ' + 'x'.repeat(140) },
          { kind: 'context', old_line: 12, new_line: 12, text: '  done' },
        ],
      },
      {
        hunk_id: 'h2', old_start: 40, old_count: 2, new_start: 40, new_count: 3, header_symbol: 'def fuelLimit',
        content_hash: 'c2', context_before_hash: 'b2', context_after_hash: 'a2',
        lines: [
          { kind: 'context', old_line: 40, new_line: 40, text: 'namespace Kernel' },
          { kind: 'add', new_line: 41, text: 'def fuelLimit : Nat := 1024' },
          { kind: 'context', old_line: 41, new_line: 42, text: 'end Kernel' },
        ],
      },
    ],
  },
  'src/kernel/abi.c': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'src/kernel/abi.c', language: 'c',
    hunks: [{
      hunk_id: 'h3', old_start: 1, old_count: 0, new_start: 1, new_count: 2, header_symbol: 'int kernel_step(void)',
      content_hash: 'c3', context_before_hash: 'b3', context_after_hash: 'a3',
      lines: [
        { kind: 'add', new_line: 1, text: 'int kernel_step(int fuel) {' },
        { kind: 'add', new_line: 2, text: '  return fuel > 0 ? 0 : -1; }' },
      ],
    }],
  },
  'ui/dist/gen.js': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'ui/dist/gen.js', language: 'js',
    hunks: [{
      hunk_id: 'h4', old_start: 1, old_count: 1, new_start: 1, new_count: 1,
      content_hash: 'c4', context_before_hash: 'b4', context_after_hash: 'a4',
      lines: [{ kind: 'del', old_line: 1, text: 'export const v=1;' }, { kind: 'add', new_line: 1, text: 'export const v=2;' }],
    }],
  },
  'Cargo.lock': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'Cargo.lock', language: 'toml',
    hunks: [{
      hunk_id: 'h5', old_start: 1, old_count: 1, new_start: 1, new_count: 1,
      content_hash: 'c5', context_before_hash: 'b5', context_after_hash: 'a5',
      lines: [{ kind: 'del', old_line: 1, text: 'version = "1.0.0"' }, { kind: 'add', new_line: 1, text: 'version = "1.0.1"' }],
    }],
  },
  'assets/icon.svg': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'assets/icon.svg', language: 'xml',
    hunks: [{
      hunk_id: 'h6', old_start: 1, old_count: 0, new_start: 1, new_count: 1,
      content_hash: 'c6', context_before_hash: 'b6', context_after_hash: 'a6',
      lines: [{ kind: 'add', new_line: 1, text: '<svg id="evil-svg"><script>window.__xss=1</script></svg>' }],
    }],
  },
  'assets/shot.png': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'assets/shot.png', hunks: [],
    binary: {
      mime_type: 'image/png', old_size_bytes: 60, new_size_bytes: 68,
      old_sha256: 'a'.repeat(64), new_sha256: 'b'.repeat(64),
      old_blob_ref: 'blob:png1', new_blob_ref: 'blob:png2', safe_inline_image: true,
    },
  },
  'assets/blob.bin': {
    schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: 'assets/blob.bin', hunks: [],
    binary: { mime_type: 'application/octet-stream', new_size_bytes: 1024, new_sha256: 'c'.repeat(64), safe_inline_image: false },
  },
};

function makeSnapshot(ref: string, rev: string, base: string, scope: string) {
  if (ref === 'git:orphan') {
    return {
      schema_version: 1, change_ref: ref, change_key: 'ck-orphan', provider: 'git',
      title: 'Orphan bundle only', description: '', state: 'draft', mutable: true,
      rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'sh-o' }, revisions: [{ rev_id: '1', ordinal: 1, snapshot_hash: 'sh-o' }],
      stats: { files: 1, added: 1, deleted: 1, hunks: 1, file_only: 0, orphan_dist_only: true },
      caps: { staged_index: false }, files: [FILES[2]],
    };
  }
  const toRev = rev || '2';
  const isStack2 = ref === 'review:acme:43';
  const isLong = ref === 'review:acme:long';
  const interdiff = base ? {
    from_rev: base === 'last_seen' ? '1' : base, to_rev: toRev,
    kind: base === 'last_seen' ? 'rebased_3way' : 'fallback_raw',
    base_moved: true, from_snapshot_hash: 'sh-1', to_snapshot_hash: 'sh-2',
  } : undefined;
  const title = isStack2
    ? 'Part 2: Wire verifier harness'
    : isLong
      ? `[DRAFT] [kernel] Minimize trusted evaluator TCB: 2,583 -> 1,658 SLOC (-35.8%, 1.335x), 9 -> 4 externs (R4)${scope ? ` (${scope})` : ''}`
      : `Part 1: Checked kernel step${scope ? ` (${scope})` : ''}`;
  return {
    schema_version: 1, change_ref: ref, change_key: isStack2 ? 'ck-43' : isLong ? 'ck-long' : 'ck-42', provider: 'acme',
    title,
    description: isLong ? 'Replaces unchecked proof with bounded fuel ABI.\n\n'.repeat(12) : 'Replaces unchecked proof with bounded fuel ABI.',
    state: isLong ? 'draft' : 'pending', mutable: true, external_url: 'https://example.invalid/review/42',
    rev: { rev_id: toRev, ordinal: Number(toRev) || 2, snapshot_hash: `sh-${toRev}`, base_rev: 'b1' },
    revisions: [
      { rev_id: '1', ordinal: 1, snapshot_hash: 'sh-1', label: 'rev 1' },
      { rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', label: 'rev 2' },
    ],
    stack: {
      active_idx: isStack2 ? 1 : 0,
      cumulative_ref: 'review:acme:42..43',
      entries: [
        { change_ref: 'review:acme:42', title: 'Checked kernel step', rev_id: '2' },
        { change_ref: 'review:acme:43', title: 'Wire verifier harness', rev_id: '1' },
      ],
    },
    ...(interdiff ? { interdiff } : {}),
    stats: { files: FILES.length, added: isLong ? 3182 : 7, deleted: isLong ? 4579 : 3, hunks: 6, file_only: 2 },
    caps: { context: true, blame: true, interdiff: true, blobs: true, stack: true, staged_index: true, ignore_whitespace: true },
    files: FILES,
  };
}

const TOUR = {
  tour_id: 'tour-1', change_key: 'ck-42', snapshot_hash: 'sh-2', schema_version: 1,
  source: 'synthesized', ordering: 'contract-first',
  overview: 'Start with the soundness proof and matching C ABI, then check remaining assets.',
  slices: [
    {
      slice_id: 's-core', title: 'Soundness proof & C ABI', role: 'core',
      rationale: 'Pairs the Lean theorem with the bounded C entry point.',
      hunk_refs: ['h1', 'h3'], file_only_refs: [], default_expanded: true,
      callouts: [{ kind: 'invariant', text: 'Fuel must remain strictly positive.', hunk_id: 'h3', line_span: { side: 'new', start: 2, end: 2 } }],
      symbol_links: [{ from_hunk: 'h1', to_hunk: 'h3', label: 'kernel_step', line: 1 }],
    },
    {
      slice_id: 's-rem', title: 'Remaining (unclassified)', role: 'remaining',
      rationale: 'Unclassified items kept expanded for full inspection.',
      hunk_refs: ['h2', 'h6'], file_only_refs: ['assets/shot.png', 'assets/blob.bin'], default_expanded: true,
    },
    {
      slice_id: 's-mech', title: 'Mechanical / generated', role: 'mechanical',
      rationale: 'Generated output bundle.',
      hunk_refs: ['h4'], file_only_refs: [], default_expanded: false,
    },
    {
      slice_id: 's-lock', title: 'Lockfile bump', role: 'config',
      rationale: 'Pinned dependency update.',
      hunk_refs: ['h5'], file_only_refs: [], default_expanded: true,
    },
  ],
  coverage: {
    total_hunks: 6, covered_hunks: 6, remaining_hunks: 2, generated_hunks: 1,
    total_file_only: 2, covered_file_only: 2, remaining_file_only: 2, generated_file_only: 0,
    total_changed_lines: 10, covered_changed_lines: 10, verified: true,
  },
};

function initialComments() {
  const now = Date.now() - 60_000;
  return [
    {
      id: 'c-shift', version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
      kind: 'action', status: 'open', publish_state: 'published', is_reply: false,
      anchor: { kind: 'line', path: 'src/kernel/eval.lean', side: 'new', line: 9, hunk_id: 'h1', rev_id: '1', snapshot_hash: 'sh-1', quote: 'exact old_proof s' },
      resolved_anchor: { status: 'shifted', original_rev_id: '1', path: 'src/kernel/eval.lean', hunk_id: 'h1', side: 'new', start_line: 11, end_line: 11 },
      body: 'Confirm zero-fuel termination case.',
      author: { id: 'alice', display_name: 'Alice', kind: 'human' },
      linked_task_ids: [], created_at_ms: now, updated_at_ms: now,
    },
    {
      id: 'c-mod', version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
      kind: 'finding', status: 'addressed', publish_state: 'published', is_reply: false,
      anchor: { kind: 'line', path: 'src/kernel/abi.c', side: 'new', line: 2, hunk_id: 'h3', rev_id: '1', snapshot_hash: 'sh-1', quote: 'return 0;' },
      resolved_anchor: { status: 'modified', original_rev_id: '1', path: 'src/kernel/abi.c', hunk_id: 'h3', side: 'new', start_line: 2, end_line: 2 },
      body: 'Return explicit error code on non-positive fuel.',
      author: { id: 'lint', display_name: 'StaticLint', kind: 'analyzer' },
      finding: { analyzer: 'StaticLint', category: 'bounds', severity: 'warning' },
      suggested_fix: { description: 'Guard fuel <= 0', replacements: [{ path: 'src/kernel/abi.c', start_line: 2, end_line: 2, new_content: '  if (fuel <= 0) return -1;\n  return 0;' }] },
      resolution_ref: { task_id: 'task-80', from_rev: '1', to_rev: '2', to_snapshot_hash: 'sh-2', summary: 'Added guard', touched_anchor: true },
      linked_task_ids: ['task-80'], created_at_ms: now + 1, updated_at_ms: now + 1,
    },
    {
      id: 'c-lock', version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
      kind: 'question', status: 'open', publish_state: 'local_only', is_reply: false,
      anchor: { kind: 'file', path: 'Cargo.lock', rev_id: '2', snapshot_hash: 'sh-2' },
      body: 'Why did this lockfile bump?',
      author: { id: 'bob', display_name: 'Bob', kind: 'human' },
      linked_task_ids: [], created_at_ms: now + 2, updated_at_ms: now + 2,
    },
    {
      id: 'c-out', version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
      kind: 'note', status: 'open', publish_state: 'published', is_reply: false,
      anchor: { kind: 'line', path: 'src/removed.c', side: 'new', line: 3, rev_id: '1', snapshot_hash: 'sh-1', quote: 'old();' },
      resolved_anchor: { status: 'outdated', original_rev_id: '1', path: 'src/removed.c' },
      body: 'Removed file note.',
      author: { id: 'alice', display_name: 'Alice', kind: 'human' },
      linked_task_ids: [], created_at_ms: now + 3, updated_at_ms: now + 3,
    },
    {
      id: 'c-det', version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
      kind: 'note', status: 'open', publish_state: 'local_draft', is_reply: false,
      anchor: { kind: 'slice', slice_id: 'old-slice', tour_id: 'tour-0', slice_title: 'Legacy', member_hunk_ids: ['h1'], rev_id: '1', snapshot_hash: 'sh-1' },
      resolved_anchor: { status: 'detached', original_rev_id: '1', surviving_hunk_ids: ['h1'] },
      body: 'Prior tour observation.',
      author: { id: 'bob', display_name: 'Bob', kind: 'human' },
      linked_task_ids: [], created_at_ms: now + 4, updated_at_ms: now + 4,
    },
  ];
}

interface Cdp { send(m: string, p?: Record<string, unknown>): Promise<Record<string, unknown>>; close(): void; }

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
  await new Promise<void>((ok, err) => { ws.addEventListener('open', () => ok(), { once: true }); ws.addEventListener('error', err, { once: true }); });
  let seq = 1;
  const map = new Map<number, { ok: (v: Record<string, unknown>) => void; err: (e: Error) => void }>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
    const h = m.id ? map.get(m.id) : undefined;
    if (h) { map.delete(m.id!); m.error ? h.err(new Error(m.error.message)) : h.ok(m.result ?? {}); }
  });
  return {
    send: (method, params) => new Promise((ok, err) => { const id = seq++; map.set(id, { ok, err }); ws.send(JSON.stringify({ id, method, params })); }),
    close: () => ws.close(),
  };
}

async function evalJs<T = unknown>(cdp: Cdp, body: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', { expression: `(async () => { ${body} })()`, returnByValue: true, awaitPromise: true });
  const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (exc) throw new Error(`JS error: ${exc.exception?.description ?? exc.text}`);
  return (out['result'] as { value?: T } | undefined)?.value as T;
}

async function waitFor(cdp: Cdp, pred: string, label: string, ms = 8000): Promise<void> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await evalJs<boolean>(cdp, `return Boolean(${pred});`)) return;
    await new Promise((r) => setTimeout(r, 80));
  }
  throw new Error(`Timed out waiting for: ${label}`);
}

const readBody = (req: IncomingMessage): Promise<Record<string, unknown>> =>
  new Promise((ok) => {
    let s = '';
    req.on('data', (c) => { s += String(c); });
    req.on('end', () => ok(s ? (JSON.parse(s) as Record<string, unknown>) : {}));
  });

describe('packages/diff/ui CDP', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: ReturnType<typeof createServer>;
  let port = 0;
  let chrome: ChildProcess;
  let wsUrl = '';
  let tmp = '';
  let diffDisabled = false;
  let diffViewFetches = 0;
  let contextFetches = 0;
  let blameFetches = 0;
  let reviewed = new Set<string>();
  let progressVer = 1;
  let comments: Array<Record<string, unknown>> = initialComments();
  let nextTask = 90;
  let taskState: Record<string, { status: string; assignee: string; title: string }> = {
    'task-80': { status: 'in_progress', assignee: 'agent:worker-80', title: 'Guard fuel' },
  };
  let lastSubmit: Record<string, unknown> | null = null;
  let lastScope = '';
  let diffGets: Array<{ url: string; inm: string | null; status: number }> = [];
  let snapDelayMs = 0;
  let fileDelayMs = 0;
  let s7Rev = '1';
  let force401 = false;
  let extraPickerItems: Array<Record<string, unknown>> = [];
  let holdDiffPosts = new Set<string>();
  let reviewGets = 0;
  const heldDiffPosts: Array<{ path: string; body: Record<string, unknown>; proceed: () => void; fail: (code: number, msg: string) => void }> = [];

  const resetMock = () => {
    diffDisabled = false;
    reviewed = new Set();
    progressVer = 1;
    comments = initialComments();
    nextTask = 90;
    lastSubmit = null;
    lastScope = '';
    contextFetches = 0;
    blameFetches = 0;
    diffGets = [];
    snapDelayMs = 0;
    fileDelayMs = 0;
    s7Rev = '1';
    force401 = false;
    extraPickerItems = [];
    holdDiffPosts = new Set();
    reviewGets = 0;
    while (heldDiffPosts.length) heldDiffPosts.shift()!.proceed();
    taskState = { 'task-80': { status: 'in_progress', assignee: 'agent:worker-80', title: 'Guard fuel' } };
  };

  before(async () => {
    if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but Chrome missing');
    server = createServer(async (req: IncomingMessage, res: ServerResponse) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const json = (v: unknown, code = 200, extra: Record<string, string> = {}) => {
        res.writeHead(code, { 'content-type': 'application/json', ...extra });
        res.end(code === 304 ? '' : JSON.stringify(v));
      };
      const sendEtag = (v: unknown, etag: string) => {
        const inm = req.headers['if-none-match'] ?? null;
        const code = inm === etag ? 304 : 200;
        diffGets.push({ url: `${u.pathname}${u.search}`, inm, status: code });
        json(v, code, { etag, 'cache-control': 'private, no-cache', vary: 'Cookie, Authorization' });
      };
      if (u.pathname === '/') { res.writeHead(200, { 'content-type': MIME['.html'] }); res.end(HTML); return; }
      if (u.pathname.includes('diff_view.')) diffViewFetches++;
      if (u.pathname === '/api/mvp/plugins') {
        return json(diffDisabled ? { enabled: [], disabled: ['diff'] } : {
          enabled: [{
            name: 'diff', trust: 'first-party', ring: 'ring1a',
            entryUrl: `/plugin-assets/diff/${HASH}/ui/dist/index.js`,
            styleUrls: [`/plugin-assets/diff/${HASH}/ui/diff.css`],
            omnibox: { enabled: true },
            pages: [{
              id: 'diff',
              title: 'Diff',
              description: 'Inspect physical diffs, 100%-coverage conceptual tours, and multi-party reviews.',
              icon: 'code',
              ariaLabel: 'Diff',
              nav: 'none',
              defaultPriority: 900,
              mode: 'module',
              layout: 'pane',
              widget: 'diff.view',
              params: ['change', 'rev', 'base', 'tab', 'task', 'section', 'focus', 'scope', 'filter', 'q'],
              filterParams: ['tab', 'filter', 'q'],
              unwindParams: ['focus', 'section', 'base', 'rev', 'change'],
              slash: 'diff',
              slashArgParam: 'change',
              omnibox: true,
              focus: true,
              search: { enabled: true, label: 'Diff', placeholder: 'Search diff\u2026', icon: 'code' },
            }],
            shortcuts: DIFF_SHORTCUTS,
          }],
          disabled: [],
        });
      }
      if (u.pathname === '/api/settings') {
        return json({ sections: [], effective: {}, disabled_plugins: diffDisabled ? ['diff'] : [], pendingRestartKeys: [] });
      }
      if (u.pathname === '/api/diff/changes') {
        const sc = u.searchParams.get('scope') || 'incoming';
        return json({
          schema_version: 1,
          providers: [{ id: 'git', schemes: ['git'], display_name: 'Git' }, { id: 'acme', schemes: ['review:acme'], display_name: 'Acme' }],
          review_providers: [{ id: 'acme', schemes: ['review:acme'], display_name: 'Acme', caps: { list_changes: true, publish_comments: false } }],
          page: {
            schema_version: 1,
            items: [{
              change_ref: 'review:acme:42', change_key: 'ck-42', provider: 'acme',
              title: `[${sc}] Checked kernel step`, state: 'pending', author: 'Alice',
              latest_rev: '2', unresolved_count: 5, in_attention: sc === 'incoming',
              stats: { files: 7, added: 7, deleted: 3 }, updated_at_ms: Date.now() - 120_000,
            }, ...extraPickerItems],
          },
        });
      }
      if (force401 && u.pathname.startsWith('/api/diff/')) {
        diffGets.push({ url: `${u.pathname}${u.search}`, inm: req.headers['if-none-match'] ?? null, status: 401 });
        return json({ error: 'unauthorized' }, 401);
      }
      if (u.pathname === '/api/diff/snapshot') {
        if (snapDelayMs > 0) await new Promise((r) => setTimeout(r, snapDelayMs));
        const ref = u.searchParams.get('change_ref') ?? 'review:acme:42';
        if (ref === 'review:acme:single') {
          const base = u.searchParams.get('base') ?? '';
          return sendEtag({
            schema_version: 1, change_ref: ref, change_key: 'ck-single', provider: 'acme',
            title: 'Single rev change', description: '', state: 'draft', mutable: true,
            external_url: 'https://example.invalid/review/single',
            rev: { rev_id: 's1', ordinal: 1, snapshot_hash: 'sh-s1' },
            revisions: [{ rev_id: 's1', ordinal: 1, snapshot_hash: 'sh-s1', label: 's1' }],
            stats: { files: 2, added: 3, deleted: 0, hunks: 3, file_only: 0 },
            caps: { context: true, interdiff: true, ignore_whitespace: true },
            files: [
              { path: 'alpha.rs', status: 'modified', category: 'source', added: 2, deleted: 0, file_hash: 'fh-a', is_file_only: false, hunk_ids: ['sa1', 'sa2'], external_url: 'https://example.invalid/review/single/alpha.rs' },
              { path: 'beta.rs', status: 'modified', category: 'source', added: 1, deleted: 0, file_hash: 'fh-b', is_file_only: false, hunk_ids: ['sb1'], external_url: 'https://example.invalid/review/single/beta.rs' },
            ],
          }, `W/"single-${base}"`);
        }
        if (ref === 'git:empty') {
          return sendEtag({
            schema_version: 1, change_ref: ref, change_key: 'ck-empty', provider: 'git',
            title: 'Empty change', description: '', state: 'draft', mutable: true,
            rev: { rev_id: '1', ordinal: 1, snapshot_hash: 'sh-empty' }, revisions: [{ rev_id: '1', ordinal: 1, snapshot_hash: 'sh-empty' }],
            stats: { files: 0, added: 0, deleted: 0, hunks: 0, file_only: 0 }, caps: {}, files: [],
          }, 'W/"empty-1"');
        }
        if (ref === 'git:s7' || ref === 'git:s7-next') {
          const sh = `s7-h${s7Rev}`;
          const fs = [0, 1, 2, 3].map((i) => ({
            path: `src/s7_${i}.rs`, status: 'modified', category: 'source', added: 1, deleted: 0,
            file_hash: `fh-${sh}-${i}`, is_file_only: false, hunk_ids: [`sh${i}`],
          }));
          return sendEtag({
            schema_version: 1, change_ref: ref, change_key: `ck-${ref}`, provider: 'git',
            title: `S7 ${ref} rev ${s7Rev}`, description: '', state: 'pending', mutable: true,
            rev: { rev_id: s7Rev, ordinal: Number(s7Rev), snapshot_hash: sh },
            revisions: [{ rev_id: s7Rev, ordinal: Number(s7Rev), snapshot_hash: sh }],
            stats: { files: 4, added: 4, deleted: 0, hunks: 4, file_only: 0 }, caps: {}, files: fs,
          }, `W/"snap-${ref}-${sh}"`);
        }
        lastScope = u.searchParams.get('scope') ?? '';
        const snap = makeSnapshot(ref, u.searchParams.get('rev') ?? '', u.searchParams.get('base') ?? '', lastScope);
        return sendEtag(snap, `W/"snap-${ref}-${snap.rev.snapshot_hash}-${u.searchParams.get('base') ?? ''}-${lastScope}"`);
      }
      if (u.pathname === '/api/diff/tour') {
        const ref = u.searchParams.get('change_ref') ?? '';
        if (ref === 'git:s7' || ref === 'git:s7-next') {
          const sh = u.searchParams.get('snapshot_hash') || `s7-h${s7Rev}`;
          return sendEtag({
            tour_id: `tour-${sh}`, change_key: `ck-${ref}`, snapshot_hash: sh, schema_version: 1,
            source: 'deterministic', ordering: 'dependency', overview: 'Four slices.',
            slices: [0, 1, 2, 3].map((i) => ({
              slice_id: `s7-${i}`, title: `Slice ${i}`, role: 'core', rationale: `Step ${i}`,
              hunk_refs: [`sh${i}`], file_only_refs: [], default_expanded: i === 0,
            })),
            coverage: { total_hunks: 4, covered_hunks: 4, remaining_hunks: 0, generated_hunks: 0, total_file_only: 0, covered_file_only: 0, total_changed_lines: 4, covered_changed_lines: 4, verified: true },
          }, `W/"tour-${ref}-${sh}"`);
        }
        if (ref === 'review:acme:single') {
          return sendEtag({
            tour_id: 'tour-s1', change_key: 'ck-single', snapshot_hash: 'sh-s1', schema_version: 1,
            source: 'synthesized', ordering: 'dependency', overview: 'One slice.',
            slices: [{
              slice_id: 'ss-1', title: 'Only slice', role: 'core', rationale: 'Single step.',
              hunk_refs: ['sa1', 'sa2', 'sb1'], file_only_refs: [], default_expanded: true,
              callouts: [
                { kind: 'risk', text: 'Dead target', hunk_id: 'h-missing' },
                { kind: 'invariant', text: 'Live target', hunk_id: 'sa1' },
              ],
              symbol_links: [{ from_hunk: 'sa1', to_hunk: 'h-missing', label: 'ghost' }],
            }],
            coverage: { total_hunks: 3, covered_hunks: 3, remaining_hunks: 0, generated_hunks: 0, total_file_only: 0, covered_file_only: 0, total_changed_lines: 3, covered_changed_lines: 3, verified: true },
          }, 'W/"tour-s1"');
        }
        if (ref === 'git:empty') {
          return sendEtag({
            tour_id: 'tour-empty', change_key: 'ck-empty', snapshot_hash: 'sh-empty', schema_version: 1,
            source: 'deterministic', ordering: 'path', overview: '', slices: [],
            coverage: { total_hunks: 0, covered_hunks: 0, remaining_hunks: 0, generated_hunks: 0, total_file_only: 0, covered_file_only: 0, total_changed_lines: 0, covered_changed_lines: 0, verified: true },
          }, 'W/"tour-empty"');
        }
        if (ref === 'git:orphan') {
          return json({
            tour_id: 'tour-o', change_key: 'ck-orphan', snapshot_hash: 'sh-o', schema_version: 1,
            source: 'deterministic', ordering: 'path', overview: '',
            slices: [{ slice_id: 's-m', title: 'Mechanical / generated', role: 'mechanical', rationale: 'Gen', hunk_refs: ['h4'], file_only_refs: [], default_expanded: false }],
            coverage: { total_hunks: 1, covered_hunks: 1, remaining_hunks: 0, generated_hunks: 1, total_file_only: 0, covered_file_only: 0, remaining_file_only: 0, generated_file_only: 0, total_changed_lines: 2, covered_changed_lines: 2, verified: true },
          });
        }
        return sendEtag(TOUR, 'W/"tour-1"');
      }
      if (u.pathname === '/api/diff/file') {
        const p = u.searchParams.get('path') ?? '';
        const kind = u.searchParams.get('kind') ?? 'diff';
        if (kind === 'context') {
          contextFetches++;
          const st = Number(u.searchParams.get('start') ?? 1);
          const en = Math.min(st + 2, Number(u.searchParams.get('end') ?? st));
          const lines = [];
          for (let l = st; l <= en; l++) lines.push({ line: l, text: `-- ctx line ${l}` });
          return json({ schema_version: 1, side: u.searchParams.get('side') ?? 'new', start: st, end: en, total_lines: 60, lines });
        }
        if (kind === 'blame') {
          blameFetches++;
          return json([{ side: 'new', start: 1, end: 50, commit: 'abc1234', author: 'Alice', summary: 'init' }]);
        }
        if (p === 'alpha.rs' || p === 'beta.rs') {
          const hs = p === 'alpha.rs'
            ? [
                { hunk_id: 'sa1', old_start: 10, old_count: 0, new_start: 10, new_count: 1, content_hash: 'ca1', context_before_hash: 'b', context_after_hash: 'a', lines: [{ kind: 'add', new_line: 10, text: 'let a = 1;' }] },
                { hunk_id: 'sa2', old_start: 40, old_count: 0, new_start: 40, new_count: 1, content_hash: 'ca2', context_before_hash: 'b', context_after_hash: 'a', lines: [{ kind: 'add', new_line: 40, text: 'let b = 2;' }] },
              ]
            : [{ hunk_id: 'sb1', old_start: 1, old_count: 0, new_start: 1, new_count: 1, content_hash: 'cb1', context_before_hash: 'b', context_after_hash: 'a', lines: [{ kind: 'add', new_line: 1, text: 'let c = 3;' }] }];
          return json({ schema_version: 1, change_ref: 'review:acme:single', snapshot_hash: 'sh-s1', path: p, language: 'rust', hunks: hs });
        }
        const s7m = /^src\/s7_(\d)\.rs$/.exec(p);
        if (s7m) {
          const sh = u.searchParams.get('snapshot_hash') || `s7-h${s7Rev}`;
          const i = s7m[1]!;
          const rec = { url: `${u.pathname}${u.search}`, inm: req.headers['if-none-match'] ?? null, status: 200 };
          diffGets.push(rec);
          if (fileDelayMs > 0) await new Promise((r) => setTimeout(r, fileDelayMs));
          return json({
            schema_version: 1, change_ref: u.searchParams.get('change_ref') ?? 'git:s7', snapshot_hash: sh, path: p, language: 'rust',
            hunks: [{
              hunk_id: `sh${i}`, old_start: 1, old_count: 0, new_start: 1, new_count: 1,
              content_hash: `c-${sh}-${i}`, context_before_hash: 'b', context_after_hash: 'a',
              lines: [{ kind: 'add', new_line: 1, text: `fn slice_${i}_${sh.replace('-', '_')}() {}` }],
            }],
          }, 200, { etag: `W/"f-${sh}-${i}"`, 'cache-control': 'private, no-cache' });
        }
        return json(FILE_DIFFS[p] ?? { schema_version: 1, change_ref: 'review:acme:42', snapshot_hash: 'sh-2', path: p, hunks: [] });
      }
      if (u.pathname === '/api/diff/review') {
        reviewGets++;
        const ref = u.searchParams.get('change_ref') ?? '';
        if (ref === 'review:acme:single') {
          const now = Date.now() - 10_000;
          return json({
            schema_version: 1, change_ref: ref, change_key: 'ck-single',
            review: {
              id: 'rv-s1', version: 1, change_key: 'ck-single', status: 'open', synced_at_ms: now,
              review: {
                change_ref: ref, provider: 'acme', state: 'draft', latest_rev: 's1',
                caps: { list_changes: true, publish_comments: true, publish_replies: true },
                participants: [{ id: 'carol', display_name: 'Carol', kind: 'human', role: 'author' }],
                requirements: [], checks: [],
              },
            },
            comments: [
              {
                id: 'cs-bad', version: 1, change_ref: ref, change_key: 'ck-single',
                kind: 'finding', status: 'open', publish_state: 'published', is_reply: false,
                anchor: { kind: 'line', path: 'other.py', side: 'new', line: 1, rev_id: 's1', snapshot_hash: 'sh-s1' },
                resolved_anchor: { status: 'outdated', original_rev_id: 's1', path: 'other.py' },
                body: 'Schemeless link finding.',
                author: { id: 'lint', display_name: 'StaticLint', kind: 'analyzer' },
                external: { provider: 'acme', external_id: 'e1', external_thread_id: 't1', external_url: 'docs/advice#rule' },
                linked_task_ids: [], created_at_ms: now, updated_at_ms: now,
              },
              {
                id: 'cs-ok', version: 1, change_ref: ref, change_key: 'ck-single',
                kind: 'finding', status: 'open', publish_state: 'published', is_reply: false,
                anchor: { kind: 'line', path: 'alpha.rs', side: 'new', line: 10, hunk_id: 'sa1', rev_id: 's1', snapshot_hash: 'sh-s1' },
                resolved_anchor: { status: 'exact', original_rev_id: 's1', path: 'alpha.rs', hunk_id: 'sa1', side: 'new', start_line: 10, end_line: 10 },
                body: 'Valid link finding.',
                author: { id: 'lint', display_name: 'StaticLint', kind: 'analyzer' },
                external: { provider: 'acme', external_id: 'e2', external_thread_id: 't2', external_url: 'https://example.invalid/doc#ok' },
                linked_task_ids: [], created_at_ms: now, updated_at_ms: now,
              },
            ],
            unresolved_count: 2,
            progress: { id: 'pr-s1', version: 1, change_key: 'ck-single', principal: 'human:dev', last_seen_rev: 's1', reviewed_hashes: [], updated_at_ms: now },
          });
        }
        if (ref.startsWith('git:s7') || ref === 'git:empty') {
          return json({ schema_version: 1, change_ref: ref, change_key: `ck-${ref}`, review: null, comments: [], unresolved_count: 0 });
        }
        const unr = comments.filter((c) => !c['is_reply'] && c['status'] !== 'resolved').length;
        return json({
          schema_version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
          review: {
            id: 'rv-1', version: 1, change_key: 'ck-42', status: 'open', synced_at_ms: Date.now(),
            review: {
              change_ref: 'review:acme:42', provider: 'acme', state: 'pending', latest_rev: '2',
              caps: { list_changes: true, checks: true, requirements: true, publish_comments: false, publish_replies: false, remote_resolve: false, votes: false },
              participants: [
                { id: 'carol', display_name: 'Carol', kind: 'human', role: 'author' },
                { id: 'alice', display_name: 'Alice', kind: 'human', role: 'required_reviewer', verdict: 'approved', verdict_rev: '1', in_attention: true },
              ],
              requirements: [{ id: 'r1', label: 'Approval', kind: 'approval', state: 'satisfied' }, { id: 'r2', label: 'Owners', kind: 'ownership', state: 'pending' }],
              checks: [{ id: 'k1', name: 'Unit tests', state: 'passed' }, { id: 'k2', name: 'StaticLint', state: 'warning', findings: 1 }],
            },
          },
          comments, unresolved_count: unr,
          progress: { id: 'pr-1', version: progressVer, change_key: 'ck-42', principal: 'human:dev', last_seen_rev: '1', reviewed_hashes: [...reviewed], updated_at_ms: Date.now() },
        });
      }
      if (u.pathname === '/api/diff/progress' && req.method === 'POST') {
        const b = await readBody(req);
        if (holdDiffPosts.has(u.pathname)) {
          const ok = await new Promise<boolean>((res) => heldDiffPosts.push({
            path: u.pathname, body: b, proceed: () => res(true),
            fail: (code, msg) => { json({ ok: false, error: msg }, code); res(false); },
          }));
          if (!ok) return;
        }
        for (const h of (b['add_reviewed_hashes'] as string[] | undefined) ?? []) reviewed.add(h);
        for (const h of (b['remove_reviewed_hashes'] as string[] | undefined) ?? []) reviewed.delete(h);
        progressVer++;
        return json({ id: 'pr-1', version: progressVer, change_key: 'ck-42', principal: 'human:dev', last_seen_rev: '2', reviewed_hashes: [...reviewed], updated_at_ms: Date.now() });
      }
      if (u.pathname === '/api/diff/reviews' && req.method === 'POST') {
        const b = await readBody(req);
        lastSubmit = b;
        const tid = `task-${nextTask++}`;
        taskState[tid] = { status: 'in_progress', assignee: 'agent:worker-fix', title: 'Address review' };
        const created: string[] = [];
        for (const d of (b['drafts'] as Array<Record<string, unknown>> | undefined) ?? []) {
          const cid = `c-new-${comments.length + 1}`;
          created.push(cid);
          comments.push({
            id: cid, version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
            kind: d['kind'], status: d['kind'] === 'action' ? 'in_progress' : 'open',
            publish_state: d['publish_state'], is_reply: false, anchor: d['anchor'], body: d['body'],
            author: { id: 'dev', display_name: 'Dev', kind: 'human' },
            linked_task_ids: d['kind'] === 'action' ? [tid] : [], created_at_ms: Date.now(), updated_at_ms: Date.now(),
          });
        }
        for (const s of (b['selected_comments'] as Array<Record<string, unknown>> | undefined) ?? []) {
          const c = comments.find((x) => x['id'] === s['comment_id']);
          if (c) { c['status'] = 'in_progress'; c['version'] = Number(c['version']) + 1; c['linked_task_ids'] = [tid]; }
        }
        return json({
          client_op_id: b['client_op_id'], change_ref: 'review:acme:42', change_key: 'ck-42',
          mode: b['mode'] ?? 'amend', created_comment_ids: created,
          tasks: [{ task_id: tid, title: 'Address review', mode: b['mode'] ?? 'amend', comment_ids: created, file_scopes: [] }],
          deduplicated: false,
        });
      }
      const resM = /^\/api\/diff\/comments\/([^/]+)\/(resolve|reply)$/.exec(u.pathname);
      if (resM && req.method === 'POST') {
        const b = await readBody(req);
        if (holdDiffPosts.has(u.pathname)) {
          const ok = await new Promise<boolean>((res) => heldDiffPosts.push({
            path: u.pathname, body: b, proceed: () => res(true),
            fail: (code, msg) => { json({ ok: false, error: msg }, code); res(false); },
          }));
          if (!ok) return;
        }
        const cid = decodeURIComponent(resM[1]!);
        const c = comments.find((x) => x['id'] === cid);
        if (resM[2] === 'resolve' && c) {
          c['status'] = b['resolved'] ? 'resolved' : 'open';
          c['version'] = Number(c['version']) + 1;
          return json({ comment: c });
        }
        if (resM[2] === 'reply' && c) {
          const rep = {
            id: `r-${comments.length + 1}`, version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
            kind: 'note', status: 'open', publish_state: b['publish_state'] ?? 'local_draft', is_reply: true, parent_id: cid,
            anchor: c['anchor'], body: b['body'], author: { id: 'dev', display_name: 'Dev', kind: 'human' },
            created_at_ms: Date.now(), updated_at_ms: Date.now(),
          };
          comments.push(rep);
          return json({ reply: rep });
        }
      }
      if (u.pathname.startsWith('/api/tasks/')) {
        const id = decodeURIComponent(u.pathname.slice('/api/tasks/'.length));
        const t = taskState[id];
        return json(t ? {
          task: { id, status: t.status, title: t.title, owner: 'human:alice' },
          edges: { assigned_to: t.assignee ? [t.assignee] : [] },
        } : { task: null });
      }
      if (u.pathname.startsWith('/api/blobs/')) {
        res.writeHead(200, { 'content-type': 'image/png' });
        res.end(ONE_PX_PNG);
        return;
      }
      if (u.pathname.startsWith('/api/')) return json({ ok: true, items: [], channels: [], posts: [] });
      const fp = resolveAssetPath(u.pathname);
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404); res.end('not found');
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    port = (server.address() as { port: number }).port;
    tmp = mkdtempSync(join(process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir(), 'diff-cdp-'));
    chrome = spawn(CHROME, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', '--no-default-browser-check', '--no-proxy-server',
      '--disable-background-networking', '--disable-extensions', '--disable-sync',
      '--disable-dbus', '--password-store=basic',
      '--remote-debugging-port=0', `--user-data-dir=${tmp}`, `http://127.0.0.1:${port}/?view=diff`,
    ], {
      stdio: ['ignore', 'ignore', 'pipe'],
      env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: tmp },
    });
    const dbg = await new Promise<number>((ok, err) => {
      const t = setTimeout(() => err(new Error('Chrome port timeout')), 15_000);
      let buf = '';
      chrome.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(buf);
        if (m) { clearTimeout(t); ok(Number(m[1])); }
      });
    });
    const end = Date.now() + 10_000;
    while (Date.now() < end && !wsUrl) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${dbg}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((x) => x.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 120));
    }
    assert.ok(wsUrl, 'CDP websocket resolved');
  });

  after(async () => {
    try { server?.close(); } catch {}
    await stopChromeAndCleanProfile(chrome, tmp);
  });

  it('1. renders bare picker lazily with 0 new nav slots, then Tour (100% coverage), Files, pivot, and media safety', async () => {
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await waitFor(cdp, `document.querySelector('imp-diff-page .df-picker-row')`, 'picker row');
      const pickerInfo = await evalJs<{ tabs: string[]; hasDiffNav: boolean; title: string; rawSelects: number }>(cdp, `
        return {
          tabs: [...document.querySelectorAll('[data-part="picker-tabs"] [role="tab"]')].map(e => e.textContent.trim()),
          hasDiffNav: Boolean(document.querySelector('[data-slot-id="diff"]')),
          title: document.querySelector('.df-picker-title')?.textContent ?? '',
          rawSelects: document.querySelectorAll('imp-diff-page select').length,
        };
      `);
      assert.deepEqual(pickerInfo.tabs, ['Needs my review', 'Authored', 'CC', 'Recent local']);
      assert.equal(pickerInfo.hasDiffNav, false);
      assert.match(pickerInfo.title, /\[incoming\]/);
      assert.equal(pickerInfo.rawSelects, 0);
      assert.equal(diffViewFetches, 0, 'diff_view.{js,css} must not load on bare picker');

      // Switch picker bucket to Recent local.
      await evalJs(cdp, `
        const t = document.querySelector('[data-part="picker-tabs"]');
        t.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'recent' } }));
      `);
      await waitFor(cdp, `document.querySelector('.df-picker-title')?.textContent?.includes('[recent]')`, 'recent bucket');

      // Open change via picker row -> auto-selects Tour.
      await evalJs(cdp, `document.querySelector('.df-picker-row').click();`);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] imp-diff-view') && document.querySelector('[data-part="coverage-meter"][data-verified="true"]') && document.querySelector('[data-comment-id="c-shift"]') && document.querySelector('[data-comment-id="c-mod"]') && document.querySelector('[data-action="open-agent"]') && document.querySelector('[data-file-path="assets/icon.svg"] [data-part="binary-diff"]')`, 'tour ready');
      assert.ok(diffViewFetches >= 2, 'lazy diff_view.js and diff_view.css fetched on open');

      const tourInfo = await evalJs<Record<string, unknown>>(cdp, `
        const p = document.querySelector('imp-diff-page');
        return {
          covLabel: p.querySelector('[data-part="coverage-meter"]')?.getAttribute('label'),
          lensVisible: !p.querySelector('[data-part="lens-tabs"]')?.hidden,
          remExpanded: p.querySelector('.df-slice-card[data-slice-id="s-rem"]')?.dataset.expanded,
          mechExpanded: p.querySelector('.df-slice-card[data-slice-id="s-mech"]')?.dataset.expanded,
          hasCallout: Boolean(p.querySelector('.df-slice-card[data-slice-id="s-core"] imp-callout')),
          hasSymLink: Boolean(p.querySelector('[data-action="symbol-link"]')),
          staleVerdict: p.querySelector('[data-part="stale-verdict"]')?.textContent?.trim(),
          reqs: p.querySelector('[data-part="requirements-summary"]')?.textContent?.trim(),
          checks: p.querySelector('[data-part="checks-summary"]')?.textContent?.trim(),
          svgKind: p.querySelector('[data-file-path="assets/icon.svg"] [data-part="binary-diff"]')?.dataset.kind,
          evilSvg: Boolean(document.getElementById('evil-svg') || window.__xss),
          rawSelects: p.querySelectorAll('select').length,
          drifts: [...p.querySelectorAll('[data-part="drift-badge"]')].map(e => e.textContent.trim()),
          hasFix: Boolean(p.querySelector('[data-part="suggested-fix"]')),
          addressed: p.querySelector('[data-action="view-delta"]')?.textContent?.trim(),
          agentChip: p.querySelector('[data-action="open-agent"]')?.textContent?.trim(),
        };
      `);
      assert.equal(tourInfo['covLabel'], '6/6 hunks \u00b7 2/2 file-only \u00b7 1 generated \u00b7 2 remaining \u00b7 0 omitted');
      assert.equal(tourInfo['lensVisible'], true);
      assert.equal(tourInfo['remExpanded'], 'true');
      assert.equal(tourInfo['mechExpanded'], 'false');
      assert.equal(tourInfo['hasCallout'], true);
      assert.equal(tourInfo['hasSymLink'], true);
      assert.equal(tourInfo['staleVerdict'], 'Stale \u00b7 rev 1');
      assert.equal(tourInfo['reqs'], 'Requirements 1/2');
      assert.equal(tourInfo['checks'], 'Checks 1/2');
      assert.equal(tourInfo['svgKind'], 'svg');
      assert.equal(tourInfo['evilSvg'], false);
      assert.equal(tourInfo['rawSelects'], 0);
      assert.ok((tourInfo['drifts'] as string[]).includes('Shifted \u00b7 rev 1'));
      assert.ok((tourInfo['drifts'] as string[]).includes('Changed since rev 1'));
      assert.ok((tourInfo['drifts'] as string[]).includes('Outdated \u00b7 rev 1'));
      assert.ok((tourInfo['drifts'] as string[]).includes('Detached \u00b7 rev 1'));
      assert.equal(tourInfo['hasFix'], true);
      assert.match(String(tourInfo['addressed']), /Addressed in rev 2/);
      assert.equal(tourInfo['agentChip'], '@worker-80');

      // Open composer on h1, type text, blur, and pivot Tour -> Files -> Tour with `m` preserving exact DOM & text!
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'c', bubbles: true, cancelable: true }));
      `);
      await waitFor(cdp, `document.querySelector('[data-part="comment-composer"]')`, 'composer open');
      await evalJs(cdp, `
        const ta = document.querySelector('[data-part="composer-input"]');
        window.__cmpNode = document.querySelector('[data-part="comment-composer"]');
        ta.value = 'Keep zero-fuel lemma';
        ta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Keep zero-fuel lemma' } }));
        (ta.textareaElement || ta).blur();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'm', bubbles: true, cancelable: true }));
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="files"] .df-file-card[data-file-path="src/kernel/eval.lean"] [data-part="comment-composer"]')`, 'pivot to files');

      const filesInfo = await evalJs<Record<string, unknown>>(cdp, `
        const p = document.querySelector('imp-diff-page');
        const delta = p.querySelector('.df-delta');
        return {
          sameComposer: p.querySelector('[data-part="comment-composer"]') === window.__cmpNode,
          composerVal: p.querySelector('[data-part="composer-input"]')?.value,
          url: location.search,
          genExpanded: p.querySelector('.df-file-card[data-file-path="ui/dist/gen.js"]')?.dataset.expanded,
          lockExpanded: p.querySelector('.df-file-card[data-file-path="Cargo.lock"]')?.dataset.expanded,
          treeRole: p.querySelector('.df-tree')?.getAttribute('role'),
          treeItems: p.querySelectorAll('.df-tree [role="treeitem"]').length,
          tabNums: delta ? getComputedStyle(delta).fontVariantNumeric : '',
          toggleInset: (() => { const t = p.querySelector('.df-file-toggle'); const c = t?.firstElementChild; return t && c ? c.getBoundingClientRect().left - t.getBoundingClientRect().left : 999; })(),
        };
      `);
      assert.equal(filesInfo['sameComposer'], true);
      assert.ok(Number(filesInfo['toggleInset']) <= 4, `file toggle must be start-aligned (inset=${filesInfo['toggleInset']})`);
      assert.equal(filesInfo['composerVal'], 'Keep zero-fuel lemma');
      assert.match(String(filesInfo['url']), /tab=files/);
      assert.match(String(filesInfo['url']), /focus=file/);
      assert.equal(filesInfo['genExpanded'], 'false', 'generated collapses');
      assert.equal(filesInfo['lockExpanded'], 'true', 'lockfile with unresolved comment stays expanded');
      assert.equal(filesInfo['treeRole'], 'tree');
      assert.ok(Number(filesInfo['treeItems']) >= 7);
      assert.match(String(filesInfo['tabNums']), /tabular-nums/);

      // Load safe raster image preview & verify binary metadata.
      await waitFor(cdp, `document.querySelector('.df-file-card[data-file-path="assets/shot.png"] [data-action="load-image"]')`, 'load image btn');
      await evalJs(cdp, `document.querySelector('.df-file-card[data-file-path="assets/shot.png"] [data-action="load-image"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelectorAll('.df-file-card[data-file-path="assets/shot.png"] img.df-img').length === 2`, 'image preview loaded');

      // Pivot back to Tour with `m` and confirm shared composer re-attaches cleanly.
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'm', bubbles: true, cancelable: true }));
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] .df-slice-card[data-slice-id="s-core"] [data-part="comment-composer"]')`, 'pivot back to tour');
      const backOk = await evalJs<boolean>(cdp, `return document.querySelector('[data-part="comment-composer"]') === window.__cmpNode && document.querySelector('[data-part="composer-input"]').value === 'Keep zero-fuel lemma';`);
      assert.equal(backOk, true);

      // Verify keyboard keys: s, w, b, e, r, j/k, [/], J/K, u/U, g, Escape.
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        for (const k of ['m', 's', 'w', 'b']) {
          document.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
        }
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="files"] imp-diff-view[mode="split"][wrap][show-blame]')`, 'split/wrap/blame');
      await waitFor(cdp, `true`, 'tick');
      await evalJs(cdp, `
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'e', bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'r', bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'J', shiftKey: true, bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'u', bubbles: true, cancelable: true }));
      `);
      const end = Date.now() + 5000;
      while (Date.now() < end && (contextFetches === 0 || blameFetches === 0 || reviewed.size === 0)) {
        await new Promise((r) => setTimeout(r, 80));
      }
      assert.ok(contextFetches >= 1, 'e triggered context expand');
      assert.ok(blameFetches >= 1, 'b triggered blame load');
      assert.equal(reviewed.size, 2, 'r marked both hunks of eval.lean reviewed');

      // Verify g focuses filter, Escape closes composer.
      await evalJs(cdp, `
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true, cancelable: true }));
      `);
      const filterFocused = await evalJs<boolean>(cdp, `return Boolean(document.activeElement?.closest('[data-part="outline-filter"]'));`);
      assert.equal(filterFocused, true);

      // Save draft -> Review (1) drawer -> verify Publish hidden -> Start work -> task + @agent chip.
      await evalJs(cdp, `
        document.querySelector('[data-action="composer-save"]').dispatchEvent(new CustomEvent('imp-action'));
      `);
      await waitFor(cdp, `document.querySelector('[data-part="review-btn"]')?.textContent?.includes('Review (1)')`, 'Review (1)');
      await evalJs(cdp, `
        document.querySelector('[data-part="review-btn"]').dispatchEvent(new CustomEvent('imp-action'));
      `);
      await waitFor(cdp, `document.querySelector('[data-part="review-drawer"][open]')`, 'review drawer open');
      const drawerInfo = await evalJs<{ hasPublish: boolean; startText: string }>(cdp, `
        const d = document.querySelector('[data-part="review-drawer"]');
        return {
          hasPublish: Boolean(d.querySelector('[data-action="publish-review"]')),
          startText: d.querySelector('[data-action="start-work"]')?.textContent?.trim() ?? '',
        };
      `);
      assert.equal(drawerInfo.hasPublish, false, 'Publish hidden when write caps are false');
      assert.equal(drawerInfo.startText, 'Start work on 1 comment');
      await evalJs(cdp, `
        document.querySelector('[data-part="review-grouping"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'single_task' } }));
        document.querySelector('[data-action="start-work"]').dispatchEvent(new CustomEvent('imp-action'));
      `);
      await waitFor(cdp, `document.querySelector('[data-task-id="task-90"]') && document.querySelector('[data-agent="worker-fix"]')`, 'spawned task-90 chip');
      assert.equal(lastSubmit?.['grouping'], 'single_task');
      assert.equal(lastSubmit?.['mode'], 'amend');
      assert.ok(String(lastSubmit?.['client_op_id']).startsWith('rev-'));

      // 1-tap Fix with task + Resolve/Reopen.
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="fix-with-task"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-task-id="task-91"]')`, 'fix-with-task task-91');
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"][data-status="resolved"] [data-action="resolve-comment"]:not([disabled])')`, 'resolved');
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"][data-status="open"]')`, 'reopened');

      // Interdiff (base=last_seen), scope (staged), stack switcher, and orphan_dist_only.
      await evalJs(cdp, `document.querySelector('[data-part="base-select"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'last_seen' } }));`);
      await waitFor(cdp, `document.querySelector('[data-part="interdiff-badge"][data-kind="rebased_3way"]')`, 'interdiff badge');
      await evalJs(cdp, `document.querySelector('[data-part="scope-select"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'staged' } }));`);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('(staged)')`, 'staged scope');
      await evalJs(cdp, `document.querySelector('[data-part="stack-select"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'review:acme:43' } }));`);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('Part 2')`, 'stack switch');

      // Verify remaining keys: ], [, K, U, and Escape closing an open composer.
      await waitFor(cdp, `document.querySelector('imp-diff-page imp-diff-view')`, 'stack 2 diff ready');
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        for (const k of [']', '[', 'K', 'U', 'c']) {
          document.dispatchEvent(new KeyboardEvent('keydown', { key: k, shiftKey: k === 'K' || k === 'U', bubbles: true, cancelable: true }));
        }
      `);
      await waitFor(cdp, `document.querySelector('[data-part="comment-composer"]')`, 'composer for escape');
      await evalJs(cdp, `
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      `);
      await waitFor(cdp, `!document.querySelector('[data-part="comment-composer"]')`, 'composer closed by escape');
      assert.equal(
        await evalJs<string | null>(cdp, `return new URL(location.href).searchParams.get('change');`),
        'review:acme:43',
        'first Escape cancels composer without unwinding diff change',
      );
      // Second Escape from inside the diff pane unwinds change back to the picker and restores row focus.
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'review:acme:42', tab: 'tour' });`);
      // Wait for acme:42 (Part 1) itself to render rather than matching the stale acme:43 (Part 2) diff view.
      await waitFor(
        cdp,
        `new URL(location.href).searchParams.get('change') === 'review:acme:42' && document.querySelector('.df-header .df-title')?.textContent?.includes('Part 1') && document.querySelector('imp-diff-page imp-diff-view') && document.querySelector('imp-diff-page [data-part="scroll"]')`,
        'reopen acme 42 for escape unwind',
      );
      await evalJs(cdp, `document.querySelector('imp-diff-page [data-part="scroll"]')?.focus?.();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await waitFor(
        cdp,
        `!new URL(location.href).searchParams.get('change') && !document.querySelector('[data-action="picker-refresh"][loading]') && document.activeElement?.getAttribute?.('data-change-ref') === 'review:acme:42'`,
        'Escape unwinds diff to picker and restores row focus',
      );

      // Orphan generated-only change stays expanded with warning callout.
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:orphan', tab: 'files' });`);
      await waitFor(cdp, `document.querySelector('[data-part="orphan-callout"]')`, 'orphan callout');
      const orphanExp = await evalJs<string>(cdp, `return document.querySelector('.df-file-card[data-file-path="ui/dist/gen.js"]')?.dataset.expanded ?? '';`);
      assert.equal(orphanExp, 'true');

      const errs = await evalJs<string[]>(cdp, `return window.__errors;`);
      assert.deepEqual(errs, []);
    } finally {
      cdp.close();
    }
  });

  it('1b. collapses top-level chrome to one pinned bar with scroll-away disclosures, overflow popover, and compact file header', async () => {
    resetMock();
    const cdp = await openCdp(wsUrl);
    const setVp = async (width: number, height: number, mobile: boolean) => {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, mobile, deviceScaleFactor: 1 });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
      await evalJs(cdp, `window.dispatchEvent(new Event('resize')); await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    };
    const pressEsc = async () => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await evalJs(cdp, `await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));`);
    };
    const checkSmallTargets = (scopeSel = 'imp-diff-page') => evalJs<string[]>(cdp, `
      const root = document.querySelector(${JSON.stringify(scopeSel)});
      if (!root) return ['missing:' + ${JSON.stringify(scopeSel)}];
      const small = [];
      const sel = 'imp-button, imp-checkbox, imp-input, imp-select, .df-title-toggle, .df-tour-sum, .df-file-toggle, .df-slice-toggle, .df-task-chip, .df-agent-chip, .df-ext-link, .df-fix-sum';
      for (const el of root.querySelectorAll(sel)) {
        if (el.hidden || el.closest('[hidden]') || el.closest('imp-sheet:not([open]), imp-drawer:not([open]), imp-popover:not([open])')) continue;
        const r = el.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) continue;
        if (r.width < 43.5 || r.height < 43.5) {
          small.push(el.tagName + ':' + (el.dataset.action || el.dataset.part || el.className) + '=' + Math.round(r.width) + 'x' + Math.round(r.height));
        }
      }
      return small;
    `);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, mobile: true, deviceScaleFactor: 1 });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:long&tab=tour` });
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] imp-diff-view') && document.querySelector('[data-part="review-bar"]:not([hidden])')`, 'long tour loaded');
      await evalJs(cdp, `document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark';`);

      for (const vp of [
        { width: 375, height: 812, mobile: true, maxPinned: 50, minScroll: 520, maxHeader: 50, maxIntro: 50 },
        { width: 443, height: 862, mobile: true, maxPinned: 50, minScroll: 570, maxHeader: 50, maxIntro: 50 },
        { width: 768, height: 1024, mobile: false, maxPinned: 44, minScroll: 840, maxHeader: 40, maxIntro: 38 },
        { width: 1024, height: 768, mobile: false, maxPinned: 44, minScroll: 660, maxHeader: 40, maxIntro: 38 },
        { width: 1120, height: 800, mobile: false, maxPinned: 44, minScroll: 690, maxHeader: 40, maxIntro: 38 },
        { width: 1280, height: 800, mobile: false, maxPinned: 44, minScroll: 690, maxHeader: 40, maxIntro: 38 },
        { width: 1440, height: 900, mobile: false, maxPinned: 44, minScroll: 780, maxHeader: 40, maxIntro: 38 },
      ]) {
        await setVp(vp.width, vp.height, vp.mobile);
        const m = await evalJs<{
          pinned: number; scrollH: number; headerH: number; headerInScroll: boolean; detailsHidden: boolean;
          descInDetails: boolean; introH: number; overviewOpen: boolean | null; hasGuidance: boolean; covVisible: boolean;
          docOv: number; pageOv: number; barOv: number; rosterInBar: boolean; rosterAria: string;
          revBarInScroll: boolean; revBarH: number;
        }>(cdp, `
          const p = document.querySelector('imp-diff-page');
          const sc = p.querySelector('[data-part="scroll"]');
          const bar = p.querySelector('.df-bar');
          const hd = p.querySelector('.df-header');
          const det = p.querySelector('[data-part="header-details"]');
          const desc = p.querySelector('.df-desc');
          const intro = p.querySelector('.df-tour-intro');
          const ovDet = p.querySelector('details[data-part="tour-overview"]');
          const cov = p.querySelector('[data-part="coverage-badge"]');
          const rb = p.querySelector('[data-part="review-bar"]');
          const pill = p.querySelector('[data-part="roster-pill"]');
          const pr = p.getBoundingClientRect();
          const sr = sc.getBoundingClientRect();
          return {
            pinned: Math.round(sr.top - pr.top),
            scrollH: Math.round(sr.height),
            headerH: Math.round(hd.getBoundingClientRect().height),
            headerInScroll: sc.contains(hd),
            detailsHidden: Boolean(det && det.hidden),
            descInDetails: Boolean(det && desc && det.contains(desc)),
            introH: Math.round(intro.getBoundingClientRect().height),
            overviewOpen: ovDet ? ovDet.open : null,
            hasGuidance: intro.textContent.includes('Generated guidance'),
            covVisible: Boolean(cov && cov.getBoundingClientRect().width > 0),
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            pageOv: p.scrollWidth - p.clientWidth,
            barOv: bar ? bar.scrollWidth - bar.clientWidth : 999,
            rosterInBar: Boolean(bar && pill && bar.contains(pill)),
            rosterAria: pill?.getAttribute('aria-label') ?? '',
            revBarInScroll: Boolean(rb && sc.contains(rb)),
            revBarH: rb ? Math.round(rb.getBoundingClientRect().height) : 0,
          };
        `);
        assert.ok(m.pinned <= vp.maxPinned, `${vp.width}x${vp.height} pinned=${m.pinned} > ${vp.maxPinned}`);
        assert.ok(m.scrollH >= vp.minScroll, `${vp.width}x${vp.height} scrollH=${m.scrollH} < ${vp.minScroll}`);
        assert.equal(m.headerInScroll, true, `${vp.width} header must live inside scroll`);
        assert.ok(m.headerH <= vp.maxHeader, `${vp.width} collapsed headerH=${m.headerH} > ${vp.maxHeader}`);
        assert.equal(m.detailsHidden, true, `${vp.width} header details collapsed by default`);
        assert.equal(m.descInDetails, true, `${vp.width} description folded into header details`);
        assert.equal(m.overviewOpen, false, `${vp.width} tour overview collapsed by default`);
        assert.ok(m.introH <= vp.maxIntro, `${vp.width} collapsed introH=${m.introH} > ${vp.maxIntro}`);
        assert.equal(m.hasGuidance, true, `${vp.width} guidance badge retained`);
        assert.equal(m.covVisible, vp.width < 1120, `${vp.width} coverage badge visibility`);
        assert.equal(m.docOv, 0, `${vp.width} doc overflow`);
        assert.equal(m.pageOv, 0, `${vp.width} page overflow`);
        assert.ok(m.barOv <= 1, `${vp.width} bar overflow=${m.barOv}`);
        if (vp.mobile) {
          assert.equal(m.rosterInBar, true, `${vp.width} roster pill in pinned bar`);
          assert.match(m.rosterAria, /1\/1 approved.*1\/2 checks.*unresolved/);
          assert.deepEqual(await checkSmallTargets(), [], `${vp.width} collapsed touch targets`);
        } else {
          assert.equal(m.revBarInScroll, true, `${vp.width} review bar in scroll`);
          assert.ok(m.revBarH <= 44, `${vp.width} single-line revBarH=${m.revBarH}`);
        }
      }

      // Header scrolls away while pinned bar stays fixed at 443x862.
      await setVp(443, 862, true);
      const scrolled = await evalJs<{ barDelta: number; headerAbove: boolean }>(cdp, `
        const sc = document.querySelector('imp-diff-page [data-part="scroll"]');
        const bar = document.querySelector('imp-diff-page .df-bar');
        const hd = document.querySelector('imp-diff-page .df-header');
        const b0 = bar.getBoundingClientRect().top;
        sc.scrollTop = 300;
        await new Promise(r => requestAnimationFrame(r));
        const res = {
          barDelta: Math.abs(bar.getBoundingClientRect().top - b0),
          headerAbove: hd.getBoundingClientRect().bottom <= sc.getBoundingClientRect().top + 1,
        };
        sc.scrollTop = 0;
        await new Promise(r => requestAnimationFrame(r));
        return res;
      `);
      assert.ok(scrolled.barDelta <= 1, `pinned bar moved: ${scrolled.barDelta}`);
      assert.equal(scrolled.headerAbove, true, 'header scrolls away above scroll viewport');

      // Expand header & tour overview; verify full title, metadata, description, touch targets, and re-render persistence.
      await evalJs(cdp, `
        document.querySelector('[data-action="toggle-header"]').click();
        document.querySelector('details[data-part="tour-overview"] > summary').click();
        await new Promise(r => requestAnimationFrame(r));
      `);
      const expanded = await evalJs<{
        aria: string | null; titleH: number; hasRef: boolean; hasExt: boolean; hasDesc: boolean;
        ovOpen: boolean; orderVisible: boolean; docOv: number;
      }>(cdp, `
        const det = document.querySelector('[data-part="header-details"]');
        const ord = document.querySelector('.df-tour-order');
        return {
          aria: document.querySelector('[data-action="toggle-header"]').getAttribute('aria-expanded'),
          titleH: Math.round(document.querySelector('.df-header .df-title').getBoundingClientRect().height),
          hasRef: Boolean(det.querySelector('.df-ref')?.textContent?.includes('review:acme:long')),
          hasExt: Boolean(det.querySelector('.df-ext-link:not([hidden])')),
          hasDesc: Boolean(det.querySelector('.df-desc:not([hidden]) .df-desc-text')?.textContent?.includes('bounded fuel ABI')),
          ovOpen: Boolean(document.querySelector('details[data-part="tour-overview"]')?.open),
          orderVisible: Boolean(ord && ord.getBoundingClientRect().width > 0),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.equal(expanded.aria, 'true');
      assert.ok(expanded.titleH > 24, `expanded title should wrap, got ${expanded.titleH}px`);
      assert.equal(expanded.hasRef, true);
      assert.equal(expanded.hasExt, true);
      assert.equal(expanded.hasDesc, true);
      assert.equal(expanded.ovOpen, true);
      assert.equal(expanded.orderVisible, true);
      assert.equal(expanded.docOv, 0);
      assert.deepEqual(await checkSmallTargets(), [], '443 expanded touch targets');

      // Same-change re-render (wrap toggle + resize 443 -> 375 -> 443) preserves open disclosures.
      await evalJs(cdp, `document.querySelector('[data-action="toggle-wrap"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await setVp(375, 812, true);
      await setVp(443, 862, true);
      const persisted = await evalJs<{ hd: string | null; ov: boolean }>(cdp, `
        return {
          hd: document.querySelector('[data-action="toggle-header"]').getAttribute('aria-expanded'),
          ov: Boolean(document.querySelector('details[data-part="tour-overview"]')?.open),
        };
      `);
      assert.deepEqual(persisted, { hd: 'true', ov: true });

      // Overflow popover: contains all 4 switchers + actions, >= 44px targets, nested select Escape layering.
      await evalJs(cdp, `document.querySelector('[data-part="more-btn"]').click();`);
      await waitFor(cdp, `(() => { const p = document.querySelector('[data-part="more-popover"][open][data-state="open"]'); return Boolean(p && p.getAnimations().length === 0); })()`, 'more popover open');
      const popInfo = await evalJs<{ parts: string[]; docOv: number; aria: string | null }>(cdp, `
        const pop = document.querySelector('[data-part="more-popover"]');
        const sels = ['[data-part="stack-select"]', '[data-part="base-select"]', '[data-part="rev-select"]', '[data-part="scope-select"]', '[data-action="toggle-ws"]', '[data-action="comment-change"]', '[data-action="sync-review"]'];
        return {
          parts: sels.filter(s => { const e = pop.querySelector(s); return e && !e.hidden && e.getBoundingClientRect().height > 0; }),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          aria: document.querySelector('[data-part="more-btn"]').getAttribute('aria-expanded'),
        };
      `);
      assert.equal(popInfo.parts.length, 7, `expected 7 popover controls, got ${popInfo.parts.join(',')}`);
      assert.equal(popInfo.docOv, 0);
      assert.equal(popInfo.aria, 'true');
      assert.deepEqual(await checkSmallTargets('[data-part="more-popover"]'), [], 'more popover touch targets');

      // Open nested stack-select -> Escape closes select only -> Escape closes more-popover without unwinding change.
      await evalJs(cdp, `document.querySelector('[data-part="more-popover"] [data-part="stack-select"]').show();`);
      await waitFor(cdp, `document.querySelector('[data-part="stack-select"][open]')`, 'nested select open');
      await pressEsc();
      const afterEsc1 = await evalJs<{ selOpen: boolean; popOpen: boolean; change: string | null }>(cdp, `
        return {
          selOpen: Boolean(document.querySelector('[data-part="stack-select"][open]')),
          popOpen: Boolean(document.querySelector('[data-part="more-popover"][open]')),
          change: new URL(location.href).searchParams.get('change'),
        };
      `);
      assert.deepEqual(afterEsc1, { selOpen: false, popOpen: true, change: 'review:acme:long' });
      await pressEsc();
      const afterEsc2 = await evalJs<{ popOpen: boolean; aria: string | null; change: string | null }>(cdp, `
        return {
          popOpen: Boolean(document.querySelector('[data-part="more-popover"][open]')),
          aria: document.querySelector('[data-part="more-btn"]').getAttribute('aria-expanded'),
          change: new URL(location.href).searchParams.get('change'),
        };
      `);
      assert.deepEqual(afterEsc2, { popOpen: false, aria: 'false', change: 'review:acme:long' });

      // Second click and Enter/Space on upgraded <imp-button> more-btn toggle more-popover cleanly (task-fw-4f60ea782c3c85ed).
      await evalJs(cdp, `document.querySelector('[data-part="more-btn"]').focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      await waitFor(cdp, `document.querySelector('[data-part="more-popover"][open]')`, 'Enter opens more popover');
      const moreIconPt = await evalJs<{ x: number; y: number }>(cdp, `
        const el = document.querySelector('[data-part="more-btn"] svg, [data-part="more-btn"] imp-icon');
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
      `);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: moreIconPt.x, y: moreIconPt.y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: moreIconPt.x, y: moreIconPt.y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: moreIconPt.x, y: moreIconPt.y, button: 'left', clickCount: 1 });
      assert.equal(await evalJs<boolean>(cdp, `return Boolean(document.querySelector('[data-part="more-popover"][open]'));`), false, '2nd click on more-btn icon closes more popover');
      await evalJs(cdp, `document.querySelector('[data-part="more-btn"]').focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', windowsVirtualKeyCode: 32, text: ' ' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32 });
      await waitFor(cdp, `document.querySelector('[data-part="more-popover"][open]')`, 'Space opens more popover');
      await evalJs(cdp, `document.querySelector('[data-part="more-btn"]').focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      assert.equal(await evalJs<boolean>(cdp, `return Boolean(document.querySelector('[data-part="more-popover"][open]'));`), false, '2nd Enter closes more popover');

      // Active interdiff-badge stays visible even when header is collapsed.
      await evalJs(cdp, `
        document.querySelector('[data-action="toggle-header"]').click();
        document.querySelector('[data-part="more-btn"]').click();
      `);
      await waitFor(cdp, `document.querySelector('[data-part="more-popover"][open]')`, 'more popover reopen for base');
      await evalJs(cdp, `document.querySelector('[data-part="base-select"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'last_seen' } }));`);
      await waitFor(cdp, `document.querySelector('[data-part="interdiff-badge"][data-kind="rebased_3way"]:not([hidden])')`, 'interdiff badge visible');
      const idVis = await evalJs<{ collapsed: boolean; w: number; h: number }>(cdp, `
        const b = document.querySelector('[data-part="interdiff-badge"]').getBoundingClientRect();
        return {
          collapsed: document.querySelector('[data-action="toggle-header"]').getAttribute('aria-expanded') === 'false',
          w: Math.round(b.width), h: Math.round(b.height),
        };
      `);
      assert.equal(idVis.collapsed, true);
      assert.ok(idVis.w > 40 && idVis.h > 10, `interdiff badge must stay visible when collapsed: ${JSON.stringify(idVis)}`);

      // Comment from open popover closes popover and focuses composer.
      await evalJs(cdp, `if (!document.querySelector('[data-part="more-popover"][open]')) document.querySelector('[data-part="more-btn"]').click();`);
      await waitFor(cdp, `document.querySelector('[data-part="more-popover"][open]')`, 'more popover open for comment');
      await evalJs(cdp, `document.querySelector('[data-action="comment-change"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-part="comment-composer"]') && !document.querySelector('[data-part="more-popover"][open]')`, 'composer opened from popover');
      const cmpFocused = await evalJs<boolean>(cdp, `return Boolean(document.activeElement?.closest('[data-part="comment-composer"]'));`);
      assert.equal(cmpFocused, true, 'composer receives focus after popover closes');
      await pressEsc();
      await waitFor(cdp, `!document.querySelector('[data-part="comment-composer"]')`, 'composer closed');

      // Resizing to >= 1280 closes more-popover and any nested select, restores inline controls, and leaves 1 sync-review button.
      await evalJs(cdp, `document.querySelector('[data-part="more-btn"]').click();`);
      await waitFor(cdp, `document.querySelector('[data-part="more-popover"][open]')`, 'more popover open before resize');
      await evalJs(cdp, `document.querySelector('[data-part="more-popover"] [data-part="stack-select"]').show();`);
      await waitFor(cdp, `document.querySelector('[data-part="stack-select"][open]')`, 'nested select open before resize');
      await setVp(1440, 900, false);
      const wideAfter = await evalJs<{ popOpen: boolean; selOpen: boolean; moreHidden: boolean; stackInBar: boolean; syncCount: number }>(cdp, `
        const bar = document.querySelector('.df-bar');
        const pop = document.querySelector('[data-part="more-popover"]');
        const st = document.querySelector('[data-part="stack-select"]');
        return {
          popOpen: pop.hasAttribute('open'),
          selOpen: st.hasAttribute('open'),
          moreHidden: document.querySelector('[data-part="more-btn"]').hidden,
          stackInBar: bar.contains(st) && !pop.contains(st),
          syncCount: document.querySelectorAll('imp-diff-page [data-action="sync-review"]').length,
        };
      `);
      assert.deepEqual(wideAfter, { popOpen: false, selOpen: false, moreHidden: true, stackInBar: true, syncCount: 1 });

      // Desktop Sync button tracks offline flips across identical review signatures.
      const offlineSync = await evalJs<{ onlineDisabled: boolean; offlineDisabled: boolean; backDisabled: boolean }>(cdp, `
        const mod = await import('/plugin-assets/diff/${HASH}/ui/dist/diff_review_render.js');
        const host = document.createElement('div');
        const base = { viewportWidth: 1440, snapshot: { rev: { rev_id: '2' } }, review: null, canSyncReview: true, syncingReview: false, unresolvedCount: 0, offline: false };
        const cb = { onSyncReview() {}, onSetRosterOpen() {} };
        mod.syncReviewBar(host, base, cb);
        const onlineDisabled = Boolean(host.querySelector('[data-action="sync-review"]')?.hasAttribute('disabled'));
        mod.syncReviewBar(host, { ...base, offline: true }, cb);
        const offlineDisabled = Boolean(host.querySelector('[data-action="sync-review"]')?.hasAttribute('disabled'));
        mod.syncReviewBar(host, base, cb);
        const backDisabled = Boolean(host.querySelector('[data-action="sync-review"]')?.hasAttribute('disabled'));
        return { onlineDisabled, offlineDisabled, backDisabled };
      `);
      assert.deepEqual(offlineSync, { onlineDisabled: false, offlineDisabled: true, backDisabled: false });

      // Switching change_key resets expanded header & tour overview; roster sheet exposes Sync.
      await setVp(443, 862, true);
      await evalJs(cdp, `
        document.querySelector('[data-action="toggle-header"]').click();
        await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'review:acme:43', tab: 'tour' });
      `);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('Part 2')`, 'switched to acme 43');
      const resetState = await evalJs<{ hd: string | null; ov: boolean }>(cdp, `
        return {
          hd: document.querySelector('[data-action="toggle-header"]').getAttribute('aria-expanded'),
          ov: Boolean(document.querySelector('details[data-part="tour-overview"]')?.open),
        };
      `);
      assert.deepEqual(resetState, { hd: 'false', ov: false });
      await evalJs(cdp, `document.querySelector('[data-part="roster-pill"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-part="roster-sheet"][open] [data-action="sync-review"]')`, 'roster sheet sync button');
      await evalJs(cdp, `document.querySelector('[data-part="roster-sheet"]').close();`);

      // Files tab: compact single-row sticky file header + expandable actions at 443 and 375.
      await evalJs(cdp, `document.querySelector('[data-part="lens-tabs"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'files' } }));`);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="files"] .df-file-head')`, 'files tab ready');
      for (const w of [443, 375]) {
        await setVp(w, w === 443 ? 862 : 812, true);
        const fh = await evalJs<{ h: number; docOv: number; pathText: string }>(cdp, `
          const head = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head');
          return {
            h: Math.round(head.getBoundingClientRect().height),
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            pathText: head.querySelector('.df-file-path')?.textContent ?? '',
          };
        `);
        assert.ok(fh.h <= 50, `${w} collapsed file header h=${fh.h} > 50`);
        assert.equal(fh.docOv, 0, `${w} files doc overflow`);
        assert.equal(fh.pathText, 'src/kernel/eval.lean');
        assert.deepEqual(await checkSmallTargets('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head'), [], `${w} file head targets`);
      }
      await evalJs(cdp, `document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] [data-action="toggle-file-actions"]').click();`);
      const fhExp = await evalJs<{ pivot: boolean; sym: boolean; cmt: boolean; docOv: number }>(cdp, `
        const head = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head');
        const vis = s => { const e = head.querySelector(s); return Boolean(e && e.getBoundingClientRect().height > 0); };
        return {
          pivot: vis('[data-action="pivot-to-tour"]'),
          sym: vis('[data-action="jump-symbol"]'),
          cmt: vis('[data-action="comment-file"]'),
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.deepEqual(fhExp, { pivot: true, sym: true, cmt: true, docOv: 0 });
      assert.deepEqual(await checkSmallTargets('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head'), [], '375 expanded file head targets');

      // Safe-area inset: no double-padding inside imp-shell, preserved standalone.
      const inset = await evalJs<{ inShellDelta: number; standalonePad: number }>(cdp, `
        const st = document.querySelector('imp-diff-page .df-stepper');
        const h0 = st.getBoundingClientRect().height;
        document.documentElement.style.setProperty('--imp-inset-bottom', '34px');
        const h1 = st.getBoundingClientRect().height;
        const solo = document.createElement('imp-diff-page');
        const soloSt = document.createElement('nav');
        soloSt.className = 'df-stepper';
        solo.appendChild(soloSt);
        document.body.appendChild(solo);
        const standalonePad = Number.parseFloat(getComputedStyle(soloSt).paddingBottom);
        solo.remove();
        document.documentElement.style.removeProperty('--imp-inset-bottom');
        return { inShellDelta: Math.round(h1 - h0), standalonePad: Math.round(standalonePad) };
      `);
      assert.equal(inset.inShellDelta, 0, `stepper double-padded inside imp-shell: +${inset.inShellDelta}px`);
      assert.ok(inset.standalonePad >= 34, `standalone stepper missing safe-area inset: ${inset.standalonePad}px`);

      // Empty description & empty overview: no dead disclosure chevron on tour intro, .df-desc hidden.
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:orphan', tab: 'tour' });`);
      await waitFor(cdp, `document.querySelector('[data-part="orphan-callout"]') && document.querySelector('.df-tour-intro:not([hidden])')`, 'orphan tour ready');
      const emptyInfo = await evalJs<{ hasDetails: boolean; hasLabel: boolean; descHidden: boolean }>(cdp, `
        const intro = document.querySelector('.df-tour-intro');
        return {
          hasDetails: Boolean(intro.querySelector('details')),
          hasLabel: intro.textContent.includes('Deterministic tour'),
          descHidden: Boolean(document.querySelector('.df-desc')?.hidden),
        };
      `);
      assert.deepEqual(emptyInfo, { hasDetails: false, hasLabel: true, descHidden: true });

      const errs = await evalJs<string[]>(cdp, `return window.__errors;`);
      assert.deepEqual(errs, []);
    } finally {
      cdp.close();
    }
  });

  it('2. passes 4 themes + data-contrast="more", 0px overflow & >= 44px touch targets at 375/443/1440, and disabled omission', async () => {
    resetMock();
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=tour` });
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] imp-diff-view') && document.querySelector('[data-comment-id="c-shift"]')`, 'tour loaded');

      for (const vp of [
        { width: 375, height: 812, mobile: true },
        { width: 443, height: 862, mobile: true },
        { width: 1440, height: 900, mobile: false },
      ]) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { ...vp, deviceScaleFactor: 1 });
        await evalJs(cdp, `window.dispatchEvent(new Event('resize')); await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        const geom = await evalJs<{
          docOv: number; pageOv: number; stepperVisible: boolean; rosterPill: boolean; smallTargets: string[];
          dock: [number, number, number, number]; scroll: [number, number, number, number]; activeFilterPill: boolean;
        }>(cdp, `
          const p = document.querySelector('imp-diff-page');
          const small = [];
          if (${vp.mobile}) {
            for (const el of p.querySelectorAll('imp-button, imp-checkbox, imp-input, imp-select, .df-file-toggle, .df-slice-toggle, .df-task-chip, .df-agent-chip, .df-ext-link')) {
              if (el.hidden || el.closest('[hidden]') || el.closest('imp-sheet:not([open]), imp-drawer:not([open])')) continue;
              const r = el.getBoundingClientRect();
              if (r.width === 0 && r.height === 0) continue;
              if (r.width < 43.5 || r.height < 43.5) {
                small.push(el.tagName + ':' + (el.dataset.action || el.dataset.part || el.className) + '=' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
          }
          const dr = p.querySelector('.df-outline-dock').getBoundingClientRect();
          const sr = p.querySelector('[data-part="scroll"]').getBoundingClientRect();
          return {
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            pageOv: p.scrollWidth - p.clientWidth,
            stepperVisible: !p.querySelector('[data-part="mobile-stepper"]').hidden,
            rosterPill: Boolean(p.querySelector('[data-part="roster-pill"]')),
            smallTargets: small,
            dock: [dr.left, dr.right, dr.width, dr.height],
            scroll: [sr.left, sr.right, sr.width, sr.height],
            activeFilterPill: Boolean(document.querySelector('[data-part="active-filters"]:not([hidden])')),
          };
        `);
        assert.equal(geom.docOv, 0, `doc overflow at ${vp.width}x${vp.height}`);
        assert.equal(geom.pageOv, 0, `page overflow at ${vp.width}x${vp.height}`);
        assert.equal(geom.stepperVisible, vp.mobile, `stepper at ${vp.width}`);
        assert.equal(geom.rosterPill, vp.mobile, `roster pill at ${vp.width}`);
        assert.equal(geom.activeFilterPill, false, `no spurious active-filter pill at ${vp.width}`);
        assert.deepEqual(geom.smallTargets, [], `touch targets < 44px at ${vp.width}x${vp.height}`);
        if (vp.width >= 1120) {
          assert.ok(geom.dock[2] >= 240 && geom.dock[3] >= 200, `desktop outline dock visible: ${geom.dock}`);
          assert.ok(geom.scroll[2] >= 560 && geom.scroll[3] >= 200, `desktop scroll pane visible: ${geom.scroll}`);
          assert.ok(geom.dock[1] <= geom.scroll[0] + 1, `outline dock must not overlap scroll pane: ${geom.dock} vs ${geom.scroll}`);
        } else {
          assert.equal(geom.dock[2], 0, `mobile outline dock hidden at ${vp.width}`);
          assert.ok(geom.scroll[2] >= vp.width - 2, `mobile scroll pane full width at ${vp.width}: ${geom.scroll}`);
        }

        if (vp.width === 375) {
          await evalJs(cdp, `document.querySelector('[data-part="roster-pill"]').dispatchEvent(new CustomEvent('imp-action'));`);
          await waitFor(cdp, `document.querySelector('[data-part="roster-sheet"][open] [data-part="stale-verdict"]')`, 'mobile roster sheet');
          await evalJs(cdp, `document.querySelector('[data-part="roster-sheet"]').close();`);
        }
      }

      // 4 themes x normal/more contrast: verify resolved non-empty tokens & readable bg/fg separation.
      for (const theme of ['default', 'warm-paper', 'terminal', 'terminal-one-dark']) {
        for (const contrast of ['normal', 'more']) {
          const check = await evalJs<{ bg: string; fg: string; add: string; del: string }>(cdp, `
            document.documentElement.dataset.theme = ${JSON.stringify(theme)};
            document.documentElement.dataset.contrast = ${JSON.stringify(contrast)};
            await new Promise(r => requestAnimationFrame(r));
            const p = document.querySelector('imp-diff-page');
            const cs = getComputedStyle(p);
            return {
              bg: cs.backgroundColor,
              fg: cs.color,
              add: getComputedStyle(p.querySelector('.df-add')).color,
              del: getComputedStyle(p.querySelector('.df-del')).color,
            };
          `);
          assert.notEqual(check.bg, check.fg, `${theme}/${contrast} bg != fg`);
          assert.notEqual(check.add, check.bg, `${theme}/${contrast} add != bg`);
          assert.notEqual(check.del, check.bg, `${theme}/${contrast} del != bg`);
        }
      }

      // Disabled-plugin omission: stale /?view=diff redirects to default page (settings) with zero diff pane/nav.
      diffDisabled = true;
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42` });
      await waitFor(cdp, `window.__cdp?.mounted?.disabledPlugins?.peek?.().includes('diff') && window.__cdp.mounted.params.peek().view === 'settings' && location.search === ''`, 'disabled diff redirect');
      const dis = await evalJs<{ hasPage: boolean; hasPane: boolean; hasNav: boolean; view: string; errors: string[] }>(cdp, `
        return {
          hasPage: Boolean(document.querySelector('imp-diff-page')),
          hasPane: Boolean(document.querySelector('[data-wb-view="diff"]')),
          hasNav: Boolean(document.querySelector('[data-slot-id="diff"]')),
          view: window.__cdp.mounted.params.peek().view,
          errors: window.__errors,
        };
      `);
      assert.equal(dis.hasPage, false);
      assert.equal(dis.hasPane, false);
      assert.equal(dis.hasNav, false);
      assert.equal(dis.view, 'settings');
      assert.deepEqual(dis.errors, []);
    } finally {
      cdp.close();
    }
  });

  it('3. delivers 120ms quiet cold load, frame-0 peekPage SWR (CLS <= 0.01), slice[i+1]/dwell/pointerdown prefetch, filtered-only Clear filter, H1->H2 isolation & purge wipe', async () => {
    resetMock();
    extraPickerItems = [
      { change_ref: 'git:s7', change_key: 'ck-git:s7', provider: 'git', title: 'S7 four slices', state: 'pending', latest_rev: '1' },
      { change_ref: 'git:s7-next', change_key: 'ck-git:s7-next', provider: 'git', title: 'S7 next change', state: 'pending', latest_rev: '1' },
    ];
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff` });
      await waitFor(cdp, `document.querySelector('imp-diff-page .df-picker-row[data-change-ref="git:s7"]')`, 's7 picker ready');

      // 1. Cold uncached open stays quiet (0 skeleton/empty/Clear filter) before 120 ms, then reveals skeleton.
      snapDelayMs = 450;
      const quiet = await evalJs<{ state: string; skels: number; cards: number; clears: number }>(cdp, `
        await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:s7', tab: 'tour' });
        const p = document.querySelector('imp-diff-page');
        return {
          state: p.dataset.loadState ?? '',
          skels: p.querySelectorAll('imp-skeleton').length,
          cards: p.querySelectorAll('imp-state-card').length,
          clears: p.querySelectorAll('[data-action="clear-filter"]').length,
        };
      `);
      assert.deepEqual(quiet, { state: 'quiet', skels: 0, cards: 0, clears: 0 });
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.dataset.loadState === 'skeleton' && document.querySelectorAll('imp-diff-page imp-skeleton').length === 1`, 'delayed cold skeleton', 2000);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_0_s7_h1')`, 's7 slice 0 hydrated');
      snapDelayMs = 0;

      // 2. slice[i+1] (s7_1.rs) prefetches after 80 ms dwell; s7_2/s7_3 stay unfetched.
      const pfEnd = Date.now() + 3000;
      while (Date.now() < pfEnd && !diffGets.some((g) => g.url.includes('s7_1.rs'))) {
        await new Promise((r) => setTimeout(r, 40));
      }
      assert.equal(diffGets.filter((g) => g.url.includes('s7_1.rs')).length, 1, 'slice[i+1] prefetched');
      assert.equal(diffGets.some((g) => g.url.includes('s7_2.rs') || g.url.includes('s7_3.rs')), false);

      // 3. Rapid hover (< 80 ms) + pointerleave on s7-2 fires 0 GETs; pointerdown promotes at 0 ms & joins click (0 dup GETs).
      await evalJs(cdp, `
        const b = document.querySelector('.df-slice-nav-btn[data-slice-id="s7-2"]');
        b.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        await new Promise(r => setTimeout(r, 30));
        b.dispatchEvent(new PointerEvent('pointerleave', { bubbles: false, pointerType: 'mouse' }));
        await new Promise(r => setTimeout(r, 120));
      `);
      assert.equal(diffGets.some((g) => g.url.includes('s7_2.rs')), false, 'leave before 80ms cancels prefetch');

      fileDelayMs = 200;
      await evalJs(cdp, `
        const b = document.querySelector('.df-slice-nav-btn[data-slice-id="s7-2"]');
        b.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
        await new Promise(r => setTimeout(r, 20));
        b.click();
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_2_s7_h1')`, 's7 slice 2 loaded');
      assert.equal(diffGets.filter((g) => g.url.includes('s7_2.rs')).length, 1, 'pointerdown + click shares 1 GET');
      fileDelayMs = 0;

      // 4. Hidden/inactive pane suppresses prefetch; explicit click on s7-1 reads L1 with 0 new GETs.
      await waitFor(cdp, `Boolean(window.__cdp.mounted.offlineCache?.peekPage?.('snap:diff_meta', { allowStale: true })) && Boolean(window.__cdp.mounted.offlineCache?.peekPage?.('snap:diff_files', { allowStale: true }))`, 'diff snap bundles persisted');
      const s1Before = diffGets.filter((g) => g.url.includes('s7_1.rs')).length;
      await evalJs(cdp, `
        const p = document.querySelector('imp-diff-page');
        p.parentElement.setAttribute('data-pane-inactive', 'true');
        const b = document.querySelector('.df-slice-nav-btn[data-slice-id="s7-1"]');
        b.click();
        p.parentElement.removeAttribute('data-pane-inactive');
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_1_s7_h1')`, 's7 slice 1 from L1');
      assert.equal(diffGets.filter((g) => g.url.includes('s7_1.rs')).length, s1Before, 'prefetched s7_1 served from L1');

      // 5. Filtered-only Clear filter: empty diff shows 0 clear buttons; filtered files shows 1.
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:empty', tab: 'files', q: '', filter: '' });`);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.textContent?.includes('Empty diff')`, 'empty diff card');
      assert.equal(await evalJs<number>(cdp, `return document.querySelectorAll('imp-diff-page [data-action="clear-filter"]').length;`), 0);
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:empty', tab: 'files', q: 'nope' });`);
      await waitFor(cdp, `document.querySelector('imp-diff-page [data-action="clear-filter"]')`, 'filtered clear button');
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:empty', tab: 'files', q: '' });`);

      // 6. Warm frame-0 peekPage SWR reopen across 1440/443/375: 0 skeleton/empty flash, ETag 304, CLS <= 0.01, 0px overflow.
      await evalJs(cdp, `
        window.__dfShifts = [];
        window.__dfShiftSrc = [];
        new PerformanceObserver((list) => {
          for (const e of list.getEntries()) {
            const srcs = (e.sources || []).filter((s) => s.node && (s.node.closest?.('imp-diff-page') || s.node.parentElement?.closest?.('imp-diff-page')));
            if (srcs.length && !e.hadRecentInput) {
              window.__dfShifts.push(e.value);
              window.__dfShiftSrc.push(...srcs.map((s) => (s.node.tagName || '#text') + '.' + (s.node.className || '') + ':' + e.value.toFixed(5)));
            }
          }
        }).observe({ type: 'layout-shift', buffered: false });
      `);
      for (const vp of [
        { width: 1440, height: 900, mobile: false },
        { width: 443, height: 862, mobile: true },
        { width: 375, height: 812, mobile: true },
      ]) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { ...vp, deviceScaleFactor: 1 });
        await evalJs(cdp, `
          window.dispatchEvent(new Event('resize'));
          await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: '', q: '' });
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        diffGets = [];
        snapDelayMs = 150;
        const f0 = await evalJs<{ state: string; hasCode: boolean; skels: number; cards: number }>(cdp, `
          window.__dfShifts = [];
          window.__dfShiftSrc = [];
          await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:s7', tab: 'tour' });
          const p = document.querySelector('imp-diff-page');
          return {
            state: p.dataset.loadState ?? '',
            hasCode: Boolean(p.textContent?.includes('fn slice_0_s7_h1')),
            skels: p.querySelectorAll('imp-skeleton').length,
            cards: p.querySelectorAll('imp-state-card').length,
          };
        `);
        const swrEnd = Date.now() + 3000;
        while (Date.now() < swrEnd && !diffGets.some((g) => g.url.startsWith('/api/diff/snapshot'))) {
          await new Promise((r) => setTimeout(r, 25));
        }
        snapDelayMs = 0;
        const post = await evalJs<{ cls: number; src: string[]; ov: number }>(cdp, `
          await new Promise(r => setTimeout(r, 60));
          await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
          const p = document.querySelector('imp-diff-page');
          return {
            cls: Number(window.__dfShifts.reduce((a, b) => a + b, 0).toFixed(5)),
            src: window.__dfShiftSrc,
            ov: Math.max(document.documentElement.scrollWidth - document.documentElement.clientWidth, p.scrollWidth - p.clientWidth),
          };
        `);
        assert.equal(f0.state, 'ready', `frame-0 ready at ${vp.width}`);
        assert.equal(f0.hasCode, true, `frame-0 cached hunks at ${vp.width}`);
        assert.equal(f0.skels, 0, `0 warm skeleton flash at ${vp.width}`);
        assert.equal(f0.cards, 0, `0 warm empty card flash at ${vp.width}`);
        assert.ok(post.cls <= 0.01, `warm SWR CLS <= 0.01 at ${vp.width}, got ${post.cls} (${post.src.join(', ')})`);
        assert.equal(post.ov, 0, `0px overflow at ${vp.width}`);
        assert.ok(
          diffGets.some((g) => g.url.startsWith('/api/diff/snapshot') && g.status === 304),
          `ETag 304 at ${vp.width}; got ${JSON.stringify(diffGets)}`,
        );
      }

      // 7. Picker pointerdown -> click single-flight promotion (0 dup snapshot GETs) & H1 -> H2 isolation.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp, `
        window.dispatchEvent(new Event('resize'));
        await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: '' });
      `);
      await waitFor(cdp, `document.querySelector('.df-picker-row[data-change-ref="git:s7-next"]')`, 'picker s7-next');
      diffGets = [];
      snapDelayMs = 150;
      await evalJs(cdp, `
        const row = document.querySelector('.df-picker-row[data-change-ref="git:s7-next"]');
        row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
        await new Promise(r => setTimeout(r, 25));
        row.click();
      `);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('S7 git:s7-next rev 1')`, 's7-next opened');
      snapDelayMs = 0;
      assert.equal(diffGets.filter((g) => g.url.includes('/api/diff/snapshot?change_ref=git%3As7-next')).length, 1, 'picker pointerdown + click shares 1 snapshot GET');

      // Advance git:s7 from H1 to H2 with delayed H2 file: H1 hunks must never remain under H2 header.
      s7Rev = '2';
      fileDelayMs = 250;
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:s7', tab: 'tour' });`);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('rev 2')`, 's7 rev 2 header');
      assert.equal(await evalJs<boolean>(cdp, `return Boolean(document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_0_s7_h1'));`), false, 'no H1 hunks under H2');
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_0_s7_h2')`, 's7 rev 2 hunks');
      fileDelayMs = 0;

      // 8. BroadcastChannel cache-purge wipes DOM and offlineCache L1; 401 also wipes cleanly.
      await evalJs(cdp, `
        const part = window.__cdp.mounted.offlineCache.partition;
        const bc = new BroadcastChannel('imp-ui-v2:cache-purge');
        bc.postMessage({ dbName: part.dbName, instanceId: part.instanceId });
        bc.close();
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.dataset.loadState === 'error' && !document.querySelector('imp-diff-page')?.textContent?.includes('fn slice_0_s7_h2') && window.__cdp.mounted.offlineCache.peekPage('snap:diff_meta') === null`, 'BroadcastChannel purge wiped DOM & L1');

      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:s7-next', tab: 'tour' });`);
      await waitFor(cdp, `document.querySelector('.df-header .df-title')?.textContent?.includes('S7 git:s7-next rev 2') && Boolean(window.__cdp.mounted.offlineCache.peekPage('snap:diff_meta'))`, 're-seeded before 401');
      force401 = true;
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'git:s7', tab: 'tour' });`);
      await waitFor(cdp, `document.querySelector('imp-diff-page')?.dataset.loadState === 'error' && window.__cdp.mounted.offlineCache.peekPage('snap:diff_meta') === null && !document.querySelector('imp-diff-page')?.textContent?.includes('S7 git:s7-next')`, '401 wiped DOM & L1');
      force401 = false;

      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      cdp.close();
    }
  });

  it('4. eliminates root :has(), per-tap DOM churn, dead/duplicate/no-op controls, and preserves lazy reply & in-place collapse', async () => {
    resetMock();
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=tour` });
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] imp-diff-view') && document.querySelector('[data-comment-id="c-out"]')`, 'tour ready');

      // Zero root :has(), no duplicate topbar diff-review, disabled Tour gap buttons hidden, outline-filter hidden on Tour.
      const tourAudit = await evalJs<{ rootHas: string[]; topbarReview: boolean; visDisGap: number; filterHidden: boolean; replyBoxes: number; addSvgs: number }>(cdp, `
        const rootHas = [];
        const walk = (rs) => { for (const r of rs) { if (r.selectorText && /(?:\\bhtml|\\bbody|:root):has\\(/.test(r.selectorText)) rootHas.push(r.selectorText); if (r.cssRules) walk(r.cssRules); } };
        for (const s of document.styleSheets) { try { walk(s.cssRules); } catch {} }
        const p = document.querySelector('imp-diff-page');
        const visDisGap = [...p.querySelectorAll('[data-part="gap"][data-disabled] .imp-dv-gap-actions')].filter(e => getComputedStyle(e).display !== 'none').length;
        return {
          rootHas,
          topbarReview: Boolean(document.querySelector('[data-view-action-id="diff-review"]')),
          visDisGap,
          filterHidden: Boolean(p.querySelector('[data-part="outline-filter"]')?.hidden),
          replyBoxes: p.querySelectorAll('.df-reply-box').length,
          addSvgs: p.querySelectorAll('.imp-dv-add-btn svg').length,
        };
      `);
      assert.deepEqual(tourAudit.rootHas, []);
      assert.equal(tourAudit.topbarReview, false);
      assert.equal(tourAudit.visDisGap, 0);
      assert.equal(tourAudit.filterHidden, true);
      assert.equal(tourAudit.replyBoxes, 0);
      assert.equal(tourAudit.addSvgs, 0);

      // Pressing g on Tour switches to Files and focuses outline-filter.
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'g', bubbles: true, cancelable: true }));
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="files"] .df-file-card[data-file-path="src/kernel/eval.lean"] imp-diff-view') && document.activeElement?.closest('[data-part="outline-filter"]')`, 'g switches to files and focuses filter');

      // Legitimate controls stay visible on multi-rev/multi-author/multi-slice/symbol change.
      const filesAudit = await evalJs<Record<string, unknown>>(cdp, `
        const p = document.querySelector('imp-diff-page');
        const ev = p.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        return {
          symVisible: !ev.querySelector('[data-action="jump-symbol"]').hidden,
          pivotVisible: !ev.querySelector('[data-action="pivot-to-tour"]').hidden,
          outViewAtRev: p.querySelector('[data-comment-id="c-out"] [data-action="view-at-rev"]')?.textContent?.trim() ?? '',
          authorVisible: !p.querySelector('[data-part="author-filter"]').hidden,
          baseVisible: !p.querySelector('[data-part="base-select"]').hidden,
          flatVisible: !p.querySelector('[data-action="toggle-flat-tree"]').hidden,
          fileExtLinks: p.querySelectorAll('.df-file-head .df-ext-link').length,
          cardCv: getComputedStyle(ev).contentVisibility,
          genLoadDiff: Boolean(p.querySelector('.df-file-card[data-file-path="ui/dist/gen.js"] [data-action="load-diff"]')),
        };
      `);
      assert.deepEqual(filesAudit, {
        symVisible: true, pivotVisible: true, outViewAtRev: 'View at rev 1',
        authorVisible: true, baseVisible: true, flatVisible: true,
        fileExtLinks: 0, cardCv: 'auto', genLoadDiff: true,
      });

      // Mobile 443x862: compact line height (< 30px), single-render step-next with 0 childList churn, in-place collapse.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
      await evalJs(cdp, `
        document.activeElement?.blur?.();
        window.dispatchEvent(new Event('resize'));
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const tapStats = await evalJs<{ lineH: number; addPe: string; renders: number; added: number; removed: number; muts: number; sameDv: boolean; colLoadDiff: boolean; colHidden: boolean; ov: number }>(cdp, `
        const p = document.querySelector('imp-diff-page');
        const line = p.querySelector('.imp-dv-line');
        const addBtn = p.querySelector('.imp-dv-line:not([data-selected]) .imp-dv-add-btn');
        const lineH = line.getBoundingClientRect().height;
        const addPe = getComputedStyle(addBtn).pointerEvents;
        let renders = 0, added = 0, removed = 0, muts = 0;
        const orig = p.render.bind(p);
        p.render = function(...a) { renders++; return orig(...a); };
        const mo = new MutationObserver((recs) => {
          muts += recs.length;
          for (const r of recs) { added += r.addedNodes.length; removed += r.removedNodes.length; }
        });
        mo.observe(p, { childList: true, subtree: true, attributes: true });
        p.querySelector('[data-action="step-next"]').click();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        mo.disconnect();
        p.render = orig;

        const ev = p.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        const dv0 = ev.querySelector('imp-diff-view');
        ev.querySelector('.df-file-toggle').click();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        const colHidden = ev.querySelector('.df-file-body').hidden;
        const colLoadDiff = Boolean(ev.querySelector('[data-action="load-diff"]'));
        ev.querySelector('.df-file-toggle').click();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          lineH, addPe, renders, added, removed, muts,
          sameDv: ev.querySelector('imp-diff-view') === dv0 && dv0.isConnected,
          colLoadDiff, colHidden,
          ov: p.scrollWidth - p.clientWidth,
        };
      `);
      assert.ok(tapStats.lineH > 0 && tapStats.lineH < 30, `expected compact line height, got ${tapStats.lineH}`);
      assert.equal(tapStats.addPe, 'none');
      assert.equal(tapStats.renders, 1, `expected 1 render on step-next, got ${tapStats.renders}`);
      // eval.lean h1 -> h2 swaps its single header_symbol span in .df-file-meta; zero other childList churn.
      assert.ok(tapStats.added <= 1 && tapStats.removed <= 1, `unexpected childList churn +${tapStats.added}/-${tapStats.removed}`);
      assert.ok(tapStats.muts <= 20, `unexpected mutation count ${tapStats.muts}`);
      assert.equal(tapStats.colHidden, true);
      assert.equal(tapStats.colLoadDiff, false);
      assert.equal(tapStats.sameDv, true);
      assert.equal(tapStats.ov, 0);

      // Lazy reply box: mounts once, preserves draft across re-render & Escape close, submits cleanly.
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"] .df-reply-box:not([hidden])')`, 'reply box mounted');
      const replyMid = await evalJs<{ count: number; hasPub: boolean; preserved: boolean }>(cdp, `
        const box = document.querySelector('[data-comment-id="c-shift"] .df-reply-box');
        const ta = box.querySelector('imp-textarea');
        ta.value = 'Verified locally';
        ta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Verified locally' } }));
        document.querySelector('[data-action="toggle-wrap"]').click();
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        const closed = box.hidden;
        document.querySelector('[data-comment-id="c-shift"] [data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          count: document.querySelectorAll('.df-reply-box').length,
          hasPub: Boolean(box.querySelector('[data-part="reply-publish"]')),
          preserved: closed && ta.value === 'Verified locally',
        };
      `);
      assert.deepEqual(replyMid, { count: 1, hasPub: false, preserved: true });
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-reply-id]')`, 'reply rendered');

      // Single-rev, single-slice, single-author, symbol-less, root-file change with write caps = true.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp, `
        window.dispatchEvent(new Event('resize'));
        await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'review:acme:single', tab: 'files' });
      `);
      await waitFor(cdp, `document.querySelector('.df-file-card[data-file-path="alpha.rs"] imp-diff-view') && document.querySelector('[data-comment-id="cs-bad"]')`, 'single rev files ready');
      const singleAudit = await evalJs<Record<string, unknown>>(cdp, `
        const p = document.querySelector('imp-diff-page');
        const alpha = p.querySelector('.df-file-card[data-file-path="alpha.rs"]');
        const fb = p.querySelector('[data-part="outline-filter"]');
        p.querySelector('[data-part="review-btn"]').dispatchEvent(new CustomEvent('imp-action'));
        p.querySelector('[data-action="comment-change"]').dispatchEvent(new CustomEvent('imp-action'));
        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          baseHidden: p.querySelector('[data-part="base-select"]').hidden,
          authorHidden: p.querySelector('[data-part="author-filter"]').hidden,
          flatHidden: p.querySelector('[data-action="toggle-flat-tree"]').hidden,
          pivotHidden: alpha.querySelector('[data-action="pivot-to-tour"]').hidden,
          symHidden: alpha.querySelector('[data-action="jump-symbol"]').hidden,
          fileExt: p.querySelectorAll('.df-file-head .df-ext-link').length,
          headerExt: !p.querySelector('.df-header .df-ext-link').hidden,
          sameRevViewAt: Boolean(p.querySelector('[data-comment-id="cs-bad"] [data-action="view-at-rev"]')),
          badLink: Boolean(p.querySelector('[data-comment-id="cs-bad"] .df-ext-link')),
          okLink: p.querySelector('[data-comment-id="cs-ok"] .df-ext-link')?.getAttribute('href') ?? '',
          facets: (fb.shortcuts || []).map(s => s.id),
          hasPublish: Boolean(p.querySelector('[data-action="publish-review"]')),
          hasCompPub: Boolean(p.querySelector('[data-part="composer-publish"]')),
        };
      `);
      assert.deepEqual(singleAudit, {
        baseHidden: true, authorHidden: true, flatHidden: true, pivotHidden: true, symHidden: true,
        fileExt: 0, headerExt: true, sameRevViewAt: false, badLink: false,
        okLink: 'https://example.invalid/doc#ok',
        facets: ['unresolved', 'commented', 'analyzer'],
        hasPublish: false, hasCompPub: false,
      });

      // Active zero-match filter chip and active base keep their controls visible (plus View at rev s1 when base is set).
      await evalJs(cdp, `
        document.querySelector('[data-part="review-drawer"]').close();
        await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'review:acme:single', tab: 'files', filter: 'generated', base: 's0' });
      `);
      await waitFor(cdp, `document.querySelector('[data-comment-id="cs-bad"] [data-action="view-at-rev"]') && !document.querySelector('[data-part="base-select"]').hidden`, 'base=s0 shows base-select and view-at-rev');
      const activeFacets = await evalJs<string[]>(cdp, `return (document.querySelector('[data-part="outline-filter"]').shortcuts || []).map(s => s.id);`);
      assert.ok(activeFacets.includes('generated'), `active generated facet must stay visible: ${activeFacets}`);

      // Dead callout Jump & symbol-link omitted on Tour; live callout Jump kept.
      await evalJs(cdp, `await window.__cdp.mounted.dispatcher.dispatch('workbench.view.diff', { change: 'review:acme:single', tab: 'tour', filter: '', base: '' });`);
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-tab="tour"] .df-slice-card[data-slice-id="ss-1"]')`, 'single tour ready');
      const tourLinks = await evalJs<{ jumps: number; syms: number }>(cdp, `
        const s = document.querySelector('.df-slice-card[data-slice-id="ss-1"]');
        return { jumps: s.querySelectorAll('[data-action="jump-callout"]').length, syms: s.querySelectorAll('[data-action="symbol-link"]').length };
      `);
      assert.deepEqual(tourLinks, { jumps: 1, syms: 0 });

      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      cdp.close();
    }
  });

  it('5. task-353 + SP-2: applies 0ms optimistic reviewed, resolve & reply with Pending badge, in-place toast morph, 500 Queued / 400+409 Needs review & draft recovery', async () => {
    resetMock();
    holdDiffPosts = new Set(['/api/diff/progress', '/api/diff/comments/c-shift/resolve', '/api/diff/comments/c-shift/reply']);
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=files` });
      await waitFor(cdp, `document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] imp-diff-view') && document.querySelector('[data-comment-id="c-shift"]')`, 'files ready');

      // 1. file-reviewed -> 0ms checked + Pending badge + info toast -> non-retryable 400 rolls back checked + Needs review + danger (same node).
      const rv0 = await evalJs<{ checked: boolean; badge: string; tone: string; dur: number }>(cdp, `
        const card = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        const cb = card.querySelector('[data-action="file-reviewed"]');
        cb.dispatchEvent(new CustomEvent('imp-change'));
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__dfRv = t;
        const b = card.querySelector('[data-part="commit-badge"]:not([hidden])');
        return { checked: Boolean(cb.checked), badge: b?.textContent?.trim() ?? '', tone: t?.tone ?? '', dur: t?.duration ?? -1 };
      `);
      assert.deepEqual(rv0, { checked: true, badge: 'Pending', tone: 'info', dur: 0 });
      for (let i = 0; i < 40 && !heldDiffPosts.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldDiffPosts.shift()!.fail(400, 'progress invalid');
      await waitFor(cdp, `!document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] [data-action="file-reviewed"]').checked && window.__dfRv?.tone === 'danger' && document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] [data-part="commit-badge"]')?.textContent?.trim() === 'Needs review'`, 'progress 400 rollback + Needs review');
      await evalJs(cdp, `document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] [data-action="commit-dismiss"]')?.dispatchEvent(new CustomEvent('imp-action'));`);

      // 2. resolve-comment -> 0ms resolved + Pending -> 409 rolls back open + Needs review + warn + reloads /api/diff/review.
      const revGets0 = reviewGets;
      const rs0 = await evalJs<{ status: string; badge: string; tone: string }>(cdp, `
        document.querySelector('[data-comment-id="c-shift"] [data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__dfRs = t;
        const c = document.querySelector('[data-comment-id="c-shift"]');
        return { status: c?.dataset.status ?? '', badge: c?.querySelector('[data-part="commit-badge"]')?.textContent?.trim() ?? '', tone: t?.tone ?? '' };
      `);
      assert.deepEqual(rs0, { status: 'resolved', badge: 'Pending', tone: 'info' });
      for (let i = 0; i < 40 && !heldDiffPosts.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldDiffPosts.shift()!.fail(409, 'version conflict');
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"]')?.dataset.status === 'open' && window.__dfRs?.tone === 'warn' && document.querySelector('[data-comment-id="c-shift"] [data-part="commit-badge"]')?.textContent?.trim() === 'Needs review'`, 'resolve 409 rollback + Needs review');
      assert.ok(reviewGets > revGets0, '409 reloads review');
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="commit-take-server"]')?.dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `!document.querySelector('[data-comment-id="c-shift"] [data-part="commit-badge"]')`, 'take-server cleared conflict');

      // 3. submit-reply -> 0ms reply rendered + Pending & box hidden -> 400 marks Needs review + danger; Edit & retry restores draft & reopens box.
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-comment-id="c-shift"] .df-reply-box:not([hidden])')`, 'reply box open');
      const rp0 = await evalJs<{ hasReply: boolean; badge: string; boxHidden: boolean; tone: string }>(cdp, `
        const box = document.querySelector('[data-comment-id="c-shift"] .df-reply-box');
        const ta = box.querySelector('imp-textarea');
        ta.value = 'Keep this draft';
        ta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Keep this draft' } }));
        document.querySelector('[data-comment-id="c-shift"] [data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        const t = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
        window.__dfRp = t;
        const rep = document.querySelector('[data-comment-id="c-shift"] [data-reply-id]');
        return { hasReply: Boolean(rep), badge: rep?.querySelector('[data-part="commit-badge"]')?.textContent?.trim() ?? '', boxHidden: box.hidden, tone: t?.tone ?? '' };
      `);
      assert.deepEqual(rp0, { hasReply: true, badge: 'Pending', boxHidden: true, tone: 'info' });
      for (let i = 0; i < 40 && !heldDiffPosts.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldDiffPosts.shift()!.fail(400, 'reply invalid');
      await waitFor(cdp, `window.__dfRp?.tone === 'danger' && document.querySelector('[data-comment-id="c-shift"] [data-reply-id] [data-action="commit-edit-retry"]')`, 'reply 400 Needs review');
      await evalJs(cdp, `document.querySelector('[data-comment-id="c-shift"] [data-reply-id] [data-action="commit-edit-retry"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `!document.querySelector('[data-comment-id="c-shift"] [data-reply-id]') && !document.querySelector('[data-comment-id="c-shift"] .df-reply-box').hidden`, 'Edit & retry restored reply box');
      assert.equal(await evalJs<string>(cdp, `return document.querySelector('[data-comment-id="c-shift"] .df-reply-box imp-textarea').value;`), 'Keep this draft');

      // 4. resolve-comment -> 200 morphs same toast to ok and clears Pending badge.
      await evalJs(cdp, `
        document.querySelector('[data-comment-id="c-shift"] [data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));
        window.__dfOk = [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1);
      `);
      for (let i = 0; i < 40 && !heldDiffPosts.length; i++) await new Promise((r) => setTimeout(r, 20));
      heldDiffPosts.shift()!.proceed();
      await waitFor(cdp, `window.__dfOk?.tone === 'ok' && document.querySelector('[data-comment-id="c-shift"]')?.dataset.status === 'resolved' && !document.querySelector('[data-comment-id="c-shift"] [data-part="commit-badge"]')`, 'resolve 200 settle');
      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      resetMock();
      cdp.close();
    }
  });

  it('6. task-375: reviewDrawer .df-drawer-body scrolls via wheel & touch, .df-fix-code chains vertically, and sticky .df-file-head holds', async () => {
    resetMock();
    const now = Date.now() - 30_000;
    for (let i = 0; i < 10; i++) {
      comments.push({
        id: `c-tall-${i}`, version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
        kind: 'action', status: 'open', publish_state: 'published', is_reply: false,
        anchor: { kind: 'line', path: 'src/kernel/eval.lean', side: 'new', line: 11, hunk_id: 'h1', rev_id: '2', snapshot_hash: 'sh-2' },
        resolved_anchor: { status: 'exact', path: 'src/kernel/eval.lean', hunk_id: 'h1', side: 'new', start_line: 11, end_line: 11 },
        body: `Follow-up review item ${i}: verify bounded scrollport behavior across long comment lists.`,
        author: { id: 'alice', display_name: 'Alice', kind: 'human' },
        linked_task_ids: [], created_at_ms: now + i, updated_at_ms: now + i,
      });
    }
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1024, height: 640, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=files` });
      await waitFor(cdp, `document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] imp-diff-view') && document.querySelector('[data-comment-id="c-mod"] [data-part="suggested-fix"]')`, 'files + fix ready');

      // 1. .df-scroll uses overflow-x: hidden with 0px overflow and keeps .df-file-head sticky.
      const sticky = await evalJs<{ ovX: string; ovY: string; docOv: number; scOv: number; headDelta: number; fixPt: { x: number; y: number }; stBefore: number; fixObX: string; fixObY: string }>(cdp, `
        const sc = document.querySelector('[data-part="scroll"]');
        const card = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        const head = card.querySelector('.df-file-head');
        const scs = getComputedStyle(sc);
        sc.scrollTop = Math.round(card.offsetTop + 180);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const headDelta = Math.abs(head.getBoundingClientRect().top - sc.getBoundingClientRect().top);
        const det = document.querySelector('[data-comment-id="c-mod"] [data-part="suggested-fix"]');
        det.open = true;
        const pre = det.querySelector('.df-fix-code');
        pre.scrollIntoView({ block: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const pr = pre.getBoundingClientRect();
        const pcs = getComputedStyle(pre);
        return {
          ovX: scs.overflowX,
          ovY: scs.overflowY,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scOv: sc.scrollWidth - sc.clientWidth,
          headDelta: Math.round(headDelta),
          fixPt: { x: Math.round(pr.left + Math.min(80, pr.width / 2)), y: Math.round(pr.top + pr.height / 2) },
          stBefore: sc.scrollTop,
          fixObX: pcs.overscrollBehaviorX,
          fixObY: pcs.overscrollBehaviorY,
        };
      `);
      assert.equal(sticky.ovX, 'hidden', '.df-scroll must use overflow-x: hidden');
      assert.equal(sticky.ovY, 'auto');
      assert.ok(sticky.docOv <= 0 && sticky.scOv <= 0, `0px horizontal overflow: ${JSON.stringify(sticky)}`);
      assert.ok(sticky.headDelta <= 2, `.df-file-head must stay sticky at top of .df-scroll: ${JSON.stringify(sticky)}`);
      assert.equal(sticky.fixObX, 'contain');
      assert.equal(sticky.fixObY, 'auto', '.df-fix-code must chain vertical scroll');

      // Wheel over non-overflowing .df-fix-code chains vertically to .df-scroll.
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: sticky.fixPt.x, y: sticky.fixPt.y, deltaX: 0, deltaY: -180 });
      await new Promise((r) => setTimeout(r, 150));
      const stAfterFixWheel = await evalJs<number>(cdp, `return document.querySelector('[data-part="scroll"]').scrollTop;`);
      assert.ok(stAfterFixWheel < sticky.stBefore - 20, `wheel over .df-fix-code must scroll .df-scroll: ${sticky.stBefore} -> ${stAfterFixWheel}`);

      // 2. Open reviewDrawer, select all unresolved comments, and verify .df-drawer-body shrinks & scrolls via wheel and touch.
      await evalJs(cdp, `document.querySelector('[data-part="review-btn"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-part="review-drawer"][open][data-state="open"]')`, 'review drawer open');
      await evalJs(cdp, `document.querySelector('[data-part="review-drawer"] [data-action="select-unresolved"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelectorAll('[data-part="review-drawer"] .df-drawer-item').length >= 10`, '10+ drawer items');

      const geom = await evalJs<{
        drCh: number; drSh: number; bCh: number; bSh: number; bBot: number; edgeTa: string;
        pt: { x: number; y: number };
      }>(cdp, `
        const dr = document.querySelector('[data-part="review-drawer"]');
        await Promise.allSettled(dr.getAnimations().map((a) => a.finished));
        const b = dr.querySelector('.df-drawer-body');
        const br = b.getBoundingClientRect();
        const edge = dr.querySelector('.imp-drawer-edge');
        b.scrollTop = 0;
        dr.scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          drCh: dr.clientHeight,
          drSh: dr.scrollHeight,
          bCh: b.clientHeight,
          bSh: b.scrollHeight,
          bBot: Math.round(br.bottom),
          edgeTa: getComputedStyle(edge).touchAction,
          pt: { x: Math.round(br.left + br.width / 2), y: Math.round(Math.min(520, br.top + Math.min(br.height, 400) * 0.7)) },
        };
      `);
      assert.equal(geom.edgeTa, 'pan-y', 'reviewDrawer .imp-drawer-edge must keep touch-action: pan-y');
      assert.ok(geom.bSh > geom.bCh + 100, `.df-drawer-body must shrink and overflow internally: ${JSON.stringify(geom)}`);
      assert.ok(geom.drSh <= geom.drCh + 2, `reviewDrawer host must not overflow around .df-drawer-body: ${JSON.stringify(geom)}`);
      assert.ok(geom.bBot <= 640, `.df-drawer-body stays inside viewport: ${JSON.stringify(geom)}`);

      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: geom.pt.x, y: geom.pt.y, deltaX: 0, deltaY: 260 });
      await new Promise((r) => setTimeout(r, 150));
      const wheelSt = await evalJs<number>(cdp, `return document.querySelector('[data-part="review-drawer"] .df-drawer-body').scrollTop;`);
      assert.ok(wheelSt > 40, `wheel must scroll .df-drawer-body, got ${wheelSt}`);

      await evalJs(cdp, `
        document.querySelector('[data-part="review-drawer"] .df-drawer-body').scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: geom.pt.x, y: geom.pt.y, id: 1 }] });
      for (let i = 1; i <= 8; i++) {
        await new Promise((r) => setTimeout(r, 14));
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: geom.pt.x, y: geom.pt.y - i * 25, id: 1 }] });
      }
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 150));
      const touchEnd = await evalJs<{ touchSt: number; lastBot: number; bBot: number }>(cdp, `
        const b = document.querySelector('[data-part="review-drawer"] .df-drawer-body');
        const touchSt = b.scrollTop;
        b.scrollTop = b.scrollHeight;
        return {
          touchSt,
          lastBot: Math.round(b.lastElementChild.getBoundingClientRect().bottom),
          bBot: Math.round(b.getBoundingClientRect().bottom),
        };
      `);
      assert.ok(touchEnd.touchSt > 40, `real touch drag must scroll .df-drawer-body, got ${touchEnd.touchSt}`);
      assert.ok(touchEnd.lastBot <= touchEnd.bBot + 1 && touchEnd.lastBot <= 640, `last child reachable at maxScrollTop: ${JSON.stringify(touchEnd)}`);
      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      resetMock();
      cdp.close();
    }
  });

  it('7. task-392: clears Diff picker q and files/review q, filter & authorFilter on Escape at 1440x900 and 443x862', async () => {
    resetMock();
    const cdp = await openCdp(wsUrl);
    const pressEsc = async (modifiers = 0): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, modifiers });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, modifiers });
    };
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      // 1. Picker ?q=: non-filter picker-ref-input blurs first keeping text; next Escape clears q via replaceState; next is no-op.
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&q=no-such-change` });
      await waitFor(cdp, `document.querySelector('[data-part="picker-ref-input"] input') && document.querySelector('[data-action="clear-filter"]')`, 'picker filtered empty');
      const pickHist = await evalJs<number>(cdp, `
        const inp = document.querySelector('[data-part="picker-ref-input"] input');
        inp.focus();
        inp.value = 'git:HEAD';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        return history.length;
      `);
      await pressEsc();
      assert.deepEqual(
        await evalJs<{ val: string; focused: boolean; q: string | null }>(cdp, `
          const inp = document.querySelector('[data-part="picker-ref-input"] input');
          return { val: inp.value, focused: document.activeElement === inp, q: new URLSearchParams(location.search).get('q') };
        `),
        { val: 'git:HEAD', focused: false, q: 'no-such-change' },
        '1st Escape blurs non-filter picker-ref-input without erasing text or clearing q',
      );
      await pressEsc();
      await waitFor(cdp, `!new URLSearchParams(location.search).get('q') && !document.querySelector('[data-action="clear-filter"]')`, 'picker q cleared');
      assert.equal(await evalJs<number>(cdp, 'return history.length;'), pickHist, 'picker clear uses replaceState');
      assert.equal(await evalJs<string>(cdp, `return document.querySelector('[data-part="picker-ref-input"] input').value;`), 'git:HEAD');

      // 2. Files/review focused <imp-filter-box> clears q + filter + authorFilter keeping change/rev/tab & box open.
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&rev=2&tab=files&filter=unresolved&q=eval` });
      await waitFor(cdp, `document.querySelector('[data-part="outline-filter"] input') && !document.querySelector('[data-part="author-filter"]')?.hidden`, 'diff files filtered ready');
      await evalJs(cdp, `
        const sel = document.querySelector('[data-part="author-filter"]');
        const opt = (sel.options || []).find((o) => o.value);
        if (opt) { sel.value = opt.value; sel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { value: opt.value } })); }
        document.querySelector('[data-part="outline-filter"] input').focus();
      `);
      await pressEsc(8);
      assert.equal(await evalJs<string | null>(cdp, `return new URLSearchParams(location.search).get('q');`), 'eval', 'Shift+Escape ignored');
      await pressEsc();
      await waitFor(cdp, `!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('filter') && document.querySelector('[data-part="author-filter"]')?.value === ''`, 'focused outline-filter cleared all');
      assert.deepEqual(
        await evalJs<Record<string, unknown>>(cdp, `
          const u = new URLSearchParams(location.search);
          return { change: u.get('change'), rev: u.get('rev'), tab: u.get('tab'), open: Boolean(document.querySelector('[data-part="outline-filter"]')?.open) };
        `),
        { change: 'review:acme:42', rev: '2', tab: 'files', open: true },
      );

      // 3. Unfocused (on Clear filters button) clears q + filter + authorFilter at 0ms (replaceState), keeps valid focus; next Escape unwinds change.
      await evalJs(cdp, `
        await window.__cdp.mounted.dispatcher.dispatch('workbench.navigate', { view: 'diff', filter: 'unresolved', q: 'zzzz', replace: true });
      `);
      await waitFor(cdp, `document.querySelector('imp-diff-page [data-action="clear-filter"]')`, 'diff empty filter CTA');
      const fileHist = await evalJs<number>(cdp, `
        document.querySelector('imp-diff-page [data-action="clear-filter"]').focus();
        return history.length;
      `);
      await pressEsc();
      await waitFor(cdp, `!new URLSearchParams(location.search).get('q') && !new URLSearchParams(location.search).get('filter') && document.querySelector('.df-file-card')`, 'diff unfocused cleared');
      assert.deepEqual(
        await evalJs<Record<string, unknown>>(cdp, `
          const u = new URLSearchParams(location.search);
          const ae = document.activeElement;
          return {
            change: u.get('change'), rev: u.get('rev'), tab: u.get('tab'),
            d: history.length - ${fileHist},
            focusOk: Boolean(ae && ae.isConnected && ae !== document.body && !ae.closest('[hidden]')),
          };
        `),
        { change: 'review:acme:42', rev: '2', tab: 'files', d: 0, focusOk: true },
      );
      await pressEsc();
      await waitFor(cdp, `!new URLSearchParams(location.search).get('change')`, 'next Escape unwinds diff change');

      // 4. Mobile 443x862: open review sheet closes first keeping filter, next Escape clears filter keeping change/rev/tab.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&rev=2&tab=files&filter=unresolved&q=eval` });
      await waitFor(cdp, `document.querySelector('imp-diff-page[data-load-state="ready"] [data-part="review-btn"]')`, 'mobile diff ready');
      await evalJs(cdp, `document.querySelector('[data-part="review-btn"]').dispatchEvent(new CustomEvent('imp-action'));`);
      await waitFor(cdp, `document.querySelector('[data-part="review-sheet"][open]')`, 'mobile review sheet open');
      await pressEsc();
      await waitFor(cdp, `!document.querySelector('[data-part="review-sheet"][open]')`, 'mobile review sheet closed');
      assert.equal(await evalJs<string | null>(cdp, `return new URLSearchParams(location.search).get('filter');`), 'unresolved');
      await pressEsc();
      await waitFor(cdp, `!new URLSearchParams(location.search).get('filter') && !new URLSearchParams(location.search).get('q')`, 'mobile diff filter cleared');
      assert.deepEqual(
        await evalJs<Record<string, string | null>>(cdp, `const u = new URLSearchParams(location.search); return { change: u.get('change'), rev: u.get('rev'), tab: u.get('tab') };`),
        { change: 'review:acme:42', rev: '2', tab: 'files' },
      );
      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      resetMock();
      cdp.close();
    }
  });

  it('8. keeps mobile .df-picker-row <= 2 lines (<= 56px) with legible title, unclipped badges, and 0px overflow across 375/393/443, RTL, themes, and scaling', async () => {
    resetMock();
    extraPickerItems = [
      {
        change_ref: 'review:acme:3b',
        change_key: 'ck-3b',
        provider: 'acme',
        title: 'Very long operational change title that exercises mobile truncation alongside three inline status badges',
        state: 'pending',
        author: 'Alice',
        latest_rev: '7',
        unresolved_count: 5,
        in_attention: true,
        stats: { files: 11, added: 84, deleted: 19 },
        updated_at_ms: Date.now() - 180_000,
      },
      {
        change_ref: 'review:acme:1b',
        change_key: 'ck-1b',
        provider: 'acme',
        title: 'Single badge landed change with a long descriptive title for mobile row density verification',
        state: 'landed',
        author: 'Bob',
        latest_rev: '3',
        unresolved_count: 0,
        in_attention: false,
        stats: { files: 2, added: 14, deleted: 4 },
        updated_at_ms: Date.now() - 240_000,
      },
      ...Array.from({ length: 3 }, (_, i) => ({
        change_ref: `review:acme:m${i}`,
        change_key: `ck-m${i}`,
        provider: 'acme',
        title: `Compact operational change ${i + 1}`,
        state: 'pending',
        author: 'Carol',
        latest_rev: '2',
        unresolved_count: i % 2,
        in_attention: false,
        stats: { files: 3, added: 12, deleted: 5 },
        updated_at_ms: Date.now() - (i + 5) * 60_000,
      })),
    ];
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 1, mobile: true });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff` });
      await waitFor(
        cdp,
        `document.querySelector('imp-diff-page .df-picker-row[data-change-ref="review:acme:3b"]') && document.querySelector('imp-diff-page .df-picker-row[data-change-ref="review:acme:1b"]')`,
        'mobile picker rows ready',
      );

      interface RowAudit {
        ref: string;
        h: number;
        badgeCount: number;
        titleW: number;
        titleH: number;
        topH: number;
        metaTop: number;
        topBottom: number;
        minFontPx: number;
        maxBadgeH: number;
        clippedVert: number;
        clippedHoriz: number;
        overlaps: number;
        wrappedBadges: number;
      }
      interface PickerAudit {
        docOv: number;
        pageOv: number;
        scrollOv: number;
        wrapPadInline: [number, number];
        aboveFold: number;
        rows: RowAudit[];
      }

      const measurePicker = async (): Promise<PickerAudit> => evalJs<PickerAudit>(cdp, `
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const p = document.querySelector('imp-diff-page');
        const sc = p.querySelector('.df-picker-scroll');
        const scr = sc.getBoundingClientRect();
        const wrap = p.querySelector('.df-picker-wrap');
        const wcs = getComputedStyle(wrap);
        let aboveFold = 0;
        const rows = [...p.querySelectorAll('.df-picker-row')].map((row) => {
          const rr = row.getBoundingClientRect();
          if (rr.bottom > scr.top + 1 && rr.top < scr.bottom - 1) aboveFold++;
          const top = row.querySelector('.df-picker-row-top');
          const tr = top.getBoundingClientRect();
          const title = row.querySelector('.df-picker-title');
          const tir = title.getBoundingClientRect();
          const meta = row.querySelector('.df-picker-meta');
          const mr = meta.getBoundingClientRect();
          const badges = [...top.querySelectorAll('imp-badge')];
          let maxBadgeH = 0;
          let clippedVert = 0;
          let clippedHoriz = 0;
          let wrappedBadges = 0;
          let overlaps = 0;
          const items = [tir];
          let minFontPx = Number.parseFloat(getComputedStyle(title).fontSize);
          const muted = meta.querySelector('.df-muted');
          if (muted) minFontPx = Math.min(minFontPx, Number.parseFloat(getComputedStyle(muted).fontSize));
          for (const b of badges) {
            const br = b.getBoundingClientRect();
            maxBadgeH = Math.max(maxBadgeH, br.height);
            minFontPx = Math.min(minFontPx, Number.parseFloat(getComputedStyle(b).fontSize));
            if (br.top < tr.top - 0.5 || br.bottom > tr.bottom + 0.5) clippedVert++;
            if (b.scrollWidth > b.clientWidth + 1) clippedHoriz++;
            if (Math.abs((br.top + br.height / 2) - (tir.top + tir.height / 2)) > 4) wrappedBadges++;
            items.push(br);
          }
          for (let i = 0; i < items.length; i++) {
            for (let j = i + 1; j < items.length; j++) {
              const a = items[i], b = items[j];
              const ow = Math.min(a.right, b.right) - Math.max(a.left, b.left);
              const oh = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
              if (ow > 0.5 && oh > 0.5) overlaps++;
            }
          }
          return {
            ref: row.dataset.changeRef || '',
            h: Number(rr.height.toFixed(1)),
            badgeCount: badges.length,
            titleW: Number(tir.width.toFixed(1)),
            titleH: Number(tir.height.toFixed(1)),
            topH: Number(tr.height.toFixed(1)),
            metaTop: Number(mr.top.toFixed(1)),
            topBottom: Number(tr.bottom.toFixed(1)),
            minFontPx: Number(minFontPx.toFixed(2)),
            maxBadgeH: Number(maxBadgeH.toFixed(1)),
            clippedVert,
            clippedHoriz,
            overlaps,
            wrappedBadges,
          };
        });
        return {
          docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          pageOv: Math.max(0, p.scrollWidth - p.clientWidth),
          scrollOv: Math.max(0, sc.scrollWidth - sc.clientWidth),
          wrapPadInline: [Number.parseFloat(wcs.paddingLeft), Number.parseFloat(wcs.paddingRight)],
          aboveFold,
          rows,
        };
      `);

      const setAxes = async (opts: {
        dir?: 'ltr' | 'rtl';
        scheme?: 'dark' | 'light';
        density?: number;
        textScale?: number;
        dataDensity?: 'compact' | 'default' | 'comfortable';
      }) => {
        await evalJs(cdp, `
          const r = document.documentElement;
          r.dir = ${JSON.stringify(opts.dir ?? 'ltr')};
          r.dataset.scheme = ${JSON.stringify(opts.scheme ?? 'dark')};
          r.style.colorScheme = ${JSON.stringify(opts.scheme ?? 'dark')};
          r.setAttribute('data-density', ${JSON.stringify(opts.dataDensity ?? 'default')});
          r.style.setProperty('--imp-density', ${JSON.stringify(String(opts.density ?? 1))});
          r.style.setProperty('--imp-text-scale', ${JSON.stringify(String(opts.textScale ?? 1))});
          window.dispatchEvent(new Event('resize'));
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        `);
      };

      const mobileViewports = [
        { name: '375x812', width: 375, height: 812 },
        { name: '393x852', width: 393, height: 852 },
        { name: '443x862', width: 443, height: 862 },
      ] as const;

      for (const vp of mobileViewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: true });
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

        for (const cfg of [
          { label: 'ltr-dark', dir: 'ltr' as const, scheme: 'dark' as const, density: 1, textScale: 1 },
          { label: 'ltr-light', dir: 'ltr' as const, scheme: 'light' as const, density: 1, textScale: 1 },
          { label: 'rtl-dark', dir: 'rtl' as const, scheme: 'dark' as const, density: 1, textScale: 1 },
          { label: 'scale125', dir: 'ltr' as const, scheme: 'dark' as const, density: 1, textScale: 1.25 },
        ]) {
          await setAxes(cfg);
          const a = await measurePicker();
          const ctx = `${vp.name}/${cfg.label}`;
          const maxRowH = Math.ceil(56 * cfg.textScale);
          const maxBadgeH = Math.ceil(24 * cfg.textScale);
          assert.equal(a.docOv, 0, `${ctx}: doc overflow ${a.docOv}px`);
          assert.equal(a.pageOv, 0, `${ctx}: page overflow ${a.pageOv}px`);
          assert.equal(a.scrollOv, 0, `${ctx}: scroll overflow ${a.scrollOv}px`);
          assert.ok(a.wrapPadInline[0] >= 10 && a.wrapPadInline[1] >= 10, `${ctx}: wrap inline padding ${a.wrapPadInline}`);
          assert.equal(a.rows.length, 6, `${ctx}: expected 6 rows`);
          if (cfg.textScale <= 1) assert.ok(a.aboveFold >= 6, `${ctx}: aboveFold ${a.aboveFold} < 6`);
          const r3 = a.rows.find((r) => r.ref === 'review:acme:3b');
          const r1 = a.rows.find((r) => r.ref === 'review:acme:1b');
          assert.equal(r3?.badgeCount, 3, `${ctx}: 3-badge row count`);
          assert.equal(r1?.badgeCount, 1, `${ctx}: 1-badge row count`);
          for (const row of a.rows) {
            assert.ok(row.h <= maxRowH + 0.5, `${ctx} ${row.ref}: row height ${row.h}px > ${maxRowH}px`);
            assert.ok(row.h >= 43.5, `${ctx} ${row.ref}: coarse row height ${row.h}px < 44px`);
            assert.ok(row.titleW >= 48, `${ctx} ${row.ref}: title collapsed (${row.titleW}px)`);
            assert.equal(row.wrappedBadges, 0, `${ctx} ${row.ref}: badge wrapped onto extra line`);
            assert.equal(row.clippedVert, 0, `${ctx} ${row.ref}: badge vertically clipped`);
            assert.equal(row.clippedHoriz, 0, `${ctx} ${row.ref}: badge text horizontally clipped`);
            assert.equal(row.overlaps, 0, `${ctx} ${row.ref}: title/badge overlap`);
            assert.ok(row.maxBadgeH <= maxBadgeH + 0.5, `${ctx} ${row.ref}: badge height ${row.maxBadgeH}px > ${maxBadgeH}px`);
            assert.ok(row.metaTop >= row.topBottom - 0.5, `${ctx} ${row.ref}: meta overlaps top row`);
            assert.ok(row.minFontPx >= 11 - 0.25, `${ctx} ${row.ref}: font ${row.minFontPx}px < 11px`);
          }
        }
      }

      // Density and text-scale extremes at 443x862 match layout_density_cdp scaling ceilings.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
      for (const ext of [
        { density: 0.82, textScale: 0.85, dataDensity: 'compact' as const },
        { density: 1.15, textScale: 1.0, dataDensity: 'comfortable' as const },
        { density: 1.0, textScale: 2.0, dataDensity: 'default' as const },
      ]) {
        await setAxes({ dir: 'ltr', scheme: 'dark', ...ext });
        const a = await measurePicker();
        const relax = Math.max(1, ext.density) * Math.max(1, ext.textScale);
        const maxRowH = Math.ceil(56 * relax);
        const ctx = `443x862(d=${ext.density},t=${ext.textScale})`;
        assert.equal(a.docOv, 0, `${ctx}: doc overflow`);
        assert.equal(a.pageOv, 0, `${ctx}: page overflow`);
        assert.equal(a.scrollOv, 0, `${ctx}: scroll overflow`);
        for (const row of a.rows) {
          assert.ok(row.h <= maxRowH + 0.5, `${ctx} ${row.ref}: row height ${row.h}px > ${maxRowH}px`);
          assert.ok(row.h >= 43.5, `${ctx} ${row.ref}: coarse row height ${row.h}px < 44px`);
          assert.equal(row.wrappedBadges, 0, `${ctx} ${row.ref}: badge wrapped`);
          assert.equal(row.clippedVert, 0, `${ctx} ${row.ref}: badge vertically clipped`);
        }
      }

      // Desktop 1440x900 remains single-line (<= 40px) with 0px overflow.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setAxes({ dir: 'ltr', scheme: 'dark', density: 1, textScale: 1 });
      const desk = await measurePicker();
      assert.equal(desk.docOv, 0, 'desktop doc overflow');
      assert.equal(desk.pageOv, 0, 'desktop page overflow');
      assert.equal(desk.scrollOv, 0, 'desktop scroll overflow');
      for (const row of desk.rows) {
        assert.ok(row.h <= 40.5, `desktop ${row.ref}: row height ${row.h}px > 40px`);
        assert.equal(row.overlaps, 0, `desktop ${row.ref}: overlap`);
      }

      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      await evalJs(cdp, `
        const r = document.documentElement;
        r.dir = 'ltr';
        r.removeAttribute('data-density');
        r.style.removeProperty('--imp-density');
        r.style.removeProperty('--imp-text-scale');
      `).catch(() => {});
      resetMock();
      cdp.close();
    }
  });

  it('9. task-512: pins Diff tour .df-slice-head -> .df-slice-file-head, tail sections & roster sheet headers across 1440/443/375, LTR/RTL & light/dark', async () => {
    resetMock();
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      for (const vp of [
        { w: 1440, h: 900, mobile: false, dir: 'ltr', scheme: 'dark' },
        { w: 443, h: 862, mobile: true, dir: 'ltr', scheme: 'light' },
        { w: 375, h: 812, mobile: true, dir: 'rtl', scheme: 'dark' },
      ] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: 1, mobile: vp.mobile });
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: vp.mobile });
        await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=tour` });
        await waitFor(cdp, `document.querySelector('.df-slice-card .df-slice-file-head')`, `tour slices ready ${vp.w}`);
        const res = await evalJs<{
          sliceStuck: string; sliceBg: string; sliceBorder: string;
          fileStuck: string; anchored: boolean;
          docOv: number; scrOv: number;
        }>(cdp, `
          const r = document.documentElement;
          r.dir = ${JSON.stringify(vp.dir)};
          r.dataset.scheme = ${JSON.stringify(vp.scheme)};
          const sc = document.querySelector('[data-part="scroll"]');
          const sl = document.querySelector('.df-slice-card');
          const slHead = sl.querySelector(':scope > .df-slice-head');
          const slFile = sl.querySelector('.df-slice-file');
          const sfHead = slFile.querySelector(':scope > .df-slice-file-head');
          const pad = document.createElement('div');
          pad.style.blockSize = '1000px';
          slFile.append(pad);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          const relTop = (el) => el.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop;
          sc.scrollTop = Math.max(120, relTop(slFile) + 120);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const sliceStuck = slHead.dataset.impStickyStuck || '';
          const fileStuck = sfHead.dataset.impStickyStuck || '';
          const sCs = getComputedStyle(slHead);
          const sliceBg = sCs.backgroundColor;
          const sliceBorder = sCs.borderBottomWidth;

          const beforeSt = sc.scrollTop;
          slHead.querySelector('.df-slice-toggle').click();
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const anchored = sc.scrollTop < beforeSt;
          pad.remove();

          return {
            sliceStuck, sliceBg, sliceBorder,
            fileStuck, anchored,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scrOv: sc.scrollWidth - sc.clientWidth,
          };
        `);
        assert.equal(res.fileStuck, 'true', `${vp.w}x${vp.h}: .df-slice-file-head pins on scroll`);
        if (!vp.mobile) {
          assert.equal(res.sliceStuck, 'true', `${vp.w}x${vp.h}: .df-slice-head pins above .df-slice-file-head on desktop`);
          assert.notEqual(res.sliceBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: opaque slice sticky bg`);
          assert.notEqual(res.sliceBorder, '0px', `${vp.w}x${vp.h}: stuck divider present`);
        }
        assert.equal(res.docOv, 0, `${vp.w}x${vp.h}: 0px doc overflow`);
        assert.equal(res.scrOv, 0, `${vp.w}x${vp.h}: 0px scroller overflow`);
      }

      // Verify stuck header button :focus-visible outline-offset <= 0 and collapsed .df-file-head reverts to position: static.
      const tabFocusOffset = async (sel: string): Promise<{ matches: boolean; oo: number }> => {
        await evalJs(cdp, `
          const el = document.querySelector(${JSON.stringify(sel)});
          const s = document.createElement('button');
          s.id = '__df-fv-s';
          s.style.cssText = 'position:fixed;inset-inline-start:0;inset-block-start:0;inline-size:1px;block-size:1px;opacity:0;';
          el.before(s);
          s.focus({ preventScroll: true });
        `);
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
        return evalJs<{ matches: boolean; oo: number }>(cdp, `
          document.getElementById('__df-fv-s')?.remove();
          const el = document.querySelector(${JSON.stringify(sel)});
          return { matches: Boolean(el?.matches(':focus-visible')), oo: el ? Number.parseFloat(getComputedStyle(el).outlineOffset) : 99 };
        `);
      };
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=tour` });
      await waitFor(cdp, `document.querySelector('.df-slice-card .df-slice-file-head')`, 'tour focus ready');
      await evalJs(cdp, `
        const sc = document.querySelector('[data-part="scroll"]');
        const slFile = document.querySelector('.df-slice-card .df-slice-file');
        const pad = document.createElement('div'); pad.style.blockSize = '1000px'; slFile.append(pad);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        sc.scrollTop = Math.max(120, slFile.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop + 120);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const sliceFv = await tabFocusOffset('.df-slice-card .df-slice-head .df-slice-toggle');
      assert.equal(sliceFv.matches, true, 'stuck .df-slice-toggle matches :focus-visible');
      assert.ok(sliceFv.oo <= 0, `stuck .df-slice-toggle outline-offset <= 0 (got ${sliceFv.oo})`);

      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=diff&change=review:acme:42&tab=files` });
      await waitFor(cdp, `document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head')`, 'files collapse ready');
      const openFile = await evalJs<{ pos: string; stuck: string }>(cdp, `
        const sc = document.querySelector('[data-part="scroll"]');
        const card = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        const head = card.querySelector(':scope > .df-file-head');
        const pad = document.createElement('div'); pad.id = '__df-fpad'; pad.style.blockSize = '1000px'; card.append(pad);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        sc.scrollTop = Math.max(120, card.getBoundingClientRect().top - sc.getBoundingClientRect().top + sc.scrollTop + 120);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { pos: getComputedStyle(head).position, stuck: head.dataset.impStickyStuck || '' };
      `);
      assert.equal(openFile.pos, 'sticky', 'open .df-file-head is sticky');
      assert.equal(openFile.stuck, 'true', 'open .df-file-head pins on scroll');
      const fileFv = await tabFocusOffset('.df-file-card[data-file-path="src/kernel/eval.lean"] .df-file-head .df-file-toggle');
      assert.equal(fileFv.matches, true, 'stuck .df-file-toggle matches :focus-visible');
      assert.ok(fileFv.oo <= 0, `stuck .df-file-toggle outline-offset <= 0 (got ${fileFv.oo})`);
      const closedFile = await evalJs<{ collapsed: string; pos: string; stuck: string }>(cdp, `
        const card = document.querySelector('.df-file-card[data-file-path="src/kernel/eval.lean"]');
        const head = card.querySelector(':scope > .df-file-head');
        head.querySelector('.df-file-toggle').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.getElementById('__df-fpad')?.remove();
        return {
          collapsed: head.dataset.impStickyCollapsed || '',
          pos: getComputedStyle(head).position,
          stuck: head.dataset.impStickyStuck || '',
        };
      `);
      assert.equal(closedFile.collapsed, 'true', 'collapsed .df-file-head sets data-imp-sticky-collapsed');
      assert.equal(closedFile.pos, 'static', 'collapsed .df-file-head must be position: static');
      assert.equal(closedFile.stuck, 'false', 'collapsed .df-file-head unsticks');
      assert.deepEqual(await evalJs<string[]>(cdp, `return window.__errors;`), []);
    } finally {
      await evalJs(cdp, `document.documentElement.dir = 'ltr';`).catch(() => {});
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      resetMock();
      cdp.close();
    }
  });
});
