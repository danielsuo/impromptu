// Unit tests for packages/swarm/ui Chief of Staff Brief (/?view=brief):
// manifest/laziness/hygiene gates, two-section Waiting on me / Needs attention ordering,
// rolling-upgrade parseBriefResponse, filter/reply/route/delta helpers, frame-0 peekPage SWR,
// 0 ms optimistic actions + Undo + confirm gate + rollback, sign-out/scope wipe,
// Decide-only nav badge, and aux-view snapshot.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI = resolve(HERE, '..');
const SWARM_ROOT = resolve(SWARM_UI, '..');
const REPO_ROOT = resolve(SWARM_ROOT, '../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', sub)).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', sub)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', sub)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      if (specifier.endsWith('.js')) {
        const ts = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      } else if (!extname(specifier)) {
        const ts = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') g['HTMLElement'] = class HTMLElement {};
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = {
    get: (n: string) => reg.get(n),
    define: (n: string, c: unknown) => { reg.set(n, c); },
  };
}

const { signal } = await import('../../../../clients/web/core/reactive.ts');
const { recordSwarmEtag, resolveSwarmPartition, wipeSwarmCaches } = await import('../channel_mute.ts');

function staticClosure(entry: string, dir: string): Set<string> {
  const seen = new Set<string>();
  const q = [entry];
  while (q.length) {
    const cur = q.pop()!;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const p = resolve(dir, cur);
    if (!existsSync(p)) continue;
    const src = readFileSync(p, 'utf8');
    for (const m of src.matchAll(/\b(?:import|export)\b[^;'"]*?\bfrom\s*['"](\.\/[^'"]+)['"]|\bimport\s*['"](\.\/[^'"]+)['"]/g)) {
      const rel = (m[1] ?? m[2] ?? '').replace(/^\.\//, '');
      if (rel && !seen.has(rel)) q.push(rel);
    }
  }
  return seen;
}

const NOW = 1_798_200_000_000;

function sampleBrief(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    ok: true,
    schema_version: 1,
    store_id: 'default',
    viewer_principal: 'human:owner',
    now_ms: NOW,
    head_seq: 42,
    state_version: 1,
    watermark: {
      first_visit: false,
      caught_up_at_ms: NOW - 7_200_000,
      caught_up_seq: 20,
      since_ms: NOW - 7_200_000,
      since_seq: 20,
      can_undo: false,
    },
    plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
    decide_count: 3,
    decide_truncated: false,
    snoozed_count: 0,
    dismissed_count: 0,
    next_expiry_ms: null,
    decide: [
      {
        id: 'approval:inbox:inb-1',
        revision: 'r1:aaaa000000000001',
        kind: 'approval',
        source: 'inbox',
        priority: 0,
        blocks_count: 1,
        since_ms: NOW - 300_000,
        age_ms: 300_000,
        title: 'Allow git push on repo-x',
        summary: 'Tool access request from worker-1',
        route: '/?view=chat&thread=th-1',
        links: { inbox_id: 'inb-1', thread_id: 'th-1' },
        actions: [
          {
            id: 'allow_once',
            label: 'Allow once',
            door: 'one_way',
            method: 'POST',
            path: '/api/inbox/inb-1/respond',
            body: { decision: 'allow_once' },
            primary: true,
            confirm: {
              title: 'Allow git push?',
              message: 'Grants one-time push access.',
              confirm_label: 'Allow once',
            },
          },
          { id: 'deny', label: 'Deny', door: 'two_way', method: 'POST', path: '/api/inbox/inb-1/respond', body: { decision: 'deny' } },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'approval:inbox:inb-1' }, requires_input: true },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'approval:inbox:inb-1', revision: 'r1:aaaa000000000001' } },
        ],
        detail: { kind: 'tool_access_request', tool: 'run_shell_command', target: 'repo-x', command: 'git push origin main' },
      },
      {
        id: 'decision:task:task-10',
        revision: 'r1:bbbb000000000002',
        kind: 'decision',
        source: 'tasks',
        priority: 1,
        blocks_count: 2,
        since_ms: NOW - 600_000,
        age_ms: 600_000,
        title: 'Choose channel syntax',
        summary: 'Pick default prefix for channel routing',
        options: ['>ch', '#ch'],
        default_option: '>ch',
        route: '/?view=tasks&task=task-10',
        links: { task_id: 'task-10', thread_id: 'th-10', channel: 'main' },
        reply_target: {
          method: 'POST',
          path: '/api/reply',
          field: 'body',
          thread_id: 'th-10',
          node_id: 'task-10',
          channel: 'main',
          source_view: 'brief',
        },
        actions: [
          { id: 'option:0', label: '>ch', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { action: 'resolve', answer: '>ch', expected_version: 2 }, primary: true },
          { id: 'option:1', label: '#ch', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { action: 'resolve', answer: '#ch', expected_version: 2 } },
          { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'decision:task:task-10' }, requires_input: true },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'decision:task:task-10', revision: 'r1:bbbb000000000002' } },
        ],
        detail: { task_status: 'needs_decision', decision: { prompt: 'Which prefix should be default?' }, latest_message: 'Waiting on prefix choice.' },
      },
      {
        id: 'triage:binding:b-9',
        revision: 'r1:cccc000000000003',
        kind: 'triage',
        source: 'flywheel',
        priority: 2,
        blocks_count: 0,
        since_ms: NOW - 900_000,
        age_ms: 900_000,
        title: 'Issue #142: flaky timeout',
        summary: 'Manual intake source',
        route: '/?view=flywheel',
        links: { binding_id: 'b-9' },
        actions: [
          { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-9', body: { action: 'accept', expected_revision: 'rev-1' }, primary: true },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'triage:binding:b-9' }, requires_input: true },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'triage:binding:b-9', revision: 'r1:cccc000000000003' } },
        ],
        detail: { source_id: 'github', external_id: '142' },
      },
    ],
    know: {
      narrative: {
        id: 'note-1',
        version: 1,
        summary: 'Two releases shipped cleanly; one quota slot is tightening.',
        highlights: ['Nav drag landed', 'Slot A at 12% remaining'],
        author: 'agent:cos',
        as_of_ms: NOW - 120_000,
        as_of_seq: 40,
      },
      shipped_count: 2,
      shipped: [
        {
          id: 'shipped:goal:g-1',
          kind: 'goal',
          title: 'Navigation polish',
          count: 2,
          latest_at_ms: NOW - 1_800_000,
          route: '/?view=tasks&task=g-1',
          items: [
            { id: 'task-1', kind: 'task', title: 'Nav reorder', at_ms: NOW - 1_800_000, route: '/?view=tasks&task=task-1' },
            { id: 'task-2', kind: 'task', title: 'Escape clears filters', at_ms: NOW - 3_600_000, route: '/?view=tasks&task=task-2' },
          ],
        },
      ],
      heads_up: [
        {
          id: 'heads_up:quota:slot-a',
          revision: 'r1:dddd000000000004',
          kind: 'quota',
          source: 'models',
          severity: 'warn',
          title: 'Slot A quota tight',
          summary: '12% remaining in 5h window',
          at_ms: NOW - 60_000,
          route: '/?view=quota',
          actions: [],
          detail: { remaining_pct: 12 },
        },
      ],
      staged: [
        {
          id: 'staged:diff:c-1',
          revision: 'r1:eeee000000000005',
          change_ref: 'git:abc123',
          change_key: 'abc123',
          publish_state: 'local_draft',
          is_reply: true,
          summary: 'Draft reply on parser change',
          author: 'human:owner',
          updated_at_ms: NOW - 240_000,
          route: '/?view=diff&change=git%3Aabc123',
          actions: [],
        },
      ],
    },
    in_motion: {
      counts: { active: 12, running: 8, in_review: 2, queued: 1, approved: 1, blocked: 0, agents_working: 4, agents_online: 6 },
      goals: [{ id: 'g-2', title: 'Fast boot', status: 'in_progress', priority: 1, done: 3, active: 2, total: 5, route: '/?view=tasks&task=g-2' }],
      health: { status: 'healthy', total: 6, passing: 6, warning: 0, failing: 0, pending: 0 },
      quota: { bucket_key: 'slot-a', label: 'Slot A', used_pct: 88, remaining_pct: 12, window: '5h', health: 'warn', tight_count: 1 },
      links: [
        { view: 'tasks', label: 'Tasks', href: '/?view=tasks' },
        { view: 'flywheel', label: 'Flywheel', href: '/?view=flywheel' },
        { view: 'diff', label: 'Diff', href: '/?view=diff' },
        { view: 'agents', label: 'Agents', href: '/?view=agents' },
        { view: 'quota', label: 'Quota', href: '/?view=quota' },
      ],
    },
    ...overrides,
  };
}

function makeFakeCache(
  partition = { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'default' },
  opts?: { isUrlFresh?: (u: string) => boolean },
) {
  const pages = new Map<string, { payload: unknown; asOfSeq?: number; fetchedAt: number }>();
  let peeks = 0;
  let gets = 0;
  let puts = 0;
  let deletes = 0;
  let cleared = 0;
  return {
    partition,
    stats: () => ({ peeks, gets, puts, deletes, cleared, size: pages.size }),
    hasPage: (key: string) => pages.has(key),
    isUrlFresh: (u: string) => opts?.isUrlFresh?.(u) ?? false,
    peekPage: (key: string, pOpts?: { storeId?: string; principalHash?: string; instanceId?: string }) => {
      peeks += 1;
      if (pOpts?.storeId && pOpts.storeId !== partition.storeId) return null;
      if (pOpts?.principalHash && pOpts.principalHash !== partition.principalHash) return null;
      if (pOpts?.instanceId && pOpts.instanceId !== partition.instanceId) return null;
      return pages.get(key) ?? null;
    },
    getPage: async (key: string) => {
      gets += 1;
      return pages.get(key) ?? null;
    },
    putPage: async (inp: { key: string; payload: unknown; asOfSeq?: number }) => {
      puts += 1;
      pages.set(inp.key, { payload: inp.payload, ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}), fetchedAt: NOW });
      return true;
    },
    deletePage: async (key: string) => {
      deletes += 1;
      pages.delete(key);
    },
    acquireBlobUrl: async () => ({ url: '', safeInline: false, release: () => {} }),
    clearMemory: () => { cleared += 1; pages.clear(); },
  };
}

