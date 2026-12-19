// W4 (task-6137) exhaustive Node unit & structural verification for `plugins/swarm/ui/` v0:
// - Structural & manifest invariants (`plugin.toml` [ui] + [[widgets]], 0 channels, <= 12 KiB/module stripped-gz,
//   <= 4 KiB combined CSS stripped-gz, @layer widgets + @scope, 100% defined --imp-* tokens, 0 raw colors/physical props,
//   0 Shadow DOM/innerHTML/eval/any/@ts-*/direct I/O/cross-plugin imports, 100% OSS-pure)
// - Store graph projection (`reply_to`, `mentions`, `about`, `cites`, `produces`, `working_on`), 0 channels, outbox dedup
// - Consecutive-author grouping, audit collapsing, frozen unread divider & mention watermark state
// - 4-mood `classifyAgentsMood()` + `>= 1.5 s` hysteresis + 7-state `classifyAgent()` + cooldown/stale reason formatting
// - `@mention` ranking (online -> offline -> `@role:<r>`) + code-fence/backtick/email safety + AbortSignal provider
// - `aux://` / `artifact://` resolution & fallback + `<html-inline>` / `<html-widget>` extraction & strict-CSP payload
// - Responsive `swarm.thread` layout modes & `WidgetRegistry` registration for all 4 v0 widgets.

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const SWARM_ROOT = resolve(SWARM_UI_ROOT, '..');
const REPO_ROOT = resolve(SWARM_ROOT, '../..');
const UI_ROOT = resolve(REPO_ROOT, 'ui');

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
        const tsCandidate = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(tsCandidate)) return nextResolve(pathToFileURL(tsCandidate).href, context);
      } else if (!extname(specifier)) {
        const tsCandidate = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(tsCandidate)) return nextResolve(pathToFileURL(tsCandidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

import type { EdgeRecord, NodeRecord, OutboxEntry } from '../../../../ui/core/state.ts';

// Prove `tokens.ts`, `mood.ts`, and `graph.ts` evaluate in bare Node with ZERO DOM globals installed.
assert.equal(typeof globalThis.HTMLElement, 'undefined');
const pureGraph = await import('../graph.ts');
assert.equal(typeof pureGraph.projectStoreGraph, 'function');
assert.equal(typeof pureGraph.classifyAgentsMood, 'function');

// Minimal class stub solely so `@imp/components/*.ts` custom-element subclasses load in Node for registry checks.
Object.assign(globalThis, { HTMLElement: class {} });

const [
  { createDispatcher },
  { createState },
  { createMemoryTransport },
  { createWidgetRegistry, wrapCapabilityState },
  msgBody,
  swarm,
] = await Promise.all([
  import('../../../../ui/core/dispatch.ts'),
  import('../../../../ui/core/state.ts'),
  import('../../../../ui/core/transports/memory.ts'),
  import('../../../../ui/core/widgets.ts'),
  import('../message_body.ts'),
  import('../index.ts'),
]);
const {
  AUTHOR_GROUP_WINDOW_MS,
  DEFAULT_OFFLINE_TTL_MS,
  DEFAULT_STALE_AFTER_MS,
  DEFAULT_WORKING_HOLD_MS,
  EDGE_ABOUT,
  EDGE_CITES,
  EDGE_MENTIONS,
  EDGE_PRODUCES,
  EDGE_REPLY_TO,
  EDGE_WORKING_ON,
  MAX_INLINE_FRAME_PX,
  MIN_INLINE_FRAME_PX,
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_PET_KIND,
  SWARM_FEED_KIND,
  SWARM_MENTIONS_PROVIDER_ID,
  SWARM_THREAD_KIND,
  SWARM_WIDGET_MANIFESTS,
  buildOmniRows,
  buildSandboxFramePayload,
  buildSendMessageOps,
  buildThreadOmniboxContext,
  buildThreadRows,
  classifyAgent,
  classifyAgentsMood,
  compareClassifiedAgents,
  createMoodTracker,
  createSwarmMentionsProvider,
  createSwarmOmniboxProvider,
  extractAuxRefs,
  extractMentions,
  filterAgents,
  filterOmniMessages,
  formatAttentionReason,
  maskCodeSpans,
  matchMentionTrigger,
  parseRichMessageBody,
  projectAgents,
  projectStoreGraph,
  rankMentionCandidates,
  registerSwarmWidgets,
  resolveAuxRef,
  resolveThreadLayout,
  shortMessageId,
  tokenizeSwarmInline,
} = swarm;

function msgNode(
  id: string,
  seq: number,
  author: string,
  body: string,
  createdAt: number,
  extra: Record<string, unknown> = {},
  tags: readonly string[] = ['message'],
): NodeRecord {
  return {
    id,
    version: 1,
    updated_at: createdAt,
    owner: author,
    deleted: false,
    tags: [...tags],
    body: { seq, author, body, created_at: createdAt, ...extra } as NodeRecord['body'],
  };
}

function agentNode(
  id: string,
  body: Record<string, unknown>,
  updatedAt: number,
  tags: readonly string[] = ['agent'],
): NodeRecord {
  return {
    id,
    version: 1,
    updated_at: updatedAt,
    owner: id,
    deleted: false,
    tags: [...tags],
    body: body as NodeRecord['body'],
  };
}

function edge(src: string, kind: string, dst: string, createdAt = 1_000): EdgeRecord {
  return { src, kind, dst, created_at: createdAt, created_by: 'human', meta: null };
}

function stripForGzip(src: string, isCss: boolean): string {
  let out = src.replace(/\/\*[\s\S]*?\*\//g, '');
  if (!isCss) out = out.replace(/^\s*\/\/.*$/gm, '');
  return out.replace(/[ \t]+/g, ' ').replace(/\n\s*\n+/g, '\n').trim();
}

function collectDefinedThemeTokens(): Set<string> {
  const out = new Set<string>();
  const walk = (dir: string): void => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      const full = join(dir, ent.name);
      if (ent.isDirectory()) walk(full);
      else if (ent.name.endsWith('.css')) {
        for (const m of readFileSync(full, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) out.add(m[1]!);
      }
    }
  };
  walk(join(UI_ROOT, 'theme'));
  for (const ent of readdirSync(join(UI_ROOT, 'core'))) {
    if (!ent.endsWith('.ts')) continue;
    for (const m of readFileSync(join(UI_ROOT, 'core', ent), 'utf8').matchAll(/setProperty\(\s*'(--imp-[a-z0-9-]+)'/g)) {
      out.add(m[1]!);
    }
  }
  return out;
}

describe('W4 plugins/swarm/ui structural, manifest, budget & hygiene gates', () => {
  it('enforces <= 12 KiB/module stripped-gz, <= 4 KiB combined CSS, 100% --imp-* tokens, strict DAG & plugin.toml [ui]', () => {
    const distDir = join(SWARM_UI_ROOT, 'dist');
    assert.ok(existsSync(distDir), 'plugins/swarm/ui/dist must exist');
    const distFiles = readdirSync(distDir).sort();
    assert.ok(distFiles.length >= 11, `expected >= 11 dist assets, got ${distFiles.length}`);

    for (const f of distFiles) {
      const src = readFileSync(join(distDir, f), 'utf8');
      const rawGz = gzipSync(Buffer.from(src, 'utf8'), { level: 9 }).byteLength;
      const strippedGz = gzipSync(Buffer.from(stripForGzip(src, f.endsWith('.css')), 'utf8'), { level: 9 }).byteLength;
      assert.ok(strippedGz <= 12 * 1024, `dist/${f} stripped-gz ${strippedGz} B exceeds 12 KiB budget`);
      assert.ok(rawGz <= 12 * 1024, `dist/${f} raw-gz ${rawGz} B exceeds 12 KiB budget`);
      if (f.endsWith('.js')) {
        for (const m of src.matchAll(/^import\s+(?:[^'"]+\s+from\s+)?['"]([^'"]+)['"]/gm)) {
          const spec = m[1]!;
          assert.ok(
            spec.startsWith('./') || spec.startsWith('@imp/core/') || spec.startsWith('@imp/components/') || spec.startsWith('@imp/theme'),
            `forbidden import '${spec}' in dist/${f}`,
          );
          if (spec.startsWith('./')) {
            assert.ok(existsSync(join(distDir, spec)), `missing relative dist module '${spec}' referenced by dist/${f}`);
          }
        }
      }
    }

    const cssFiles = ['feed.css', 'thread.css', 'agents_pet.css', 'agents.css'] as const;
    const definedTokens = collectDefinedThemeTokens();
    const combinedCss: string[] = [];
    for (const cf of cssFiles) {
      const css = readFileSync(join(SWARM_UI_ROOT, cf), 'utf8');
      combinedCss.push(css);
      const noComments = css.replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(noComments, /@layer\s+widgets\s*\{/, `${cf} must wrap rules in @layer widgets`);
      assert.match(noComments, /@scope\s*\(/, `${cf} must scope rules with @scope`);
      assert.doesNotMatch(noComments, /!important/i, `${cf} must not use !important`);
      assert.doesNotMatch(noComments, /#[0-9a-fA-F]{3,8}\b/, `${cf} must not contain hex colors`);
      assert.doesNotMatch(noComments, /\b(?:rgb|rgba|hsl|hsla|oklch|oklab|hwb|lab|lch)\s*\(/i, `${cf} must not contain raw color functions`);
      assert.doesNotMatch(noComments, /\b100v[hw]\b/, `${cf} must not use 100vh/100vw`);
      assert.doesNotMatch(
        noComments,
        /(?:^|[;{\s])(?:left|right|margin-(?:left|right)|padding-(?:left|right)|border-(?:left|right)|inset-(?:left|right))\s*:/m,
        `${cf} must use logical CSS properties only`,
      );
      assert.doesNotMatch(noComments, /text-align\s*:\s*(?:left|right)\b/, `${cf} must use text-align: start/end`);
      for (const m of noComments.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
        assert.ok(definedTokens.has(m[1]!), `${cf} references undefined theme token ${m[1]}`);
      }
    }
    const combinedStrippedGz = gzipSync(
      Buffer.from(stripForGzip(combinedCss.join('\n'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(combinedStrippedGz <= 4 * 1024, `combined widget CSS stripped-gz ${combinedStrippedGz} B exceeds 4 KiB`);

    const tsFiles = readdirSync(SWARM_UI_ROOT).filter((f) => f.endsWith('.ts')).sort();
    for (const tf of tsFiles) {
      const ts = readFileSync(join(SWARM_UI_ROOT, tf), 'utf8');
      const noComments = ts.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
      assert.doesNotMatch(noComments, /\b(?:attachShadow|shadowRoot|innerHTML|outerHTML|insertAdjacentHTML)\b/, `${tf} forbidden DOM sink`);
      assert.doesNotMatch(noComments, /document\.write|\beval\s*\(|new\s+Function\b/, `${tf} forbidden dynamic code`);
      assert.doesNotMatch(noComments, /@ts-(?:ignore|expect-error|nocheck)|:\s*any\b|\bas\s+any\b/, `${tf} forbidden type suppression`);
      assert.doesNotMatch(noComments, /\b(?:fetch|EventSource|WebSocket)\s*\(|\b(?:localStorage|sessionStorage)\b|__IMP_/, `${tf} forbidden I/O or global`);
      assert.doesNotMatch(noComments, /plugins\/(?:workbench|models|feedback|telemetry|gemini)/, `${tf} cross-plugin import`);
      assert.doesNotMatch(noComments, /swarm\.channels|channel[-_](?:rail|sidebar|selector|switcher)/i, `${tf} forbidden MVP channel UI`);
    }

    const toml = readFileSync(join(SWARM_ROOT, 'plugin.toml'), 'utf8');
    assert.match(toml, /^\[ui\]$/m);
    assert.ok(toml.includes('\n[ui]\n'), 'plugin.toml must declare [ui] section');
    assert.ok(!toml.includes('\n[[widgets]]\n'), 'plugin.toml must not use legacy root-canonicalizing [[widgets]] (breaks embedded built-ins)');
    for (const kind of [SWARM_FEED_KIND, SWARM_THREAD_KIND, SWARM_AGENTS_PET_KIND, SWARM_AGENTS_KIND]) {
      assert.ok(toml.includes(`id = "${kind}"`), `plugin.toml missing [[ui.widgets]] id = "${kind}"`);
      assert.ok(toml.includes(`kind = "${kind}"`), `plugin.toml missing [[widgets]] kind = "${kind}"`);
    }
    assert.ok(toml.includes(`id = "${SWARM_MENTIONS_PROVIDER_ID}"`), 'plugin.toml missing swarm.omnibox.mentions');
    assert.ok(!toml.includes('swarm.channels'), 'plugin.toml must not register swarm.channels in MVP');
    const assetsBlock = /assets\s*=\s*\[([\s\S]*?)\]/.exec(toml);
    assert.ok(assetsBlock?.[1], 'plugin.toml [ui].assets must be declared');
    const declaredAssets = Array.from(assetsBlock[1].matchAll(/"ui\/dist\/([^"]+)"/g), (m) => m[1]!).sort();
    assert.deepEqual(declaredAssets, distFiles, 'plugin.toml [ui].assets must match plugins/swarm/ui/dist/* 1:1');
  });

  it('registers all 4 exact W4 widgets cleanly into ui/core/widgets.ts WidgetRegistry', () => {
    const reg = createWidgetRegistry({ dispatcher: createDispatcher() });
    registerSwarmWidgets(reg);
    const expected = ['swarm.feed', 'swarm.thread', 'swarm.agents_pet', 'swarm.agents'];
    assert.deepEqual(
      SWARM_WIDGET_MANIFESTS.map((m) => m.kind),
      expected,
    );
    for (const kind of expected) {
      assert.equal(reg.has(kind), true, `registry missing ${kind}`);
      const entry = reg.get(kind);
      assert.ok(entry);
      assert.equal(entry.trust, 'first-party');
    }
    const ac = new AbortController();
    const scoped = createWidgetRegistry({ dispatcher: createDispatcher() });
    registerSwarmWidgets(scoped, { signal: ac.signal });
    assert.equal(scoped.list().length, 4);
    ac.abort();
    assert.equal(scoped.list().length, 0);
  });
});

describe('W4 Store graph projection, 0 channels, author grouping, frozen unread & outbox dedup', () => {
  it('projects messages + reply_to/mentions/about/cites/produces edges into one chronological Omni-Chat (0 channels)', () => {
    const t0 = Date.UTC(2026, 11, 17, 18, 0, 0);
    const knNode: NodeRecord = {
      id: 'kn-0001',
      version: 3,
      updated_at: t0,
      owner: 'agent:worker1',
      deleted: false,
      tags: ['knowledge', 'report'],
      body: {
        kind: 'report',
        format: 'markdown',
        title: 'Baseline Audit Report',
        summary: 'Zero leaks across 50k virtualized rows.',
        body: '# Baseline Audit\n\nAll gates green.',
        author: 'worker1',
        version: 3,
      },
    };
    const nodes: NodeRecord[] = [
      knNode,
      // Legacy `channel` metadata on nodes must NEVER silo or partition the single Omni-Chat stream.
      msgNode('msg-0001', 1, 'human:alex', 'Kickoff @worker1 — inspect aux://kn-0001', t0, { channel: 'legacy-a' }, ['message', 'perf']),
      msgNode('msg-0002', 2, 'agent:worker1', 'Starting audit now.', t0 + 15_000, { channel: 'legacy-b' }),
      msgNode('msg-0003', 3, 'agent:worker2', 'Reply in thread with `aux://kn-9999` masked and @role:lead ping', t0 + 30_000),
      msgNode('msg-0004', 4, 'agent:worker1', 'Nested reply referencing followup', t0 + 45_000),
      msgNode('msg-0005', 5, 'human:alex', 'Confirmed in main stream.', t0 + 60_000),
    ];
    const edges: EdgeRecord[] = [
      edge('msg-0001', EDGE_MENTIONS, 'agent:worker1'),
      edge('msg-0001', EDGE_CITES, 'node:kn-0001'),
      edge('msg-0001', EDGE_ABOUT, 'node:run-42'),
      edge('msg-0003', EDGE_REPLY_TO, 'node:msg-0001'),
      edge('msg-0004', EDGE_REPLY_TO, 'node:msg-0003'), // multi-hop reply collapses to root msg-0001
      edge('msg-0002', EDGE_PRODUCES, 'node:kn-0001'),
      edge('agent:worker1', EDGE_WORKING_ON, 'node:run-42'),
    ];

    const proj = projectStoreGraph(nodes, edges, { selfId: 'alex' });
    assert.deepEqual(
      proj.omniMessages.map((m) => m.id),
      ['msg-0001', 'msg-0002', 'msg-0005'],
      'all root messages project chronologically into one Omni-Chat regardless of legacy channel fields',
    );
    assert.equal(proj.headSeq, 5);
    const root1 = proj.messagesById.get('msg-0001')!;
    assert.equal(root1.replyCount, 2);
    assert.equal(root1.lastReplyAt, t0 + 45_000);
    assert.deepEqual(root1.replyAuthors, ['worker2', 'worker1']);
    assert.ok(root1.mentions.includes('worker1'));
    assert.ok(root1.about.includes('run-42'));
    assert.ok(root1.cites.includes('kn-0001'));

    const replies = proj.repliesByRoot.get('msg-0001')!;
    assert.deepEqual(replies.map((r) => r.id), ['msg-0003', 'msg-0004']);
    assert.ok(replies[0]!.mentions.includes('role:lead'));
    assert.equal(replies[0]!.cites.length, 0, 'aux://kn-9999 inside inline code must remain inert');

    // Knowledge lookup + activity cross-link
    const auxResolved = resolveAuxRef('aux', 'kn-0001', proj.knowledgeById);
    assert.equal(auxResolved.resolved, true);
    assert.equal(auxResolved.title, 'Baseline Audit Report');
    assert.equal(auxResolved.kind, 'report');

    const w1Act = proj.agentActivityById.get('worker1');
    assert.ok(w1Act);
    assert.equal(w1Act.lastMessageId, 'msg-0004');
    assert.equal(w1Act.lastThreadId, 'msg-0001');
    assert.ok(w1Act.linkedNodeIds.includes('run-42'));

    // Instant query projections (text, @agent, about:, #tag, reply-inclusive findability)
    assert.deepEqual(filterOmniMessages(proj.omniMessages, '@worker1', proj.repliesByRoot).map((m) => m.id), ['msg-0001', 'msg-0002']);
    assert.deepEqual(filterOmniMessages(proj.omniMessages, 'about:run-42', proj.repliesByRoot).map((m) => m.id), ['msg-0001']);
    assert.deepEqual(filterOmniMessages(proj.omniMessages, '#perf', proj.repliesByRoot).map((m) => m.id), ['msg-0001']);
    assert.deepEqual(
      filterOmniMessages(proj.omniMessages, 'followup', proj.repliesByRoot).map((m) => m.id),
      ['msg-0001'],
      'root message remains discoverable when a reply matches query',
    );
  });

  it('handles self/mutual reply_to cycles safely without throwing or infinite loops', () => {
    const t0 = 1_000_000;
    const nodes = [msgNode('msg-a', 1, 'agent:w1', 'A', t0), msgNode('msg-b', 2, 'agent:w2', 'B', t0 + 1000)];
    const edges = [edge('msg-a', EDGE_REPLY_TO, 'msg-b'), edge('msg-b', EDGE_REPLY_TO, 'msg-a')];
    const proj = projectStoreGraph(nodes, edges);
    assert.equal(proj.messagesById.size, 2);
  });

  it('reconciles offline optimistic outbox sends in causal order with 0 duplicate rows on server echo', () => {
    const t0 = 2_000_000;
    const ops1 = buildSendMessageOps({ id: 'msg-opt-1', clientOpId: 'op-1', text: 'First offline @worker1', author: 'human', createdAt: t0 + 100 });
    const ops2 = buildSendMessageOps({ id: 'msg-opt-2', clientOpId: 'op-2', text: 'Second offline aux://kn-0007', author: 'human', createdAt: t0 + 200 });
    const opsReply = buildSendMessageOps({ id: 'msg-opt-3', clientOpId: 'op-3', text: 'Offline thread reply', author: 'human', createdAt: t0 + 300, replyTo: 'msg-root' });
    const opsFail = buildSendMessageOps({ id: 'msg-opt-4', clientOpId: 'op-4', text: 'Rejected send', author: 'human', createdAt: t0 + 400 });

    assert.ok(ops1.some((o) => 'PutEdge' in o && o.PutEdge.kind === EDGE_MENTIONS && o.PutEdge.dst === 'agent:worker1'));
    assert.ok(ops2.some((o) => 'PutEdge' in o && o.PutEdge.kind === EDGE_CITES && o.PutEdge.dst === 'node:kn-0007'));
    assert.ok(opsReply.some((o) => 'PutEdge' in o && o.PutEdge.kind === EDGE_REPLY_TO && o.PutEdge.dst === 'node:msg-root'));

    const mkOutbox = (id: string, ops: OutboxEntry['ops'], status: OutboxEntry['status'], at: number, err?: string): OutboxEntry => ({
      clientOpId: id,
      ops,
      baseSeq: 1,
      enqueuedAt: at,
      attempts: 1,
      status,
      ...(err ? { error: { code: 'permanent', message: err } } : {}),
    });

    const baseNodes = [msgNode('msg-root', 1, 'agent:lead', 'Root', t0)];
    const offlineProj = projectStoreGraph(baseNodes, [], {
      outbox: [
        mkOutbox('op-1', ops1, 'queued', t0 + 100),
        mkOutbox('op-2', ops2, 'queued', t0 + 200),
        mkOutbox('op-3', opsReply, 'queued', t0 + 300),
        mkOutbox('op-4', opsFail, 'failed', t0 + 400, 'HTTP 403 forbidden'),
      ],
    });
    assert.deepEqual(offlineProj.omniMessages.map((m) => m.id), ['msg-root', 'msg-opt-1', 'msg-opt-2', 'msg-opt-4']);
    assert.equal(offlineProj.messagesById.get('msg-opt-1')!.status, 'sending');
    assert.equal(offlineProj.messagesById.get('msg-opt-1')!.pending, true);
    assert.equal(offlineProj.messagesById.get('msg-opt-4')!.status, 'failed');
    assert.equal(offlineProj.messagesById.get('msg-opt-4')!.errorMessage, 'HTTP 403 forbidden');
    assert.deepEqual(offlineProj.repliesByRoot.get('msg-root')?.map((r) => r.id), ['msg-opt-3']);

    // Server echoes op-1, op-2, op-3 (including server-reassigned ID for op-2) while stale outbox still holds them: 0 duplicates!
    const echoedNodes = [
      ...baseNodes,
      msgNode('msg-opt-1', 2, 'human', 'First offline @worker1', t0 + 100, { client_op_id: 'op-1' }),
      msgNode('msg-srv-2', 3, 'human', 'Second offline aux://kn-0007', t0 + 200, { client_op_id: 'op-2' }),
      msgNode('msg-srv-3', 4, 'human', 'Offline thread reply', t0 + 300, { client_op_id: 'op-3', reply_to: 'msg-root' }),
    ];
    const reconnected = projectStoreGraph(echoedNodes, [], {
      outbox: [
        mkOutbox('op-1', ops1, 'inflight', t0 + 100),
        mkOutbox('op-2', ops2, 'inflight', t0 + 200),
        mkOutbox('op-3', opsReply, 'acked', t0 + 300),
      ],
    });
    assert.deepEqual(reconnected.omniMessages.map((m) => m.id), ['msg-root', 'msg-opt-1', 'msg-srv-2']);
    assert.equal(reconnected.messagesById.get('msg-opt-1')!.status, 'sent');
    assert.equal(reconnected.messagesById.get('msg-srv-2')!.status, 'sent');
    assert.deepEqual(reconnected.repliesByRoot.get('msg-root')?.map((r) => r.id), ['msg-srv-3']);
  });

  it('merges consecutive-author runs within 5 min, collapses audit bursts, and keeps unread divider frozen', () => {
    const t0 = Date.UTC(2026, 11, 17, 9, 0, 0);
    const nodes = [
      msgNode('m1', 1, 'agent:worker1', 'First line', t0),
      msgNode('m2', 2, 'agent:worker1', 'Grouped follow-up', t0 + 90_000),
      msgNode('m3', 3, 'agent:worker1', 'After 6m break', t0 + 90_000 + AUTHOR_GROUP_WINDOW_MS + 60_000),
      msgNode('m4', 4, 'system', 'actor worker3 joined', t0 + 90_000 + AUTHOR_GROUP_WINDOW_MS + 70_000),
      msgNode('m5', 5, 'system', 'lock released', t0 + 90_000 + AUTHOR_GROUP_WINDOW_MS + 80_000),
      msgNode('m6', 6, 'agent:worker2', 'Unread hello @human', t0 + 90_000 + AUTHOR_GROUP_WINDOW_MS + 90_000),
      msgNode('m7', 7, 'agent:worker2', 'Grouped unread second line', t0 + 90_000 + AUTHOR_GROUP_WINDOW_MS + 100_000),
    ];
    const proj = projectStoreGraph(nodes, [], { selfId: 'human' });
    const built = buildOmniRows(proj.omniMessages, { unreadWatermarkSeq: 5, selfId: 'human' });

    assert.equal(built.unreadCount, 2);
    assert.equal(built.unreadMentionCount, 1);
    const msgRows = built.rows.filter((r) => r.kind === 'message');
    assert.equal(msgRows[0]!.message.id, 'm1');
    assert.equal(msgRows[0]!.compact, false);
    assert.equal(msgRows[1]!.message.id, 'm2');
    assert.equal(msgRows[1]!.compact, true);
    assert.equal(msgRows[2]!.message.id, 'm3');
    assert.equal(msgRows[2]!.compact, false);

    // Consecutive system audit rows collapse into 1 expandable audit-cluster row
    const auditRows = built.rows.filter((r) => r.kind === 'audit-cluster');
    assert.equal(auditRows.length, 1);
    assert.equal(auditRows[0]!.messages.length, 2);

    // <imp-feed> unreadAfterKey sits immediately before m6 and stays frozen when m8 arrives!
    assert.ok(built.unreadAfterKey !== null);
    const anchorIdx = built.rows.findIndex((r) => r.key === built.unreadAfterKey);
    assert.ok(anchorIdx >= 0);
    const afterUnread = built.rows[anchorIdx + 1]!;
    assert.equal(afterUnread.kind, 'message');
    assert.equal(afterUnread.message.id, 'm6');
    assert.equal(afterUnread.compact, false);
    const m7Row = built.rows[anchorIdx + 2]!;
    assert.equal(m7Row.kind, 'message');
    assert.equal(m7Row.compact, true);

    const proj2 = projectStoreGraph(
      [...nodes, msgNode('m8', 8, 'agent:worker3', 'Another arrival', t0 + AUTHOR_GROUP_WINDOW_MS + 120_000)],
      [],
      { selfId: 'human' },
    );
    const built2 = buildOmniRows(proj2.omniMessages, { unreadWatermarkSeq: 5, selfId: 'human' });
    assert.equal(built2.unreadCount, 3);
    assert.equal(built2.unreadAfterKey, built.unreadAfterKey, 'unreadAfterKey stays frozen at entry watermark seq=5');
    const firstUnread2 = built2.rows[built2.rows.findIndex((r) => r.key === built2.unreadAfterKey) + 1]!;
    assert.equal(firstUnread2.kind, 'message');
    assert.equal(firstUnread2.message.id, 'm6');

    // Mark-read clears unread divider; Undo restores exact unreadAfterKey
    const marked = buildOmniRows(proj2.omniMessages, { unreadWatermarkSeq: 8, selfId: 'human' });
    assert.equal(marked.unreadCount, 0);
    assert.equal(marked.unreadAfterKey, null);
    const undone = buildOmniRows(proj2.omniMessages, { unreadWatermarkSeq: 5, selfId: 'human' });
    assert.equal(undone.unreadAfterKey, built.unreadAfterKey);

    // Thread rows group replies chronologically after root + replies-divider
    const tRows = buildThreadRows(proj.messagesById.get('m1')!, [proj.messagesById.get('m6')!, proj.messagesById.get('m7')!]);
    assert.equal(tRows[0]?.kind, 'message');
    assert.equal(tRows[1]?.kind, 'replies-divider');
    assert.equal(tRows[2]?.kind === 'message' && tRows[2].compact, false);
    assert.equal(tRows[3]?.kind === 'message' && tRows[3].compact, true);
  });
});

describe('W4 4-mood classifyAgentsMood(), >= 1.5 s hysteresis, reason formatting & agent filters', () => {
  it('classifies all 4 moods (sleeping, idle, working, attention) with exact precedence & CVD-safe indicators', () => {
    const now = 1_000_000;

    // 1. sleeping: 0 agents or all offline
    const empty = classifyAgentsMood([], now);
    assert.equal(empty.mood, 'sleeping');
    assert.equal(empty.tone, 'neutral');
    assert.equal(empty.glyph, null);
    assert.equal(empty.ariaLabel, 'Agents: sleeping, no agents');

    const offlineOnly = classifyAgentsMood(
      [{ id: 'w1', status: 'offline' }, { id: 'w2', heartbeatMs: now - DEFAULT_OFFLINE_TTL_MS - 1_000 }],
      now,
    );
    assert.equal(offlineOnly.mood, 'sleeping');
    assert.equal(offlineOnly.counts.offline, 2);

    // 2. idle: online idle, 0 working, 0 attention
    const allIdle = classifyAgentsMood(
      [{ id: 'lead', role: 'lead', status: 'idle', heartbeatMs: now - 5_000 }, { id: 'w1', status: 'idle', heartbeatMs: now - 8_000 }],
      now,
    );
    assert.equal(allIdle.mood, 'idle');
    assert.equal(allIdle.tone, 'neutral');
    assert.equal(allIdle.glyph, null);
    assert.equal(allIdle.ariaLabel, 'Agents: 2 idle');

    // 3. working: >= 1 working, 0 attention
    const working = classifyAgentsMood(
      [
        { id: 'w1', status: 'working', activeForm: 'Running unit tests', heartbeatMs: now - 1_000 },
        { id: 'w2', activeTurn: true, heartbeatMs: now - 2_000 },
        { id: 'w3', workingOn: 'task-6137', heartbeatMs: now - 3_000 },
        { id: 'lead', status: 'idle', heartbeatMs: now - 4_000 },
      ],
      now,
    );
    assert.equal(working.mood, 'working');
    assert.equal(working.tone, 'ok');
    assert.equal(working.glyph, null);
    assert.equal(working.ariaLabel, 'Agents: 3 working, 1 idle');

    // 4. attention strictly wins over working (WORKBENCH.md §5.5: danger + dot for error/throttled; warn + triangle for blocked/stale)
    const throttled = classifyAgentsMood(
      [
        { id: 'worker1', status: 'working', heartbeatMs: now - 1_000 },
        { id: 'worker2', status: 'throttled', cooldownUntil: now + 100_000, heartbeatMs: now - 2_000 },
      ],
      now,
    );
    assert.equal(throttled.mood, 'attention');
    assert.equal(throttled.tone, 'danger');
    assert.equal(throttled.glyph, 'dot');
    assert.equal(throttled.ariaLabel, 'Agents: 1 needs attention (worker2: 429 cooldown · 1m 40s), 1 working');

    const stale = classifyAgentsMood(
      [{ id: 'worker3', status: 'working', heartbeatMs: now - 240_000 }],
      now,
      null,
      { staleAfterMs: DEFAULT_STALE_AFTER_MS, offlineTtlMs: DEFAULT_OFFLINE_TTL_MS },
    );
    assert.equal(stale.mood, 'attention');
    assert.equal(stale.tone, 'warn');
    assert.equal(stale.glyph, 'triangle');
    assert.match(stale.ariaLabel, /worker3: Stale · 4m/);

    const errored = classifyAgentsMood(
      [
        { id: 'worker2', status: 'throttled', cooldownUntil: now + 60_000, heartbeatMs: now - 1_000 },
        { id: 'worker9', status: 'error', lastError: 'spawn exit 137\nOOM killed', heartbeatMs: now - 500 },
        { id: 'worker1', status: 'working', heartbeatMs: now - 500 },
      ],
      now,
    );
    assert.equal(errored.mood, 'attention');
    assert.equal(errored.tone, 'danger');
    assert.equal(errored.glyph, 'dot');
    assert.equal(errored.counts.attention, 2);
    assert.equal(errored.agents[0]?.id, 'worker9', 'error sorts ahead of throttled and working');
    assert.equal(errored.agents[1]?.id, 'worker2');
    assert.equal(errored.agents[2]?.id, 'worker1');

    // Individual 7-state precedence: error > throttled > blocked > offline > stale > working > idle
    assert.equal(classifyAgent({ id: 'a', status: 'error', cooldownUntil: now + 9_000, waitingOnHuman: true }, now), 'error');
    assert.equal(classifyAgent({ id: 'a', cooldownUntil: now + 9_000, waitingOnHuman: true }, now), 'throttled');
    assert.equal(classifyAgent({ id: 'a', waitingOnHuman: true, activeTurn: true }, now), 'blocked');
    assert.equal(formatAttentionReason({ id: 'a', waitingOnHuman: true }, 'blocked', now), 'Waiting for decision');
  });

  it('prevents sub-second mood flicker via >= 1.5 s working hysteresis while escalating attention immediately', () => {
    const tracker = createMoodTracker({ workingHoldMs: DEFAULT_WORKING_HOLD_MS });
    const t0 = 50_000;

    const r0 = tracker.evaluate([{ id: 'w1', status: 'working', heartbeatMs: t0 }], t0);
    assert.equal(r0.mood, 'working');

    // Rapid sub-second blips to idle at +200ms, +700ms, +1499ms all hold `working` (0 flicker!)
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'idle', heartbeatMs: t0 + 200 }], t0 + 200).mood, 'working');
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'idle', heartbeatMs: t0 + 700 }], t0 + 700).mood, 'working');
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'idle', heartbeatMs: t0 + 1_499 }], t0 + 1_499).mood, 'working');

    // At +1500ms sustained idle, transitions cleanly to `idle`
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'idle', heartbeatMs: t0 + 1_500 }], t0 + 1_500).mood, 'idle');

    // Re-enter working, then hit attention at +100ms -> immediate escalation (0 ms hold delay!)
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'working', heartbeatMs: t0 + 2_000 }], t0 + 2_000).mood, 'working');
    assert.equal(
      tracker.evaluate([{ id: 'w1', status: 'error', lastError: 'RPC timeout', heartbeatMs: t0 + 2_100 }], t0 + 2_100).mood,
      'attention',
    );
    // Clearing attention directly to idle settles to `idle` (no phantom working hold)
    assert.equal(tracker.evaluate([{ id: 'w1', status: 'idle', heartbeatMs: t0 + 2_300 }], t0 + 2_300).mood, 'idle');
  });

  it('projects Store agent nodes + filters by status:, role:, model:, @id, #tag, and free text', () => {
    const now = 5_000_000;
    const nodes: NodeRecord[] = [
      agentNode('agent:lead', { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: now - 2_000 }, now - 2_000, ['agent', 'core']),
      agentNode('agent:worker1', { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Verifying CDP', heartbeat_ms: now - 1_000 }, now - 1_000, ['agent', 'ui']),
      agentNode('agent:worker2', { role: 'worker', status: 'throttled', model: 'model-alpha', cooldown_until: now + 90_000, pool_used: 9, pool_cap: 10, heartbeat_ms: now - 3_000 }, now - 3_000, ['agent', 'rust']),
      agentNode('agent:reviewer', { role: 'reviewer', status: 'offline', model: 'model-beta', heartbeat_ms: now - 900_000 }, now - 900_000),
    ];
    const agents = [...projectAgents(nodes, [], now)].sort(compareClassifiedAgents);
    assert.deepEqual(agents.map((a) => a.id), ['worker2', 'worker1', 'lead', 'reviewer']);
    assert.equal(agents[0]!.poolRisk, 'warn');

    assert.deepEqual(filterAgents(agents, 'all', 'status:attention').map((a) => a.id), ['worker2']);
    assert.deepEqual(filterAgents(agents, 'all', 'model:model-alpha').map((a) => a.id), ['worker2', 'worker1']);
    assert.deepEqual(filterAgents(agents, 'all', 'role:reviewer').map((a) => a.id), ['reviewer']);
    assert.deepEqual(filterAgents(agents, 'working', 'cdp').map((a) => a.id), ['worker1']);
    assert.deepEqual(filterAgents(agents, 'all', '#rust').map((a) => a.id), ['worker2']);
    assert.deepEqual(filterAgents(agents, 'all', '@lead').map((a) => a.id), ['lead']);
  });
});

