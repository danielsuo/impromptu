// Unit, Direct-Store API, SSE, validation, and structural tests for packages/automations/ui
// (`automations.automations`, `/?view=automations`, `automations.automations.open`).
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const CRON_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(CRON_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [idx, model, api, drawerMod, appMod] = await Promise.all([
  import('../index.ts'),
  import('../automations_model.ts'),
  import('../automations_api.ts'),
  import('../automations_drawer.ts'),
  import('../automations_app.ts'),
]);

import type { RawStoreNode } from '../automations_model.ts';

const NOW = 1_767_200_000_000;

const ALLOWED_BODY_KEYS = new Set([
  'id',
  'title',
  'enabled',
  'source',
  'when',
  'do',
  'guardrails',
  'allowed_tools',
  'timeout_s',
  'budget',
  'next_check_at_ms',
  'consecutive_failures',
  'created_at_ms',
  'updated_at_ms',
]);

function makeRawRule(overrides: Partial<RawStoreNode> & { body?: Record<string, unknown> } = {}): RawStoreNode {
  const body = {
    id: 'watch-build',
    title: 'Watch release build',
    enabled: true,
    source: { kind: 'cron', expr: '*/15 * * * *', tz: 'UTC' },
    when: { kind: 'program', code: 'return { fire: true, reason: "ok" };', allowed_tools: [] },
    do: { kind: 'program', code: 'return { done: true };', allowed_tools: [] },
    guardrails: {
      ignore_self_runs: true,
      one_shot: false,
      cooldown_s: 30,
      max_fires_per_hour: 12,
      max_depth: 2,
      max_consecutive_failures: 3,
    },
    allowed_tools: [],
    timeout_s: 60,
    consecutive_failures: 0,
    created_at_ms: NOW - 10_000,
    updated_at_ms: NOW - 5_000,
    ...(overrides.body ?? {}),
  };
  return {
    id: overrides.id ?? `automation:default:${String(body.id)}`,
    tags: overrides.tags ?? ['automation', 'tenant:default', 'source:cron', 'status:enabled'],
    owner: overrides.owner ?? 'human:alice',
    version: overrides.version ?? 1,
    updated_at: overrides.updated_at ?? NOW - 5_000,
    body,
  };
}

function makeRawRun(id: string, automationId: string, bodyOverrides: Record<string, unknown> = {}): RawStoreNode {
  return {
    id: `automation_run:${automationId}:${id}`,
    tags: ['automation_run', `automation:${automationId}`, 'when:fired', 'status:succeeded'],
    owner: 'agent:cron',
    version: 1,
    updated_at: NOW,
    body: {
      run_id: id,
      automation_id: automationId,
      trace_id: `tr-${id}`,
      source_kind: 'cron',
      started_at_ms: NOW - 2_000,
      finished_at_ms: NOW - 1_000,
      duration_ms: 1_000,
      when_decision: 'fired',
      when_verdict: { fire: true, reason: 'Changed' },
      do_status: 'succeeded',
      do_output: { ok: true },
      evidence_blobs: [],
      usage: { tokens: 120, cost_micros: 0, steps: 2, agents: 1, repairs: 0 },
      children: [],
      disabled_after_run: false,
      ...bodyOverrides,
    },
  };
}

function jsonResp(payload: unknown, status = 200, seq?: number): Response {
  const headers: Record<string, string> = { 'content-type': 'application/json' };
  if (seq !== undefined) headers['x-imp-store-seq'] = String(seq);
  return new Response(JSON.stringify(payload), { status, headers });
}

// Minimal DOM shim so drawer & app modules are exercised in pure Node too.
type EvFn = (ev: Record<string, unknown>) => void;
class FakeNode {
  tagName: string;
  className = '';
  textContent = '';
  hidden = false;
  open = false;
  value = '';
  checked = false;
  disabled = false;
  type = '';
  noValidate = false;
  side = '';
  size = '';
  modal = false;
  dismissible = false;
  title = '';
  options: unknown[] = [];
  tabs: unknown[] = [];
  dataset: Record<string, string> = {};
  attrs = new Map<string, string>();
  children: FakeNode[] = [];
  parent: FakeNode | null = null;
  ownerDocument: FakeDoc;
  private listeners = new Map<string, EvFn[]>();

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.attrs.has(k);
    if (next) this.attrs.set(k, ''); else this.attrs.delete(k);
    return next;
  }
  append(...nodes: FakeNode[]): void {
    for (const n of nodes) {
      if (n.tagName === '#FRAGMENT') {
        this.append(...n.children);
      } else {
        n.parent = this;
        this.children.push(n);
      }
    }
  }
  replaceChildren(...nodes: FakeNode[]): void {
    this.children = [];
    this.append(...nodes);
  }
  remove(): void {
    if (this.parent) {
      this.parent.children = this.parent.children.filter((c) => c !== this);
      this.parent = null;
    }
  }
  show(): void { this.open = true; this.hidden = false; }
  close(): void { this.open = false; this.hidden = true; }
  addEventListener(type: string, fn: EvFn): void {
    const arr = this.listeners.get(type) ?? [];
    arr.push(fn);
    this.listeners.set(type, arr);
  }
  removeEventListener(type: string, fn: EvFn): void {
    const arr = this.listeners.get(type);
    if (arr) this.listeners.set(type, arr.filter((f) => f !== fn));
  }
  emit(type: string, detail?: unknown): void {
    const ev = { type, target: this, detail, stopPropagation() {}, preventDefault() {} };
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
  }
  findAll(pred: (n: FakeNode) => boolean, out: FakeNode[] = []): FakeNode[] {
    if (pred(this)) out.push(this);
    for (const c of this.children) c.findAll(pred, out);
    return out;
  }
}