function jsonRes(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(status === 304 ? null : JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function makeFakeDoc(): Document {
  const et = new EventTarget();
  return {
    addEventListener: et.addEventListener.bind(et),
    removeEventListener: et.removeEventListener.bind(et),
    dispatchEvent: et.dispatchEvent.bind(et),
    querySelector: () => null,
    activeElement: null,
  } as unknown as Document;
}

describe('packages/swarm/ui Brief (task-417)', () => {
  it('1. declares brief [[ui.pages]] (nav_order=21, split, item, aux_views), embeds lazy brief.js + brief_detail.js, and keeps 0 G8 sibling IDs', () => {
    const toml = readFileSync(resolve(SWARM_ROOT, 'plugin.toml'), 'utf8');
    assert.ok(toml.includes('[[ui.blocks]]\nkind = "swarm.brief"'), 'swarm.brief block declared');
    assert.ok(toml.includes('[[ui.blocks]]\nkind = "swarm.brief_detail"'), 'swarm.brief_detail block declared');
    const idx = toml.indexOf('[[ui.pages]]\nid = "brief"');
    assert.ok(idx > 0, 'brief [[ui.pages]] declared');
    const nextIdx = toml.indexOf('\n[[ui.pages]]\n', idx + 1);
    const block = toml.slice(idx, nextIdx > 0 ? nextIdx : undefined);
    for (const want of [
      'title = "Brief"',
      'icon = "inbox"',
      'nav = "primary"',
      'nav_order = 21',
      'default_priority = 21',
      'layout = "split"',
      'widget = "swarm.brief"',
      'detail_widget = "swarm.brief_detail"',
      'detail_param = "item"',
      'slash = "brief"',
      'omnibox = true',
      'focus = true',
      'enabled = true',
      '[[ui.pages.aux_views]]',
      'id = "digest"',
    ]) {
      assert.ok(block.includes(want), `brief page block missing ${want}`);
    }

    for (const [cmd, chord] of [['swarm.brief.next', 'j'], ['swarm.brief.prev', 'k']] as const) {
      assert.ok(
        toml.includes(`[[ui.shortcuts]]\ncommand = "${cmd}"\nchord = "${chord}"\nwhen = "view.id == 'brief' && !focus.editable && !focus.capture && !overlay.open"`),
        `plugin.toml must declare view-scoped ${cmd} (${chord})`,
      );
    }

    const libRs = readFileSync(resolve(SWARM_ROOT, 'src/lib.rs'), 'utf8');
    assert.doesNotMatch(libRs, /EMBEDDED_UI_ASSETS|include_(?:bytes|str)!\("\.\.\/ui\//);
    const packRs = readFileSync(
      resolve(REPO_ROOT, 'clients/web/embedded_assets/src/plugins/swarm.rs'),
      'utf8',
    );
    for (const f of ['brief.js', 'brief_detail.js']) {
      assert.ok(
        packRs.includes(`"ui/dist/${f}"`) &&
          packRs.includes(`include_bytes!("../../../../../packages/swarm/ui/dist/${f}")`),
        `clients/web/embedded_assets/src/plugins/swarm.rs must embed ui/dist/${f}`,
      );
    }

    const distDir = resolve(SWARM_UI, 'dist');
    for (const f of ['brief.js', 'brief_detail.js', 'brief_sources.js']) {
      const p = resolve(distDir, f);
      assert.equal(existsSync(p), true, `dist/${f} built`);
      const gz = gzipSync(readFileSync(p), { level: 9 }).byteLength;
      assert.ok(gz <= 12 * 1024, `dist/${f} raw-gz ${gz} B exceeds 12 KiB`);
    }
    const closure = staticClosure('index.js', distDir);
    assert.equal(closure.has('brief.js'), false, 'brief.js excluded from swarm index.js static closure');
    assert.equal(closure.has('brief_detail.js'), false, 'brief_detail.js excluded from swarm index.js static closure');
    assert.equal(closure.size, 17, `expected 17 eager swarm modules, got ${closure.size}`);
    const auxClosure = staticClosure('swarm_aux.js', distDir);
    assert.equal(auxClosure.has('brief.js'), false, 'brief.js excluded from swarm_aux.js static closure');
    assert.equal(auxClosure.has('brief_detail.js'), false, 'brief_detail.js excluded from swarm_aux.js static closure');

    // Zero hardcoded brief sibling ID inside packages/workbench/ui/{shell,pages}.ts.
    for (const wf of ['shell.ts', 'pages.ts']) {
      const ws = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui', wf), 'utf8');
      assert.doesNotMatch(ws, /\bswarm\.brief\b|['"]brief['"]|\bbrief_decide\b/, `${wf} must stay free of brief sibling IDs`);
    }

    // Brief inline CSS & I/O hygiene (including single-bounded-scroller contract: no overflow-x:clip with overflow-y:auto).
    for (const sf of ['brief.ts', 'brief_detail.ts', 'brief_sources.ts']) {
      const src = readFileSync(resolve(SWARM_UI, sf), 'utf8');
      const noComments = src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
      assert.doesNotMatch(noComments, /!important|#[0-9a-fA-F]{3,8}\b|\b100v[hw]\b|\b(?:rgba?|hsla?|oklch)\s*\(/i, `${sf} CSS hygiene`);
      assert.doesNotMatch(noComments, /overflow-y\s*:\s*auto[^}]*overflow-x\s*:\s*clip|overflow-x\s*:\s*clip[^}]*overflow-y\s*:\s*auto/, `${sf} single-bounded-scroller hygiene`);
      assert.doesNotMatch(noComments, /\b(?:fetch|EventSource|WebSocket)\s*\(|\b(?:localStorage|sessionStorage)\b|__IMP_/, `${sf} I/O hygiene`);
      assert.doesNotMatch(noComments, /(?:packages|plugins)\/(?:workbench|models|tasks|flywheel|diff|views|feedback)/, `${sf} zero cross-plugin imports`);
      assert.doesNotMatch(noComments, /\bcreateKeyEngine\b|\b(?:doc|document|window)\.addEventListener\(\s*['"]key(?:down|press)['"]/, `${sf} routes shortcuts via shared KeyEngine`);
    }
  });

  it('2. parses legacy + trimmed responses, orders Waiting on me before Needs attention, filters #tags, checks deltas, builds reply requests, parses plugin-gated routes, and computes next item', async () => {
    const brief = await import('../brief.ts');
    const parsed = brief.parseBriefResponse(sampleBrief());
    assert.ok(parsed);
    assert.equal(parsed.decide_count, 3);

    // Rolling-upgrade tolerance: trimmed payload omitting watermark, know, and in_motion parses cleanly.
    const trimmedRaw = { ...sampleBrief() };
    delete trimmedRaw['watermark'];
    delete trimmedRaw['know'];
    delete trimmedRaw['in_motion'];
    const trimmed = brief.parseBriefResponse(trimmedRaw);
    assert.ok(trimmed, 'trimmed Brief response without watermark/know/in_motion must parse');
    assert.equal(trimmed.decide_count, 3);

    assert.equal(brief.parseBriefResponse({ ok: false }), null);
    assert.equal(brief.parseBriefResponse({ ok: true, schema_version: 2 }), null);
    assert.equal(
      brief.parseBriefResponse({
        ok: true, schema_version: 1, decide_count: 1, now_ms: NOW, head_seq: 42,
        plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
      }),
      null,
      'summary-only response (missing decide array) rejected from full view parse',
    );
    assert.equal(brief.parseBriefResponse({ ok: true, schema_version: 1, decide_count: 1, now_ms: NOW, head_seq: 42, decide: [] }), null, 'missing plugins rejected');

    // Legacy Know/In-motion/Mark-caught-up symbols are deleted.
    assert.equal('formatInMotionSummary' in brief, false);
    assert.deepEqual(
      brief.BRIEF_SEARCH_TAGS.map((t: { tag: string }) => t.tag),
      ['waiting', 'active', 'attention', 'approval', 'decision', 'review', 'blocked', 'triage'],
    );

    // Decide-only ID check for omnibox reply targeting.
    assert.equal(brief.isBriefDecideItemId('decision:task:task-10'), true);
    assert.equal(brief.isBriefDecideItemId('approval:inbox:inb-1'), true);
    assert.equal(brief.isBriefDecideItemId('shipped:goal:g-1'), false);
    assert.equal(brief.isBriefDecideItemId('heads_up:quota:slot-a'), false);
    assert.equal(brief.isBriefDecideItemId('staged:diff:c-1'), false);
    assert.equal(brief.isBriefDecideItemId(''), false);

    // Two-bucket ordering: p=2 decision/review always precede p=0/p=1 blocked/triage while preserving server order within each bucket.
    const mixed = brief.parseBriefResponse(sampleBrief({
      decide_count: 5,
      decide: [
        { ...(sampleBrief()['decide'] as Record<string, unknown>[])[2], id: 'blocked:task:b-0', kind: 'blocked', priority: 0, title: 'P0 blocked lane' },
        { ...(sampleBrief()['decide'] as Record<string, unknown>[])[2], id: 'triage:binding:t-1', kind: 'triage', priority: 1, title: 'P1 triage item' },
        { ...(sampleBrief()['decide'] as Record<string, unknown>[])[0], id: 'approval:inbox:a-1', kind: 'approval', priority: 1, title: 'P1 approval' },
        { ...(sampleBrief()['decide'] as Record<string, unknown>[])[1], id: 'decision:task:d-2', kind: 'decision', priority: 2, title: 'P2 decision thread' },
        { ...(sampleBrief()['decide'] as Record<string, unknown>[])[1], id: 'review:task:r-2', kind: 'review', priority: 2, title: 'P2 review' },
      ],
    }))!;
    const mixedFv = brief.filterBriefView(mixed, '');
    assert.deepEqual(mixedFv.waiting.map((d: { id: string }) => d.id), ['approval:inbox:a-1', 'decision:task:d-2', 'review:task:r-2']);
    assert.deepEqual(mixedFv.attention.map((d: { id: string }) => d.id), ['blocked:task:b-0', 'triage:binding:t-1']);
    assert.deepEqual(
      mixedFv.decide.map((d: { id: string }) => d.id),
      ['approval:inbox:a-1', 'decision:task:d-2', 'review:task:r-2', 'blocked:task:b-0', 'triage:binding:t-1'],
    );

    // Filter with #waiting, #attention, kind #tag, and free text.
    const onlyWaiting = brief.filterBriefView(mixed, '#waiting');
    assert.deepEqual(onlyWaiting.waiting.map((d: { id: string }) => d.id), ['approval:inbox:a-1', 'decision:task:d-2', 'review:task:r-2']);
    assert.equal(onlyWaiting.attention.length, 0);

    const onlyAttention = brief.filterBriefView(mixed, '#attention');
    assert.equal(onlyAttention.waiting.length, 0);
    assert.deepEqual(onlyAttention.attention.map((d: { id: string }) => d.id), ['blocked:task:b-0', 'triage:binding:t-1']);

    const onlyDec = brief.filterBriefView(parsed, '#decision');
    assert.deepEqual(onlyDec.waiting.map((d: { id: string }) => d.id), ['decision:task:task-10']);
    assert.equal(onlyDec.attention.length, 0);

    const noMatch = brief.filterBriefView(parsed, '#triage nonexistent');
    assert.equal(noMatch.totalMatches, 0);
    assert.equal(brief.filterBriefView(parsed, '#know').totalMatches, 0);

    // Store delta filter ignores quota.* events and triggers on wait/flywheel/task/review/plugin.
    assert.equal(brief.isBriefDelta({ kind: 'delta', ops: [{ kind: 'emit_event', eventKind: 'quota.updated' }] }), false);
    for (const ek of ['wait.opened', 'flywheel.triage', 'task.updated', 'review.submitted', 'plugin.toggled']) {
      assert.equal(brief.isBriefDelta({ kind: 'delta', ops: [{ kind: 'emit_event', eventKind: ek }] }), true, `${ek} refreshes Brief`);
    }

    // Reply request builders across canonical reply_target shapes + non-resolving fallback.
    const decItem = parsed.decide[1]!;
    const rThread = brief.buildBriefReplyRequest(decItem, 'Use >ch', { mentions: ['lead'], sourceView: 'brief' });
    assert.equal(rThread.method, 'POST');
    assert.equal(rThread.path, '/api/reply');
    assert.equal(rThread.body['body'], 'Use >ch');
    assert.equal(rThread.body['thread_id'], 'th-10');
    assert.equal(rThread.body['source_view'], 'brief');
    assert.equal(rThread.resolves, true);

    const rTask = brief.buildBriefReplyRequest(
      { ...decItem, reply_target: { method: 'PATCH', path: '/api/tasks/task-10', field: 'reply', node_id: 'task-10', source_view: 'brief' } },
      'Ship it',
      { sourceView: 'brief' },
    );
    assert.equal(rTask.method, 'PATCH');
    assert.equal(rTask.body['reply'], 'Ship it');
    assert.equal(rTask.body['source_view'], 'brief');
    assert.equal(rTask.resolves, true);

    const rInbox = brief.buildBriefReplyRequest(
      { ...decItem, reply_target: { method: 'POST', path: '/api/inbox/inb-2/respond', field: 'text', node_id: 'inb-2' } },
      'Option A',
    );
    assert.equal(rInbox.body['text'], 'Option A');
    assert.equal('source_view' in rInbox.body, false);

    const rApproval = brief.buildBriefReplyRequest(parsed.decide[0]!, 'Why is push needed?', { sourceView: 'brief' });
    assert.equal(rApproval.path, '/api/reply');
    assert.equal(rApproval.body['thread_id'], 'th-1');
    assert.equal(rApproval.body['source_view'], 'brief');
    assert.equal(rApproval.resolves, false, 'replying to an approval must never mark it approved/resolved');

    // Blocked/review tasks with both task_id and internal activity thread_id route to PATCH /api/tasks/{id}.
    for (const kind of ['blocked', 'review'] as const) {
      const rTaskFb = brief.buildBriefReplyRequest(
        {
          ...decItem,
          id: `${kind}:task:task-77`,
          kind,
          reply_target: undefined,
          links: { task_id: 'task-77', thread_id: 'fw-thread-task-77', channel: 'imp::flywheel' },
        },
        'Follow-up note',
        { sourceView: 'brief' },
      );
      assert.equal(rTaskFb.method, 'PATCH', `${kind} fallback uses PATCH /api/tasks/{id}`);
      assert.equal(rTaskFb.path, '/api/tasks/task-77');
      assert.equal(rTaskFb.body['reply'], 'Follow-up note');
      assert.equal(rTaskFb.body['source_view'], 'brief');
      assert.equal(rTaskFb.resolves, false);
    }

    // Route parsing (safe same-origin /?view=... only, gated directly by snap.plugins without in_motion.links).
    const allPlugins = { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true };
    const noPlugins = { swarm: false, tasks: false, flywheel: false, models: false, diff: false, views: false };
    assert.deepEqual(brief.parseBriefRoute('/?view=diff&change=git%3Aabc123', allPlugins), { view: 'diff', params: { change: 'git:abc123' }, label: 'Diff' });
    assert.deepEqual(brief.parseBriefRoute('/?view=chat&thread=th-1', allPlugins), { view: 'chat', params: { thread: 'th-1' }, label: 'Chat' });
    assert.deepEqual(brief.parseBriefRoute('/?view=agents&agent=a-1', allPlugins), { view: 'agents', params: { agent: 'a-1' }, label: 'Agents' });
    assert.deepEqual(brief.parseBriefRoute('/?view=tasks&task=t-1', allPlugins), { view: 'tasks', params: { task: 't-1' }, label: 'Tasks' });
    assert.deepEqual(brief.parseBriefRoute('/?view=flywheel&focus=b-1', allPlugins), { view: 'flywheel', params: { focus: 'b-1' }, label: 'Flywheel' });
    assert.deepEqual(brief.parseBriefRoute('/?view=views&view_id=v-1', allPlugins), { view: 'views', params: { view_id: 'v-1' }, label: 'Views' });
    assert.deepEqual(brief.parseBriefRoute('/?view=quota&focus=slot-a', allPlugins), { view: 'quota', params: { focus: 'slot-a' }, label: 'Quota' });
    assert.equal(brief.parseBriefRoute('https://evil.invalid/?view=chat', allPlugins), null);
    assert.equal(brief.parseBriefRoute('javascript:alert(1)', allPlugins), null);
    assert.equal(brief.parseBriefRoute('/?view=unknown', allPlugins), null, 'unknown view rejected when plugins present');
    for (const u of ['/?view=chat', '/?view=agents', '/?view=tasks&task=t1', '/?view=flywheel', '/?view=diff', '/?view=views', '/?view=quota']) {
      assert.equal(brief.parseBriefRoute(u, noPlugins), null, `disabled plugin omits ${u}`);
    }

    // Auto-advance helper.
    const ids = ['a', 'b', 'c'];
    assert.equal(brief.pickNextDecideId(ids, 'a'), 'b');
    assert.equal(brief.pickNextDecideId(ids, 'b'), 'c');
    assert.equal(brief.pickNextDecideId(ids, 'c'), 'b');
    assert.equal(brief.pickNextDecideId(['a'], 'a'), '');
    assert.equal(brief.pickNextDecideId(ids, 'missing'), '');

    // Unified canonical snooze presets (1h / 4h / Tomorrow 9 AM / 1 week) are strictly in the future and ordered.
    const presets = brief.buildSnoozePresets(NOW);
    assert.deepEqual(presets.map((p: { label: string }) => p.label), ['1h', '4h', 'Tomorrow 9 AM', '1 week']);
    for (let i = 0; i < presets.length; i++) {
      assert.ok(presets[i]!.untilMs > NOW);
      if (i > 0) assert.ok(presets[i]!.untilMs > presets[i - 1]!.untilMs);
    }
  });

  it('3. hydrates frame-0 via peekPage SWR, runs 0 ms canonical snooze + Undo + confirm gate + rollback, rejects retired dismiss, advances in section order, and wipes on sign-out/scope/401', async () => {
    const brief = await import('../brief.ts');
    const cache = makeFakeCache();
    await cache.putPage({ key: 'snap:swarm_brief', payload: sampleBrief(), asOfSeq: 42 });

    const calls: { url: string; method: string; body: unknown; headers: Record<string, string> }[] = [];
    let nextHandler: ((url: string, init?: RequestInit) => Promise<Response>) | null = null;
    let serverData = sampleBrief();
    const client = {
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
        const headers: Record<string, string> = {};
        new Headers(init?.headers).forEach((v, k) => { headers[k] = v; });
        calls.push({ url, method, body, headers });
        if (nextHandler) return nextHandler(url, init);
        if (method === 'GET') return jsonRes(200, serverData, { etag: 'W/"b1"' });
        return jsonRes(200, { ok: true, state_version: 2 });
      },
    };

    const ac = new AbortController();
    const doc = makeFakeDoc();
    const sync = signal<{ storeId: string; phase: string; storeEpoch: number; authRequired: boolean }>({
      storeId: 'default', phase: 'live', storeEpoch: 1, authRequired: false,
    });
    const toasts: { title?: string; description?: string; tone?: string; undo?: unknown }[] = [];
    const advances: { from: string; to: string }[] = [];
    let confirmAnswer = false;
    let confirmCalls = 0;
    let customConfirm: ((o: { signal?: AbortSignal }) => Promise<boolean>) | null = null;

    const ctl = brief.createBriefController({
      doc,
      client,
      cache: cache as never,
      sync,
      getStoreId: () => sync.peek().storeId,
      getViewer: () => 'owner',
      now: () => NOW,
      signal: ac.signal,
      notify: (o: { title?: string; description?: string; tone?: string; undo?: unknown }) => { toasts.push(o); },
      confirm: async (o: { signal?: AbortSignal }) => { confirmCalls += 1; return customConfirm ? customConfirm(o) : confirmAnswer; },
      onAdvance: (from: string, to: string) => { advances.push({ from, to }); },
    });

    // Frame-0 synchronous peekPage hydration before any GET resolves.
    assert.equal(ctl.hydrateFromCache(), true);
    assert.equal(ctl.projected.peek()?.decide_count, 3);
    assert.equal(cache.stats().gets, 0, 'warm peekPage skips async getPage');
    assert.equal(calls.length, 0, 'hydrateFromCache issues 0 network requests');

    // One-way action cancelled at confirm gate -> 0 optimistic removal, 0 POST.
    const approval = ctl.projected.peek()!.decide[0]!;
    const cancelled = await ctl.runAction(approval, approval.actions[0]!);
    assert.equal(cancelled, false);
    assert.equal(confirmCalls, 1);
    assert.equal(ctl.projected.peek()!.decide_count, 3);
    assert.equal(calls.length, 0);

    // One-way action confirmed -> 0 ms removal + POST.
    confirmAnswer = true;
    const gatePost = deferred<Response>();
    nextHandler = async (_u, init) => (init?.method === 'POST' ? gatePost.promise : jsonRes(200, serverData));
    const okP = ctl.runAction(approval, approval.actions[0]!);
    await Promise.resolve();
    assert.equal(ctl.projected.peek()!.decide_count, 2, '0 ms removal after confirm');
    assert.deepEqual(advances.at(-1), { from: 'approval:inbox:inb-1', to: 'decision:task:task-10' });
    serverData = sampleBrief({ decide_count: 2, decide: (sampleBrief()['decide'] as unknown[]).slice(1) });
    gatePost.resolve(jsonRes(200, { ok: true }));
    assert.equal(await okP, true);

    // Retired dismiss is removed from controller and ignored by runAction with 0 POSTs.
    assert.equal('dismiss' in ctl, false, 'dismiss removed from controller');
    const triage = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'triage:binding:b-9')!;
    const callsBeforeDis = calls.length;
    assert.equal(await ctl.runAction(triage, { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' }), false);
    assert.equal(calls.length, callsBeforeDis, 'retired dismiss sends 0 POSTs');

    // Canonical Snooze -> 0 ms removal, settles with Undo callback, Undo calls unsnooze and restores.
    const snoozePost = deferred<Response>();
    nextHandler = async (_u, init) => (init?.method === 'POST' ? snoozePost.promise : jsonRes(200, serverData));
    const snzUntil = NOW + 3_600_000;
    const snzP = ctl.snooze(triage, snzUntil, '1h');
    assert.equal(ctl.projected.peek()!.decide_count, 1, '0 ms snooze');
    const snzCall = calls.find((c) => c.method === 'POST' && (c.body as Record<string, unknown>)?.['action'] === 'snooze');
    assert.ok(snzCall);
    assert.equal((snzCall.body as Record<string, unknown>)['until_ms'], snzUntil);
    assert.ok(snzCall.headers['idempotency-key'], 'sends Idempotency-Key');
    const beforeSnooze = serverData;
    serverData = sampleBrief({ decide_count: 1, decide: [(sampleBrief()['decide'] as unknown[])[1]] });
    snoozePost.resolve(jsonRes(200, { ok: true, snoozed_until_ms: snzUntil }));
    assert.equal(await snzP, true);
    const undoToast = [...toasts].reverse().find((t) => typeof t.undo === 'function');
    assert.ok(undoToast, 'snooze toast offers Undo');
    serverData = beforeSnooze;
    nextHandler = null;
    await (undoToast.undo as () => Promise<void>)();
    assert.equal(ctl.projected.peek()!.decide_count, 2, 'Undo restores snoozed item');
    assert.ok(calls.some((c) => (c.body as Record<string, unknown>)?.['action'] === 'unsnooze'));

    // Snooze 409 / 500 / 403 / offline all roll back cleanly with error toast.
    for (const status of [409, 500, 403]) {
      const d = deferred<Response>();
      nextHandler = async (_u, init) => (init?.method === 'POST' ? d.promise : jsonRes(200, serverData));
      const p = ctl.snooze(triage, NOW + 3_600_000, '1 hour');
      assert.equal(ctl.projected.peek()!.decide_count, 1, `0 ms snooze before ${status}`);
      d.resolve(jsonRes(status, { error: `boom ${status}` }));
      assert.equal(await p, false);
      assert.equal(ctl.projected.peek()!.decide_count, 2, `rolled back on ${status}`);
      assert.equal(toasts.at(-1)?.tone, status === 409 ? 'warn' : 'danger');
    }
    sync.value = { ...sync.peek(), phase: 'offline' };
    const offRes = await ctl.snooze(triage, NOW + 3_600_000, '1 hour');
    assert.equal(offRes, false);
    assert.equal(ctl.projected.peek()!.decide_count, 2, 'offline keeps row intact');
    const offOneWay = await ctl.runAction(approval, approval.actions[0]!);
    assert.equal(offOneWay, false);
    assert.equal(toasts.at(-1)?.description, 'E_OFFLINE_ONE_WAY');
    sync.value = { ...sync.peek(), phase: 'live' };

    // Post-mutation refresh({ invalidate: true }) 500 or thrown network error MUST NOT fall back to stale cache & resurrect item.
    await cache.putPage({ key: 'snap:swarm_brief', payload: serverData, asOfSeq: 42 });
    nextHandler = async (_u, init) => ((init?.method ?? 'GET').toUpperCase() === 'POST' ? jsonRes(200, { ok: true, snoozed_until_ms: NOW + 3_600_000 }) : jsonRes(500, { error: 'backend hiccup' }));
    assert.equal(await ctl.snooze(triage, NOW + 3_600_000, '1h'), true);
    assert.equal(ctl.projected.peek()!.decide_count, 1, '500 follow-up GET keeps committed snooze hidden');
    assert.equal(ctl.projected.peek()!.decide.some((d: { id: string }) => d.id === triage.id), false);
    nextHandler = async (_u, init) => {
      if ((init?.method ?? 'GET').toUpperCase() === 'GET') throw new Error('network dropped');
      return jsonRes(200, { ok: true });
    };
    assert.equal(await ctl.refresh({ invalidate: true }), null);
    assert.equal(ctl.projected.peek()!.decide_count, 1, 'thrown follow-up GET keeps committed snooze hidden');
    const staleUndo = [...toasts].reverse().find((t) => typeof t.undo === 'function');
    assert.ok(staleUndo, 'snooze toast carries undo');
    nextHandler = null;

    // Epoch fence: store switch before clicking lingering Undo must NOT post to the new store.
    const callsBeforeSwitch = calls.length;
    sync.value = { ...sync.peek(), storeId: 'other-store' };
    assert.equal(ctl.projected.peek(), null, 'store switch wipes Brief snapshot');
    await (staleUndo.undo as () => Promise<void>)();
    assert.equal(calls.slice(callsBeforeSwitch).some((c) => c.method === 'POST'), false, 'stale Undo after store switch sends 0 POSTs');

    // Epoch fence: store switch while one_way confirmGate is open aborts/no-ops without posting to new store.
    sync.value = { ...sync.peek(), storeId: 'default' };
    serverData = sampleBrief();
    await ctl.refresh();
    assert.equal(ctl.projected.peek()?.decide_count, 3);
    const gateGate = deferred<boolean>();
    let gateSigAborted = false;
    customConfirm = async (o) => {
      o.signal?.addEventListener('abort', () => { gateSigAborted = true; }, { once: true });
      return gateGate.promise;
    };
    const callsBeforeGate = calls.length;
    const fencedP = ctl.runAction(ctl.projected.peek()!.decide[0]!, approval.actions[0]!);
    sync.value = { ...sync.peek(), storeId: 'third-store' };
    assert.equal(gateSigAborted, true, 'wipe() aborts per-epoch confirmGate signal');
    gateGate.resolve(true);
    assert.equal(await fencedP, false, 'confirm after store switch fails closed');
    assert.equal(calls.slice(callsBeforeGate).some((c) => c.method === 'POST'), false, '0 POSTs after store switch during confirmGate');
    customConfirm = null;

    // Cross-section auto-advance follows rendered [...waiting, ...attention] order even when raw snap.decide has blocked before p=2 decision.
    sync.value = { ...sync.peek(), storeId: 'default' };
    const rawDecide = sampleBrief()['decide'] as Record<string, unknown>[];
    serverData = sampleBrief({
      decide_count: 3,
      decide: [
        { ...rawDecide[2], id: 'blocked:task:p1-blk', kind: 'blocked', priority: 1, title: 'P1 blocked' },
        { ...rawDecide[2], id: 'triage:binding:p1-tri', kind: 'triage', priority: 1, title: 'P1 triage' },
        { ...rawDecide[1], id: 'decision:task:p2-dec', kind: 'decision', priority: 2, title: 'P2 decision' },
      ],
    });
    await ctl.refresh();
    const p2Dec = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'decision:task:p2-dec')!;
    const advCountBefore = advances.length;
    assert.equal(await ctl.snooze(p2Dec, NOW + 3_600_000, '1h'), true);
    assert.deepEqual(
      advances[advCountBefore],
      { from: 'decision:task:p2-dec', to: 'blocked:task:p1-blk' },
      'snoozing last Waiting on me row advances to first Needs attention row (not raw snap.decide neighbor)',
    );
    assert.equal('markCaughtUp' in ctl, false, 'markCaughtUp removed from controller');

    // Purge / sign-out wipes projected snapshot immediately.
    wipeSwarmCaches({ target: cache.partition });
    assert.equal(ctl.projected.peek(), null, 'purge wipes Brief snapshot');

    // Store switch wipes immediately.
    await ctl.refresh();
    assert.ok(ctl.projected.peek());
    sync.value = { ...sync.peek(), storeId: 'other' };
    assert.equal(ctl.projected.peek(), null, 'store switch wipes Brief snapshot');

    // 401 wipes snapshot and cache.
    sync.value = { ...sync.peek(), storeId: 'default' };
    await ctl.refresh();
    assert.ok(ctl.projected.peek());
    nextHandler = async () => jsonRes(401, { error: 'unauthorized' });
    await ctl.refresh();
    assert.equal(ctl.projected.peek(), null, '401 wipes Brief snapshot');
    assert.ok(cache.stats().cleared >= 1, '401 clears offline cache memory');
    ac.abort();
  });

  it('4. wires Decide-only nav indicator (hidden at 0, never counts Know), detailReplyCommandId, canReplyDetail, and aux snapshot', async () => {
    const swarm = await import('../index.ts');
    const aux = await import('../swarm_aux.ts');
    const brief = await import('../brief.ts');

    const doc = makeFakeDoc();
    const sync = signal<{ phase: string; storeId: string; authRequired?: boolean }>({ phase: 'live', storeId: 'default' });
    const chromeSummary = signal<{ storeId: string; extras?: Record<string, unknown> } | null>({
      storeId: 'default',
      extras: { brief_decide: 0 },
    });
    let registered: { pageHooks: readonly Record<string, unknown>[]; commands: readonly { id: string }[] } | null = null;
    const dispose = swarm.registerWorkbenchPlugin({
      document: doc,
      state: { sync },
      chromeSummary,
      navigateView: () => {},
      registerPlugin: (c: unknown) => {
        registered = c as typeof registered;
        return () => {};
      },
    } as never);

    const hook = registered!.pageHooks.find((h) => h['id'] === 'brief');
    assert.ok(hook, 'brief pageHook registered');
    assert.equal(hook['detailReplyCommandId'], 'swarm.brief.reply');
    assert.ok(registered!.commands.some((c) => c.id === 'swarm.brief.reply'));
    const canReply = hook['canReplyDetail'] as (p: Record<string, string>) => boolean;
    assert.equal(canReply({ item: 'decision:thread:t1' }), true);
    assert.equal(canReply({ item: 'shipped:task:t1' }), false);
    assert.equal(canReply({ item: '' }), false);

    const ind = hook['indicator'] as { value: { count?: number; tone?: string } | null };
    assert.equal(ind.value, null, 'hidden at 0');
    chromeSummary.value = { storeId: 'default', extras: { brief_decide: 4 } };
    assert.equal(ind.value?.count, 4);
    assert.equal(ind.value?.tone, 'warn');

    // Live 0 ms override from Brief view (including 0 while Know has items) overrides stale chromeSummary.
    doc.dispatchEvent(new CustomEvent(swarm.BRIEF_DECIDE_EVENT, { detail: { count: 0 } }));
    assert.equal(ind.value, null, 'live 0 hides badge immediately');
    doc.dispatchEvent(new CustomEvent(swarm.BRIEF_DECIDE_EVENT, { detail: { count: 2 } }));
    assert.equal(ind.value?.count, 2);

    // Auth-required / sign-out clears badge immediately.
    sync.value = { phase: 'paused_auth', storeId: 'default', authRequired: true };
    assert.equal(ind.value, null, 'auth_required clears brief badge');
    dispose();

    // Aux snapshot orders Waiting on me before Needs attention, drops know meta, and reports concise waiting/attention counts.
    const rawItems = sampleBrief()['decide'] as Record<string, unknown>[];
    const reordered = brief.parseBriefResponse(sampleBrief({
      decide_count: 3,
      decide: [
        { ...rawItems[2], id: 'blocked:task:aux-b', kind: 'blocked', priority: 1, title: 'Blocked lane' },
        { ...rawItems[0], id: 'approval:inbox:aux-a', kind: 'approval', priority: 1, title: 'Approve push' },
        { ...rawItems[1], id: 'decision:task:aux-d', kind: 'decision', priority: 2, title: 'Pick prefix' },
      ],
    }))!;
    const readyAux = aux.buildBriefAuxSnapshot(reordered, { offline: false });
    assert.equal(readyAux.state, 'ready');
    assert.equal(readyAux.badge, '3');
    assert.equal(readyAux.kpi, '3 need you');
    assert.equal(readyAux.meta, undefined, 'know meta dropped from Brief aux snapshot');
    assert.deepEqual(
      readyAux.rows?.map((r: { key: string }) => r.key),
      ['approval:inbox:aux-a', 'decision:task:aux-d', 'blocked:task:aux-b'],
      'aux rows ordered decisions/approvals before blocked',
    );
    assert.equal(readyAux.actionLabel, 'Open Brief');
    const withActiveAux = aux.buildBriefAuxSnapshot({ ...reordered, active: [{ id: 't-a1' }, { id: 't-a2' }] }, { offline: false });
    assert.equal(withActiveAux.kpi, '3 need you \u00b7 2 active');
    assert.equal(withActiveAux.badge, '3', 'active tasks never inflate Decide-only badge');

    const emptyParsed = brief.parseBriefResponse(sampleBrief({ decide_count: 0, decide: [] }))!;
    const emptyAux = aux.buildBriefAuxSnapshot(emptyParsed, { offline: false });
    assert.equal(emptyAux.badge, undefined, 'aux badge hidden at 0');
    assert.equal(emptyAux.kpi, 'Nothing needs you');
    assert.equal(emptyAux.meta, undefined);
    assert.equal(aux.buildBriefAuxSnapshot(null, { offline: true }).state, 'offline');
    assert.equal(aux.buildBriefAuxSnapshot(null, { offline: false }).state, 'loading');
  });

  it('5. renders structured TaskTriageContext cleanly via textContent, suppresses raw internal fields, falls back when absent, and updates detail key at same revision', async () => {
    const detail = await import('../brief_detail.ts');
    const brief = await import('../brief.ts');

    interface FakeEl {
      tagName: string;
      className: string;
      dataset: Record<string, string>;
      hidden: boolean;
      children: FakeEl[];
      _text: string;
      _htmlWrites: number;
      textContent: string;
      innerHTML: string;
      href?: string;
      target?: string;
      rel?: string;
      appendChild(c: FakeEl): FakeEl;
      append(...cs: FakeEl[]): void;
    }
    const mkFakeEl = (tag: string): FakeEl => {
      const el: FakeEl = {
        tagName: tag.toUpperCase(),
        className: '',
        dataset: {},
        hidden: false,
        children: [],
        _text: '',
        _htmlWrites: 0,
        get textContent(): string {
          return this.children.length ? this.children.map((c) => c.textContent).join('\n') : this._text;
        },
        set textContent(v: string) { this._text = v; this.children = []; },
        get innerHTML(): string { return ''; },
        set innerHTML(_v: string) { this._htmlWrites += 1; throw new Error('unsafe innerHTML sink forbidden'); },
        appendChild(c: FakeEl) { this.children.push(c); return c; },
        append(...cs: FakeEl[]) { this.children.push(...cs); },
      };
      return el;
    };
    const fakeDoc = { createElement: (tag: string) => mkFakeEl(tag) } as unknown as Document;
    const readPairs = (dl: FakeEl): [string, string][] => {
      const out: [string, string][] = [];
      for (let i = 0; i < dl.children.length; i += 2) {
        out.push([dl.children[i]!.textContent, dl.children[i + 1]!.textContent]);
      }
      return out;
    };

    const baseTriage = {
      id: 'triage:binding:flywheel_binding:b-1',
      revision: 'r1:cccc000000000003',
      kind: 'triage' as const,
      source: 'flywheel',
      priority: 1,
      blocks_count: 0,
      since_ms: NOW - 300_000,
      age_ms: 300_000,
      title: '[shift-left:canary] raw fallback',
      summary: 'Raw fallback ask',
      route: '/?view=flywheel&tab=triage&focus=flywheel_binding%3Ab-1',
      links: { binding_id: 'flywheel_binding:b-1' },
      actions: [],
      detail: {
        id: 'flywheel_binding:b-1',
        title: '[shift-left:canary] raw fallback',
        ask: 'Raw fallback ask',
        source: 'shift_left',
        kind: 'shift_left_ratchet',
        trusted: false,
        priority: 1,
        action_path: '/api/flywheel/triage/flywheel_binding%3Ab-1',
        expected_revision: 'fp-1',
        updated_at: NOW - 300_000,
      },
    };

    // Unenriched fallback: raw internal fields suppressed, non-empty scalar fields preserved.
    const unenrichedDl = detail.buildDecideDl(fakeDoc, baseTriage) as unknown as FakeEl;
    const unenrichedPairs = readPairs(unenrichedDl);
    const unenrichedKeys = unenrichedPairs.map(([k]) => k);
    for (const rawKey of ['Id', 'Action path', 'Expected revision', 'Title', 'Ask', 'Context', 'Updated at']) {
      assert.equal(unenrichedKeys.includes(rawKey), false, `raw internal key ${rawKey} must be suppressed`);
    }
    assert.ok(unenrichedPairs.some(([k, v]) => k === 'Source' && v === 'shift_left'));

    // Enriched untrusted context with XSS payloads: strictly textContent, no duplicate summary.
    const enrichedTriage = {
      ...baseTriage,
      title: '2 canary rollbacks: UI probe',
      summary: 'UI probe rolled back twice in 24h.',
      detail: {
        ...baseTriage.detail,
        context: {
          kind_label: 'Shift-left guard',
          source_label: 'Canary',
          severity: 'error',
          headline: '2 canary rollbacks: UI probe',
          summary: 'UI probe rolled back twice in 24h.',
          why_it_matters: '<img src=x onerror=alert(1)> blocks promotion',
          finding_count: 3,
          findings: [
            { summary: '<script>evil()</script> selector race', location: 'brief.ts:42', detail: 'Cold boot' },
            { summary: 'Stale ETag retry', location: 'brief.ts:90' },
          ],
          recommendation: 'Add deterministic ready check.',
          downsides: 'Adds 1.2s to verify.',
          caveat: 'Cold reconnects untested.',
          scope_label: 'packages/swarm/ui',
          detail: 'Observed twice in canary window.',
          accept_hint: 'Creates a P1 task.',
          reject_hint: 'Dismisses until revision changes.',
        },
      },
    };
    const enrichedDl = detail.buildDecideDl(fakeDoc, enrichedTriage) as unknown as FakeEl;
    const pairs = readPairs(enrichedDl);
    const byKey = new Map(pairs);
    assert.equal(byKey.get('Type'), 'Shift-left guard \u00b7 Canary \u00b7 error');
    assert.equal(byKey.has('Summary'), false, 'must not duplicate context.summary already in header');
    assert.equal(byKey.get('Why it matters'), '<img src=x onerror=alert(1)> blocks promotion');
    assert.match(byKey.get('Findings (2/3)') ?? '', /<script>evil\(\)<\/script> selector race \(brief\.ts:42\) — Cold boot/);
    assert.match(byKey.get('Findings (2/3)') ?? '', /Stale ETag retry \(brief\.ts:90\)/);
    assert.equal(byKey.get('Recommendation'), 'Add deterministic ready check.');
    assert.equal(byKey.get('Downsides'), 'Adds 1.2s to verify.');
    assert.equal(byKey.get('Caveat'), 'Cold reconnects untested.');
    assert.equal(byKey.get('Scope'), 'packages/swarm/ui');
    assert.equal(byKey.get('Details'), 'Observed twice in canary window.');
    assert.equal(byKey.get('If accepted'), 'Creates a P1 task.');
    assert.equal(byKey.get('If rejected'), 'Dismisses until revision changes.');
    for (const rawKey of ['Id', 'Action path', 'Expected revision', 'Title', 'Ask', 'Context', 'Updated at']) {
      assert.equal(byKey.has(rawKey), false, `enriched view must suppress ${rawKey}`);
    }

    // Same revision + arriving enrichment produces a distinct detail render key.
    const snapBefore = brief.parseBriefResponse(sampleBrief({ decide: [baseTriage], decide_count: 1 }))!;
    const snapAfter = brief.parseBriefResponse(sampleBrief({ decide: [enrichedTriage], decide_count: 1 }))!;
    const kBefore = detail.resolveDetailKey(snapBefore, baseTriage.id);
    const kAfter = detail.resolveDetailKey(snapAfter, baseTriage.id);
    assert.ok(kBefore && kAfter && kBefore !== kAfter, 'open triage pane key must change when enrichment arrives at same revision');
  });

  it('6. resolves unified BriefDecideCard view-model (pre-S1 fallbacks, deduplication, non-blocking Health check, unstripped approval), labeled <=3 action bars, card search & detailKey', async () => {
    const brief = await import('../brief.ts');
    const detail = await import('../brief_detail.ts');
    const baseItems = sampleBrief()['decide'] as Record<string, unknown>[];

    // 1) Minimal pre-S1 payload (card omitted, detail = {}): zero blank labels.
    const minItem = {
      ...baseItems[1],
      id: 'decision:task:min-1',
      title: 'Brief decision item 1',
      summary: 'Concise context for item 1',
      options: undefined,
      default_option: undefined,
      detail: {},
    };
    const minCard = detail.resolveBriefCard(minItem as never);
    assert.equal(minCard.kindLabel, 'Decision');
    assert.equal(minCard.kindTone, 'accent');
    assert.equal(minCard.title, 'Brief decision item 1');
    assert.equal(minCard.originTitle, '');
    assert.equal(minCard.why, 'Concise context for item 1');
    assert.equal(minCard.prompt, '');
    assert.equal(minCard.aux, '');

    // 2) Pre-S1 live triage (card omitted, detail.context populated, title === summary): no duplicate title.
    const preS1Triage = {
      ...baseItems[2],
      id: 'triage:binding:pre-1',
      title: '2 canary rollbacks: UI probe',
      summary: '2 canary rollbacks: UI probe',
      detail: {
        context: {
          kind_label: 'Shift-left guard',
          source_label: 'Canary',
          why_it_matters: 'Blocks main promotion when probe flakes.',
          recommendation: 'Add deterministic ready check.',
          downsides: 'Adds 1.2s to verify.',
        },
      },
    };
    const triCard = detail.resolveBriefCard(preS1Triage as never);
    assert.equal(triCard.kindLabel, 'Shift-left guard');
    assert.equal(triCard.sourceLabel, 'Canary');
    assert.equal(triCard.why, 'Blocks main promotion when probe flakes.');
    assert.equal(triCard.promptLabel, 'Fix:');
    assert.equal(triCard.prompt, 'Add deterministic ready check.');
    assert.equal(triCard.auxLabel, 'Trade-off:');
    assert.equal(triCard.aux, 'Adds 1.2s to verify.');

    // 3) Pre-S1 thread decision (leading @handle + backticks, title === summary): stripped & deduplicated.
    const preS1Thread = {
      ...baseItems[1],
      id: 'decision:thread:th-99',
      source: 'swarm',
      title: '@owner Audited `Tasks -> Explore` against **spec**',
      summary: '@owner Audited `Tasks -> Explore` against **spec**',
      options: undefined,
      default_option: undefined,
      links: { thread_id: 'th-99', channel: 'ops' },
      detail: {},
    };
    const thCard = detail.resolveBriefCard(preS1Thread as never);
    assert.equal(thCard.title, 'Audited Tasks -> Explore against spec');
    assert.equal(thCard.sourceLabel, '#ops');
    assert.equal(thCard.why, '', 'duplicate summary omitted as Why');

    // 4) Approval card: NEVER stripped, control/bidi chars escaped via escapeApprovalText.
    const apprRaw = {
      ...baseItems[0],
      title: '@worker Allow `git push --force`\u202e on repo-x',
      summary: 'Run `git push`\tnow',
    };
    const apprCard = detail.resolveBriefCard(apprRaw as never);
    assert.ok(apprCard.title.includes('@worker Allow `git push --force`\\u{202E} on repo-x'), `approval title must remain unstripped & escaped, got: ${apprCard.title}`);
    assert.ok(apprCard.why.includes('Run `git push`\\tnow'), `approval summary must remain unstripped & escaped, got: ${apprCard.why}`);

    // 5) Blocked non-blocking health suite (detail.gate = triage/advisory) -> warn Health check; blocking -> danger Blocked.
    for (const gate of ['triage', 'advisory']) {
      const nb = detail.resolveBriefCard({
        ...baseItems[2], id: `blocked:suite:${gate}`, kind: 'blocked', title: 'Runtime Efficiency', summary: 'Stale error', detail: { gate },
      } as never);
      assert.equal(nb.kindLabel, 'Health check');
      assert.equal(nb.kindTone, 'warn');
      assert.equal(nb.blocksLanding, false);
    }
    const blk = detail.resolveBriefCard({
      ...baseItems[2], id: 'blocked:suite:blocking', kind: 'blocked', title: 'Arch gate', summary: 'Failed', detail: { gate: 'blocking' },
    } as never);
    assert.equal(blk.kindLabel, 'Blocked');
    assert.equal(blk.kindTone, 'danger');
    assert.equal(blk.blocksLanding, true);

    // 6) Full S1 BriefDecideCard payload preserves >ch/#ch options, action_hint, filterBriefView, and same-revision detailKey.
    const richCardItem = {
      ...baseItems[1],
      card: {
        kind_label: 'Product decision',
        source_label: 'Tasks #routing',
        origin_title: 'Channel prefix RFC',
        requested_by: 'lead',
        blocks_landing: true,
        why_it_matters: 'Unblocks 2 queued UI slices.',
        question: 'Which prefix should be default?',
        recommendation: '>ch',
        downsides: 'Breaks muscle memory for # users.',
        action_hint: 'Pick an option or reply below to unblock.',
      },
    };
    const rc = detail.resolveBriefCard(richCardItem as never);
    assert.equal(rc.kindLabel, 'Product decision');
    assert.equal(rc.sourceLabel, 'Tasks #routing');
    assert.equal(rc.originTitle, 'Channel prefix RFC');
    assert.equal(rc.requestedBy, 'lead');
    assert.equal(rc.why, 'Unblocks 2 queued UI slices.');
    assert.equal(rc.promptLabel, 'Decide:');
    assert.equal(rc.prompt, 'Which prefix should be default?');
    assert.equal(rc.auxLabel, 'Options:');
    assert.ok(rc.aux.includes('>ch') && rc.aux.includes('#ch'), `options must preserve >ch and #ch: ${rc.aux}`);
    assert.equal(rc.actionHint, 'Pick an option or reply below to unblock.');

    const snapPlain = brief.parseBriefResponse(sampleBrief({ decide: [baseItems[1]], decide_count: 1 }))!;
    const snapRich = brief.parseBriefResponse(sampleBrief({ decide: [richCardItem], decide_count: 1 }))!;
    assert.notEqual(
      detail.resolveDetailKey(snapPlain, 'decision:task:task-10'),
      detail.resolveDetailKey(snapRich, 'decision:task:task-10'),
      'detailKey must update when d.card changes at same revision',
    );
    assert.equal(brief.filterBriefView(snapRich, 'muscle memory').totalMatches, 1, 'filterBriefView searches d.card.downsides');
    assert.equal(brief.filterBriefView(snapRich, 'Channel prefix RFC').totalMatches, 1, 'filterBriefView searches d.card.origin_title');
    assert.equal(brief.filterBriefView(snapRich, 'lead').totalMatches, 1, 'filterBriefView searches d.card.requested_by');

    // 7) Consistent <= 3 labeled action bars across every kind.
    const decOptActs = brief.resolveCardActions(richCardItem as never);
    assert.deepEqual(decOptActs.map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', '>ch'],
      ['open-options', 'Options'],
      ['snooze', 'Snooze'],
    ]);
    const longOptItem = {
      ...richCardItem,
      actions: [
        { id: 'option:0', label: 'Option B: keep compact single-row header', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { answer: 'B' }, primary: true },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    };
    assert.equal(
      brief.resolveCardActions(longOptItem as never)[0]!.label,
      'Option B: keep compact single-row header',
      'long primary option label must never be masked as Accept default',
    );
    const unmatchedRecItem = {
      ...richCardItem,
      card: { ...richCardItem.card, recommendation: 'Option B — keeps 5s timeout to catch hangs' },
      default_option: undefined,
      actions: [
        { id: 'option:0', label: 'Option A: fix order + 30s timeout', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { answer: 'A' } },
        { id: 'option:1', label: 'Option B: fix order only', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { answer: 'B' } },
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    };
    assert.deepEqual(
      brief.resolveCardActions(unmatchedRecItem as never).map((a: { dataAction: string; label: string; mode: string }) => [a.dataAction, a.label, a.mode]),
      [
        ['primary', 'Reply', 'reply'],
        ['open-options', 'Options', 'options-menu'],
        ['snooze', 'Snooze', 'snooze'],
      ],
    );
    assert.equal(
      brief.resolveCardActions({
        ...unmatchedRecItem,
        reply_target: undefined,
        actions: unmatchedRecItem.actions.filter((a: { id: string }) => a.id !== 'reply'),
      } as never)[0]!.mode,
      'open-detail',
    );

    const decReplyClearWait = {
      ...baseItems[1],
      actions: [
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
        { id: 'clear_wait', label: 'Clear wait', door: 'two_way', method: 'POST', path: '/api/nodes/n1/waiting', body: { remove: ['human:owner'] } },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
        { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    };
    assert.deepEqual(brief.resolveCardActions(decReplyClearWait as never).map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', 'Reply'],
      ['snooze', 'Snooze'],
      ['clear-wait', 'Clear wait'],
    ]);
    const decReplyHide = {
      ...baseItems[1],
      actions: [
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
        { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    };
    assert.deepEqual(brief.resolveCardActions(decReplyHide as never).map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', 'Reply'],
      ['snooze', 'Snooze'],
    ]);

    const triWithReject = {
      ...baseItems[2],
      actions: [
        { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-9', body: { action: 'accept' }, primary: true },
        { id: 'reject', label: 'Reject', door: 'one_way', method: 'POST', path: '/api/flywheel/triage/b-9', body: { action: 'reject' } },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
        { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    };
    const triActs = brief.resolveCardActions(triWithReject as never);
    assert.deepEqual(triActs.map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', 'Accept'],
      ['snooze', 'Snooze'],
      ['secondary', 'Reject'],
    ]);
    assert.equal(triActs[2]!.action?.id, 'reject');
    assert.equal(triActs[2]!.action?.door, 'one_way');

    const apprActs = brief.resolveCardActions(baseItems[0] as never);
    assert.deepEqual(apprActs.map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', 'Allow once'],
      ['secondary', 'Deny'],
      ['snooze', 'Snooze'],
    ]);

    const blkActs = brief.resolveCardActions({
      ...baseItems[2],
      kind: 'blocked',
      actions: [
        { id: 'run', label: 'Run', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run', primary: true },
        { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
        { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' },
      ],
    } as never);
    assert.deepEqual(blkActs.map((a: { label: string; dataAction: string }) => [a.dataAction, a.label]), [
      ['primary', 'Run'],
      ['snooze', 'Snooze'],
    ]);
  });

  it('7. task-512: adopts @imp/components/section sticky headers in lazy Brief + detail without polluting cold swarm index', () => {
    const briefSrc = readFileSync(resolve(SWARM_UI, 'brief.ts'), 'utf8');
    const detailSrc = readFileSync(resolve(SWARM_UI, 'brief_detail.ts'), 'utf8');
    const indexDist = readFileSync(resolve(SWARM_UI, 'dist', 'index.js'), 'utf8');
    assert.match(briefSrc, /import\s*\{[^}]*attachStickySections[^}]*\}\s*from\s*'@imp\/components\/section\.js'/);
    assert.match(briefSrc, /setAttribute\('sticky',\s*''\)/);
    assert.match(detailSrc, /attachStickySections/);
    assert.match(detailSrc, /data-imp-sticky-section|impStickySection/);
    assert.match(detailSrc, /imp-section-sticky-head/);
    assert.match(detailSrc, /forced-colors:active/);
    assert.doesNotMatch(indexDist, /components\/section/, 'cold swarm index.js must not import @imp/components/section');
    assert.doesNotMatch(indexDist, /components\/decision_card/, 'cold swarm index.js must not import @imp/components/decision_card');
  });

  it('7b. BR2 S1: places recommended/default option first in Options: (preserving detail order, single/no-match & approval escaping) and leads with prompt inside .imp-decision-card-fields', async () => {
    const detail = await import('../brief_detail.ts');
    const briefSrc = readFileSync(resolve(SWARM_UI, 'brief.ts'), 'utf8');
    const baseItems = sampleBrief()['decide'] as Record<string, unknown>[];

    // Matching recommendation at index 1 moves first in aux with (rec), keeping rc.options order intact.
    const recB = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Option A — Compact', 'Option B — Three-lens', 'Option C — Retire'],
      default_option: 'Option B — Three-lens',
      card: { recommendation: '  option b — three-lens ' },
    } as never);
    assert.equal(recB.auxLabel, 'Options:');
    assert.equal(recB.aux, 'Option B — Three-lens (rec) / Option A — Compact / Option C — Retire');
    assert.deepEqual(recB.options, ['Option A — Compact', 'Option B — Three-lens', 'Option C — Retire']);

    // Matching recommendation past index 3 is promoted before the 4-item slice and keeps (+N) tail.
    const recFifth = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['A', 'B', 'C', 'D', 'E', 'F'],
      default_option: 'E',
      card: { recommendation: 'E' },
    } as never);
    assert.equal(recFifth.aux, 'E (rec) / A / B / C (+2)');

    // Distinct prose recommendation falls back to default_option for promotion while keeping extraRec.
    const defFallback = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Option A', 'Option B (`fast`)', 'Option C'],
      default_option: 'Option B (`fast`)',
      card: { recommendation: 'Pick the fast path first' },
    } as never);
    assert.equal(defFallback.aux, 'Option B (`fast`) (rec) / Option A / Option C \u00b7 rec: Pick the fast path first');

    // No match preserves original order and appends distinct extraRec.
    const noMatch = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Alpha', 'Beta', 'Gamma'],
      default_option: undefined,
      card: { recommendation: 'Wait for v2' },
    } as never);
    assert.equal(noMatch.aux, 'Alpha / Beta / Gamma \u00b7 rec: Wait for v2');

    // Single option preserves order without (rec) marker (and keeps extraRec only when distinct).
    const singleMatch = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Only choice'],
      default_option: 'Only choice',
      card: { recommendation: 'Only choice' },
    } as never);
    assert.equal(singleMatch.aux, 'Only choice');
    const singleDistinct = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Only choice'],
      default_option: undefined,
      card: { recommendation: 'Defer instead' },
    } as never);
    assert.equal(singleDistinct.aux, 'Only choice \u00b7 rec: Defer instead');

    // Approval options preserve escapeApprovalText when promoting default/recommended option.
    const apprOpts = detail.resolveBriefCard({
      ...baseItems[0],
      options: ['Allow\u202eall', 'Deny\u202enow'],
      default_option: 'Deny\u202enow',
      card: { recommendation: 'Deny\u202enow' },
    } as never);
    assert.equal(apprOpts.aux.includes('\u202e'), false, 'bidi override escaped on approval options');
    assert.ok(apprOpts.aux.startsWith('Deny'), `expected escaped Deny first, got ${apprOpts.aux}`);
    assert.ok(apprOpts.aux.includes('(rec) / Allow'), `expected (rec) marker before Allow, got ${apprOpts.aux}`);

    // Brief card wraps fields in .imp-decision-card-fields leading with prompt (Decide:/Fix:).
    assert.match(briefSrc, /imp-decision-card-fields/);
    assert.match(briefSrc, /fields\.append\(prompt,\s*why,\s*aux,\s*origin\)/);
  });

  it('8. BR S4a/S5 polish: adopts @imp/components/decision_card, exact recommendation dedup, constrained chips, ellipsis summary dedup & breadcrumb', async () => {
    const detail = await import('../brief_detail.ts');
    const briefSrc = readFileSync(resolve(SWARM_UI, 'brief.ts'), 'utf8');
    const detailSrc = readFileSync(resolve(SWARM_UI, 'brief_detail.ts'), 'utf8');
    assert.match(briefSrc, /import\s*\{[^}]*setDecisionLine[^}]*\}\s*from\s*'@imp\/components\/decision_card\.js'/);
    assert.match(detailSrc, /import\s*\{[^}]*renderDecisionPacket[^}]*\}\s*from\s*'@imp\/components\/decision_card\.js'/);
    assert.doesNotMatch(detailSrc, /\bsetLabeledLine\b/, 'duplicate setLabeledLine deleted from brief_detail.ts');
    assert.match(detailSrc, /\.sb-wrap>imp-button\{min-inline-size:0;max-inline-size:100%\}/, 'option chips constrained to container width');
    assert.match(detailSrc, /imp-workbench-detail/, 'brief_detail emits workbench title breadcrumb');

    const baseItems = sampleBrief()['decide'] as Record<string, unknown>[];

    // (a) Exact normCmp equality for recommendation: short ">ch" or "Option B" still renders Recommended: / (rec)
    // even when title/why/question mentions ">ch" or "Option B"; exact duplicate still drops.
    const shortRec = detail.resolveBriefCard({
      ...baseItems[1],
      title: 'Choose >ch vs #ch prefix',
      summary: 'Team asked whether Option B or >ch is safer.',
      options: ['>ch', '#ch'],
      default_option: '>ch',
      card: {
        why_it_matters: 'Team asked whether Option B or >ch is safer.',
        question: 'Should we standardize on >ch or #ch?',
        recommendation: '>ch',
      },
    } as never);
    assert.equal(shortRec.recommendation, '>ch', 'substring mention in title/why/question must not drop recommendation');
    assert.equal(shortRec.auxLabel, 'Options:');
    assert.match(shortRec.aux, />ch \(rec\)/, 'recommended option keeps (rec) marker');

    const shortRecNoOpts = detail.resolveBriefCard({
      ...baseItems[1],
      title: 'Approve Option B rollout',
      summary: 'Waiting on confirmation for Option B.',
      options: undefined,
      default_option: undefined,
      card: {
        why_it_matters: 'Waiting on confirmation for Option B.',
        question: 'Proceed with Option B or keep legacy?',
        recommendation: 'Option B',
      },
    } as never);
    assert.equal(shortRecNoOpts.recommendation, 'Option B');
    assert.equal(shortRecNoOpts.auxLabel, 'Recommended:');
    assert.equal(shortRecNoOpts.aux, 'Option B');

    const exactDupRec = detail.resolveBriefCard({
      ...baseItems[1],
      title: 'Option B',
      summary: '',
      options: undefined,
      default_option: undefined,
      card: { recommendation: '  option   b ' },
    } as never);
    assert.equal(exactDupRec.recommendation, '', 'exact duplicate recommendation still drops');

    // (c) Non-approval detail-summary hidden when equal or ellipsis-trimmed prefix of question/title/why;
    // distinct triage summary and approval summary stay visible.
    const truncItem = {
      ...baseItems[1],
      title: 'Tasks Explore filter audit',
      summary: 'Should we replace the inline filter bar with the shared omnibox tag chip...',
      card: {
        why_it_matters: 'Reduces mobile header height.',
        question: 'Should we replace the inline filter bar with the shared omnibox tag chip across all views?',
      },
    };
    const truncRc = detail.resolveBriefCard(truncItem as never);
    assert.equal(detail.shouldShowBriefSummary(truncItem.summary, truncRc), false, 'ellipsis-truncated prefix of question hidden');
    assert.equal(
      detail.shouldShowBriefSummary('Should we replace the inline filter bar\u2026', truncRc),
      false,
      'unicode ellipsis-truncated prefix of question hidden',
    );
    assert.equal(
      detail.shouldShowBriefSummary('Distinct triage summary not in packet.', truncRc),
      true,
      'distinct non-approval summary stays visible',
    );
    const apprItem = {
      ...baseItems[0],
      title: 'Allow git push',
      summary: 'Run git push...',
      card: {
        why_it_matters: 'Worker needs push access.',
        question: 'Run git push origin main now?',
      },
    };
    const apprRc = detail.resolveBriefCard(apprItem as never);
    assert.equal(
      detail.shouldShowBriefSummary(apprItem.summary, apprRc),
      true,
      'approval summary keeps exact non-stripped behavior and is not dropped by question prefix check',
    );
  });

  it('9. RC S8c EC4: treats stale cached next_expiry_ms as expired on hydrateFromCache (even when isUrlFresh=true), preserves fresh srvNow skew, skips redundant fresh mount refresh, and evicts Brief snap on 403 without wipeSwarmAuth', async () => {
    const brief = await import('../brief.ts');
    const T = NOW;
    let urlFresh = true;
    const cache = makeFakeCache(undefined, { isUrlFresh: () => urlFresh });
    // Stale cached snapshot: now_ms = T - 2h, next_expiry_ms = T - 90m (expired 90m ago relative to now() = T!).
    await cache.putPage({
      key: 'snap:swarm_brief',
      payload: sampleBrief({ now_ms: T - 7_200_000, next_expiry_ms: T - 5_400_000, decide_count: 1, decide: [(sampleBrief()['decide'] as unknown[])[0]] }),
      asOfSeq: 40,
    });

    const gets: Array<{ url: string; inm: string | null }> = [];
    let handler: (url: string, init?: RequestInit) => Promise<Response> = async () =>
      jsonRes(200, sampleBrief({ now_ms: T - 60_000, next_expiry_ms: T - 50_000, decide_count: 3 }), { etag: 'W/"b-fresh"' });
    const client = {
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        gets.push({ url, inm: new Headers(init?.headers).get('if-none-match') });
        return handler(url, init);
      },
    };
    const part = resolveSwarmPartition(cache as never, 'default');
    const briefUrl = brief.withStoreId(brief.BRIEF_API_PATH, 'default');
    recordSwarmEtag(client, part, briefUrl, 'W/"b-stale"', cache as never, 'snap:swarm_brief');
    const ac = new AbortController();
    const doc = makeFakeDoc();
    const sync = signal<{ storeId: string; phase: string; storeEpoch: number; authRequired: boolean }>({
      storeId: 'default', phase: 'live', storeEpoch: 1, authRequired: false,
    });

    try {
      const ctl = brief.createBriefController({
        doc, client, cache: cache as never, sync,
        getStoreId: () => sync.peek().storeId, getViewer: () => 'owner',
        now: () => T, signal: ac.signal,
      });

      // 1. hydrateFromCache on expired next_expiry_ms triggers immediate refresh({ invalidate: true }) even when isUrlFresh=true.
      assert.equal(ctl.hydrateFromCache(), true);
      assert.equal(ctl.loading.peek(), true, 'expired cached next_expiry_ms starts immediate refresh synchronously');
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(gets.length, 1, 'expired cached snapshot must trigger immediate GET /api/brief');
      assert.equal(gets[0]!.inm, null, 'expired refresh uses invalidate: true (clears pre-recorded stale ETag)');
      assert.equal(ctl.projected.peek()?.decide_count, 3, 'fresh response replaced expired cached items');

      // 2. Fresh network response with server clock 60s behind client (now_ms = T - 60s, next_expiry_ms = T - 50s -> +10s skew-adjusted)
      //    must NOT re-refresh after the 250ms minimum expiry clamp.
      await new Promise((r) => setTimeout(r, 320));
      assert.equal(gets.length, 1, 'fresh network response preserves srvNow skew adjustment past 275ms');

      // 2b. A 304 response must NOT re-shift expAtMs forward using stale cached d.now_ms.
      gets.length = 0;
      await cache.putPage({
        key: 'snap:swarm_brief',
        payload: sampleBrief({ now_ms: T - 60_000, next_expiry_ms: T - 1_000, decide_count: 1, decide: [(sampleBrief()['decide'] as unknown[])[0]] }),
        asOfSeq: 42,
      });
      recordSwarmEtag(client, part, briefUrl, 'W/"b-304"', cache as never, 'snap:swarm_brief');
      handler = async (_u, init) => {
        const inm = new Headers(init?.headers).get('if-none-match');
        if (inm === 'W/"b-304"') return new Response(null, { status: 304, headers: { etag: 'W/"b-304"' } });
        return jsonRes(200, sampleBrief({ now_ms: T, next_expiry_ms: T + 600_000, decide_count: 3 }), { etag: 'W/"b-after-304"' });
      };
      await ctl.refresh();
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(gets.length, 2, '304 on expired cached snap must trigger immediate invalidated refresh instead of shifting expAtMs');
      assert.equal(gets[0]!.inm, 'W/"b-304"');
      assert.equal(gets[1]!.inm, null);
      assert.equal(ctl.projected.peek()?.decide_count, 3);

      // 3. Unexpired cached snapshot with isUrlFresh=true skips mount refresh; expired or non-fresh triggers refresh;
      //    offline hydrated mount skips refresh (including expired) while cold offline mount still allows IDB fallback.
      gets.length = 0;
      const unexpiredSnap = brief.parseBriefResponse(sampleBrief({ now_ms: T - 60_000, next_expiry_ms: T + 600_000 }))!;
      const expiredSnap = brief.parseBriefResponse(sampleBrief({ now_ms: T - 7_200_000, next_expiry_ms: T - 5_400_000 }))!;
      await cache.putPage({ key: 'snap:swarm_brief', payload: unexpiredSnap, asOfSeq: 43 });
      assert.equal(brief.resolveBriefMountRefresh(true, unexpiredSnap, cache as never, 'default', T), 'skip', 'fresh + unexpired skips mount refresh');
      assert.equal(brief.resolveBriefMountRefresh(true, expiredSnap, cache as never, 'default', T), 'invalidate', 'fresh + expired invalidates');
      assert.equal(brief.resolveBriefMountRefresh(true, expiredSnap, cache as never, 'default', T, true), 'skip', 'offline hydrated expired skips mount refresh');
      assert.equal(brief.resolveBriefMountRefresh(false, null, cache as never, 'default', T, true), 'refresh', 'offline cold mount allows async IDB fallback');
      urlFresh = false;
      assert.equal(brief.resolveBriefMountRefresh(true, unexpiredSnap, cache as never, 'default', T), 'refresh', 'unfresh + unexpired refreshes');
      assert.equal(brief.resolveBriefMountRefresh(true, unexpiredSnap, cache as never, 'default', T, true), 'skip', 'offline hydrated unfresh skips mount refresh');
      assert.equal(brief.resolveBriefMountRefresh(false, null, cache as never, 'default', T), 'refresh', 'cold mount refreshes');
      urlFresh = true;
      const ctl2 = brief.createBriefController({
        doc: makeFakeDoc(), client, cache: cache as never, sync,
        getStoreId: () => sync.peek().storeId, getViewer: () => 'owner',
        now: () => T, signal: ac.signal,
      });
      assert.equal(ctl2.hydrateFromCache(), true);
      assert.equal(ctl2.loading.peek(), false);
      assert.equal(gets.length, 0);

      // 4. 403 evicts snap:swarm_brief via deletePage and clears stale items WITHOUT calling wipeSwarmAuth (clearMemory).
      const clearedBefore403 = cache.stats().cleared;
      const deletesBefore403 = cache.stats().deletes;
      handler = async () => jsonRes(403, { error: 'channel forbidden' });
      await ctl.refresh();
      assert.equal(ctl.projected.peek(), null, '403 clears stale Brief items');
      assert.equal(ctl.error.peek(), 'channel forbidden');
      assert.equal(cache.hasPage('snap:swarm_brief'), false, '403 evicts cached Brief snap');
      assert.equal(cache.stats().deletes, deletesBefore403 + 1, '403 uses targeted deletePage');
      assert.equal(cache.stats().cleared, clearedBefore403, '403 does not invoke wipeSwarmAuth/clearMemory');

      // 5. 401 still invokes wipeSwarmAuth (clearMemory).
      handler = async () => jsonRes(200, sampleBrief());
      await ctl.refresh();
      assert.ok(ctl.projected.peek());
      handler = async () => jsonRes(401, { error: 'unauthorized' });
      await ctl.refresh();
      assert.equal(ctl.projected.peek(), null);
      assert.ok(cache.stats().cleared > clearedBefore403, '401 preserves wipeSwarmAuth');

      urlFresh = false;
    } finally {
      ac.abort();
    }
  });

  it('10. BR2 S3: resolves 4-slot swipe mapping across all 5 BriefDecideKinds, builds empty-only prose reply drafts, adopts <imp-scroll> + swipe_helpers, and folds cleaned (rec) matching', async () => {
    const brief = await import('../brief.ts');
    const detail = await import('../brief_detail.ts');
    const briefSrc = readFileSync(resolve(SWARM_UI, 'brief.ts'), 'utf8');
    const indexDist = readFileSync(resolve(SWARM_UI, 'dist', 'index.js'), 'utf8');

    // Architectural & laziness contracts.
    assert.match(briefSrc, /import\s*\{[^}]*defineScroll[^}]*\}\s*from\s*'@imp\/components\/scroll\.js'/);
    assert.match(briefSrc, /import\s*\{[^}]*attachRowSwipe[^}]*\}\s*from\s*'@imp\/components\/swipe_helpers\.js'/);
    assert.match(briefSrc, /mkEl<ImpScroll>\(doc,\s*'imp-scroll'/);
    assert.match(briefSrc, /scroll\.onRefresh\s*=/);
    assert.doesNotMatch(briefSrc, /\battachDrag\b/, 'Brief must reuse @imp/components/swipe_helpers with 0 bespoke attachDrag');
    assert.doesNotMatch(indexDist, /swipe_helpers/, 'cold swarm index.js must not import swipe_helpers');

    const baseItems = sampleBrief()['decide'] as Record<string, unknown>[];
    const ov = (id: string, withDismiss = true) => [
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
      ...(withDismiss ? [{ id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } }] : []),
    ];

    // 1) Structured decision: short-right -> primary option:i with unmasked option label (never Accept default),
    //    long-right -> Reply (or Clear wait if present), short-left -> Snooze Tomorrow, long-left -> Hide.
    const structDec = {
      ...baseItems[1],
      actions: [
        { id: 'option:0', label: 'Option A: keep compact single-row header', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { answer: 'A' }, primary: true },
        { id: 'option:1', label: 'Option B: split rows', door: 'two_way', method: 'POST', path: '/api/tasks/task-10/decide', body: { answer: 'B' } },
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true },
        ...ov('decision:task:task-10'),
      ],
    };
    const structSw = brief.resolveBriefSwipeActions(structDec as never);
    assert.equal(structSw.start?.short?.id, 'option:0');
    assert.equal(structSw.start?.short?.label, 'Option A: keep compact single-row header');
    const noPriSw = brief.resolveBriefSwipeActions({
      ...structDec,
      actions: structDec.actions.map((a: { id: string; primary?: boolean }) =>
        a.id === 'option:0' ? { ...a, primary: false } : a),
    } as never);
    assert.equal(noPriSw.start?.short?.mode, 'reply');
    const noPriNoReplySw = brief.resolveBriefSwipeActions({
      ...structDec,
      reply_target: undefined,
      actions: structDec.actions
        .filter((a: { id: string }) => a.id !== 'reply')
        .map((a: { id: string; primary?: boolean }) => (a.id === 'option:0' ? { ...a, primary: false } : a)),
    } as never);
    assert.equal(noPriNoReplySw.start?.short?.mode, 'open-detail');
    assert.equal(structSw.start?.short?.door, 'two_way');
    assert.equal(structSw.start?.long?.id, 'reply');
    assert.equal(structSw.start?.long?.mode, 'reply');
    assert.equal(structSw.end?.short?.mode, 'snooze-tomorrow');
    assert.equal(structSw.end?.short?.armedLabel, 'Tomorrow 9 AM');
    assert.equal(structSw.end?.long, undefined, 'Hide/dismiss swipe removed');
    const structCardActs = brief.resolveCardActions(structDec as never);
    assert.equal(structCardActs[1]?.dataAction, 'open-options');
    assert.equal(structCardActs[1]?.mode, 'options-menu');
    assert.equal(brief.buildProseReplyDraft(structDec as never), '', 'structured option:i decision must not build prose draft');

    // 2) Prose-only decision with clear_wait -> short-right Reply (read), long-right Clear wait, short-left Snooze, long-left Hide.
    const proseCw = {
      ...baseItems[1],
      options: ['Option A: live counter', 'Option B: dot only'],
      default_option: 'Option B: dot only',
      card: { recommendation: 'Option B: dot only' },
      actions: [
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
        { id: 'clear_wait', label: 'Clear wait', door: 'two_way', method: 'POST', path: '/api/nodes/m1/waiting', body: { remove: ['human:owner'] } },
        ...ov('decision:task:task-10'),
      ],
    };
    const proseCwSw = brief.resolveBriefSwipeActions(proseCw as never);
    assert.equal(proseCwSw.start?.short?.mode, 'reply');
    assert.equal(proseCwSw.start?.short?.door, 'read');
    assert.equal(proseCwSw.start?.long?.id, 'clear_wait');
    assert.equal(proseCwSw.end?.short?.mode, 'snooze-tomorrow');
    assert.equal(proseCwSw.end?.long, undefined);
    assert.equal(brief.buildProseReplyDraft(proseCw as never), 'Go with Option B: dot only');

    // Prose-only decision without clear_wait omits start.long; freeform rec & already-prefixed rec avoid double prefix.
    const proseNoCw = {
      ...proseCw,
      default_option: undefined,
      options: ['Alpha', 'Beta'],
      card: { recommendation: 'Hold until next week' },
      actions: [
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
        ...ov('decision:task:task-10', false),
      ],
    };
    const proseNoCwSw = brief.resolveBriefSwipeActions(proseNoCw as never);
    assert.equal(proseNoCwSw.start?.short?.mode, 'reply');
    assert.equal(proseNoCwSw.start?.long, undefined, 'no duplicate start.long when start.short is already Reply and clear_wait is absent');
    assert.equal(proseNoCwSw.end?.long, undefined, 'end.long omitted when dismiss is absent');
    assert.equal(brief.buildProseReplyDraft(proseNoCw as never), 'Hold until next week');
    assert.equal(
      brief.buildProseReplyDraft({ ...proseCw, default_option: 'Go with Option B: dot only' } as never),
      'Go with Option B: dot only',
      'avoids double Go with prefix',
    );
    assert.equal(brief.buildProseReplyDraft({ ...proseCw, reply_target: undefined } as never), '');

    // 3) Triage: short-right Accept, long-right Open, short-left Snooze, long-left Reject (preserving one_way);
    //    without reject falls back to Hide.
    const triOneWay = {
      ...baseItems[2],
      actions: [
        { id: 'accept', label: 'Accept', door: 'one_way', method: 'POST', path: '/api/flywheel/triage/b-9', body: { action: 'accept' }, primary: true },
        { id: 'reject', label: 'Reject', door: 'one_way', method: 'POST', path: '/api/flywheel/triage/b-9', body: { action: 'reject' } },
        ...ov('triage:binding:b-9'),
      ],
    };
    const triSw = brief.resolveBriefSwipeActions(triOneWay as never);
    assert.equal(triSw.start?.short?.id, 'accept');
    assert.equal(triSw.start?.short?.door, 'one_way');
    assert.equal(triSw.start?.short?.tone, 'warn');
    assert.equal(triSw.start?.long?.mode, 'open-detail');
    assert.equal(triSw.end?.long?.id, 'reject');
    assert.equal(triSw.end?.long?.door, 'one_way');
    assert.equal(triSw.end?.long?.tone, 'danger');
    const triNoRejSw = brief.resolveBriefSwipeActions(baseItems[2] as never);
    assert.equal(triNoRejSw.end?.long, undefined);
    const triReadOnly = {
      ...baseItems[2],
      actions: [
        { id: 'open', label: 'Open', door: 'read', method: 'GET', path: '/?view=flywheel', primary: true },
        ...ov('triage:binding:b-ro'),
      ],
    };
    const triReadSw = brief.resolveBriefSwipeActions(triReadOnly as never);
    assert.equal(triReadSw.start?.short?.mode, 'open-detail', 'read-only triage fallback resolves to Open');
    assert.equal(triReadSw.start?.short?.tone, 'accent');
    assert.equal(triReadSw.start?.long, undefined, 'read-only triage must not duplicate Open on start.long');
    assert.equal(triReadSw.end?.long, undefined);

    // 4) Approval: short-right primary (excluding deny/reject, one_way -> warn), long-right Open,
    //    short-left Snooze, long-left explicit Deny/Reject only (never a secondary grant like allow_session).
    const apprSw = brief.resolveBriefSwipeActions(baseItems[0] as never);
    assert.equal(apprSw.start?.short?.id, 'allow_once');
    assert.equal(apprSw.start?.short?.door, 'one_way');
    assert.equal(apprSw.start?.short?.tone, 'warn');
    assert.equal(apprSw.start?.long?.mode, 'open-detail');
    assert.equal(apprSw.end?.short?.mode, 'snooze-tomorrow');
    assert.equal(apprSw.end?.long?.id, 'deny');
    assert.equal(apprSw.end?.long?.tone, 'danger');

    // Production tool_access_request order (clients/web/src/brief_rpc/sources.rs): [allow_once, allow_session, deny, snooze, dismiss].
    const toolAppr = {
      ...baseItems[0],
      id: 'approval:inbox:inb-tool',
      actions: [
        { id: 'allow_once', label: 'Allow 1x', door: 'two_way', method: 'POST', path: '/api/inbox/inb-tool/respond', body: { decision: 'allow_once' }, primary: true },
        { id: 'allow_session', label: 'Allow session', door: 'one_way', method: 'POST', path: '/api/inbox/inb-tool/respond', body: { decision: 'allow_session' }, confirm: { title: 'Allow session?', message: 'Session grant', confirm_label: 'Allow session' } },
        { id: 'deny', label: 'Deny', door: 'two_way', method: 'POST', path: '/api/inbox/inb-tool/respond', body: { decision: 'deny' } },
        ...ov('approval:inbox:inb-tool'),
      ],
    };
    const toolApprSw = brief.resolveBriefSwipeActions(toolAppr as never);
    assert.equal(toolApprSw.start?.short?.id, 'allow_once');
    assert.equal(toolApprSw.start?.short?.door, 'two_way');
    assert.equal(toolApprSw.start?.short?.tone, 'ok');
    assert.equal(toolApprSw.end?.long?.id, 'deny', 'tool_access_request long-left must map to deny, never allow_session');
    assert.equal(toolApprSw.end?.long?.door, 'two_way');
    assert.equal(toolApprSw.end?.long?.tone, 'danger');

    // Production view_class approval order (clients/web/src/brief_rpc/collectors.rs): [approve, reject, snooze, dismiss].
    const viewAppr = {
      ...baseItems[0],
      id: 'approval:view_class:vc-1',
      actions: [
        { id: 'approve', label: 'Approve', door: 'one_way', method: 'POST', path: '/api/views/classes/vc-1/approve-staged', body: { staged_version: 2 }, primary: true },
        { id: 'reject', label: 'Reject', door: 'two_way', method: 'POST', path: '/api/views/classes/vc-1/approve-staged', body: { staged_version: 2, reject: true } },
        ...ov('approval:view_class:vc-1'),
      ],
    };
    const viewApprSw = brief.resolveBriefSwipeActions(viewAppr as never);
    assert.equal(viewApprSw.start?.short?.id, 'approve');
    assert.equal(viewApprSw.start?.short?.tone, 'warn');
    assert.equal(viewApprSw.end?.long?.id, 'reject');
    assert.equal(viewApprSw.end?.long?.tone, 'danger');

    // Without deny/reject, approval end.long must never bind allow_session (always omitted; Hide removed).
    const grantOnlyAppr = {
      ...toolAppr,
      actions: [toolAppr.actions[0], toolAppr.actions[1], ...ov('approval:inbox:inb-tool')],
    };
    assert.equal(brief.resolveBriefSwipeActions(grantOnlyAppr as never).end?.long, undefined);
    const grantOnlyNoDismiss = {
      ...toolAppr,
      actions: [toolAppr.actions[0], toolAppr.actions[1], ...ov('approval:inbox:inb-tool', false)],
    };
    assert.equal(brief.resolveBriefSwipeActions(grantOnlyNoDismiss as never).end?.long, undefined);

    // Deny-only / deny-first approvals exclude deny/reject from start.short and preserve one_way on end.long.
    const denyOnlyAppr = {
      ...baseItems[0],
      actions: [
        { id: 'deny', label: 'Deny', door: 'one_way', method: 'POST', path: '/api/inbox/inb-1/respond', body: { decision: 'deny' }, primary: true },
        ...ov('approval:inbox:inb-1'),
      ],
    };
    const denyOnlySw = brief.resolveBriefSwipeActions(denyOnlyAppr as never);
    assert.equal(denyOnlySw.start?.short?.mode, 'open-detail', 'deny must never be picked as approval start.short');
    assert.equal(denyOnlySw.start?.long, undefined);
    assert.equal(denyOnlySw.end?.long?.id, 'deny');
    assert.equal(denyOnlySw.end?.long?.door, 'one_way');

    const denyFirstAppr = {
      ...baseItems[0],
      actions: [
        { id: 'deny', label: 'Deny', door: 'two_way', method: 'POST', path: '/api/inbox/inb-1/respond', body: { decision: 'deny' }, primary: true },
        { id: 'allow_once', label: 'Allow 1x', door: 'two_way', method: 'POST', path: '/api/inbox/inb-1/respond', body: { decision: 'allow_once' } },
        ...ov('approval:inbox:inb-1'),
      ],
    };
    const denyFirstSw = brief.resolveBriefSwipeActions(denyFirstAppr as never);
    assert.equal(denyFirstSw.start?.short?.id, 'allow_once');
    assert.equal(denyFirstSw.end?.long?.id, 'deny');

    const readOnlyAppr = {
      ...baseItems[0],
      actions: [
        { id: 'open', label: 'Open', door: 'read', method: 'GET', path: '/?view=chat', primary: true },
        { id: 'reject', label: 'Reject', door: 'two_way', method: 'POST', path: '/api/inbox/inb-1/respond', body: { decision: 'reject' } },
        ...ov('approval:inbox:inb-1'),
      ],
    };
    const readOnlyApprSw = brief.resolveBriefSwipeActions(readOnlyAppr as never);
    assert.equal(readOnlyApprSw.start?.short?.mode, 'open-detail');
    assert.equal(readOnlyApprSw.start?.long, undefined);
    assert.equal(readOnlyApprSw.end?.long?.id, 'reject');

    // 5) Blocked: prefers retry, else primary non-read action, else Open.
    const blkRetry = {
      ...baseItems[2],
      kind: 'blocked',
      actions: [
        { id: 'nudge', label: 'Ping lead', door: 'two_way', method: 'POST', path: '/api/tasks/t1/nudge', primary: true },
        { id: 'retry', label: 'Retry', door: 'two_way', method: 'POST', path: '/api/tasks/t1/retry' },
        ...ov('blocked:task:t1'),
      ],
    };
    const blkRetrySw = brief.resolveBriefSwipeActions(blkRetry as never);
    assert.equal(blkRetrySw.start?.short?.id, 'retry');
    assert.equal(blkRetrySw.start?.long?.mode, 'open-detail');
    assert.equal(blkRetrySw.end?.long, undefined);

    const blkRun = {
      ...baseItems[2],
      kind: 'blocked',
      actions: [
        { id: 'run', label: 'Run', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run', primary: true },
        ...ov('blocked:suite:s1', false),
      ],
    };
    const blkRunSw = brief.resolveBriefSwipeActions(blkRun as never);
    assert.equal(blkRunSw.start?.short?.id, 'run');
    assert.equal(blkRunSw.end?.long, undefined);

    const blkReadOnly = {
      ...baseItems[2],
      kind: 'blocked',
      actions: [
        { id: 'open', label: 'Inspect', door: 'read', method: 'GET', path: '/?view=tasks', primary: true },
        ...ov('blocked:task:t2'),
      ],
    };
    const blkReadSw = brief.resolveBriefSwipeActions(blkReadOnly as never);
    assert.equal(blkReadSw.start?.short?.mode, 'open-detail');
    assert.equal(blkReadSw.start?.long, undefined);

    // 6) Review: short-right Open, long-right omitted (unless clear_wait/reply), short-left Snooze, long-left Hide.
    const revItem = {
      ...baseItems[0],
      id: 'review:task:t-rev',
      kind: 'review',
      actions: [
        { id: 'approve', label: 'Approve', door: 'two_way', method: 'PATCH', path: '/api/tasks/t-rev', body: { verdict: 'approve' }, primary: true },
        ...ov('review:task:t-rev'),
      ],
    };
    const revSw = brief.resolveBriefSwipeActions(revItem as never);
    assert.equal(revSw.start?.short?.mode, 'open-detail');
    assert.equal(revSw.start?.short?.door, 'read');
    assert.equal(revSw.start?.long, undefined);
    assert.equal(revSw.end?.short?.mode, 'snooze-tomorrow');
    assert.equal(revSw.end?.long, undefined);

    // S1 R1 P3 fold: cleaned option text matches card.recommendation when promoting (rec).
    const cleanedRec = detail.resolveBriefCard({
      ...baseItems[1],
      options: ['Option A', '**Option B**'],
      default_option: undefined,
      card: { recommendation: 'Option B' },
    } as never);
    assert.equal(cleanedRec.aux, '**Option B** (rec) / Option A');
  });

  it('11. keeps non-resolving Brief actions in place at 0 ms (nudge, kick_train, run, paused+halted resume_train), maps semantic icons, and rolls back on error/409/offline', async () => {
    const brief = await import('../brief.ts');

    // Semantic action icon mapping: never fall through to 'check' on lane/nudge/resume actions.
    assert.equal(brief.actionIcon('action', 'primary', { id: 'kick_train', label: 'Check for fix', door: 'two_way', method: 'POST', path: '/api/flywheel/control' }), 'refresh-cw');
    assert.equal(brief.actionIcon('action', 'primary', { id: 'reset_breaker', label: 'Reset breaker', door: 'one_way', method: 'POST', path: '/api/flywheel/control' }), 'refresh-cw');
    assert.equal(brief.actionIcon('action', 'primary', { id: 'nudge', label: 'Ping lead', door: 'two_way', method: 'POST', path: '/api/tasks/t-1/nudge' }), 'send');
    assert.equal(brief.actionIcon('action', 'primary', { id: 'resume_train', label: 'Resume', door: 'two_way', method: 'POST', path: '/api/flywheel/control' }), 'play');
    assert.equal(brief.actionIcon('action', 'primary', { id: 'resume_dispatch', label: 'Resume', door: 'two_way', method: 'POST', path: '/api/flywheel/control' }), 'play');

    // Explicit resolves flag + legacy fallback classification.
    assert.equal(brief.briefActionResolves({ id: 'nudge', label: 'Ping lead', door: 'two_way', method: 'POST', path: '/api/tasks/t-1/nudge' }), false);
    assert.equal(brief.briefActionResolves({ id: 'run', label: 'Re-run', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run' }), false);
    assert.equal(brief.briefActionResolves({ id: 'kick_train', label: 'Check for fix', door: 'two_way', method: 'POST', path: '/api/flywheel/control', body: { action: 'kick_train', lane: 'promote' } }), false);
    assert.equal(brief.briefActionResolves({ id: 'kick_train', label: 'Override', door: 'one_way', method: 'POST', path: '/api/flywheel/control', body: { action: 'kick_train', lane: 'promote', override_culprit_rev: 501 } }), true);
    assert.equal(brief.briefActionResolves({ id: 'resume_train', label: 'Resume', door: 'two_way', method: 'POST', path: '/api/flywheel/control', resolves: false }), false);
    assert.equal(brief.briefActionResolves({ id: 'resume_train', label: 'Resume', door: 'two_way', method: 'POST', path: '/api/flywheel/control' }), true);
    assert.equal(brief.briefActionResolves({ id: 'retry', label: 'Retry', door: 'two_way', method: 'POST', path: '/api/tasks/pipeline/control' }), true);

    const makeBlockedSnap = (opts: {
      readonly nudgedAt?: number;
      readonly cooldownUntil?: number;
      readonly taskVer?: number;
      readonly kickedAt?: number;
      readonly laneUpdatedAt?: number;
      readonly promoteActivePrep?: Record<string, unknown>;
      readonly includeLane?: boolean;
      readonly lanePaused?: boolean;
    } = {}): Record<string, unknown> => {
      const taskVer = opts.taskVer ?? 3;
      const laneUpdatedAt = opts.laneUpdatedAt ?? NOW - 10_000;
      const decide: Record<string, unknown>[] = [];
      if (opts.includeLane !== false) {
        decide.push({
          id: 'blocked:lane:promote',
          revision: 'r1:lane-prom-1',
          kind: 'blocked',
          source: 'flywheel',
          priority: 0,
          blocks_count: 2,
          since_ms: NOW - 120_000,
          age_ms: 120_000,
          title: 'Deploy halted at revision @501',
          summary: 'error: cannot update Cargo.lock because --locked was passed',
          route: '/?view=tasks&tab=pipeline',
          links: {},
          actions: [
            opts.lanePaused
              ? { id: 'resume_train', label: 'Resume', door: 'two_way', method: 'POST', path: '/api/flywheel/control', body: { action: 'resume_train', lane: 'promote' }, primary: true, resolves: false }
              : { id: 'kick_train', label: 'Check for fix', door: 'two_way', method: 'POST', path: '/api/flywheel/control', body: { action: 'kick_train', lane: 'promote' }, primary: true, resolves: false },
            { id: 'open', label: 'Open pipeline', door: 'read', method: 'GET', path: '/?view=tasks&tab=pipeline' },
            { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'blocked:lane:promote' }, requires_input: true },
            { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'blocked:lane:promote', revision: 'r1:lane-prom-1' } },
          ],
          detail: {
            lane: 'promote',
            blocked_culprit_rev: 501,
            paused: Boolean(opts.lanePaused),
            updated_at_ms: laneUpdatedAt,
            ...(opts.kickedAt ? { kick_requested_at_ms: opts.kickedAt } : {}),
            ...(opts.promoteActivePrep ? { active_prep: opts.promoteActivePrep } : {}),
          },
        });
      }
      decide.push({
        id: 'blocked:task:t-own',
        revision: `r1:task-own-v${taskVer}`,
        kind: 'blocked',
        source: 'tasks',
        priority: 1,
        blocks_count: 0,
        since_ms: NOW - 300_000,
        age_ms: 300_000,
        title: 'Use ephemeral port in smoke test',
        summary: 'Awaiting explicit owner sign-off',
        route: '/?view=tasks&task=t-own',
        links: { task_id: 't-own', thread_id: 'msg-origin-1' },
        actions: [
          { id: 'nudge', label: 'Ping lead', door: 'two_way', method: 'POST', path: '/api/tasks/t-own/nudge', body: {}, primary: true, resolves: false },
          { id: 'open', label: 'Open', door: 'read', method: 'GET', path: '/?view=tasks&task=t-own' },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'blocked:task:t-own' }, requires_input: true },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'blocked:task:t-own', revision: `r1:task-own-v${taskVer}` } },
        ],
        detail: {
          task_id: 't-own',
          status: 'blocked',
          stop_reason: 'owner_blocker',
          version: taskVer,
          ...(opts.nudgedAt ? { last_nudged_at_ms: opts.nudgedAt } : {}),
          ...(opts.cooldownUntil ? { nudge_cooldown_until_ms: opts.cooldownUntil } : {}),
        },
      });
      decide.push({
        id: 'blocked:suite:rt-eff',
        revision: 'r1:suite-1',
        kind: 'blocked',
        source: 'flywheel',
        priority: 2,
        blocks_count: 0,
        since_ms: NOW - 60_000,
        age_ms: 60_000,
        title: 'Runtime Efficiency check failed to run',
        summary: 'runner timed out',
        route: '/?view=flywheel&tab=health&focus=rt-eff',
        links: { suite_id: 'rt-eff' },
        actions: [
          { id: 'run', label: 'Re-run', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run', body: { suite_id: 'rt-eff', force: true }, primary: true, resolves: false },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'blocked:suite:rt-eff' }, requires_input: true },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'blocked:suite:rt-eff', revision: 'r1:suite-1' } },
        ],
        detail: { gate: 'triage' },
      });
      return sampleBrief({
        decide_count: decide.length,
        decide,
        next_expiry_ms: opts.cooldownUntil ?? null,
      });
    };

    let serverData = makeBlockedSnap();
    const calls: Array<{ method: string; url: string }> = [];
    let postGate: ReturnType<typeof deferred<Response>> | null = null;
    const client = {
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        const method = (init?.method ?? 'GET').toUpperCase();
        const url = String(input);
        calls.push({ method, url });
        if (method === 'POST' && postGate) return postGate.promise;
        return jsonRes(200, serverData);
      },
    };
    const cache = makeFakeCache();
    const doc = makeFakeDoc();
    const { BRIEF_DECIDE_EVENT } = await import('../mention_mask.ts');
    const badgeCounts: Array<number | null> = [];
    doc.addEventListener(BRIEF_DECIDE_EVENT, (ev) => {
      badgeCounts.push((ev as CustomEvent<{ count: number | null }>).detail.count);
    });
    const toasts: Array<{ title?: string; description?: string; tone?: string }> = [];
    const advances: Array<{ from: string; to: string }> = [];
    const sync = signal({ storeId: 'default', phase: 'live', storeEpoch: 1, authRequired: false });
    const ac = new AbortController();
    let nowVal = NOW;
    const ctl = brief.createBriefController({
      doc,
      client,
      cache: cache as never,
      sync,
      getStoreId: () => sync.peek().storeId,
      getViewer: () => 'owner',
      now: () => nowVal,
      signal: ac.signal,
      notify: (o: { title?: string; description?: string; tone?: string }) => { toasts.push(o); },
      onAdvance: (from: string, to: string) => { advances.push({ from, to }); },
    });

    try {
      await ctl.refresh();
      assert.equal(ctl.projected.peek()?.decide_count, 3);
      badgeCounts.length = 0;

      // 1) Nudge: stays in place at 0 ms, dedups rapid double-tap, settles with Pinged cooldown even as version bumps.
      const taskItem = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:task:t-own')!;
      const nudgeAct = taskItem.actions.find((a: { id: string }) => a.id === 'nudge')!;
      postGate = deferred<Response>();
      const p1 = ctl.runAction(taskItem, nudgeAct);
      const pDup = ctl.runAction(taskItem, nudgeAct);
      assert.equal(await pDup, false, 'rapid double-tap deduplicated while in flight');
      assert.equal(ctl.projected.peek()?.decide_count, 3, 'nudge must NOT hide row or drop decide_count at 0 ms');
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:task:t-own'), true);
      assert.equal(advances.length, 0, 'nudge must NOT auto-advance');
      assert.equal(badgeCounts.length, 0, 'nudge must NOT drop nav badge');
      assert.equal(ctl.getActionState(taskItem, nudgeAct, nowVal).busy, true, '0 ms busy state active');
      assert.equal(ctl.getActionState(taskItem, nudgeAct, nowVal).disabled, true, '0 ms disabled while in flight');

      const cdUntil = NOW + 5 * 60_000;
      serverData = makeBlockedSnap({ taskVer: 4, nudgedAt: NOW, cooldownUntil: cdUntil });
      postGate.resolve(jsonRes(200, { ok: true, nudged: true, cooldown: false, last_nudged_at_ms: NOW, cooldown_until_ms: cdUntil, node_version: 4 }));
      postGate = null;
      assert.equal(await p1, true);
      assert.equal(ctl.projected.peek()?.decide_count, 3, 'card remains visible after nudge refresh');
      const taskAfter = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:task:t-own')!;
      const nudgeAfter = taskAfter.actions.find((a: { id: string }) => a.id === 'nudge')!;
      const cdState = ctl.getActionState(taskAfter, nudgeAfter, nowVal);
      assert.equal(cdState.label, 'Pinged');
      assert.equal(cdState.disabled, true);
      assert.equal(cdState.state, 'cooldown');
      assert.match(toasts.at(-1)?.title ?? '', /Pinged lead/i);

      // Once cooldown expires, Ping lead re-enables cleanly.
      nowVal = cdUntil + 1_000;
      const expState = ctl.getActionState(taskAfter, nudgeAfter, nowVal);
      assert.equal(expState.label, 'Ping lead');
      assert.equal(expState.disabled, false);
      nowVal = NOW;

      // 2) kick_train (non-override): 409 rolls back busy immediately (no Check queued sticks) and triggers refresh.
      const laneItem = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:lane:promote')!;
      const kickAct = laneItem.actions.find((a: { id: string }) => a.id === 'kick_train')!;
      const getsBefore409 = calls.filter((c) => c.method === 'GET').length;
      postGate = deferred<Response>();
      const p409 = ctl.runAction(laneItem, kickAct);
      assert.equal(ctl.getActionState(laneItem, kickAct, nowVal).busy, true);
      postGate.resolve(jsonRes(409, { error: 'promote lane is paused; resume_train before kick_train' }));
      postGate = null;
      assert.equal(await p409, false);
      assert.equal(ctl.getActionState(laneItem, kickAct, nowVal).busy, false);
      assert.equal(ctl.getActionState(laneItem, kickAct, nowVal).state, 'idle');
      assert.equal(toasts.at(-1)?.tone, 'warn');
      await new Promise((r) => setTimeout(r, 10));
      assert.ok(calls.filter((c) => c.method === 'GET').length > getsBefore409, '409 triggers refresh');

      // 3) kick_train 200 OK: stays in place with Check queued, then removes naturally if server clears it on refresh.
      postGate = deferred<Response>();
      const pKick = ctl.runAction(laneItem, kickAct);
      assert.equal(ctl.projected.peek()?.decide_count, 3, 'kick_train keeps row visible at 0 ms');
      assert.equal(advances.length, 0);
      serverData = makeBlockedSnap({ taskVer: 4, nudgedAt: NOW, cooldownUntil: cdUntil, kickedAt: NOW, laneUpdatedAt: NOW });
      postGate.resolve(jsonRes(200, { ok: true, kick_requested_at_ms: NOW }));
      postGate = null;
      assert.equal(await pKick, true);
      const laneAfter = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:lane:promote')!;
      const kickAfter = laneAfter.actions.find((a: { id: string }) => a.id === 'kick_train')!;
      assert.equal(ctl.getActionState(laneAfter, kickAfter, nowVal).label, 'Check queued');
      assert.equal(ctl.getActionState(laneAfter, kickAfter, nowVal).state, 'queued');

      // Active prep -> Checking…
      serverData = makeBlockedSnap({ taskVer: 4, nudgedAt: NOW, cooldownUntil: cdUntil, kickedAt: NOW, laneUpdatedAt: NOW, promoteActivePrep: { batch_id: 7 } });
      await ctl.refresh({ invalidate: true });
      const lanePrep = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:lane:promote')!;
      assert.equal(ctl.getActionState(lanePrep, lanePrep.actions[0]!, nowVal).label, 'Checking\u2026');

      // If kick_train actually clears the lane on refresh, item disappears naturally.
      serverData = makeBlockedSnap({ taskVer: 4, nudgedAt: NOW, cooldownUntil: cdUntil, includeLane: false });
      await ctl.refresh({ invalidate: true });
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:lane:promote'), false);

      // 4) Health run: stays in place with session queued fallback; 500 & offline roll back cleanly.
      const suiteItem = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:suite:rt-eff')!;
      const runAct = suiteItem.actions.find((a: { id: string }) => a.id === 'run')!;
      postGate = deferred<Response>();
      const p500 = ctl.runAction(suiteItem, runAct);
      postGate.resolve(jsonRes(500, { error: 'runner crashed' }));
      postGate = null;
      assert.equal(await p500, false);
      assert.equal(ctl.getActionState(suiteItem, runAct, nowVal).state, 'idle');

      sync.value = { ...sync.peek(), phase: 'offline' };
      assert.equal(await ctl.runAction(suiteItem, runAct), false);
      assert.equal(ctl.getActionState(suiteItem, runAct, nowVal).state, 'idle');
      sync.value = { ...sync.peek(), phase: 'live' };

      postGate = deferred<Response>();
      const pRun = ctl.runAction(suiteItem, runAct);
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:suite:rt-eff'), true);
      postGate.resolve(jsonRes(200, { ok: true }));
      postGate = null;
      assert.equal(await pRun, true);
      assert.equal(ctl.getActionState(suiteItem, runAct, nowVal).state, 'queued');
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:suite:rt-eff'), true);

      // 5) Paused+culprit resume_train (resolves: false) also stays in place.
      serverData = makeBlockedSnap({ lanePaused: true });
      await ctl.refresh({ invalidate: true });
      const pausedLane = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:lane:promote')!;
      const resumeAct = pausedLane.actions.find((a: { id: string }) => a.id === 'resume_train')!;
      postGate = deferred<Response>();
      const pRes = ctl.runAction(pausedLane, resumeAct);
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:lane:promote'), true, 'paused+halted resume_train keeps card visible at 0 ms');
      assert.equal(advances.length, 0);
      serverData = makeBlockedSnap({ lanePaused: false });
      postGate.resolve(jsonRes(200, { ok: true }));
      postGate = null;
      assert.equal(await pRes, true);
      assert.equal(ctl.projected.peek()?.decide.some((d: { id: string }) => d.id === 'blocked:lane:promote'), true);

      // 6) Leaving Brief mid-action (setActive(false)) keeps the nav count: nothing else supplies it,
      //    and Store deltas go on refreshing it in the background.
      serverData = makeBlockedSnap({ taskVer: 5 });
      await ctl.refresh({ invalidate: true });
      badgeCounts.length = 0;
      const leaveTask = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:task:t-own')!;
      const leaveNudge = leaveTask.actions.find((a: { id: string }) => a.id === 'nudge')!;
      postGate = deferred<Response>();
      const pLeaveOk = ctl.runAction(leaveTask, leaveNudge);
      ctl.setActive(false);
      assert.deepEqual(badgeCounts, [], 'badge stays held while non-resolving nudge is still in flight');
      serverData = makeBlockedSnap({ taskVer: 6, nudgedAt: NOW, cooldownUntil: cdUntil });
      postGate.resolve(jsonRes(200, { ok: true, nudged: true, last_nudged_at_ms: NOW, cooldown_until_ms: cdUntil, node_version: 6 }));
      postGate = null;
      assert.equal(await pLeaveOk, true);
      assert.equal(ctl.projected.peek()?.decide_count, 3);
      assert.deepEqual(badgeCounts, [], 'nudge 200 keeps the count after leaving Brief');

      ctl.setActive(true);
      assert.deepEqual(badgeCounts, [], 're-entering Brief does not flicker the nav badge');
      badgeCounts.length = 0;
      const leaveLane = ctl.projected.peek()!.decide.find((d: { id: string }) => d.id === 'blocked:lane:promote')!;
      const leaveKick = leaveLane.actions.find((a: { id: string }) => a.id === 'kick_train')!;
      postGate = deferred<Response>();
      const pLeaveErr = ctl.runAction(leaveLane, leaveKick);
      ctl.setActive(false);
      assert.deepEqual(badgeCounts, [], 'badge stays held while non-resolving kick_train is still in flight');
      postGate.resolve(jsonRes(500, { error: 'kick failed' }));
      postGate = null;
      assert.equal(await pLeaveErr, false);
      assert.equal(ctl.getActionState(leaveLane, leaveKick, nowVal).state, 'idle');
      assert.deepEqual(badgeCounts, [], 'kick_train error keeps the count after leaving Brief');
    } finally {
      ac.abort();
    }
  });

  it('S0: orders Brief drawer owner-thread feed newest-first and removes desktop 1-line clamp in decision_card.css', async () => {
    const detail = await import('../dist/brief_detail.js');

    const replies = Array.from({ length: 14 }, (_, idx) => ({
      id: `m-${idx + 1}`,
      owner: idx % 2 === 0 ? 'human:owner' : 'agent:lead',
      body: { body: `Reply #${idx + 1}`, created_at: 1_000 + (idx + 1) * 100 },
    }));
    const parsed = detail.parseBriefThreadFeed({
      root: { id: 'msg-owner-root', owner: 'human:owner', body: { body: 'Owner root ask', created_at: 1_000 } },
      replies: [{ id: 'msg-owner-root', owner: 'human:owner', body: { body: 'Owner root ask', created_at: 1_000 } }, ...replies],
    });
    assert.equal(parsed.length, 12);
    assert.equal(parsed[0]?.id, 'm-14', 'newest reply appears first');
    assert.equal(parsed[1]?.id, 'm-13');
    assert.equal(parsed[11]?.id, 'm-3');

    const shortParsed = detail.parseBriefThreadFeed({
      root: { id: 'msg-owner-root', owner: 'human:owner', body: { body: 'Root ask', created_at: 1_000 } },
      replies: [
        { id: 'm-1', owner: 'agent:lead', body: { body: 'Options A/B/C', created_at: 1_100 } },
        { id: 'm-2', owner: 'human:owner', body: { body: 'Go with recommended', created_at: 1_200 } },
      ],
    });
    assert.deepEqual(shortParsed.map((m: { id: string }) => m.id), ['m-2', 'm-1', 'msg-owner-root']);

    const { readFileSync } = await import('node:fs');
    const dcCss = readFileSync(resolve(import.meta.dirname, '../../../../clients/web/components/decision_card.css'), 'utf8');
    assert.doesNotMatch(dcCss, /-webkit-line-clamp:\s*1\b/, 'desktop 1-line clamp must be removed');
    assert.match(dcCss, /@container \(max-inline-size:\s*36rem\)[\s\S]*?-webkit-line-clamp:\s*2\b/);
    assert.match(dcCss, /@media \(max-width:\s*768px\)[\s\S]*?-webkit-line-clamp:\s*2\b/);
  });

  it('14. S3: deletes Hide from Brief only / Accept default / overlay delta, keeps ask_question non-resolving, and tracks canonical decision + answered Ping lead cooldown', async () => {
    const brief = await import('../brief.ts');
    const detail = await import('../brief_detail.ts');
    const dc = await import('../../../../clients/web/components/decision_card.ts');

    for (const file of ['brief.ts', 'brief_detail.ts']) {
      const src = readFileSync(resolve(SWARM_UI, file), 'utf8');
      assert.doesNotMatch(src, /Hide from Brief only|Hidden from Brief|undismiss|Accept default|optPrimaryLabel|swarm\\\.brief\\\./, `${file} must drop retired copy/overlay`);
    }

    assert.equal(brief.isBriefDelta({ kind: 'delta', ops: [{ kind: 'put_node', node: { id: 'state:human:owner:swarm.brief.abc' }, tags: [] }] } as never), false);
    assert.equal(brief.isBriefDelta({ kind: 'delta', ops: [{ kind: 'emit_event', eventKind: 'decision.clarified' }] } as never), true);
    assert.equal(brief.briefActionResolves({ id: 'ask_question', label: 'Ask a question', door: 'two_way', method: 'POST', path: '/api/inbox/inb-1/respond' }), false);

    const baseDec = (sampleBrief()['decide'] as Array<Record<string, unknown>>)[1]!;
    const mkCanon = (status: 'open' | 'clarifying', clarifications: unknown[] = []) => ({
      decision_id: 'inb-s3',
      decision_status: status,
      headline: 'Canonical full-context headline',
      context: 'Plain-English context.',
      options: [{ id: 'opt-1', label: 'Adopt canonical snooze across Brief, Inbox, and Tasks right now', summary: 'One clock.', door: 'two_way' as const }],
      recommended_option_id: 'opt-1',
      clarifications,
    });
    const openItem = { ...baseDec, id: 'decision:inbox:inb-s3', decision: mkCanon('open') };
    const clarItem = {
      ...openItem,
      decision: mkCanon('clarifying', [{ id: 'q-1', question: 'Any migration?', asked_by: 'human:owner', asked_at_ms: NOW }]),
    };
    assert.equal(detail.resolveBriefCard(openItem as never).title, 'Canonical full-context headline');
    const sOpen = sampleBrief({ decide_count: 1, decide: [openItem] });
    const sClar = sampleBrief({ decide_count: 1, decide: [clarItem] });
    assert.notEqual(
      detail.resolveDetailKey(sOpen as never, 'decision:inbox:inb-s3'),
      detail.resolveDetailKey(sClar as never, 'decision:inbox:inb-s3'),
      'detailKey must change when canonical decision enters clarifying',
    );

    // Controller keeps ask_question row visible at 0 ms and preserves answered Ping lead cooldown across refresh.
    const answeredRow = {
      id: 'inb-ans-1',
      decision_status: 'answered' as const,
      headline: 'Roll out S3',
      chosen_option_id: 'opt-1',
      chosen_option_label: 'Adopt canonical snooze across Brief, Inbox, and Tasks right now',
      answered_at_ms: NOW - 20 * 60_000,
      agent_waiting_sla_exceeded: true,
      route: '/?view=tasks&task=t-ans-1',
      links: { task_id: 't-ans-1' },
    };
    let snap: Record<string, unknown> = sampleBrief({ decide_count: 1, decide: [openItem], answered: [answeredRow] });
    delete snap['dismissed_count'];
    delete snap['state_version'];
    assert.ok(brief.parseBriefResponse(snap), 'parseBriefResponse accepts snapshots without retired state_version/dismissed_count');

    const posts: Array<{ url: string; body: unknown }> = [];
    const origFetch = globalThis.fetch;
    const ac = new AbortController();
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if ((init?.method ?? 'GET').toUpperCase() === 'POST') {
        const body = init?.body ? JSON.parse(String(init.body)) : {};
        posts.push({ url, body });
        if (url.includes('/api/inbox/inb-s3/respond')) {
          snap = { ...snap, head_seq: 43, decide: [clarItem] };
          return jsonRes(200, { ok: true, decision_status: 'clarifying' });
        }
        if (url.includes('/api/tasks/t-ans-1/nudge')) {
          snap = { ...snap, head_seq: 44 };
          return jsonRes(200, { ok: true, nudged: true, cooldown_until_ms: NOW + 300_000 });
        }
      }
      return jsonRes(200, snap);
    }) as typeof fetch;
    try {
      const ctl = brief.createBriefController({
        doc: { addEventListener() {}, removeEventListener() {} } as unknown as Document,
        signal: ac.signal,
        cache: null,
        now: () => NOW,
        notify: () => {},
      });
      await ctl.refresh();
      const askSpec = dc.buildCanonicalDecisionAction(mkCanon('open') as never, { kind: 'ask_question', question: 'Any migration?' }, 3);
      const askP = ctl.runAction(openItem as never, askSpec);
      assert.equal(ctl.projected.peek()!.decide_count, 1, 'ask_question must not optimistically hide card');
      assert.equal(await askP, true);
      assert.equal(ctl.projected.peek()!.decide[0]!.decision?.decision_status, 'clarifying');
      assert.deepEqual(posts[0]?.body, { action: 'ask_question', question: 'Any migration?', expected_version: 3 });

      const ansStub = { id: answeredRow.id, revision: 'ans', title: answeredRow.headline, summary: '', detail: {} };
      const pingSpec = dc.buildAnsweredPingAction(answeredRow);
      assert.equal(await ctl.runAction(ansStub as never, pingSpec), true);
      const st = ctl.getActionState(ansStub as never, pingSpec, NOW + 1_000);
      assert.equal(st.label, 'Pinged');
      assert.equal(st.disabled, true);
    } finally {
      ac.abort();
      globalThis.fetch = origFetch;
    }
  });

  it('15. S4b: delegates non-decision task items to WorkDrawer, rejects traversal IDs, and drops duplicate task <dl> rows', async () => {
    const detail = await import('../brief_detail.ts');
    interface DlNode {
      tag: string; className: string; dataset: Record<string, string>; hidden: boolean;
      children: DlNode[]; textContent: string;
      appendChild(c: DlNode): DlNode; append(...cs: DlNode[]): void;
    }
    const mkNode = (tag: string): DlNode => ({
      tag, className: '', dataset: {}, hidden: false, children: [], textContent: '',
      appendChild(c) { this.children.push(c); return c; },
      append(...cs) { this.children.push(...cs); },
    });
    const dlDoc = { createElement: (tag: string) => mkNode(tag) } as unknown as Document;
    const mkItem = (over: Record<string, unknown>) => ({
      id: 'blocked:task:task-42', kind: 'blocked', source: 'tasks', revision: 'r1',
      priority: 1, blocks_count: 0, since_ms: NOW - 1_000, age_ms: 1_000,
      title: 'Blocked task', summary: 'Waiting on upstream.', route: '/?view=tasks&task=task-42',
      links: { task_id: 'task-42' }, actions: [],
      detail: { blocked_reason: 'Waiting on upstream.', parked_reason: 'same', decision: { question: 'Pick one?' } },
      ...over,
    }) as never;

    assert.equal(detail.isBriefTaskOnlyItem(mkItem({})), true);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ id: 'review:task:task-9', kind: 'review', source: 'tasks', links: { task_id: 'task-9' } })), true);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ id: 'blocked:task:task-7', source: 'swarm', links: { task_id: 'task-7' } })), true);
    // Rejects traversal, empty, non-task kinds, and canonical decisions.
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ links: { task_id: '../etc/passwd' } })), false);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ links: { task_id: '' } })), false);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ id: 'decision:task:task-42', kind: 'decision' })), false);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ id: 'approval:1', kind: 'approval', source: 'swarm' })), false);
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ id: 'triage:1', kind: 'triage', source: 'flywheel' })), false);
    const canon = {
      decision_id: 'inb-1', decision_status: 'open', headline: 'Pick mode', context: 'Ctx',
      evidence: [], options: [{ id: 'a', label: 'A', summary: '', tradeoff: '', what_happens_next: '', door: 'two_way' }],
      clarifications: [],
    };
    assert.equal(detail.isBriefTaskOnlyItem(mkItem({ decision: canon })), false);

    // Duplicate task-detail <dl> suppressed for task-only, canonical-decision, and task-linked decision items.
    assert.equal((detail.buildDecideDl(dlDoc, mkItem({})) as unknown as DlNode).children.length, 0);
    assert.equal((detail.buildDecideDl(dlDoc, mkItem({ id: 'decision:inbox:inb-1', kind: 'decision', decision: canon, detail: { inbox: { requester: 'lead' } } })) as unknown as DlNode).children.length, 0);
    assert.equal((detail.buildDecideDl(dlDoc, mkItem({ id: 'decision:task:task-42', kind: 'decision' })) as unknown as DlNode).children.length, 0);
    // Approvals retain their command/tool <dl> even when linked to a task.
    const appDl = detail.buildDecideDl(dlDoc, mkItem({
      id: 'approval:1', kind: 'approval', source: 'swarm', detail: { tool: 'shell', command: 'echo hi' },
    })) as unknown as DlNode;
    assert.ok(appDl.children.length >= 4, 'approval detail <dl> preserved');
  });

  it('16. renders direct-store Brief payloads (blocked/waiting tasks, triage, decision:v1 inbox, empty state) and guards missing links/detail/route', async () => {
    const brief = await import('../brief.ts');
    const detail = await import('../brief_detail.ts');
    const dc = await import('../../../../clients/web/components/decision_card.ts');

    // Defensive guards on malformed/legacy cached items with missing links/detail or non-string route.
    assert.equal(brief.parseBriefRoute(undefined as unknown as string), null);
    assert.equal(brief.parseBriefRoute({ kind: 'reply', path: '/api/reply' } as unknown as string), null);
    const sparse = {
      id: 'triage:legacy', revision: '1', kind: 'triage', source: 'flywheel',
      priority: 2, title: 'Sparse item', summary: 'No links or detail', actions: [],
    } as unknown as import('../brief.ts').BriefDecideItem;
    assert.equal(detail.resolveBriefCard(sparse).title, 'Sparse item');
    assert.equal(detail.isBriefTaskOnlyItem(sparse), false);
    assert.equal(typeof detail.resolveDetailKey(sampleBrief({ decide: [sparse] }) as never, 'triage:legacy'), 'string');
    assert.equal(brief.buildBriefReplyRequest(sparse, 'Ping').path, '/api/reply');

    // Minimal DOM shim supporting createSwarmBriefFactory & createSwarmBriefDetailFactory.
    class DomNode {
      nodeType: number;
      nodeValue: string | null = null;
      parentNode: DomEl | null = null;
      constructor(t: number) { this.nodeType = t; }
      get parentElement(): DomEl | null { return this.parentNode; }
      remove(): void {
        if (!this.parentNode) return;
        const i = this.parentNode.childNodes.indexOf(this);
        if (i >= 0) this.parentNode.childNodes.splice(i, 1);
        this.parentNode = null;
      }
    }
    class DomEl extends DomNode {
      tagName: string;
      ownerDocument: Document;
      id = '';
      className = '';
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      styleMap = new Map<string, string>();
      style = {
        cssText: '',
        transform: '',
        getPropertyValue: (k: string) => this.styleMap.get(k) ?? '',
        setProperty: (k: string, v: string) => { this.styleMap.set(k, v); },
        removeProperty: (k: string) => { this.styleMap.delete(k); },
      };
      childNodes: DomNode[] = [];
      hidden = false;
      disabled = false;
      open = false;
      isConnected = true;
      clientWidth = 0;
      clientHeight = 0;
      scrollTop = 0;
      title = '';
      description = '';
      kind = '';
      icon = '';
      name = '';
      size = '';
      tone = '';
      variant = '';
      type = '';
      value = '';
      placeholder = '';
      src = '';
      href = '';
      target = '';
      rel = '';
      placement = '';
      trigger = '';
      anchor: unknown = null;
      items: unknown[] = [];
      iconOnly = false;
      onRefresh: unknown = null;
      et = new EventTarget();
      constructor(tag: string, doc: Document) {
        super(1);
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      get children(): DomEl[] { return this.childNodes.filter((n): n is DomEl => n.nodeType === 1); }
      get firstChild(): DomNode | null { return this.childNodes[0] ?? null; }
      get lastElementChild(): DomEl | null { const cs = this.children; return cs[cs.length - 1] ?? null; }
      get textContent(): string {
        return this.childNodes.map((n) => (n.nodeType === 3 ? (n.nodeValue ?? '') : (n as DomEl).textContent)).join('');
      }
      set textContent(v: string) {
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = [];
        if (v) { const t = new DomNode(3); t.nodeValue = v; t.parentNode = this; this.childNodes.push(t); }
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      toggleAttribute(k: string, force?: boolean): boolean {
        const on = force === undefined ? !this.attrs.has(k) : force;
        if (on) this.attrs.set(k, ''); else this.attrs.delete(k);
        return on;
      }
      appendChild<T extends DomNode>(c: T): T { c.remove(); c.parentNode = this; this.childNodes.push(c); return c; }
      append(...cs: Array<DomNode | string>): void {
        for (const c of cs) {
          if (typeof c === 'string') { const t = new DomNode(3); t.nodeValue = c; this.appendChild(t); }
          else this.appendChild(c);
        }
      }
      insertBefore<T extends DomNode>(c: T, ref: DomNode | null): T {
        c.remove();
        c.parentNode = this;
        const i = ref ? this.childNodes.indexOf(ref) : -1;
        if (i >= 0) this.childNodes.splice(i, 0, c);
        else this.childNodes.push(c);
        return c;
      }
      replaceChildren(...cs: Array<DomNode | string>): void {
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = [];
        this.append(...cs);
      }
      contains(other: unknown): boolean {
        let cur = other as DomNode | null;
        while (cur) { if (cur === this) return true; cur = cur.parentNode; }
        return false;
      }
      closest(): null { return null; }
      querySelector(): null { return null; }
      querySelectorAll(): DomEl[] { return []; }
      focus(): void {}
      blur(): void {}
      show(a: unknown): void { this.open = true; this.anchor = a; }
      hide(): void { this.open = false; }
      addEventListener(t: string, fn: EventListenerOrEventListenerObject, o?: AddEventListenerOptions): void { this.et.addEventListener(t, fn, o); }
      removeEventListener(t: string, fn: EventListenerOrEventListenerObject): void { this.et.removeEventListener(t, fn); }
      dispatchEvent(ev: Event): boolean { return this.et.dispatchEvent(ev); }
    }
    const mkDomDoc = () => {
      const et = new EventTarget();
      const doc = {
        defaultView: null,
        activeElement: null,
        adoptedStyleSheets: [],
        createElement: (tag: string) => new DomEl(tag, doc),
        createTextNode: (v: string) => { const t = new DomNode(3); t.nodeValue = v; return t; },
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener: et.addEventListener.bind(et),
        removeEventListener: et.removeEventListener.bind(et),
        dispatchEvent: et.dispatchEvent.bind(et),
      } as unknown as Document;
      const body = new DomEl('body', doc);
      const head = new DomEl('head', doc);
      (doc as unknown as Record<string, unknown>)['body'] = body;
      (doc as unknown as Record<string, unknown>)['head'] = head;
      return doc;
    };
    const findAll = (root: DomEl, pred: (e: DomEl) => boolean): DomEl[] => {
      const out: DomEl[] = [];
      const walk = (e: DomEl): void => { if (pred(e)) out.push(e); for (const c of e.children) walk(c); };
      walk(root);
      return out;
    };
    const findPart = (root: DomEl, part: string): DomEl | undefined => findAll(root, (e) => e.dataset['part'] === part)[0];

    const doc = mkDomDoc();
    assert.equal((detail.buildDecideDl(doc, sparse) as unknown as DomEl).children.length, 0);

    let mode: 'populated' | 'empty' = 'populated';
    const seenQueries: Array<Record<string, unknown>> = [];
    const dsClient = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:owner', briefSources: ['chat_tasks', 'all_tasks', 'flywheel', 'inbox'] },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p.endsWith('/api/v1/read')) return jsonRes(200, { result: { Node: null } });
        if (p.endsWith('/api/v1/query')) {
          const q = body['query'] as Record<string, unknown>;
          seenQueries.push(body);
          if (mode === 'empty') return jsonRes(200, { result: { items: [], exhausted: true } });
          if (q['tag'] === 'task') {
            return jsonRes(200, {
              result: {
                items: [
                  { node: { id: 'task-w', owner: 'agent:lead', tags: ['task', 'waiting:human:owner'], body: { title: 'Confirm rollout', description: 'Ready for sign-off', status: 'in_progress', priority: 1, thread_id: 'th-w', updated_at_ms: NOW - 60_000 }, version: 1, updated_at: NOW - 60_000 }, out_edges: [] },
                  { node: { id: 'task-b', owner: 'agent:lead', tags: ['task', 'status:blocked'], body: { title: 'Unblock build', blocked_reason: 'Missing token', status: 'blocked', priority: 1, updated_at_ms: NOW - 120_000 }, version: 1, updated_at: NOW - 120_000 }, out_edges: [] },
                  { node: { id: 'task-a', owner: 'agent:worker', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Ship retry backoff', active_form: 'Running tests', status: 'in_progress', priority: 1, created_by: 'human:owner', thread_id: 'th-a', channel: 'main', updated_at_ms: NOW - 45_000 }, version: 1, updated_at: NOW - 45_000 }, out_edges: [] },
                ],
                exhausted: true,
              },
            });
          }
          if (q['tag'] === 'triage:pending') {
            return jsonRes(200, {
              result: {
                items: [
                  { node: { id: 'bind-1', owner: 'agent:fw', tags: ['triage:pending'], body: { status: 'pending', source: 'flywheel', title: 'Review flaky suite', summary: 'Failed once', updated_at_ms: NOW - 180_000 }, version: 1, updated_at: NOW - 180_000 }, out_edges: [] },
                ],
                exhausted: true,
              },
            });
          }
          if (q['tag'] === 'inbox') {
            return jsonRes(200, {
              result: {
                items: [{
                  node: {
                    id: 'inb-1',
                    owner: 'agent:lead',
                    tags: ['inbox', 'status:pending', 'decision:v1'],
                    body: {
                      inbox_kind: 'decision_request',
                      status: 'pending',
                      decision_status: 'open',
                      requested_by: 'agent:lead',
                      thread_id: 'th-inb-1',
                      created_at: NOW - 30_000,
                      decision_packet: {
                        headline: 'Choose rollout window',
                        context: 'Pick morning or evening.',
                        options: [{ id: 'am', label: 'Morning', summary: 'Low traffic.', door: 'two_way' }],
                        recommended_option_id: 'am',
                      },
                    },
                    version: 2,
                    updated_at: NOW - 30_000,
                  },
                  out_edges: [],
                }],
                exhausted: true,
              },
            });
          }
        }
        return jsonRes(404, { error: `unexpected ${p}` });
      },
    };

    const ac = new AbortController();
    const root = new DomEl('div', doc);
    const detailRoot = new DomEl('div', doc);
    const paramSubs = new Set<(v: Record<string, unknown>) => void>();
    const paramsObj = {
      value: { view: 'brief', item: '' } as Record<string, unknown>,
      subscribe: (fn: (v: Record<string, unknown>) => void) => { paramSubs.add(fn); return () => { paramSubs.delete(fn); }; },
    };
    const ctx = {
      signal: ac.signal,
      params: paramsObj,
      state: { sync: signal({ storeId: 's1', phase: 'live', storeEpoch: 1 }) },
      dispatch: async () => ({ ok: true }),
    } as unknown as import('@imp/core/widgets.js').WidgetContext;

    const origErr = console.error;
    const errors: unknown[] = [];
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    g['__impBootPlugins'] = { enabled: ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] };
    console.error = (...args: unknown[]) => { errors.push(args); };
    try {
      brief.createSwarmBriefFactory({ client: dsClient, cache: null, now: () => NOW, notify: () => {} })(root as unknown as HTMLElement, ctx);
      await detail.createSwarmBriefDetailFactory({ client: dsClient, cache: null, now: () => NOW, notify: () => {} })(detailRoot as unknown as HTMLElement, ctx);
      const ctl = brief.getBriefController(doc)!;
      for (let i = 0; i < 40 && !ctl.projected.peek() && !ctl.error.peek(); i++) await new Promise((r) => setTimeout(r, 5));

      assert.equal(errors.length, 0, `unexpected render errors: ${String(errors[0])}`);
      assert.equal(ctl.error.peek(), '');
      const snap = ctl.projected.peek()!;
      assert.ok(snap);
      assert.equal(snap.decide_count, 4);
      const taskQ = seenQueries.find((b) => (b['query'] as Record<string, unknown>)['tag'] === 'task')!;
      assert.deepEqual((taskQ['query'] as Record<string, unknown>)['exclusion'], {
        exclude_tags: ['status:done', 'status:archived', 'status:cancelled'],
      });

      const wrap = root.children[0]!;
      assert.equal(wrap.dataset['loadState'], 'content');
      assert.equal(findPart(root, 'waiting-section')?.hidden, false);
      assert.equal(findPart(root, 'waiting-section')?.title, 'Needs you (4)');
      assert.equal(findPart(root, 'active-section')?.hidden, false);
      assert.equal(findPart(root, 'active-section')?.title, 'Active (1)');
      assert.equal(findPart(root, 'attention-section'), undefined);
      assert.equal(findPart(root, 'brief-summary')?.textContent, '4 need you \u00b7 1 active');
      assert.equal(findPart(root, 'zero-state')?.hidden, true);
      const cards = findAll(root, (e) => e.tagName === 'IMP-DECISION-CARD');
      assert.equal(cards.length, 4);
      const canonCard = cards.find((c) => c.dataset['canonical'] === 'true');
      assert.ok(canonCard, 'decision:v1 inbox item renders canonical decision card');
      assert.ok(canonCard.textContent.includes('Choose rollout window'));
      assert.equal(dc.isCanonicalDecision(snap.decide.find((d) => d.links.inbox_id === 'inb-1')?.decision), true);
      assert.deepEqual(brief.parseBriefRoute('/?view=tasks&task=task-w', snap.plugins)?.view, 'tasks');
      assert.deepEqual(brief.parseBriefRoute('/?view=chat&thread=th-inb-1', snap.plugins)?.view, 'chat');
      assert.deepEqual(brief.parseBriefRoute('/?view=flywheel', snap.plugins)?.view, 'flywheel');

      // Select canonical inbox item in brief_detail without throwing.
      paramsObj.value = { view: 'brief', item: 'decision:inbox:inb-1' };
      for (const fn of paramSubs) fn(paramsObj.value);
      assert.equal(findPart(detailRoot, 'detail-body')?.hidden, false);
      assert.equal(findPart(detailRoot, 'detail-title')?.textContent, 'Choose rollout window');

      // Empty decide: [] + active: [] renders the clean zero-state card (never blank).
      mode = 'empty';
      await ctl.refresh({ invalidate: true });
      assert.equal(wrap.dataset['loadState'], 'empty');
      assert.equal(findPart(root, 'waiting-section')?.hidden, true);
      assert.equal(findPart(root, 'active-section')?.hidden, true);
      const zero = findPart(root, 'zero-state')!;
      assert.equal(zero.hidden, false);
      assert.equal(zero.title, 'Nothing needs you');
      assert.equal(zero.description, 'All decisions and active work are clear.');
      assert.equal(errors.length, 0);
    } finally {
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
      console.error = origErr;
      ac.abort();
    }
  });

  it('17. task-7493: flywheel defaults disabled, Sources control persists via state.local(persisted), and #active filters Active rows', async () => {
    const brief = await import('../brief.ts');
    const briefSrc = await import('../brief_sources.ts');
    const { signal } = await import('../../../../clients/web/core/reactive.ts');

    // packages/flywheel/plugin.toml sets default_enabled = false at top level AND on [[groups]] name = "flywheel".
    const fwToml = readFileSync(resolve(REPO_ROOT, 'packages/flywheel/plugin.toml'), 'utf8');
    assert.match(fwToml, /^default_enabled\s*=\s*false$/m);
    assert.match(fwToml, /\[\[groups\]\]\nname = "flywheel"\nscope = "agent"\nkind = "capability"\ndefault_enabled = false/);
    assert.equal(brief.BRIEF_WAITING_LABEL, 'Needs you');
    assert.equal(brief.BRIEF_ACTIVE_LABEL, 'Active');
    assert.equal(brief.BRIEF_EMPTY_TITLE, 'Nothing needs you');

    // Fresh default: flywheel & cos off, only Chat listed and enabled; registered source stays OFF even if enabled: true passed.
    const g = globalThis as Record<string, unknown>;
    const hadBoot = Object.hasOwn(g, '__impBootPlugins');
    const prevBoot = g['__impBootPlugins'];
    delete g['__impBootPlugins'];
    const unregSlack = briefSrc.registerBriefSource('slack', { label: 'Slack', description: 'Slack threads', enabled: true });
    const unregGated = briefSrc.registerBriefSource('fw_extra', { label: 'FW Extra', plugin: 'flywheel' });
    try {
      assert.equal(briefSrc.readBriefPlugins().flywheel, false);
      assert.deepEqual([...briefSrc.resolveBriefSources()], ['chat_tasks']);
      assert.deepEqual([...briefSrc.resolveBriefSources(['chat_tasks', 'flywheel', 'fw_extra'])], ['chat_tasks']);
      assert.deepEqual([...briefSrc.resolveBriefSources([])], []);
      assert.deepEqual([...briefSrc.resolveBriefSources(['none'])], []);
      assert.equal(briefSrc.withBriefSources('/api/brief', null), '/api/brief');
      assert.equal(briefSrc.withBriefSources('/api/brief', []), '/api/brief?sources=none');
      assert.equal(briefSrc.withBriefSources('/api/brief?store_id=s1', ['slack', 'chat_tasks']), '/api/brief?store_id=s1&sources=chat_tasks,slack');

      const listed = briefSrc.listBriefSources(briefSrc.resolveBriefSources());
      assert.deepEqual(listed.map((d) => [d.id, d.label, d.enabled]), [
        ['chat_tasks', 'Chat', true],
        ['slack', 'Slack', false],
      ]);

      // Enabling flywheel package exposes it in Sources, still strictly OFF until opted in.
      g['__impBootPlugins'] = { enabled: ['swarm', 'tasks', 'flywheel'] };
      assert.deepEqual([...briefSrc.resolveBriefSources()], ['chat_tasks']);
      assert.deepEqual(
        briefSrc.listBriefSources(briefSrc.resolveBriefSources()).map((d) => [d.id, d.enabled]),
        [['chat_tasks', true], ['flywheel', false], ['slack', false], ['fw_extra', false]],
      );
      assert.deepEqual([...briefSrc.resolveBriefSources(['chat_tasks', 'flywheel'])].sort(), ['chat_tasks', 'flywheel']);
    } finally {
      unregSlack();
      unregGated();
      if (hadBoot) g['__impBootPlugins'] = prevBoot;
      else delete g['__impBootPlugins'];
    }

    // Per-store persistence via state.local('persisted', 'swarm.brief.sources', null) + proto-key safety.
    const persisted = signal<unknown>(JSON.parse('{"v":1,"s":{"__proto__":["bad"],"s1":["slack","chat_tasks","INVALID ID"]}}'));
    const syncSig = signal({ storeId: 's1' });
    const seen: Array<[readonly string[] | null, boolean]> = [];
    const ac = new AbortController();
    const save = briefSrc.bindBriefSourcesPref(
      { sync: syncSig, local: (_scope: string, key: string) => { assert.equal(key, briefSrc.BRIEF_SOURCES_STORAGE_KEY); return persisted; } },
      () => syncSig.peek().storeId,
      (next, init) => seen.push([next, init]),
      ac.signal,
    );
    assert.deepEqual(seen, [[['chat_tasks', 'slack'], true]]);
    save([]);
    assert.deepEqual(seen.at(-1), [[], false]);
    assert.deepEqual(persisted.peek(), { v: 1, s: { s1: [] } });
    syncSig.value = { storeId: 's2' };
    assert.deepEqual(seen.at(-1), [null, false]);
    ac.abort();

    // #active search filter & zero-state copy when all sources are off.
    const snap = brief.parseBriefResponse(sampleBrief({
      active: [{
        id: 'task-act-1', title: 'Sync backoff', status: 'in_progress', status_label: 'In progress',
        tone: 'accent', source: 'chat_tasks', priority: 1, updated_at_ms: NOW - 1000,
        route: '/?view=chat&thread=msg-9&channel=main', note: 'Running stress suite', channel: 'main',
      }],
    }))!;
    const fvAct = brief.filterBriefView(snap, '#active');
    assert.equal(fvAct.decide.length, 0);
    assert.deepEqual(fvAct.active.map((a) => a.id), ['task-act-1']);
    assert.equal(fvAct.totalMatches, 1);
    assert.equal(briefSrc.formatBriefZeroDesc(0, 2), 'All sources are off. Open Sources to choose what appears in Brief.');
  });
});