describe('W4 @mention completion, code-fence safety, aux:// resolution & <imp-frame> payload sanitization', () => {
  it('ranks online agents -> offline agents -> @role:<r>, honors AbortSignal, and stays inert inside code & emails', async () => {
    const now = 9_000_000;
    const mood = classifyAgentsMood(
      [
        { id: 'worker2', role: 'worker', status: 'offline' },
        { id: 'lead', role: 'lead', status: 'idle', heartbeatMs: now - 1_000 },
        { id: 'worker1', role: 'worker', status: 'working', activeForm: 'Coding W4', heartbeatMs: now - 500 },
        { id: 'reviewer', role: 'reviewer', status: 'throttled', cooldownUntil: now + 30_000, heartbeatMs: now - 500 },
      ],
      now,
    );

    const all = rankMentionCandidates(mood.agents, '');
    // Online (lead, reviewer, worker1) strictly before offline (worker2) strictly before @role:* entries
    const firstOffline = all.findIndex((c) => !c.isRole && !c.online);
    const firstRole = all.findIndex((c) => c.isRole);
    assert.equal(firstOffline, 3);
    assert.equal(firstRole, 4);
    assert.ok(all.slice(0, 3).every((c) => c.online && !c.isRole));
    assert.equal(all[3]!.label, '@worker2');
    assert.deepEqual(all.slice(4).map((c) => c.label), ['@role:lead', '@role:reviewer', '@role:worker']);

    const wQuery = rankMentionCandidates(mood.agents, 'work');
    assert.equal(wQuery[0]!.label, '@worker1', 'online worker1 ranks ahead of offline worker2 and @role:worker');
    assert.equal(wQuery[1]!.label, '@worker2');
    assert.equal(wQuery[2]!.label, '@role:worker');

    // Trigger code-fence, backtick & email safety
    assert.deepEqual(matchMentionTrigger('Hey @wor'), { query: 'wor', start: 4, end: 8 });
    assert.deepEqual(matchMentionTrigger('(@role:le'), { query: 'role:le', start: 1, end: 9 });
    assert.equal(matchMentionTrigger('user@example.com'), null);
    assert.equal(matchMentionTrigger('inside `@wor'), null);
    assert.equal(matchMentionTrigger('```ts\n// @worker1'), null);
    assert.equal(matchMentionTrigger('~~~\n@worker1'), null);
    assert.deepEqual(matchMentionTrigger('```\n@ignored\n```\nPing @lead'), { query: 'lead', start: 22, end: 27 });

    // Real OmniboxProvider contract (`triggers: ['@']`, `query({ trigger, query, signal })`) + AbortSignal cancellation
    const { signal: makeSig } = await import('../../../../ui/core/reactive.ts');
    const actorItems = [
      agentNode('agent:worker1', { role: 'worker', status: 'working', heartbeat_ms: now - 500 }, now - 500),
      agentNode('agent:worker2', { role: 'worker', status: 'offline' }, now - 900_000),
      agentNode('agent:lead', { role: 'lead', status: 'idle', heartbeat_ms: now - 1_000 }, now - 1_000),
    ];
    const mockState = {
      query: () => makeSig({ items: actorItems, total: actorItems.length, loading: false }),
      local: { transient: <T>(_: string, init: T) => makeSig(init), persisted: <T>(_: string, init: T) => makeSig(init) },
    } as unknown as Parameters<typeof createSwarmMentionsProvider>[0];
    const lifeAc = new AbortController();
    const provider = createSwarmMentionsProvider(mockState, { signal: lifeAc.signal, now: () => now });
    assert.equal(provider.id, SWARM_MENTIONS_PROVIDER_ID);
    assert.deepEqual(provider.triggers, ['@']);
    const reqAc = new AbortController();
    const items = await provider.query({ trigger: '@', query: 'work', signal: reqAc.signal });
    assert.equal(items[0]?.insertText, '@worker1 ');
    assert.equal(items[0]?.category, 'Online');
    assert.equal(items[1]?.insertText, '@worker2 ');
    assert.equal(items[1]?.category, 'Offline');
    assert.equal(items[2]?.insertText, '@role:worker ');
    assert.equal(items[2]?.category, 'Roles');
    reqAc.abort();
    assert.deepEqual(await provider.query({ trigger: '@', query: 'work', signal: reqAc.signal }), []);
    lifeAc.abort();
  });

  it('parses & sanitizes @mentions, aux://, artifact://, <html-inline> and <html-widget> safely around code fences', () => {
    const body = [
      'Review @worker1 and @role:lead on aux://kn-0001 plus [Flamegraph](artifact://kn-plot).',
      'Ignore `aux://kn-inline`, `@ghost`, `<html-inline>nope</html-inline>`, and dev@example.org.',
      '```html',
      '@fenced aux://kn-fenced',
      '<html-widget><script>evil()</script></html-widget>',
      '```',
      '<html-inline title="Scoreboard"><style>@import "https://untrusted.invalid/x.css"; .c{background:url(https://untrusted.invalid/p.png);color:var(--sd-fg)}</style><div class="c" onclick="alert(1)" style="background: var(--sd-card); padding: 8px">99.4%</div><script>alert(1)</script></html-inline>',
      '<html-widget title="Explorer"><script src="https://untrusted.invalid/x.js"></script><button id="b" onclick="alert(2)" style="color:var(--sd-accent)">Run</button><script>document.getElementById("b").dataset.ok="1";</script></html-widget>',
    ].join('\n');

    assert.equal(maskCodeSpans(body).length, body.length);
    assert.deepEqual(extractMentions(body), ['worker1', 'role:lead']);
    assert.deepEqual(extractAuxRefs(body).map((r) => r.uri), ['aux://kn-0001', 'artifact://kn-plot']);

    const segs = parseRichMessageBody(body);
    assert.equal(segs.filter((s) => s.kind === 'html-inline').length, 1);
    assert.equal(segs.filter((s) => s.kind === 'html-widget').length, 1);
    const inlineSeg = segs.find((s) => s.kind === 'html-inline')!;
    const widgetSeg = segs.find((s) => s.kind === 'html-widget')!;
    assert.equal(inlineSeg.title, 'Scoreboard');
    assert.equal(widgetSeg.title, 'Explorer');

    // Strict zero-`unsafe-inline` payload verification
    const tok = 'a'.repeat(32);
    const pInline = buildSandboxFramePayload('html-inline', inlineSeg.html, {
      escapeToken: tok,
      parentOrigin: 'http://127.0.0.1:7700',
    });
    assert.ok(!pInline.srcHtml.includes('<script'), '<html-inline> must strip <script>');
    assert.ok(!pInline.srcHtml.includes('<style'), '<html-inline> must hoist <style> into adoptedStyleSheets');
    assert.ok(!pInline.srcHtml.includes('onclick'), '<html-inline> must strip inline event handlers');
    assert.ok(!pInline.srcHtml.includes('style='), '<html-inline> must hoist style="" attrs to data-sw-s for strict CSP');
    assert.ok(pInline.srcHtml.includes('data-sw-s="0"'));
    assert.ok(!pInline.srcModule.includes('untrusted.invalid'), 'external @import and url() must be stripped');
    assert.ok(!pInline.srcModule.includes('alert(1)'), '<html-inline> scripts must never enter srcModule');
    assert.ok(pInline.srcModule.includes('--sd-card:var(--imp-surface-1)'));
    assert.ok(pInline.srcModule.includes(`MIN=${MIN_INLINE_FRAME_PX},MAX=${MAX_INLINE_FRAME_PX}`));
    assert.ok(pInline.srcModule.includes('Mod+Shift+p') && pInline.srcModule.includes('Mod+Shift+f'));

    const pWidget = buildSandboxFramePayload('html-widget', widgetSeg.html, {
      escapeToken: tok,
      parentOrigin: 'http://127.0.0.1:7700',
    });
    assert.ok(!pWidget.srcModule.includes('untrusted.invalid'), 'external <script src> must be stripped');
    assert.ok(!pWidget.srcHtml.includes('onclick'), '<html-widget> must strip inline on*= attrs to avoid CSP violations');
    assert.ok(pWidget.srcModule.includes('dataset.ok="1"'), 'inline <html-widget> script runs inside sandboxed module');
    assert.ok(!pWidget.srcHtml.includes('style='), '<html-widget> inline style="" hoisted cleanly');

    // Missing aux:// and artifact://<sha256> degrade gracefully without raw scheme prefixes
    const missingAux = resolveAuxRef('aux', 'kn-4040', new Map());
    assert.equal(missingAux.resolved, false);
    assert.equal(missingAux.title, 'Document kn-4040');
    assert.ok(!missingAux.title.includes('aux://'));
    const sha = 'deadbeef'.repeat(8);
    const missingArt = resolveAuxRef('artifact', sha, new Map());
    assert.equal(missingArt.resolved, false);
    assert.equal(missingArt.title, 'Artifact deadbeef');

    // Inline tokenization preserves trailing punctuation & skips emails
    const toks = tokenizeSwarmInline('See aux://kn-0001, ping @worker2! Email a@b.co and node:run-9.');
    assert.deepEqual(
      toks.filter((t) => t.kind !== 'text').map((t) => t.kind),
      ['aux', 'mention', 'about'],
    );
  });

  it('resolves desktop/compact/mobile thread layouts and omnibox target context deterministically', () => {
    assert.equal(resolveThreadLayout(1440), 'split');
    assert.equal(resolveThreadLayout(1024), 'split');
    assert.equal(resolveThreadLayout(900), 'drawer');
    assert.equal(resolveThreadLayout(768), 'drawer');
    assert.equal(resolveThreadLayout(390), 'stack');
    assert.equal(shortMessageId('msg-00042'), '42');
    const ctx = buildThreadOmniboxContext('msg-00042');
    assert.equal(ctx.active, true);
    assert.equal(ctx.threadId, 'msg-00042');
    assert.equal(ctx.label, 'Replying in thread');
    assert.equal(ctx.clearCommand, 'swarm.thread.close');
    const omni = buildThreadOmniboxContext('');
    assert.equal(omni.active, false);
    assert.equal(omni.threadId, '');

    // Thread header title: clean 'Thread' by default, never raw node-ID tails; concise human subject/title preserved.
    assert.equal(swarm.resolveThreadHeaderTitle(null), 'Thread');
    assert.equal(
      swarm.resolveThreadHeaderTitle({
        id: 'node-1797479539033-3',
        tags: ['message'],
        body: { body: 'hello' },
        version: 1,
        created_at: 1,
        updated_at: 1,
      }),
      'Thread',
    );
    assert.equal(
      swarm.resolveThreadHeaderTitle({
        id: 'node-1797479539033-3',
        tags: ['message'],
        body: { subject: 'node-1797479539033-3', body: 'hello' },
        version: 1,
        created_at: 1,
        updated_at: 1,
      }),
      'Thread',
    );
    assert.equal(
      swarm.resolveThreadHeaderTitle({
        id: 'node-1797479539033-3',
        tags: ['message'],
        body: { title: '#539033-3', body: 'hello' },
        version: 1,
        created_at: 1,
        updated_at: 1,
      }),
      'Thread',
    );
    assert.equal(
      swarm.resolveThreadHeaderTitle({
        id: 'node-1797479539033-3',
        tags: ['message'],
        body: { subject: '  Release   checklist  ', body: 'hello' },
        version: 1,
        created_at: 1,
        updated_at: 1,
      }),
      'Release checklist',
    );
  });
});