class FakeDoc {
  body: FakeNode;
  constructor() { this.body = new FakeNode('body', this); }
  createElement(tag: string): FakeNode { return new FakeNode(tag, this); }
  createDocumentFragment(): FakeNode { return new FakeNode('#fragment', this); }
}

describe('packages/automations/ui — manifest, budgets & hygiene', () => {
  it('registers automations.automations lazily with zero primary-nav chrome and matches plugin.toml', () => {
    const registered: Array<{ kind: string; trust: string; mode: string }> = [];
    idx.registerWidgets({
      register(manifest: { kind: string; mode: string }, opts: { trust: string }) {
        registered.push({ kind: manifest.kind, trust: opts.trust, mode: manifest.mode });
      },
    } as never);
    assert.deepEqual(registered, [{ kind: 'automations.automations', trust: 'first-party', mode: 'module' }]);

    let contrib: unknown = null;
    const unreg = idx.registerWorkbenchPlugin({
      registerPlugin(c) { contrib = c; return () => {}; },
    });
    assert.deepEqual(contrib, { plugin: 'automations', chrome: [] });
    unreg();

    const manifest = readFileSync(resolve(CRON_UI, '..', 'plugin.toml'), 'utf8');
    assert.match(manifest, /id = "automations"/);
    assert.match(manifest, /kind = "automations\.automations"/);
    assert.match(manifest, /id = "automations\.automations\.open"/);
    assert.match(manifest, /nav = "none"/);
    assert.match(manifest, /slash = "automations"/);
    assert.match(manifest, /target = "\?view=automations"/);

    // Zero cross-plugin imports, zero innerHTML, zero raw colors/!important in CSS.
    for (const name of readdirSync(CRON_UI).filter((f) => f.endsWith('.ts'))) {
      const src = readFileSync(resolve(CRON_UI, name), 'utf8');
      assert.doesNotMatch(src, /from ['"][^'"]*packages\/(?!automations\/)/, `${name} cross-plugin import`);
      assert.doesNotMatch(src, /\.innerHTML\b/, `${name} innerHTML forbidden`);
      assert.doesNotMatch(src, /\bsetInterval\s*\(/, `${name} polling forbidden`);
    }
    const css = readFileSync(resolve(CRON_UI, 'automations.css'), 'utf8');
    assert.match(css, /^@layer widgets \{/);
    assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b/);
    assert.doesNotMatch(css, /\b(?:rgb|rgba|hsl|hsla)\s*\(/);
    assert.doesNotMatch(css, /!important/);

    // Every compiled dist module stays <= 12 KiB gz and entry stays <= 2 KiB gz.
    const distDir = resolve(CRON_UI, 'dist');
    for (const name of readdirSync(distDir).filter((f) => f.endsWith('.js'))) {
      const gz = gzipSync(readFileSync(resolve(distDir, name)), { level: 9 }).length;
      assert.ok(gz <= 12_288, `${name} is ${gz} B gz (> 12288)`);
      if (name === 'index.js') assert.ok(gz <= 2_048, `index.js is ${gz} B gz (> 2048)`);
    }
  });
});

describe('packages/automations/ui — automations_model', () => {
  it('parses all 6 source kinds, hides tombstones/deleted/malformed, and serializes strict §3.1 keys', () => {
    const sources = [
      { kind: 'cron', expr: '0 9 * * mon-fri', tz: 'America/Los_Angeles' },
      { kind: 'store_event', event_kind: 'task.updated', channel: 'ops', topic: 'deploy' },
      { kind: 'git_commit', repo: 'org/repo', branch: 'main', path_glob: 'src/**' },
      { kind: 'webhook', provider: 'github', event: 'push' },
      { kind: 'conversation', hint: 'When discussing a UI change', channel: 'design' },
      { kind: 'conversation' },
      { kind: 'manual' },
    ];
    for (const source of sources) {
      const rec = model.parseAutomationNode(makeRawRule({
        tags: ['automation', 'tenant:team-a', `source:${source.kind}`, 'status:enabled'],
        body: { source, extra_unknown_field: 'must-be-dropped' },
      }));
      assert.ok(rec, `expected ${source.kind} to parse`);
      assert.equal(rec.tenantId, 'team-a');
      const ser = model.serializeAutomationBody(rec.body);
      for (const k of Object.keys(ser)) {
        assert.ok(ALLOWED_BODY_KEYS.has(k), `unexpected serialized key: ${k}`);
      }
      assert.equal('extra_unknown_field' in ser, false);
      assert.ok(model.summarizeSource(rec.body.source).length > 0);
    }

    assert.equal(model.sourceLabel('conversation'), 'Conversation');
    assert.equal(model.sourceTone('conversation'), 'info');
    assert.equal(model.sourceTone('manual'), 'neutral');
    assert.equal(
      model.summarizeSource({ kind: 'conversation', hint: 'When citing perf', channel: '#perf' }),
      'When citing perf · #perf',
    );
    assert.equal(model.summarizeSource({ kind: 'conversation' }), 'In-conversation trigger');

    // Conversation draft validation, trimming, hint cap, and edit round-trip.
    const convDraft = model.buildAutomationDraft();
    convDraft.title = 'Capture UI shots';
    convDraft.sourceKind = 'conversation';
    convDraft.conversationHint = '  When discussing a UI change  ';
    convDraft.conversationChannel = '  design  ';
    const convBuilt = model.validateAndBuildAutomation(convDraft, { nowMs: 1_700_000_000_000 });
    assert.equal(convBuilt.ok, true);
    if (convBuilt.ok) {
      assert.deepEqual(convBuilt.body.source, {
        kind: 'conversation',
        hint: 'When discussing a UI change',
        channel: 'design',
      });
      assert.deepEqual(
        model.projectAutomationTags(convBuilt.body, 'default', 'enabled'),
        ['automation', 'tenant:default', 'source:conversation', 'status:enabled'],
      );
      const convRec = model.parseAutomationNode(makeRawRule({
        tags: ['automation', 'tenant:default', 'source:conversation', 'status:enabled'],
        body: model.serializeAutomationBody(convBuilt.body),
      }))!;
      const editDraft = model.buildAutomationDraft(convRec);
      assert.equal(editDraft.sourceKind, 'conversation');
      assert.equal(editDraft.conversationHint, 'When discussing a UI change');
      assert.equal(editDraft.conversationChannel, 'design');
    }
    const bareConv = model.buildAutomationDraft();
    bareConv.title = 'Bare conversation rule';
    bareConv.sourceKind = 'conversation';
    bareConv.conversationHint = '   ';
    bareConv.conversationChannel = '   ';
    const bareBuilt = model.validateAndBuildAutomation(bareConv, { nowMs: 1_700_000_000_000 });
    assert.equal(bareBuilt.ok, true);
    if (bareBuilt.ok) {
      assert.deepEqual(bareBuilt.body.source, { kind: 'conversation' });
      assert.deepEqual(model.serializeAutomationBody(bareBuilt.body)['source'], { kind: 'conversation' });
    }
    const longConv = model.buildAutomationDraft();
    longConv.title = 'Too long hint';
    longConv.sourceKind = 'conversation';
    longConv.conversationHint = 'x'.repeat(model.MAX_CONVERSATION_HINT_CHARS + 1);
    longConv.conversationChannel = '#';
    const longBuilt = model.validateAndBuildAutomation(longConv, { nowMs: 1_700_000_000_000 });
    assert.equal(longBuilt.ok, false);
    if (!longBuilt.ok) {
      assert.ok(longBuilt.errors.some((e) => e.field === 'conversationHint'));
      assert.ok(longBuilt.errors.some((e) => e.field === 'conversationChannel'));
    }

    // Tombstone, deleted flag, wrong tag, and corrupt body return null.
    assert.equal(model.parseAutomationNode(makeRawRule({ tags: ['automation', 'status:deleted'] })), null);
    assert.equal(model.parseRawStoreNode({ ...makeRawRule(), deleted: true }), null);
    assert.equal(model.parseAutomationNode(makeRawRule({ tags: ['task'] })), null);
    assert.equal(model.parseAutomationNode(makeRawRule({ body: { source: { kind: 'bogus' } } })), null);
    assert.equal(model.parseAutomationNode(makeRawRule({ body: { source: { kind: 'store_event' } } })), null);
    assert.equal(model.parseAutomationNode(makeRawRule({ body: { when: { kind: 'agent', prompt: '  ' } } })), null);
    assert.equal(model.parseAutomationNode(makeRawRule({ body: { enabled: 'yes' } })), null);
  });

  it('validates drafts, cron/IANA tz, guardrails, allowed_tools subset, and preserves extra callable fields on edit', () => {
    assert.equal(model.validateCronExpr('*/5 0-23 1,15 jan-dec mon-fri'), null);
    assert.equal(model.validateCronExpr('0 0 * * 7'), null);
    assert.ok(model.validateCronExpr('* * *'));
    assert.ok(model.validateCronExpr('60 * * * *'));
    assert.ok(model.validateCronExpr('0 10-5 * * *'));
    assert.ok(model.validateCronExpr('*/0 * * * *'));
    assert.equal(model.isValidIanaTimeZone('UTC'), true);
    assert.equal(model.isValidIanaTimeZone('America/Los_Angeles'), true);
    assert.equal(model.isValidIanaTimeZone('Mars/Olympus'), false);
    assert.equal(model.isValidIanaTimeZone('+05:00'), false);
    assert.equal(model.canonicalizeIanaTimeZone('america/los_angeles'), 'America/Los_Angeles');
    assert.equal(model.canonicalizeIanaTimeZone('Not/AZone'), null);

    const tzDraft = model.buildAutomationDraft();
    tzDraft.title = 'Lowercase tz rule';
    tzDraft.cronTz = 'america/los_angeles';
    const tzRes = model.validateAndBuildAutomation(tzDraft, { nowMs: NOW });
    assert.equal(tzRes.ok, true);
    assert.deepEqual(tzRes.body?.source, { kind: 'cron', expr: tzDraft.cronExpr, tz: 'America/Los_Angeles' });

    const bad = model.buildAutomationDraft();
    bad.title = 'x'.repeat(161);
    bad.cronExpr = 'bad cron';
    bad.cronTz = 'Not/AZone';
    bad.whenCode = '   ';
    bad.doKind = 'agent';
    bad.doPrompt = '';
    bad.maxDepth = '17';
    bad.timeoutS = '3601';
    bad.cooldownS = '-1';
    bad.allowedTools = 'fs.read, *';
    bad.whenAllowedTools = 'fs.write';
    bad.doAllowedTools = 'fs.read, shell.exec';
    const badRes = model.validateAndBuildAutomation(bad, { nowMs: NOW });
    assert.equal(badRes.ok, false);
    const fields = new Set(badRes.errors.map((e) => e.field));
    for (const f of ['title', 'cronExpr', 'cronTz', 'whenBody', 'doBody', 'maxDepth', 'timeoutS', 'cooldownS', 'allowedTools', 'whenAllowedTools', 'doAllowedTools']) {
      assert.ok(fields.has(f), `expected error on ${f}`);
    }

    // Preserves input/output_schema/max_calls/effort/budget on edit; resuming clears backoff & failures.
    const existing = model.parseAutomationNode(makeRawRule({
      body: {
        enabled: false,
        consecutive_failures: 3,
        next_check_at_ms: NOW + 60_000,
        budget: { tokens: 1000, max_depth: 2 },
        allowed_tools: ['fs.read'],
        when: { kind: 'program', code: 'return { fire: true, reason: "a" };', max_calls: 5, allowed_tools: ['fs.read'], input: { k: 1 } },
        do: { kind: 'agent', prompt: 'Summarize', effort: 'low', output_schema: { type: 'object' }, allowed_tools: ['fs.read'] },
      },
    }))!;
    const draft = model.buildAutomationDraft(existing);
    draft.title = 'Updated title';
    draft.enabled = true;
    draft.oneShot = true;
    const okRes = model.validateAndBuildAutomation(draft, { existing, nowMs: NOW + 1 });
    assert.equal(okRes.ok, true);
    assert.equal(okRes.body.id, 'watch-build');
    assert.equal(okRes.body.consecutive_failures, 0);
    assert.equal(okRes.body.next_check_at_ms, undefined);
    assert.equal(okRes.body.when.kind === 'program' && okRes.body.when.max_calls, 5);
    assert.equal(okRes.body.do.kind === 'agent' && okRes.body.do.effort, 'low');
    assert.deepEqual(okRes.body.budget, { tokens: 1000, max_depth: 2 });
    assert.deepEqual(
      model.projectAutomationTags(okRes.body, 'default', 'enabled'),
      ['automation', 'tenant:default', 'source:cron', 'status:enabled', 'one_shot'],
    );
  });

  it('caps deeply nested CallTraceEntry trees, breaks cycles, and classifies modes/verdicts/filters', () => {
    let deep: Record<string, unknown> = {
      run_id: 'leaf', trace_id: 't', kind: 'program', remaining_depth: 0, status: 'succeeded', duration_ms: 1, children: [],
    };
    for (let i = 20; i >= 1; i -= 1) {
      deep = {
        run_id: `n-${i}`, trace_id: 't', kind: i % 2 === 0 ? 'agent' : 'program',
        remaining_depth: i, status: 'succeeded', duration_ms: i, children: [deep],
      };
    }
    const cyc: Record<string, unknown> = {
      run_id: 'cyc', trace_id: 't', kind: 'agent', remaining_depth: 1, status: 'failed', duration_ms: 5, error_code: 'timeout',
    };
    cyc['children'] = [cyc];

    const run = model.parseAutomationRunNode(makeRawRun('r1', 'watch-build', { children: [deep, cyc] }))!;
    let cur = run.body.children[0]!;
    let depth = 1;
    while (cur.children.length > 0) {
      cur = cur.children[0]!;
      depth += 1;
    }
    assert.equal(depth, model.MAX_TRACE_DEPTH);
    assert.equal(cur.truncated, true);
    assert.equal(run.body.children[1]!.children.length, 0);
    assert.equal(run.body.children[1]!.truncated, true);

    assert.equal(model.classifyDoMode({ kind: 'program', code: 'await agent.invoke({ prompt: "hi" })', allowed_tools: [] }).mode, 'nested');
    assert.equal(model.classifyDoMode({ kind: 'agent', prompt: 'run', allowed_tools: ['callable.run_program'] }).mode, 'nested');
    assert.equal(model.classifyDoMode({ kind: 'agent', prompt: 'run', allowed_tools: [] }).mode, 'agent');
    assert.equal(model.classifyDoMode({ kind: 'program', code: 'return 1;', allowed_tools: [] }, true).mode, 'nested');
    assert.equal(model.classifyWhenMode({ kind: 'agent', prompt: 'check', allowed_tools: [] }).label, 'Agent');

    const skipped = model.parseAutomationRunNode(makeRawRun('r2', 'watch-build', {
      when_decision: 'skipped',
      when_verdict: { fire: false, reason: 'Still running', next_check_after_s: 300 },
      do_status: 'skipped',
      do_output: null,
    }))!;
    assert.equal(skipped.body.do_output, undefined);
    assert.equal(skipped.body.when_verdict?.next_check_after_s, 300);
    assert.equal(model.runVerdictSummary(skipped).label, 'Skipped');

    const a = model.parseAutomationNode(makeRawRule({ body: { id: 'a', title: 'Alpha', enabled: true } }))!;
    const b = model.parseAutomationNode(makeRawRule({ body: { id: 'b', title: 'Beta', enabled: false, source: { kind: 'webhook', provider: 'github' } } }))!;
    assert.deepEqual(model.countAutomations([a, b]), { total: 2, enabled: 1, paused: 1 });
    assert.equal(model.filterAutomations([a, b], { status: 'paused', query: 'github' }).length, 1);
    assert.equal(model.filterAutomations([a, b], { status: 'enabled', query: 'github' }).length, 0);
  });
});

describe('packages/automations/ui — automations_api & SSE', () => {
  it('uses /stores/default/api/v1/*, clamps limits, batches >64 edge-linked runs, and handles CAS/run_now', async () => {
    const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const runCount = 70;
    const fx = async (url: string, init?: RequestInit): Promise<Response> => {
      const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
      calls.push({ url, body });
      if (url === '/stores/default/api/v1/query') {
        const q = body['query'] as Record<string, unknown>;
        assert.ok(Number(q['limit']) <= 200);
        if (q['tag'] === 'automation') {
          return jsonResp({
            result: {
              items: [
                { node: makeRawRule() },
                { node: makeRawRule({ id: 'automation:default:dead', tags: ['automation', 'status:deleted'], body: { id: 'dead' } }) },
              ],
              exhausted: true,
            },
          }, 200, 10);
        }
        return jsonResp({ result: { items: [{ node: makeRawRun('r-1', 'watch-build') }], exhausted: true } }, 200, 11);
      }
      if (url === '/stores/default/api/v1/read') {
        const rd = body['read'] as Record<string, unknown>;
        if ('Edges' in rd) {
          const edges = Array.from({ length: runCount }, (_, i) => ({
            src: 'automation:default:watch-build',
            dst: `node:automation_run:watch-build:r-${i}`,
            kind: 'automation.run',
            created_at: NOW - i * 100,
          }));
          edges.push({ src: 'automation:default:watch-build', dst: 'node:other', kind: 'unrelated', created_at: NOW });
          return jsonResp({ result: { Edges: edges } }, 200, 12);
        }
        const reads = (rd['Snapshot'] as { reads: Array<{ Node: { id: string } }> }).reads;
        assert.ok(reads.length <= 64, `snapshot batch ${reads.length} > 64`);
        return jsonResp({
          result: {
            Snapshot: {
              seq: 12,
              results: reads.map((r) => {
                const rid = r.Node.id.split(':').pop()!;
                const idxNum = Number(rid.slice(2));
                return { Node: makeRawRun(rid, 'watch-build', { finished_at_ms: NOW - idxNum * 100 }) };
              }),
            },
          },
        }, 200, 12);
      }
      if (url === '/stores/default/api/v1/commit') {
        if (body['client_op_id'] === 'force-409') {
          return jsonResp({ error: 'CAS conflict' }, 409);
        }
        return jsonResp({ nodes: [], edges: [], events: [], head_seq: 15, deduped: false }, 200, 15);
      }
      throw new Error(`unexpected URL: ${url}`);
    };

    const ac = new AbortController();
    const snap = await api.fetchAutomationsSnapshot({ fetch: fx, limit: 999, now: () => NOW }, ac.signal);
    assert.equal(snap.automations.length, 1);
    assert.equal(snap.latestRuns.get('watch-build')?.body.run_id, 'r-1');
    assert.equal(snap.asOfSeq, 11);

    const runs = await api.fetchAutomationRuns({ fetch: fx }, 'automation:default:watch-build', ac.signal, 100);
    assert.equal(runs.runs.length, 70);
    assert.equal(runs.runs[0]!.body.run_id, 'r-0');
    assert.equal(runs.runs[69]!.body.run_id, 'r-69');

    // Resume clears consecutive_failures & next_check_at_ms; delete writes status:deleted tombstone.
    const rec = snap.automations[0]!;
    const paused = { ...rec, body: { ...rec.body, enabled: false, consecutive_failures: 2, next_check_at_ms: NOW + 999 } };
    const resumed = await api.setAutomationEnabled({ fetch: fx, now: () => NOW }, paused, true, ac.signal, 'op-resume');
    assert.equal(resumed.record?.body.enabled, true);
    assert.equal(resumed.record?.body.consecutive_failures, 0);
    assert.equal(resumed.record?.body.next_check_at_ms, undefined);

    await api.deleteAutomation({ fetch: fx, now: () => NOW }, rec, ac.signal, 'op-del');
    const delCall = calls.find((c) => c.body['client_op_id'] === 'op-del')!;
    const delPut = ((delCall.body['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
    assert.ok((delPut['tags'] as string[]).includes('status:deleted'));
    assert.equal((delPut['body'] as Record<string, unknown>)['enabled'], false);
    assert.equal('owner' in delPut, false, 'PutNode omits owner so Store resolves caller/cur.owner');

    // 409 sets conflict = true.
    await assert.rejects(
      () => api.setAutomationEnabled({ fetch: fx, now: () => NOW }, rec, false, ac.signal, 'force-409'),
      (err: unknown) => err instanceof api.AutomationsApiError && err.conflict && err.status === 409,
    );

    // Run now uses canonical dispatchCommand (automation.run_now, two_way).
    const runNow = await api.triggerAutomationRunNow(
      { fetch: fx },
      { id: 'watch-build', tenantId: 'default', clientOpId: 'op-run-1' },
      ac.signal,
    );
    assert.equal(runNow.commandId, 'cmd:op-run-1');
    const runCall = calls.find((c) => c.body['client_op_id'] === 'op-run-1')!;
    const cmdPut = ((runCall.body['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
    const cmdBody = cmdPut['body'] as Record<string, unknown>;
    assert.equal(cmdBody['op'], 'automation.run_now');
    assert.ok((runCall.body['ops'] as Array<Record<string, unknown>>).some((op) => {
      const e = op['PutEdge'] as Record<string, unknown> | undefined;
      return e?.['kind'] === 'assigned_to' && e['dst'] === 'agent:lead';
    }), 'command is addressed to the lead');
    assert.equal(cmdBody['door'], 'two_way');
    assert.deepEqual(cmdBody['params'], { id: 'watch-build', event: {}, skip_when: false });
  });

  it('resolves the placeholder `default` store to the active store when no store has that id', () => {
    const g = globalThis as Record<string, unknown>;
    const prev = g['__impDirectStoreConfig'];
    try {
      g['__impDirectStoreConfig'] = { stores: [{ id: 'primary', url: '/stores/primary' }], activeStoreId: 'primary' };
      assert.equal(api.resolveStoreBase({ storeId: 'default' }), '/stores/primary');
      assert.equal(api.resolveStoreBase({}), '/stores/primary');
      g['__impDirectStoreConfig'] = {
        stores: [{ id: 'primary', url: '/stores/primary' }, { id: 'default', url: '/stores/default' }],
        activeStoreId: 'primary',
      };
      assert.equal(api.resolveStoreBase({ storeId: 'default' }), '/stores/default');
    } finally {
      if (prev === undefined) delete g['__impDirectStoreConfig'];
      else g['__impDirectStoreConfig'] = prev;
    }
  });

  it('filters SSE events on both subscribeStoreDelta and openSse, and closes on abort', () => {
    const ac1 = new AbortController();
    let deltaListener: ((ev: unknown) => void) | null = null;
    let hits = 0;
    const unsub1 = api.subscribeAutomationEvents(
      {
        subscribeStoreDelta(fn) {
          deltaListener = fn as (ev: unknown) => void;
          return () => { deltaListener = null; };
        },
      },
      { onChange: () => { hits += 1; } },
      ac1.signal,
    );
    deltaListener!({ kind: 'delta', ops: [{ kind: 'delete_node', id: 'task:1' }] });
    assert.equal(hits, 0);
    deltaListener!({ kind: 'delta', ops: [{ kind: 'delete_node', id: 'automation:default:a' }] });
    deltaListener!({ kind: 'delta', ops: [{ kind: 'put_edge', edge: { src: 'x', dst: 'node:y', kind: 'automation.run', created_at: 0 } }] });
    deltaListener!({ kind: 'resync' });
    assert.equal(hits, 3);
    unsub1();

    const ac2 = new AbortController();
    const listeners = new Map<string, (ev: Event) => void>();
    let openedUrl = '';
    let closed = false;
    let sseHits = 0;
    api.subscribeAutomationEvents(
      {
        openSse(url) {
          openedUrl = url;
          return {
            onopen: null,
            onerror: null,
            addEventListener(type: string, fn: (ev: Event) => void) { listeners.set(type, fn); },
            close() { closed = true; },
          } as never;
        },
      },
      { sinceSeq: 5, onChange: () => { sseHits += 1; } },
      ac2.signal,
    );
    assert.equal(openedUrl, '/stores/default/api/v1/events?since_seq=5');
    listeners.get('hello')!({ data: JSON.stringify({ head_seq: 5 }) } as never);
    listeners.get('store_event')!({ data: JSON.stringify({ seq: 6, kind: 'node.put', target: 'task:9', payload: {} }) } as never);
    assert.equal(sseHits, 0);
    listeners.get('store_event')!({ data: JSON.stringify({ seq: 7, kind: 'node.put', target: 'automation:default:a', payload: {} }) } as never);
    listeners.get('hello')!({ data: JSON.stringify({ head_seq: 8 }) } as never);
    listeners.get('resync')!({ data: '{}' } as never);
    assert.equal(sseHits, 3);
    ac2.abort();
    assert.equal(closed, true);
  });

  it('replaces the loading line with an error when the first load fails', async () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const handle = appMod.mountAutomationsView(
      root as unknown as HTMLElement,
      { signal: ac.signal, params: { peek: () => ({ view: 'automations' }), subscribe: () => () => {} } } as never,
      { now: () => NOW, notify: () => {}, navigate: () => {}, subscribeStoreDelta: () => () => {}, fetch: async () => jsonResp({ error: 'database is locked' }, 500) },
    );
    await handle.refresh();
    assert.equal(root.findAll((n) => n.textContent === 'Loading automations…').length, 0);
    assert.ok(root.findAll((n) => n.textContent === 'Could not load automations').length > 0
      || root.findAll((n) => n.getAttribute('title') === 'Could not load automations').length > 0);
    ac.abort();
  });

  it('mounts view and renders history + form drawers in pure Node without throwing', async () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const rule = makeRawRule();
    const run = makeRawRun('r1', 'watch-build', {
      children: [{
        run_id: 'c1', trace_id: 'tr-r1', kind: 'agent', remaining_depth: 1, status: 'succeeded', duration_ms: 42, children: [],
      }],
    });
    const toasts: string[] = [];
    const navCalls: Array<{ readonly params: Record<string, unknown>; readonly replace?: boolean }> = [];
    let paramsState: Record<string, unknown> = { view: 'automations', status: 'all', q: '' };
    const paramSubs = new Set<(p: Record<string, unknown>) => void>();
    const handle = appMod.mountAutomationsView(
      root as unknown as HTMLElement,
      {
        signal: ac.signal,
        params: {
          peek: () => paramsState,
          subscribe: (fn: (p: Record<string, unknown>) => void) => {
            paramSubs.add(fn);
            return () => { paramSubs.delete(fn); };
          },
        },
      } as never,
      {
        now: () => NOW,
        notify: (o) => { toasts.push(String(o.title ?? o.message ?? '')); },
        navigate: (params, opts) => { navCalls.push({ params, ...(opts?.replace !== undefined ? { replace: opts.replace } : {}) }); },
        confirm: async () => true,
        subscribeStoreDelta: () => () => {},
        fetch: async (url, init) => {
          const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          if (url.endsWith('/query')) {
            const tag = (body['query'] as Record<string, unknown>)['tag'];
            return jsonResp({ result: { items: [{ node: tag === 'automation' ? rule : run }], exhausted: true } }, 200, 1);
          }
          if (url.endsWith('/read')) {
            const rd = body['read'] as Record<string, unknown>;
            if ('Edges' in rd) {
              return jsonResp({ result: { Edges: [{ src: rule.id, dst: `node:${run.id}`, kind: 'automation.run', created_at: NOW }] } }, 200, 1);
            }
            return jsonResp({ result: { Snapshot: { seq: 1, results: [{ Node: run }] } } }, 200, 1);
          }
          return jsonResp({ error: 'stale' }, 409);
        },
      },
    );
    await handle.refresh();
    await new Promise((r) => setTimeout(r, 10));
    const rows = root.findAll((n) => n.dataset['part'] === 'automation-row');
    assert.equal(rows.length, 1);

    // Open history, then exercise optimistic toggle rollback on 409.
    rows[0]!.findAll((n) => n.dataset['action'] === 'open-history')[0]!.emit('click');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(root.findAll((n) => n.dataset['part'] === 'trace-node').length, 1);

    const toggle = root.findAll((n) => n.dataset['action'] === 'toggle-enabled')[0]!;
    toggle.emit('imp-action');
    assert.equal(root.findAll((n) => n.dataset['part'] === 'automation-row')[0]!.dataset['enabled'], 'false');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(root.findAll((n) => n.dataset['part'] === 'automation-row')[0]!.dataset['enabled'], 'true');
    assert.ok(toasts.some((t) => t.includes('changed elsewhere')));

    // Render create form across all 6 source kinds.
    const bodyEl = doc.createElement('div');
    const footEl = doc.createElement('div');
    for (const sk of model.SOURCE_KINDS) {
      const d = model.buildAutomationDraft();
      d.sourceKind = sk;
      d.whenKind = sk === 'store_event' ? 'agent' : 'program';
      d.doKind = sk === 'webhook' ? 'agent' : 'program';
      drawerMod.renderFormDrawer(doc as unknown as Document, bodyEl as unknown as HTMLElement, footEl as unknown as HTMLElement, {
        mode: 'create', draft: d, errors: [], bannerError: null, conflict: false, saving: false,
        onSubmit() {}, onCancel() {},
      });
      assert.equal(bodyEl.findAll((n) => n.dataset['part'] === 'source-config')[0]!.dataset['sourceKind'], sk);
    }
    // Route param q syncs into <imp-filter-box> and imp-clear clears q via replace navigation.
    const fb = root.findAll((n) => n.tagName === 'IMP-FILTER-BOX')[0]!;
    paramsState = { view: 'automations', status: 'all', q: 'zzz-roundtrip' };
    for (const fn of paramSubs) fn(paramsState);
    assert.equal(fb.value, 'zzz-roundtrip');
    assert.equal(root.findAll((n) => n.dataset['part'] === 'automation-row').length, 0);
    // Params for an inactive view are ignored.
    for (const fn of paramSubs) fn({ view: 'tasks', q: 'other' });
    assert.equal(fb.value, 'zzz-roundtrip');
    fb.emit('imp-clear');
    assert.deepEqual(navCalls.at(-1), { params: { view: 'automations', q: null, status: 'all' }, replace: true });
    assert.equal(root.findAll((n) => n.dataset['part'] === 'automation-row').length, 1);

    handle.dispose();
    assert.equal(paramSubs.size, 0);
  });
});