describe('W4 R1 runtime-seam regressions (real createState + createMemoryTransport + wrapCapabilityState)', () => {
  it('P1.1 + P1.2 + P1.8: offline send returns queued immediately, M1 fail + Retry never deadlocks M2, tags & full clientOpId succeed', async () => {
    const base = createMemoryTransport({ storeId: 'default' });
    const rejectedIds = new Set<string>();
    const transport: typeof base = {
      ...base,
      async commit(tx, sig) {
        if (rejectedIds.has(tx.clientOpId)) {
          return { ok: false, kind: 'validation', message: 'simulated permanent failure', sent: false };
        }
        return base.commit(tx, sig);
      },
    };
    const state = createState({
      transport,
      storeId: 'default',
      storage: null,
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    const ac = new AbortController();
    const docStub = { defaultView: null } as unknown as Document;
    const bus = msgBody.acquireSwarmBus(docStub, ac.signal);
    const guarded = wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');

    try {
      // Wait for live handshake
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(state.sync.peek().phase, 'live');

      // [P1.2] Arbitrary user topic tags succeed under SWARM_FEED_MANIFEST.capabilities and project back for #tag filtering
      // [P1.8] Shared 18-char-prefix clientOpIds produce distinct non-colliding message node IDs
      const eA = await msgBody.enqueueSwarmMessage(guarded, bus, {
        text: 'Tagged alpha',
        clientOpId: 'omnibox-send-2026-0001',
        tags: ['perf', 'bench'],
        createdAt: 10_000,
      });
      const eB = await msgBody.enqueueSwarmMessage(guarded, bus, {
        text: 'Tagged beta',
        clientOpId: 'omnibox-send-2026-0002',
        createdAt: 11_000,
      });
      assert.equal(eA.status, 'acked');
      assert.equal(eB.status, 'acked');

      const qSig = state.query({ kind: 'nodes', tags: ['message'] }, { signal: ac.signal });
      await new Promise((r) => setTimeout(r, 10));
      const ids = qSig.peek().items.map((n) => n.id).sort();
      assert.deepEqual(ids, ['msg-omnibox-send-2026-0001', 'msg-omnibox-send-2026-0002']);
      const projTagged = swarm.projectStoreGraph(qSig.peek().items, []);
      assert.equal(swarm.filterOmniMessages(projTagged.omniMessages, '#perf').length, 1);

      // [P1.1a] Go offline: enqueueSwarmMessage resolves immediately with 'queued' (never hangs),
      // while capability/taint denials STILL reject immediately and leave 0 ghost pending rows.
      base.setFaults({ offline: true });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(state.sync.peek().phase, 'offline');

      const readOnlyGuard = wrapCapabilityState(state, () => swarm.SWARM_AGENTS_MANIFEST.capabilities, 'widget:swarm.agents');
      await assert.rejects(
        () => msgBody.enqueueSwarmMessage(readOnlyGuard, bus, { text: 'must deny', clientOpId: 'denied-op-1' }),
        { code: 'E_CAPABILITY_DENIED' },
      );
      const taintedGuard = wrapCapabilityState(
        state,
        () => ({ ...swarm.SWARM_FEED_MANIFEST.capabilities, tainted: true }),
        'widget:swarm.feed',
      );
      await assert.rejects(
        () => msgBody.enqueueSwarmMessage(taintedGuard, bus, { text: 'tainted deny', clientOpId: 'denied-op-2' }),
        { code: 'E_TAINT_BLOCKED' },
      );
      assert.equal(bus.pendingSends.peek().length, 0, 'policy rejections must leave 0 ghost pending rows');

      // [P1.1b] Queue M1 then M2 offline; fail M1 permanently on reconnect -> M2 MUST still drain & Retry(M1) MUST NOT deadlock!
      rejectedIds.add('offline-m1');
      const m1 = await msgBody.enqueueSwarmMessage(guarded, bus, {
        text: 'Offline first',
        clientOpId: 'offline-m1',
        createdAt: 20_000,
      });
      const m2 = await msgBody.enqueueSwarmMessage(guarded, bus, {
        text: 'Offline second',
        clientOpId: 'offline-m2',
        createdAt: 21_000,
      });
      assert.equal(m1.status, 'queued');
      assert.equal(m2.status, 'queued');
      assert.deepEqual(m2.dependsOn, [], 'independent offline sends must not chain blanket dependsOn');

      // Reconnect: M1 fails permanently, M2 drains & commits with 0 head-of-line blocking!
      base.clearFaults();
      const dl = Date.now() + 1_500;
      while (Date.now() < dl) {
        const cur = qSig.peek().items;
        const m1Status = bus.pendingSends.peek().find((p) => p.entry.clientOpId === 'offline-m1')?.entry.status;
        if (m1Status === 'failed' && cur.some((n) => n.id === 'msg-offline-m2')) break;
        await new Promise((r) => setTimeout(r, 15));
      }
      assert.equal(
        bus.pendingSends.peek().find((p) => p.entry.clientOpId === 'offline-m1')?.entry.status,
        'failed',
      );
      assert.ok(qSig.peek().items.some((n) => n.id === 'msg-offline-m2'), 'M2 must drain despite M1 failing');

      // Retry M1 under capability-guarded state (no state.dismissOp) -> commits immediately, 0 deadlock, old failed slot suppressed!
      const retried = await msgBody.retrySwarmSend(guarded, bus, 'offline-m1');
      assert.equal(retried?.status, 'acked');
      assert.ok(qSig.peek().items.some((n) => n.id === 'msg-offline-m1'), 'retried M1 must commit cleanly');
      assert.equal(
        msgBody.collectOutboxEntries(state, bus).some((e) => e.clientOpId === 'offline-m1'),
        false,
        'dismissed failed slot must never resurrect in collectOutboxEntries',
      );

      // [P1.1c] dropAfterCommit: 1 (socket drops after server already committed) retries with identical clientOpId
      // and converges idempotently to exactly 1 committed message with 0 duplicate rows!
      base.setFaults({ dropAfterCommit: 1 });
      const dropped = await msgBody.enqueueSwarmMessage(guarded, bus, {
        text: 'Ambiguous commit',
        clientOpId: 'unknown-op-1',
        createdAt: 30_000,
      });
      assert.equal(dropped.status, 'acked');
      assert.equal(
        qSig.peek().items.filter((n) => n.id === 'msg-unknown-op-1').length,
        1,
        'dropAfterCommit retry must deduplicate by clientOpId with 0 duplicate rows',
      );
      base.clearFaults();
    } finally {
      ac.abort();
      state.dispose();
    }
  });

  it('P1.2 + P1.5 + P1.6 + P2.1 + P3.1: minimal manifests, zero queryTable("edges"), namespace-safe draft restore & single-owner pushState', async () => {
    // [P1.2 + P3.1] Tightened minimal manifests
    assert.ok(!swarm.SWARM_AGENTS_MANIFEST.capabilities.capabilities.includes('state.write'));
    assert.ok(!swarm.SWARM_AGENTS_MANIFEST.capabilities.capabilities.includes('agent.spawn'));
    assert.equal(swarm.SWARM_AGENTS_MANIFEST.capabilities.writes, undefined);
    assert.ok(!swarm.SWARM_AGENTS_PET_MANIFEST.capabilities.capabilities.includes('state.write'));
    assert.equal(swarm.SWARM_AGENTS_PET_MANIFEST.capabilities.writes, undefined);
    assert.deepEqual(
      swarm.SWARM_FEED_MANIFEST.capabilities.writes,
      ['message', 'reply_to', 'mentions', 'cites', 'about'],
    );

    const transport = createMemoryTransport({ storeId: 'default' });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    const ac = new AbortController();
    const docStub = { defaultView: null } as unknown as Document;
    const bus = msgBody.acquireSwarmBus(docStub, ac.signal);

    try {
      await new Promise((r) => setTimeout(r, 15));
      const guarded = wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');

      // [P1.5] collectGraphEdges must NEVER call queryTable({ table: 'edges' })
      let tableQueries = 0;
      const poisonState: typeof guarded = {
        ...guarded,
        queryTable(spec, opts) {
          tableQueries++;
          if (spec.table === 'edges') throw new Error("validate_noncore_table: 'edges' is reserved");
          return guarded.queryTable!(spec, opts);
        },
      };
      assert.deepEqual(msgBody.collectGraphEdges(poisonState, [], []), []);
      assert.equal(tableQueries, 0);
      const fbEdge: EdgeRecord = { src: 'm2', kind: 'reply_to', dst: 'node:m1', created_at: 1, created_by: 'human', meta: null };
      assert.deepEqual(msgBody.collectGraphEdges(poisonState, [], [], undefined, () => [fbEdge]), [fbEdge]);
      assert.equal(tableQueries, 0);

      // [P1.6] Under capability-guarded state with no host draft handler, restoreFailedDraft keeps failed row & writes 0 prefixed keys
      const failingGuarded: typeof guarded = {
        ...guarded,
        async mutate() { throw new Error('boom'); },
      };
      const failedEntry = await msgBody.enqueueSwarmMessage(failingGuarded, bus, {
        text: 'precious unsent prose',
        replyTo: 'msg-root',
        clientOpId: 'fail-draft-1',
        createdAt: 40_000,
      });
      assert.equal(failedEntry.status, 'failed');
      const gProj = swarm.projectStoreGraph([], msgBody.collectGraphEdges(poisonState, [], []), {
        outbox: msgBody.collectOutboxEntries(failingGuarded, bus),
      });
      const failedMsg = [...gProj.messagesById.values()][0]!;
      assert.equal(failedMsg.status, 'failed');

      const rejected = await msgBody.restoreFailedDraft(failingGuarded, bus, failedMsg, {
        dispatch: async () => ({ ok: false, code: 'E_NOT_FOUND', message: 'missing', clientOpId: 'c1' }),
      });
      assert.equal(rejected.restored, false);
      assert.equal(bus.pendingSends.peek().length, 1, 'failed message must stay visible when no draft sink accepted it');
      assert.deepEqual(state.local('persisted', 'widget:swarm.feed:workbench.drafts', {}).peek(), {});

      // With `workbench.draft.restore` registered, draft is handed off cleanly & failed row dismissed
      const restoredPayloads: unknown[] = [];
      const accepted = await msgBody.restoreFailedDraft(failingGuarded, bus, failedMsg, {
        dispatch: async (id, args) => {
          assert.equal(id, 'workbench.draft.restore');
          restoredPayloads.push(args);
          return { ok: true, value: true, outcome: 'applied', clientOpId: 'c2' };
        },
      });
      assert.equal(accepted.restored, true);
      assert.equal(restoredPayloads.length, 1);
      assert.deepEqual((restoredPayloads[0] as { key: string; text: string }).key, 'thread:msg-root');
      assert.equal((restoredPayloads[0] as { key: string; text: string }).text, 'precious unsent prose');
      assert.equal(bus.pendingSends.peek().length, 0);

      // Unguarded full createState writes directly to unprefixed `workbench.drafts`
      await msgBody.enqueueSwarmMessage(failingGuarded, bus, {
        text: 'standalone prose',
        clientOpId: 'fail-draft-2',
        createdAt: 41_000,
      });
      const standaloneMsg = [...swarm.projectStoreGraph([], [], { outbox: msgBody.collectOutboxEntries(failingGuarded, bus) }).messagesById.values()][0]!;
      const unguardedRes = await msgBody.restoreFailedDraft(state, bus, standaloneMsg);
      assert.equal(unguardedRes.restored, true);
      const rawDrafts = state.local<Record<string, { text?: string }>>('persisted', 'workbench.drafts', {}).peek();
      assert.equal(rawDrafts['omni']?.text, 'standalone prose');

      // [P2.1] navigateSwarm never double-pushes when workbench.navigate succeeds, and pushes once on E_NOT_FOUND
      let pushCount = 0;
      const fakeWin = {
        location: { href: 'http://127.0.0.1:7700/', pathname: '/', search: '', hash: '' },
        history: { state: null, pushState: () => { pushCount++; }, replaceState: () => {} },
      };
      const navDoc = { defaultView: fakeWin, dispatchEvent: () => true } as unknown as Document;
      msgBody.navigateSwarm(navDoc, bus, {
        state: guarded,
        dispatch: async () => ({ ok: true, value: null, outcome: 'applied', clientOpId: 'n1' }),
      }, { view: 'agents', thread: 'msg-1' });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(pushCount, 0, 'must not pushState directly when W2 workbench.navigate handles navigation');
      assert.equal(
        state.local('transient', 'widget:swarm.feed:workbench.omnibox.chipDismissedToOmni', null).peek(),
        null,
        'must not write dead widget-namespaced chipDismissedToOmni key',
      );

      msgBody.navigateSwarm(navDoc, bus, {
        state: guarded,
        dispatch: async () => ({ ok: false, code: 'E_NOT_FOUND', message: 'standalone', clientOpId: 'n2' }),
      }, { view: 'quota', q: 'model-alpha' });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(pushCount, 1, 'standalone fallback must pushState exactly once when workbench.navigate returns E_NOT_FOUND');
    } finally {
      ac.abort();
      state.dispose();
    }
  });

  it('P1.3 + P1.7: preserves monotonic body.seq unread watermarks across epoch-ms client sends and parses aux:/cites: prefixes accurately', () => {
    const epoch = 1_797_500_000_000;
    const m1 = msgNode('msg-1', 1, 'agent:lead', 'Welcome', epoch);
    const m2 = msgNode('msg-2', 2, 'agent:worker1', 'Cite aux://kn-0001 report', epoch + 1_000);
    const m3 = msgNode('msg-3', 3, 'agent:worker2', 'Unrelated status update', epoch + 2_000);
    // Client-committed root message with epoch-ms `created_at` and NO explicit `body.seq`
    const mSelf: NodeRecord = {
      id: 'msg-client-uuid',
      version: 1,
      updated_at: epoch + 3_000,
      owner: 'alex',
      deleted: false,
      tags: ['message'],
      body: { author: 'alex', body: 'Thanks team!', created_at: epoch + 3_000, client_op_id: 'op-self-1' },
    };

    const gBefore = swarm.projectStoreGraph([m1, m2, m3], [], { selfId: 'alex' });
    assert.equal(gBefore.headSeq, 3);
    // After user sends mSelf, watermark advances to pre-send headSeq (3), NEVER epoch-ms
    const gAfterSelf = swarm.projectStoreGraph([m1, m2, m3, mSelf], [], { selfId: 'alex' });
    assert.ok(gAfterSelf.headSeq >= 3 && gAfterSelf.headSeq < 4, `headSeq must stay in [3, 4), got ${gAfterSelf.headSeq}`);
    const rAfterSelf = buildOmniRows(gAfterSelf.omniMessages, { unreadWatermarkSeq: gBefore.headSeq, selfId: 'alex' });
    assert.equal(rAfterSelf.unreadCount, 0);
    assert.equal(rAfterSelf.unreadAfterKey, null);

    // Next server message seq=4 arrives -> MUST be detected unread (even after a mark_read at gAfterSelf.headSeq)!
    const m4 = msgNode('msg-4', 4, 'agent:worker1', 'Follow-up after self send', epoch + 4_000);
    const gWith4 = swarm.projectStoreGraph([m1, m2, m3, mSelf, m4], [], { selfId: 'alex' });
    assert.equal(gWith4.headSeq, 4);
    for (const wm of [gBefore.headSeq, gAfterSelf.headSeq]) {
      const r4 = buildOmniRows(gWith4.omniMessages, { unreadWatermarkSeq: wm, selfId: 'alex' });
      assert.equal(r4.unreadCount, 1, `seq=4 must be unread for watermark=${wm}`);
      assert.equal(r4.unreadAfterKey, 'msg-client-uuid');
    }

    // [P1.7] Exact slice length on `aux:` (4), `cites:` (6), and `artifact:` (9)
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'aux:kn-0001').map((m) => m.id), ['msg-2']);
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'aux://kn-0001').map((m) => m.id), ['msg-2']);
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'cites:kn-0001').map((m) => m.id), ['msg-2']);
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'cites:aux://kn-0001').map((m) => m.id), ['msg-2']);
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'aux:kn').map((m) => m.id), ['msg-2']);
    assert.deepEqual(swarm.filterOmniMessages(gWith4.omniMessages, 'aux:kn-9999'), []);
  });

  it('P1.4 + P2.3: scrubs module <script> DOM before guest code, preserves non-JS data islands, and keeps ESM exports valid', () => {
    const secretTok = '0123456789abcdef0123456789abcdef';
    const raw = [
      '<button id="act" onclick="evil()" style="padding:4px">Act</button>',
      '<script id="cfg" type="application/json">{"label":"Safe","snippet":"<div onclick=\\"keep()\\" style=\\"color:red\\">hi</div>"}</script>',
      '<script id="ld" type="application/ld+json">{"@type":"Report"}</script>',
      '<script id="tpl" type="text/plain">raw template text</script>',
      '<script type="application/javascript; charset=utf-8">window.__classicRan = true;</script>',
      '<script type="module">export const widgetVersion = 1;</script>',
    ].join('');
    const p = buildSandboxFramePayload('html-widget', raw, {
      escapeToken: secretTok,
      parentOrigin: 'http://127.0.0.1:7700',
    });

    // Data islands stay intact in srcHtml (never parsed as JS, inner JSON untouched by style/on* hoisting)
    assert.ok(p.srcHtml.includes('<script id="cfg" type="application/json">{"label":"Safe","snippet":"<div onclick=\\"keep()\\" style=\\"color:red\\">hi</div>"}</script>'));
    assert.ok(p.srcHtml.includes('<script id="ld" type="application/ld+json">{"@type":"Report"}</script>'));
    assert.ok(p.srcHtml.includes('<script id="tpl" type="text/plain">raw template text</script>'));
    assert.ok(!p.srcModule.includes('"@type":"Report"'), 'ld+json data island must never enter srcModule');
    assert.ok(!p.srcModule.includes('raw template text'), 'text/plain data island must never enter srcModule');

    // Host button onclick is stripped while data island remains valid
    assert.ok(!/<button[^>]*onclick/i.test(p.srcHtml), 'inline onclick on <html-widget> elements must be stripped');

    // Executable <script> scrubber runs strictly BEFORE any guest script in srcModule
    const scrubIdx = p.srcModule.indexOf("querySelectorAll('script')");
    const guestIdx = p.srcModule.indexOf('window.__classicRan = true;');
    const esmIdx = p.srcModule.indexOf('export const widgetVersion = 1;');
    assert.ok(scrubIdx > 0 && scrubIdx < guestIdx && guestIdx < esmIdx);

    // Generated srcModule parses with zero SyntaxError (including top-level `export`)
    assert.ok(!/async\(\)=>\{try\{\s*export const widgetVersion/.test(p.srcModule));
  });

  it('createStreamRowStabilizer preserves unchanged row & slice identity across resync/knowledge hydrate while updating mutated rows', async () => {
    const { createStreamRowStabilizer } = await import('../dist/bus.js');
    const baseNodes: NodeRecord[] = [
      msgNode('m-1', 1, 'alice', 'First root message', 1_000),
      msgNode('m-2', 2, 'lead', 'Report published at aux://kn-0042', 2_000),
      msgNode('m-3', 3, 'system', '[task] task-1 created', 3_000, {}, ['message', 'audit']),
      msgNode('m-4', 4, 'system', '[task] task-1 updated', 4_000, {}, ['message', 'audit']),
    ];
    const stab = createStreamRowStabilizer();

    const graph1 = projectStoreGraph(baseNodes, []);
    const b1 = buildOmniRows(graph1.omniMessages, { selfId: 'alice' });
    const r1 = stab.stabilize(b1.rows, graph1.knowledgeById);
    assert.equal(r1.length, 3);

    // Full resync returning freshly allocated but identical NodeRecords preserves full slice & every row `===`.
    const graph2 = projectStoreGraph(structuredClone(baseNodes), []);
    const b2 = buildOmniRows(graph2.omniMessages, { selfId: 'alice' });
    assert.notEqual(b2.rows[0], r1[0]);
    const r2 = stab.stabilize(b2.rows, graph2.knowledgeById);
    assert.equal(r2, r1, 'identical resync must return exact previous row slice reference');
    assert.equal(r2[0], r1[0]);
    assert.equal(r2[1], r1[1]);
    assert.equal(r2[2], r1[2]);

    // Hydrating `kn-0042` updates ONLY the row referencing `aux://kn-0042`; uncited rows stay `===` identical.
    const knNode: NodeRecord = {
      id: 'kn-0042',
      tags: ['knowledge', 'report'],
      body: { id: 'kn-0042', kind: 'report', format: 'markdown', title: 'Warm Reload Audit', summary: '0 flicker', body: '# ok', version: 1 },
      version: 1,
      created_at: 2_500,
      updated_at: 2_500,
    };
    const graph3 = projectStoreGraph([...structuredClone(baseNodes), knNode], []);
    const b3 = buildOmniRows(graph3.omniMessages, { selfId: 'alice' });
    const r3 = stab.stabilize(b3.rows, graph3.knowledgeById);
    assert.notEqual(r3, r1);
    assert.equal(r3[0], r1[0], 'uncited message row must keep exact identity when knowledge hydrates');
    assert.notEqual(r3[1], r1[1], 'row citing newly resolved aux:// doc must refresh');
    assert.equal(r3[2], r1[2], 'audit-cluster row must keep exact identity when knowledge hydrates');

    // Adding a reply to `m-1` updates ONLY `m-1`; `m-2` and audit cluster keep exact identity.
    const reply = msgNode('m-1r', 5, 'worker1', 'On it', 5_000, { reply_to: 'm-1' });
    const graph4 = projectStoreGraph(
      [...structuredClone(baseNodes), knNode, reply],
      [{ src: 'm-1r', dst: 'node:m-1', kind: 'reply_to', created_at: 5_000 }],
    );
    const b4 = buildOmniRows(graph4.omniMessages, { selfId: 'alice' });
    const r4 = stab.stabilize(b4.rows, graph4.knowledgeById);
    assert.notEqual(r4[0], r3[0], 'root gaining a reply must refresh reply count');
    assert.equal(r4[1], r3[1], 'sibling row must keep exact identity');
    assert.equal(r4[2], r3[2], 'audit-cluster row must keep exact identity');

    // Expanding audit cluster updates ONLY the cluster row.
    const b5 = buildOmniRows(graph4.omniMessages, { selfId: 'alice', expandedAuditKeys: new Set([r4[2]!.key]) });
    const r5 = stab.stabilize(b5.rows, graph4.knowledgeById);
    assert.equal(r5[0], r4[0]);
    assert.equal(r5[1], r4[1]);
    assert.notEqual(r5[2], r4[2]);

    // Resolving a 64-hex `cites` artifact stored under `blob:<sha256>` refreshes ONLY the citing row.
    const sha64 = 'ab'.repeat(32);
    const citeEdges = [
      { src: 'm-1r', dst: 'node:m-1', kind: 'reply_to', created_at: 5_000 },
      { src: 'm-1', dst: `node:${sha64}`, kind: 'cites', created_at: 5_100 },
    ];
    const graph6 = projectStoreGraph([...structuredClone(baseNodes), knNode, reply], citeEdges);
    const r6 = stab.stabilize(buildOmniRows(graph6.omniMessages, { selfId: 'alice' }).rows, graph6.knowledgeById);
    const blobArtifact: NodeRecord = {
      id: 'kn-art-1',
      tags: ['knowledge', 'artifact'],
      body: { id: 'kn-art-1', kind: 'artifact', format: 'markdown', title: 'filmstrip.png', blob_id: sha64, mime: 'image/png', version: 1 },
      version: 1,
      created_at: 5_200,
      updated_at: 5_200,
    };
    const graph7 = projectStoreGraph([...structuredClone(baseNodes), knNode, reply, blobArtifact], citeEdges);
    const r7 = stab.stabilize(buildOmniRows(graph7.omniMessages, { selfId: 'alice' }).rows, graph7.knowledgeById);
    assert.notEqual(r7[0], r6[0], 'row citing 64-hex blob artifact via cites edge must refresh when artifact hydrates');
    assert.equal(r7[1], r6[1], 'uncited sibling row must keep exact identity when blob artifact hydrates');
    assert.equal(r7[2], r6[2], 'audit cluster must keep exact identity when blob artifact hydrates');
  });

  it('excludes retired & offline ephemeral workers from projectAgents, mood, and @mentions while keeping standing & paged_out', () => {
    const now = 200_000_000;
    const nodes: NodeRecord[] = [
      // Live :7700 shape: untagged offline @chat/@lead/@reviewer (keep_alive false/omitted) + standing names.
      agentNode('agent:lead', { role: 'lead', offline: true, spec: {}, heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'role:lead', 'offline']),
      agentNode('agent:chat', { role: 'chat', offline: true, spec: { keep_alive: false }, heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'role:chat', 'offline']),
      agentNode('agent:reviewer', { role: 'reviewer', offline: true, spec: { keep_alive: false }, heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'role:reviewer', 'offline']),
      agentNode('agent:worker', { role: 'worker', status: 'offline', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      agentNode('agent:worker1', { role: 'worker', status: 'offline', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      agentNode('agent:worker1000', { role: 'worker', status: 'offline', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      agentNode('agent:writer', { role: 'worker', status: 'offline', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      agentNode('agent:watchdog', { role: 'worker', status: 'offline', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      // Paged-out ephemeral worker stays visible.
      agentNode('agent:w-paged', { role: 'worker', offline: true, meta: { ephemeral: true, paged_out: true }, heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'ephemeral', 'paged_out', 'offline']),
      // Live ephemeral task-dispatch worker stays visible.
      agentNode('agent:w-node-live-a1', { role: 'worker', status: 'working', active_turn: true, heartbeat_ms: now - 1_000 }, now - 1_000, ['actor', 'agent', 'ephemeral']),
      // Fresh unresolved human escalation ephemeral worker stays visible in attention.
      agentNode('agent:w-node-esc-a1', { role: 'worker', meta: { ephemeral: true, waiting_on_human: true }, heartbeat_ms: now - 1_000 }, now - 1_000, ['actor', 'agent', 'ephemeral']),
      // Hidden: retired, :7700 offline w-node-* (both tagged & untagged), offline w-node with last_error, 2-day-old stale waiting_on_human.
      agentNode('agent:w-node-1797443188468-10-a4', { role: 'worker', spec: { keep_alive: false }, heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'ephemeral', 'ephemeral_for:node-10', 'offline']),
      agentNode('agent:w-node-1797447565616-21-a3', { role: 'worker', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'offline']),
      agentNode('agent:w-node-err-a1', { role: 'worker', last_error: 'crashed', heartbeat_ms: now - 900_000 }, now - 900_000, ['actor', 'agent', 'ephemeral', 'offline']),
      agentNode('agent:w-node-stale-esc-a1', { role: 'worker', meta: { ephemeral: true, waiting_on_human: true }, heartbeat_ms: now - 172_800_000 }, now - 172_800_000, ['actor', 'agent', 'ephemeral']),
      agentNode('agent:ep-retired', { role: 'worker', meta: { ephemeral: true, retired: true }, heartbeat_ms: now - 2_000 }, now - 2_000, ['actor', 'agent', 'ephemeral', 'offline', 'retired']),
    ];
    const projected = projectAgents(nodes, [], now);
    assert.deepEqual(
      projected.map((a) => a.id).sort(),
      ['chat', 'lead', 'reviewer', 'w-node-esc-a1', 'w-node-live-a1', 'w-paged', 'watchdog', 'worker', 'worker1', 'worker1000', 'writer'],
    );
    const mood = classifyAgentsMood(projected, now);
    assert.equal(mood.counts.working, 1);
    assert.equal(mood.counts.blocked, 1);
    assert.equal(mood.counts.error, 0);
    assert.equal(mood.counts.offline, 9);
    const mentions = rankMentionCandidates(mood.agents, 'w-node');
    assert.deepEqual(
      mentions.filter((c) => !c.isRole).map((c) => c.label),
      ['@w-node-live-a1', '@w-node-esc-a1'],
    );

    // Pure :7700 passive snapshot check: 3 offline standing role agents + 5 offline @w-node-17974*-a* -> All 3 / Offline 3, sleeping mood.
    const live7700Nodes: NodeRecord[] = [
      agentNode('agent:chat', { spec: { keep_alive: false }, heartbeat_ms: now - 172_800_000 }, now - 172_800_000, ['actor', 'agent', 'role:chat', 'offline']),
      agentNode('agent:lead', { spec: {}, heartbeat_ms: now - 172_800_000 }, now - 172_800_000, ['actor', 'agent', 'role:lead', 'offline']),
      agentNode('agent:reviewer', { spec: { keep_alive: false }, heartbeat_ms: now - 172_800_000 }, now - 172_800_000, ['actor', 'agent', 'role:reviewer', 'offline']),
      ...[
        'w-node-1797443188468-10-a4',
        'w-node-1797447565616-21-a3',
        'w-node-1797447565678-23-a3',
        'w-node-1797454664504-6-a1',
        'w-node-1797462665130-2-a1',
      ].map((wid) =>
        agentNode(`agent:${wid}`, { spec: { keep_alive: false }, last_error: 'exit 1', heartbeat_ms: now - 172_800_000 }, now - 172_800_000, ['actor', 'agent', 'ephemeral', `ephemeral_for:${wid}`, 'offline']),
      ),
    ];
    const proj7700 = projectAgents(live7700Nodes, [], now);
    assert.deepEqual(proj7700.map((a) => a.id), ['chat', 'lead', 'reviewer']);
    const mood7700 = classifyAgentsMood(proj7700, now);
    assert.equal(mood7700.mood, 'sleeping');
    assert.equal(mood7700.counts.offline, 3);
    assert.equal(mood7700.agents.length, 3);
  });
  it('indexes curated Store channel/message/task/agent nodes with real exclusions, per-kind caps, reactive updates & strict opt-in (task-6240)', async () => {
    const { signal: makeSig } = await import('../../../../ui/core/reactive.ts');
    const nodes: NodeRecord[] = [
      agentNode('agent:worker7', { role: 'worker', status: 'working', heartbeat_ms: 1000 }, 1000),
      {
        id: 'channel:general',
        tags: ['channel'],
        body: { name: 'general', description: 'Main team channel' },
        version: 1,
        updated_at: 1500,
      },
      {
        id: 'task-6240',
        tags: ['task', 'quota'],
        body: { title: 'Audit quota display', status: 'in_progress', owner: 'agent:worker7', thread_id: 'm-root' },
        version: 1,
        updated_at: 1800,
      },
      {
        id: 'm-root',
        tags: ['message'],
        body: { text: 'Investigate omnibox bundle budget', from: 'human:alice', channel: 'general', thread_id: 'm-root' },
        version: 1,
        updated_at: 6000,
        owner: 'human:alice',
      },
      {
        id: 'node-1797659183927',
        tags: ['message'],
        body: { text: 'Raw node ID should stay hidden in description', from: 'human:alice' },
        version: 1,
        updated_at: 6050,
        owner: 'human:alice',
      },
      {
        id: 'm-reply',
        tags: ['message'],
        body: { text: 'Reply should not clutter root thread search', reply_to: 'm-root', thread_id: 'm-root' },
        version: 1,
        updated_at: 2100,
        owner: 'human:alice',
      },
      ...['feedback', 'blob_ref', 'telemetry', 'quota_snapshot', 'hook', 'tape', 'heartbeat', 'event', 'ui_state'].map((ex, i) => ({
        id: `excluded-${ex}`,
        tags: [ex, 'message'],
        body: { text: `Excluded ${ex} node` },
        version: 1,
        updated_at: 2200 + i,
        owner: 'system',
      })),
      {
        id: 'prefixed-node',
        tags: ['state:cursor', 'message'],
        body: { text: 'Excluded state: prefixed node' },
        version: 1,
        updated_at: 2300,
        owner: 'system',
      },
    ];
    for (let i = 0; i < 90; i++) {
      nodes.push({
        id: `post-flood-${i}`,
        tags: ['message'],
        body: { text: `Flood thread ${i}`, from: 'human:alice' },
        version: 1,
        updated_at: 5000 + i,
        owner: 'human:alice',
      });
    }
    const querySig = makeSig({ items: nodes, total: nodes.length, loading: false });
    const mockState = {
      query: () => querySig,
      local: { transient: <T>(_: string, init: T) => makeSig(init), persisted: <T>(_: string, init: T) => makeSig(init) },
    } as unknown as Parameters<typeof createSwarmOmniboxProvider>[0];
    const ac = new AbortController();

    const disabledProv = createSwarmOmniboxProvider(mockState, { signal: ac.signal, omniboxConfig: { enabled: false } });
    const omittedProv = createSwarmOmniboxProvider(mockState, { signal: ac.signal });
    const reqAc = new AbortController();
    assert.deepEqual(await disabledProv.query({ trigger: '', query: '', signal: reqAc.signal }), []);
    assert.deepEqual(await omittedProv.query({ trigger: '', query: '', signal: reqAc.signal }), []);

    const navEvents: Array<Readonly<Record<string, unknown>>> = [];
    const storeProvider = createSwarmOmniboxProvider(mockState, {
      signal: ac.signal,
      omniboxConfig: { enabled: true },
      navigate: (next) => navEvents.push(next),
    });
    assert.equal(storeProvider.id, 'swarm.omnibox.store');
    assert.deepEqual(storeProvider.triggers, ['#', '>', ':', '']);
    const items = await storeProvider.query({ trigger: '', query: '', signal: reqAc.signal });
    const ids = items.map((i) => i.id);
    assert.ok(ids.includes('swarm.store:agent:worker7'));
    assert.ok(ids.includes('swarm.store:channel:general'));
    assert.ok(ids.includes('swarm.store:task-6240'), 'task with domain tag quota stays indexed');
    assert.equal(ids.includes('swarm.store:m-reply'), false);
    assert.equal(ids.includes('swarm.store:prefixed-node'), false);
    for (const ex of ['feedback', 'blob_ref', 'telemetry', 'quota_snapshot', 'hook', 'tape', 'heartbeat', 'event', 'ui_state']) {
      assert.equal(ids.includes(`swarm.store:excluded-${ex}`), false, `${ex} must be excluded`);
    }
    const rawIdItem = items.find((i) => i.id === 'swarm.store:node-1797659183927');
    assert.ok(rawIdItem);
    assert.equal(rawIdItem.description?.includes('node-1797659183927'), false, 'raw node-* id must not leak into subtitle');

    assert.equal(items.filter((i) => i.category === 'Threads').length, 80);

    await items.find((i) => i.id === 'swarm.store:channel:general')?.onSelect?.();
    await items.find((i) => i.id === 'swarm.store:task-6240')?.onSelect?.();
    assert.deepEqual(navEvents, [
      { view: 'chat', q: '#general' },
      { view: 'chat', thread: 'm-root' },
    ]);

    querySig.value = {
      items: [
        ...nodes,
        { id: 'channel:ops', tags: ['channel'], body: { name: 'ops', description: 'Ops channel' }, version: 1, updated_at: 9999 },
      ],
      total: nodes.length + 1,
      loading: false,
    };
    const updatedItems = await storeProvider.query({ trigger: '#', query: '', signal: reqAc.signal });
    assert.ok(updatedItems.some((i) => i.id === 'swarm.store:channel:ops'), 'reactive Store update must refresh cached index');

    reqAc.abort();
    assert.deepEqual(await storeProvider.query({ trigger: '#', query: 'worker', signal: reqAc.signal }), []);
    ac.abort();
  });

  it('legacy parent_id replies, created_ms timestamps, and tag-order-independent filtering', () => {
    const legacyRoot: NodeRecord = {
      id: 'slack-ui-1',
      tags: ['post', 'channel:main'],
      owner: 'human:owner',
      body: { text: 'Root post', channel: 'main', created_ms: 12_345 },
      version: 2,
      created_at: 99_999,
      updated_at: 99_999,
    };
    const legacyReply: NodeRecord = {
      id: 'slack-ui-2',
      tags: ['post', 'channel:main'],
      owner: 'agent:w1',
      body: { text: 'Threaded via parent_id', parent_id: 'slack-ui-1', created_at: 12_500 },
      version: 2,
      created_at: 99_999,
      updated_at: 99_999,
    };
    const decisionMsg: NodeRecord = {
      id: 'msg-sorted-tags',
      tags: ['decision', 'message'],
      owner: 'agent:lead',
      body: { body: 'Sorted tags message', created_at: 13_000 },
      version: 1,
      created_at: 13_000,
      updated_at: 13_000,
    };
    const notePost: NodeRecord = {
      id: 'post-note',
      tags: ['note', 'post'],
      owner: 'agent:lead',
      body: { text: 'Should stay excluded', created_at: 14_000 },
      version: 1,
      created_at: 14_000,
      updated_at: 14_000,
    };
    const g = projectStoreGraph([legacyRoot, legacyReply, decisionMsg, notePost], []);
    assert.equal(g.omniMessages.length, 2, 'only root post + sorted-tag message are top-level');
    assert.equal(g.omniMessages[0]!.id, 'slack-ui-1');
    assert.equal(g.omniMessages[0]!.createdAt, 12_345);
    assert.equal(g.omniMessages[1]!.id, 'msg-sorted-tags');
    const threadMsgs = g.repliesByRoot.get('slack-ui-1') ?? [];
    assert.deepEqual(threadMsgs.map((m) => m.id), ['slack-ui-2']);
  });
});
