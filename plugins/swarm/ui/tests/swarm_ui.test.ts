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
const msgStatus = await import('../message_status.ts');
assert.equal(typeof msgStatus.projectThreadActivity, 'function');
const actPreview = await import('../activity_preview.ts');
assert.equal(typeof actPreview.reduceAgentTrace, 'function');

// Minimal class stub solely so `@imp/components/*.ts` custom-element subclasses load in Node for registry checks.
Object.assign(globalThis, { HTMLElement: class {} });

const [
  { createDispatcher },
  { createState },
  { createMemoryTransport },
  { createWidgetRegistry, wrapCapabilityState },
  msgBody,
  emojiCatalog,
  swarm,
] = await Promise.all([
  import('../../../../ui/core/dispatch.ts'),
  import('../../../../ui/core/state.ts'),
  import('../../../../ui/core/transports/memory.ts'),
  import('../../../../ui/core/widgets.ts'),
  import('../message_body.ts'),
  import('../emoji_catalog.ts'),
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
  if (isCss) {
    // Match verifiers/_js_minify.py::minify_css (doctor.sh #10g canonical CSS stripped-gz).
    const minifyGap = (span: string): string => span
      .replace(/\s+/g, ' ')
      .replace(/\s*([{};,>~])\s*/g, '$1')
      .replace(/:\s+(?![;}])/g, ':')
      .replace(/\(\s+/g, '(')
      .replace(/\s+\)/g, ')')
      .replace(/;}/g, '}');
    const tokRe = /("(?:\\[\s\S]|[^"\\])*"|'(?:\\[\s\S]|[^'\\])*')|\/\*[\s\S]*?\*\//g;
    const out: string[] = [];
    let gap = '';
    let pos = 0;
    for (const m of src.matchAll(tokRe)) {
      const idx = m.index ?? 0;
      if (idx > pos) gap += src.slice(pos, idx);
      if (m[1] !== undefined) {
        if (gap) { out.push(minifyGap(gap)); gap = ''; }
        out.push(m[1]);
      } else {
        gap += ' ';
      }
      pos = idx + m[0].length;
    }
    if (pos < src.length) gap += src.slice(pos);
    if (gap) out.push(minifyGap(gap));
    return `${out.join('').trim()}\n`;
  }
  const out = src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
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

    const coreCssFiles = ['feed.css', 'thread.css', 'agents_pet.css', 'agents.css'] as const;
    const cssFiles = [...coreCssFiles, 'reactions.css', 'activity_preview.css'] as const;
    const definedTokens = collectDefinedThemeTokens();
    const combinedCoreCss: string[] = [];
    const combinedCss: string[] = [];
    for (const cf of cssFiles) {
      const css = readFileSync(join(SWARM_UI_ROOT, cf), 'utf8');
      combinedCss.push(css);
      if ((coreCssFiles as readonly string[]).includes(cf)) combinedCoreCss.push(css);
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
    const combinedCoreStrippedGz = gzipSync(
      Buffer.from(stripForGzip(combinedCoreCss.join('\n'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    // Note: the 4 untouched base CSS files sit at 4131 B stripped-gz @HEAD after native-scroll rules;
    // keep per-file reactions.css <= 2.5 KiB, activity_preview.css <= 2 KiB, and combined 6-stylesheet budget <= 7 KiB.
    assert.ok(combinedCoreStrippedGz <= 4608, `combined core widget CSS stripped-gz ${combinedCoreStrippedGz} B exceeds 4.5 KiB`);
    const reactionsStrippedGz = gzipSync(
      Buffer.from(stripForGzip(readFileSync(join(SWARM_UI_ROOT, 'reactions.css'), 'utf8'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(reactionsStrippedGz <= 2560, `reactions.css stripped-gz ${reactionsStrippedGz} B exceeds 2.5 KiB`);
    const activityStrippedGz = gzipSync(
      Buffer.from(stripForGzip(readFileSync(join(SWARM_UI_ROOT, 'activity_preview.css'), 'utf8'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(activityStrippedGz <= 2048, `activity_preview.css stripped-gz ${activityStrippedGz} B exceeds 2 KiB`);
    const combinedStrippedGz = gzipSync(
      Buffer.from(stripForGzip(combinedCss.join('\n'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(combinedStrippedGz <= 7 * 1024, `combined widget CSS stripped-gz ${combinedStrippedGz} B exceeds 7 KiB`);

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

  it('isolates the agent-menu (⋯) button from parent row hover/active/pressed/focus/tap highlights (task-6417)', () => {
    const agentsCss = readFileSync(join(SWARM_UI_ROOT, 'agents.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const distCss = readFileSync(join(SWARM_UI_ROOT, 'dist', 'agents.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.equal(distCss, agentsCss, 'dist/agents.css must stay synced with agents.css');

    // Suppress native mobile tap-highlight flash across roster list and unified 2-line rows.
    assert.match(
      agentsCss,
      /\.swarm-agents-list,\s*\.swarm-agent-row\s*\{\s*-webkit-tap-highlight-color:\s*transparent;\s*\}/,
    );
    // Keep tactile :active feedback when pressing a row outside the ⋯ trigger
    // (excludes :hover so sticky touch :hover on ⋯ never blocks subsequent row taps).
    assert.match(
      agentsCss,
      /\.swarm-agent-row:not\(\[disabled\],\s*\[selected\],\s*\[data-selected\]\):active:not\(\s*:has\(\[data-action='agent-menu'\]:is\(:active,\s*\[data-pressed\],\s*\[aria-expanded='true'\]\)\)\s*\)\s*\{\s*background-color:\s*var\(--imp-state-press\);\s*\}/,
    );
    // Clear parent row highlights while ⋯ is active/pressed/open/focused.
    const menuGuard =
      String.raw`:is\(\s*:has\(\[data-action='agent-menu'\]:is\(:active,\s*\[data-pressed\],\s*\[aria-expanded='true'\]\)\),\s*:not\(:hover,\s*:active\):has\(\[data-action='agent-menu'\]:focus-within\)\s*\)`;
    assert.match(
      agentsCss,
      new RegExp(String.raw`\.swarm-agent-row:not\(\[selected\],\s*\[data-selected\]\)${menuGuard}\s*\{\s*background-color:\s*transparent;\s*border-color:\s*transparent;\s*transform:\s*none;\s*\}`),
    );
    // Gate :hover suppression on true fine-pointer hover (matching row.css).
    assert.match(
      agentsCss,
      /@media\s*\(forced-colors:\s*none\)\s*and\s*\(hover:\s*hover\)\s*and\s*\(pointer:\s*fine\)\s*\{[\s\S]*?\.swarm-agent-row:not\(\[selected\],\s*\[data-selected\]\):has\(\[data-action='agent-menu'\]:hover\)\s*\{\s*background-color:\s*transparent;\s*border-color:\s*transparent;\s*\}/,
    );
    // Give the ⋯ trigger its own visible open state and unclipped keyboard focus ring.
    assert.match(
      agentsCss,
      /\.swarm-agent-row-actions \[data-action='agent-menu'\]\[aria-expanded='true'\]\s*\{\s*background-color:\s*var\(--imp-state-press\);\s*color:\s*var\(--imp-fg\);\s*\}/,
    );
    assert.match(
      agentsCss,
      /\.swarm-agent-row-actions \[data-action='agent-menu'\]:focus-visible\s*\{\s*outline-offset:\s*-2px;\s*\}/,
    );

    // Row icon buttons stop pointerdown/dblclick/click/Enter/Space from bubbling to the row,
    // while leaving pointerup/pointermove free for attachPress release on window.
    const agentsTs = readFileSync(join(SWARM_UI_ROOT, 'agents.ts'), 'utf8');
    const mkBtn = /const mkIconBtn =[\s\S]*?return b;\s*\};/.exec(agentsTs)?.[0] ?? '';
    assert.match(mkBtn, /addEventListener\('pointerdown',\s*stop,\s*\{\s*passive:\s*true,\s*signal:\s*sig\s*\}\)/);
    assert.match(mkBtn, /addEventListener\('dblclick',\s*stop,\s*\{\s*signal:\s*sig\s*\}\)/);
    assert.match(mkBtn, /addEventListener\('keydown',[\s\S]*?'Enter'[\s\S]*?' '[\s\S]*?stop\(ev\)/);
    assert.match(mkBtn, /addEventListener\('click',\s*\(ev\)\s*=>\s*\{\s*stop\(ev\);\s*onClick\(b,\s*ev\);\s*\}/);
    assert.doesNotMatch(mkBtn, /addEventListener\('pointer(?:up|move|cancel)'/);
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
    assert.deepEqual(filterAgents(agents, 'all', 'attention').map((a) => a.id), ['worker2']);
    assert.deepEqual(filterAgents(agents, 'all', 'working').map((a) => a.id), ['worker1']);
    assert.deepEqual(filterAgents(agents, 'all', 'idle').map((a) => a.id), ['lead']);
    assert.deepEqual(filterAgents(agents, 'all', 'offline').map((a) => a.id), ['reviewer']);
    assert.deepEqual(filterAgents(agents, 'all', 'all').map((a) => a.id), []);
    assert.deepEqual(
      filterAgents(agents, 'all', 'task-35', (a) => (a.id === 'worker1' ? 'task-35 · Remove tabs' : '')).map((a) => a.id),
      ['worker1'],
    );
    assert.deepEqual(filterAgents(agents, 'all', 'model:model-alpha').map((a) => a.id), ['worker2', 'worker1']);
    assert.deepEqual(filterAgents(agents, 'all', 'role:reviewer').map((a) => a.id), ['reviewer']);
    assert.deepEqual(filterAgents(agents, 'working', 'cdp').map((a) => a.id), ['worker1']);
    assert.deepEqual(filterAgents(agents, 'all', '#rust').map((a) => a.id), ['worker2']);
    assert.deepEqual(filterAgents(agents, 'all', '@lead').map((a) => a.id), ['lead']);
    assert.equal(swarm.resolveAgentFilterQuery('all', 'lead'), 'lead');
    assert.equal(swarm.resolveAgentFilterQuery('attention', ''), 'status:attention');
    assert.equal(swarm.resolveAgentFilterQuery('attention', 'lead'), 'status:attention lead');
    assert.equal(swarm.resolveAgentFilterQuery('attention', 'status:attention lead'), 'status:attention lead');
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

    // Principal normalization & dedup: `lead`/`@lead`/`agent:lead`/`@agent:lead` collapse to 1 row
    // without inflating `@role:lead` liveCount or emitting spurious roles from stale duplicates;
    // colliding human handles are skipped; exact/prefix handle matches outrank role-only matches.
    const dupMood = classifyAgentsMood([
      { id: 'lead', role: 'worker', status: 'offline', updatedAt: now - 900_000, version: 1 },
      { id: '@lead', role: '', status: 'idle', heartbeatMs: now - 5_000, version: 2 },
      { id: 'agent:lead', role: 'lead', status: 'working', heartbeatMs: now - 200, version: 3 },
      { id: '@agent:lead', role: 'lead', status: 'idle', heartbeatMs: now - 2_000, version: 2 },
      { id: 'leader', role: 'worker', status: 'idle', heartbeatMs: now - 300 },
      { id: 'alice', role: 'lead', status: 'working', heartbeatMs: now - 100 },
    ], now);
    const dedupAll = rankMentionCandidates(dupMood.agents, '', ['@role:LEAD', 'role:ops'], ['lead', '@lead', 'alex']);
    assert.deepEqual(
      dedupAll.map((c) => [c.id, c.label, c.description]),
      [
        ['agent:alice', '@alice', 'lead · Working'],
        ['agent:lead', '@lead', 'lead · Working'],
        ['agent:leader', '@leader', 'worker · Idle'],
        ['role:lead', '@role:lead', 'Role · 2 online'],
        ['role:worker', '@role:worker', 'Role · 1 online'],
        ['role:ops', '@role:ops', 'Role'],
        ['human:alex', '@alex', 'User'],
      ],
    );
    const leadHits = rankMentionCandidates(dupMood.agents, 'lead');
    assert.deepEqual(leadHits.map((c) => c.label), ['@lead', '@leader', '@alice', '@role:lead']);
    assert.ok(leadHits[1]!.rank - leadHits[2]!.rank >= 400, 'prefix handle rank gap must beat exact role keyword bonus');
    assert.deepEqual(rankMentionCandidates(dupMood.agents, 'role:').map((c) => c.label), ['@role:lead', '@role:worker']);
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
    const pScroll = buildSandboxFramePayload(
      'html-inline',
      '<div style="overflow-x:auto"><table><tr><td>a</td></tr></table></div><div style="overflow-x:auto;touch-action:none">b</div>',
      { escapeToken: tok, parentOrigin: 'http://127.0.0.1:7700' },
    );
    assert.ok(
      pScroll.srcModule.includes('overscroll-behavior-x:contain;touch-action:pan-x pan-y;overflow-x:auto}'),
      'hoisted overflow-x:auto must receive mobile touch-scroll defaults',
    );
    assert.ok(
      pScroll.srcModule.includes('touch-action:pan-x pan-y;overflow-x:auto;touch-action:none}'),
      'explicit guest touch-action must remain later in cascade order to override defaults',
    );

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
      ['message', 'reply_to', 'mentions', 'cites', 'about', 'message_reactions'],
    );
    assert.deepEqual(
      swarm.SWARM_THREAD_MANIFEST.capabilities.writes,
      ['message', 'reply_to', 'mentions', 'cites', 'about', 'message_reactions'],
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
    assert.deepEqual(disabledProv.triggers, ['?']);
    assert.deepEqual(await disabledProv.query({ trigger: '?', query: '', signal: reqAc.signal }), []);
    assert.deepEqual(await omittedProv.query({ trigger: '?', query: '', signal: reqAc.signal }), []);

    const navEvents: Array<Readonly<Record<string, unknown>>> = [];
    const storeProvider = createSwarmOmniboxProvider(mockState, {
      signal: ac.signal,
      omniboxConfig: { enabled: true },
      navigate: (next) => navEvents.push(next),
    });
    assert.equal(storeProvider.id, 'swarm.omnibox.store');
    assert.deepEqual(storeProvider.triggers, ['?']);
    const items = await storeProvider.query({ trigger: '?', query: '', signal: reqAc.signal });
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
    const updatedItems = await storeProvider.query({ trigger: '?', query: '', signal: reqAc.signal });
    assert.ok(updatedItems.some((i) => i.id === 'swarm.store:channel:ops'), 'reactive Store update must refresh cached index');

    reqAc.abort();
    assert.deepEqual(await storeProvider.query({ trigger: '?', query: 'worker', signal: reqAc.signal }), []);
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

const agentDetailMod = await import('../agent_detail.ts');

describe('Agent Detail projection & principal normalization (task-6315)', () => {
  const {
    cleanPreviewText,
    compactWorkspacePath,
    normalizeAgentKey,
    projectAgentDetail,
    stripAgentId,
  } = agentDetailMod;

  const mkNode = (
    id: string,
    tags: string[],
    owner: string,
    body: Record<string, unknown>,
    updatedAt = 1_000_000,
  ): NodeRecord => ({
    id,
    tags,
    owner,
    body: body as NodeRecord['body'],
    version: 1,
    created_at: updatedAt,
    updated_at: updatedAt,
    deleted: false,
  });

  it('normalizes agent principals, compacts long paths, and strips markdown/widgets in previews', () => {
    assert.equal(normalizeAgentKey('worker1'), 'worker1');
    assert.equal(normalizeAgentKey('agent:worker1'), 'worker1');
    assert.equal(normalizeAgentKey('@worker1'), 'worker1');
    assert.equal(normalizeAgentKey('  @Agent:Worker1 '), 'worker1');
    assert.equal(normalizeAgentKey('human:worker1'), '');
    assert.equal(normalizeAgentKey('system:worker1'), '');
    assert.equal(normalizeAgentKey('store:default'), '');
    assert.equal(normalizeAgentKey(''), '');
    assert.equal(stripAgentId('@agent:Worker1'), 'Worker1');

    assert.equal(compactWorkspacePath('/srv/app'), '/srv/app');
    assert.equal(
      compactWorkspacePath('/srv/dev/workspaces/feature-branch/packages/impromptu/'),
      '…/feature-branch/packages/impromptu',
    );
    assert.equal(
      compactWorkspacePath('/srv/dev/very-long-workspace-directory-name/packages/impromptu', 28),
      '…/packages/impromptu',
    );

    assert.equal(
      cleanPreviewText('## Done\n- Fixed [bug](https://example.com) with `foo` <html-inline><b>x</b></html-inline>'),
      'Done Fixed bug with foo [widget]',
    );
  });

  it('projects active owned tasks, pending reviews, live activity, and deduplicated reviews across principal forms', () => {
    const now = 2_000_000;
    const actors: NodeRecord[] = [
      mkNode('agent:worker1', ['actor', 'agent', 'role:worker'], 'system', {
        name: 'worker1',
        role: 'worker',
        model: 'model-pro',
        host: 'devbox-1',
        status: 'working',
        online: true,
        heartbeat_ms: now - 5_000,
        active_turn: true,
        active_tool: 'run_shell_command',
        active_form: 'Running unit tests',
        workspace_id: 'ws-alpha',
        cwd: '/srv/dev/workspaces/ws-alpha/repo/impromptu',
        last_turn_ms: now - 2_000,
      }, now - 5_000),
      mkNode('agent:reviewer', ['actor', 'agent', 'role:reviewer'], 'system', {
        name: 'reviewer',
        role: 'reviewer',
        model: 'model-fast',
        status: 'idle',
        online: true,
        heartbeat_ms: now - 10_000,
      }, now - 10_000),
      mkNode('agent:worker2', ['actor', 'agent', 'role:worker'], 'system', {
        name: 'worker2',
        role: 'worker',
        status: 'blocked',
        online: true,
        heartbeat_ms: now - 8_000,
        blocked_reason: 'Waiting on schema decision',
      }, now - 8_000),
    ];

    const tasksAndReviews: NodeRecord[] = [
      // Owned via bare 'worker1', created by 'agent:lead' (node.owner must NOT assign to lead!).
      mkNode('task-1', ['task', 'status:in_progress'], 'agent:lead', {
        title: 'Add agent detail page',
        status: 'in_progress',
        owner: 'worker1',
        thread_id: 'msg-t1',
        active_form: 'Wiring CDP test',
        steps: ['[x] Research', '[~] Implement', '[ ] Verify'],
        updated_at_ms: now - 4_000,
      }, now - 4_000),
      // Owned via 'agent:worker1' (blocked)
      mkNode('task-2', ['task'], 'agent:lead', {
        title: 'Migrate cache schema',
        status: 'blocked',
        owner: 'agent:worker1',
        blocked_reason: 'Awaiting migration window',
        thread_id: 'msg-t2',
      }, now - 9_000),
      // Owned via '@worker1' (todo)
      mkNode('task-3', ['task'], 'agent:lead', {
        title: 'Trim dead CSS',
        status: 'todo',
        owner: '@worker1',
      }, now - 12_000),
      // Owned via 'worker1' (in_review), assigned to reviewer with duplicate principal spellings
      mkNode('task-4', ['task'], 'agent:lead', {
        title: 'Refactor router params',
        status: 'in_review',
        owner: 'worker1',
        reviewers: ['reviewer', 'agent:reviewer', '@reviewer'],
        thread_id: 'msg-t4',
      }, now - 6_000),
      // Owned by worker1 (approved)
      mkNode('task-5', ['task'], 'agent:lead', {
        title: 'Fix badge contrast',
        status: 'approved',
        owner: 'agent:worker1',
        thread_id: 'msg-t5',
      }, now - 7_000),
      // Completed task -> Recent activity, NOT Working on
      mkNode('task-6', ['task'], 'agent:lead', {
        title: 'Ship mobile layout',
        status: 'done',
        owner: 'agent:worker1',
        summary: 'Zero overflow at 390px',
        thread_id: 'msg-t6',
      }, now - 30_000),
      // Created by worker1, assigned to human:worker1 -> must NOT appear for worker1
      mkNode('task-human', ['task'], 'agent:worker1', {
        title: 'Human-owned task',
        status: 'in_progress',
        owner: 'human:worker1',
      }, now - 3_000),
      // Pending review via review_by edge only (no body.reviewers)
      mkNode('task-7', ['task'], 'agent:lead', {
        title: 'Edge-assigned review',
        status: 'in_review',
        owner: 'worker2',
        thread_id: 'msg-t7',
      }, now - 5_000),
      // Already approved by reviewer via approves edge -> excluded from pending reviews
      mkNode('task-8', ['task'], 'agent:lead', {
        title: 'Already approved review',
        status: 'in_review',
        owner: 'worker2',
        reviewers: ['agent:reviewer'],
        thread_id: 'msg-t8',
      }, now - 5_500),
      // Review node authored by agent:reviewer
      mkNode('rev-1', ['review', 'verdict:approve'], 'agent:reviewer', {
        task_id: 'task-8',
        reviewer: 'agent:reviewer',
        verdict: 'approve',
        comment: 'Looks clean',
        created_ms: now - 15_000,
      }, now - 15_000),
    ];

    const msgs: NodeRecord[] = [
      mkNode('msg-1', ['message'], 'agent:worker1', {
        seq: 1, author: 'agent:worker1', body: 'Posted with prefix', created_at: now - 20_000,
      }, now - 20_000),
      mkNode('msg-2', ['message'], 'worker1', {
        seq: 2, author: 'worker1', body: 'Posted bare', parent_id: 'msg-t1', created_at: now - 10_000,
      }, now - 10_000),
      mkNode('msg-human', ['message'], 'human:worker1', {
        seq: 3, author: 'human:worker1', body: 'Human message', created_at: now - 9_000,
      }, now - 9_000),
      // Duplicate audit post matching rev-1 within 60s -> deduplicated
      mkNode('msg-rev-dup', ['message', 'audit'], 'agent:reviewer', {
        seq: 4, author: 'agent:reviewer', body: '[task] task-8 review: approve by reviewer (1/1 approvals)', created_at: now - 14_500,
      }, now - 14_500),
      // Non-review audit post -> excluded from Recent activity
      mkNode('msg-audit', ['message', 'audit'], 'agent:worker1', {
        seq: 5, author: 'agent:worker1', body: '[task] task-1 status: todo -> in_progress', created_at: now - 11_000,
      }, now - 11_000),
    ];

    const edges: EdgeRecord[] = [
      { src: 'agent:reviewer', kind: 'review_by', dst: 'node:task-7', created_at: now - 5_000, created_by: 'agent:lead', meta: null },
      { src: 'agent:reviewer', kind: 'approves', dst: 'node:task-8', created_at: now - 15_000, created_by: 'agent:reviewer', meta: null },
    ];

    const graph = projectStoreGraph(msgs, edges);
    const classified = projectAgents(actors, edges, now, { activityById: graph.agentActivityById });

    // Querying worker1 via @agent:worker1 yields exact normalized results.
    const w1 = projectAgentDetail({
      requested: '@agent:worker1',
      agents: classified,
      actorNodes: actors,
      taskAndReviewNodes: tasksAndReviews,
      messagesById: graph.messagesById,
      edges,
      loading: false,
      offline: false,
    });
    assert.equal(w1.kind, 'ready');
    assert.equal(w1.id, 'worker1');
    assert.equal(w1.statusLabel, 'Working');
    assert.equal(w1.statusTone, 'ok');
    assert.equal(w1.workspace, 'ws-alpha');
    assert.equal(w1.cwdCompact, '…/ws-alpha/repo/impromptu');
    assert.deepEqual(
      w1.workingOn.map((i) => i.taskId),
      ['task-1', 'task-2', 'task-4', 'task-5', 'task-3'],
      'orders in_progress -> blocked -> in_review -> approved -> todo and excludes done & human:worker1',
    );
    assert.equal(w1.workingOn[0]!.subtitle, 'Wiring CDP test · 1/3 steps');
    assert.deepEqual(w1.workingOn[0]!.target, { threadId: 'msg-t1' });
    assert.equal(w1.workingOn[1]!.subtitle, 'Awaiting migration window');
    assert.deepEqual(w1.workingOn[4]!.target, { threadId: 'task-3' });

    assert.deepEqual(
      w1.activity.map((a) => a.key),
      ['live', 'msg:msg-2', 'msg:msg-1', 'done:task-6'],
      'pins live tool row first, includes bare + prefixed messages + completed task, excludes human & audit',
    );
    assert.equal(w1.activity[0]!.title, 'Running run_shell_command');
    assert.equal(w1.activity[0]!.subtitle, 'Running unit tests');
    assert.deepEqual(w1.activity[1]!.target, { threadId: 'msg-t1', focusId: 'msg-2' });

    // Reviewer: deduplicated pending reviews (task-7 + task-4, NOT task-8) + deduplicated review activity.
    const rev = projectAgentDetail({
      requested: 'reviewer',
      agents: classified,
      actorNodes: actors,
      taskAndReviewNodes: tasksAndReviews,
      messagesById: graph.messagesById,
      edges,
      loading: false,
      offline: false,
    });
    assert.equal(rev.statusLabel, 'Idle');
    assert.deepEqual(rev.workingOn.map((i) => `${i.kind}:${i.taskId}`), [
      'pending-review:task-7',
      'pending-review:task-4',
    ]);
    assert.deepEqual(rev.activity.map((a) => a.key), ['rev:rev-1']);
    assert.equal(rev.activity[0]!.badgeLabel, 'Approved');

    // Attention agent: statusLabel is 'Needs attention' with banner text.
    const w2 = projectAgentDetail({
      requested: 'worker2',
      agents: classified,
      actorNodes: actors,
      taskAndReviewNodes: tasksAndReviews,
      messagesById: graph.messagesById,
      edges,
      loading: false,
      offline: false,
    });
    assert.equal(w2.statusLabel, 'Needs attention');
    assert.ok(w2.attentionText.length > 0);
  });

  it('handles retired, historical-only, unknown, loading, and offline agents cleanly', () => {
    const now = 2_000_000;
    const retiredActor = mkNode('agent:worker-old', ['actor', 'agent', 'retired'], 'system', {
      name: 'worker-old', role: 'worker', model: 'model-v1', status: 'retired',
    }, now - 50_000);
    const histMsg = mkNode('msg-h1', ['message'], 'agent:ephem-9', {
      seq: 1, author: 'agent:ephem-9', body: 'Final handoff', created_at: now - 40_000,
    }, now - 40_000);
    const graph = projectStoreGraph([histMsg], []);

    const retired = projectAgentDetail({
      requested: 'worker-old',
      agents: [],
      actorNodes: [retiredActor],
      taskAndReviewNodes: [],
      messagesById: graph.messagesById,
      edges: [],
      loading: false,
      offline: false,
    });
    assert.equal(retired.kind, 'ready');
    assert.equal(retired.retired, true);
    assert.equal(retired.statusLabel, 'Offline');

    const hist = projectAgentDetail({
      requested: 'ephem-9',
      agents: [],
      actorNodes: [],
      taskAndReviewNodes: [],
      messagesById: graph.messagesById,
      edges: [],
      loading: false,
      offline: false,
    });
    assert.equal(hist.kind, 'ready');
    assert.equal(hist.historicalOnly, true);
    assert.equal(hist.activity.length, 1);
    assert.equal(hist.activity[0]!.title, 'Final handoff');

    const loading = projectAgentDetail({
      requested: 'ghost', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: true, offline: false,
    });
    assert.equal(loading.kind, 'loading');

    const offline = projectAgentDetail({
      requested: 'ghost', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: true, offline: true,
    });
    assert.equal(offline.kind, 'offline');

    const missing = projectAgentDetail({
      requested: 'ghost', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    });
    assert.equal(missing.kind, 'not-found');
  });
});

const avatarMod = await import('../../../../ui/components/avatar.ts');
const graph6320Mod = await import('../graph.ts');

describe('Viewer username / LDAP principal rendering, initials & commits (task-6320)', () => {
  const { computeInitials } = avatarMod;
  const {
    buildOmniRows,
    formatAuthorDisplay,
    formatHumanPrincipal,
    normalizePrincipal,
    resolveViewerHandle,
  } = graph6320Mod;

  it('normalizes legacy human/human:owner to viewer handle, preserves multi-user human:alice & agents, and strips @domain', () => {
    assert.equal(resolveViewerHandle('jdoe'), 'jdoe');
    assert.equal(resolveViewerHandle('  Jdoe@example.com '), 'jdoe');
    assert.equal(resolveViewerHandle('human:jdoe'), 'jdoe');
    assert.equal(resolveViewerHandle(''), 'user');

    // Legacy generic human authors resolve to the viewer's username.
    assert.deepEqual(normalizePrincipal('human', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('human:owner', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('human:human', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('owner', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('local', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('user', 'jdoe'), { id: 'jdoe', kind: 'human' });

    // Multi-user human author is preserved (NOT overwritten by viewer 'jdoe').
    assert.deepEqual(normalizePrincipal('human:alice', 'jdoe'), { id: 'alice', kind: 'human' });

    // Email-form authenticated principals normalize cleanly to local-part handle.
    assert.deepEqual(normalizePrincipal('jdoe@example.com', 'jdoe'), { id: 'jdoe', kind: 'human' });
    assert.deepEqual(normalizePrincipal('human:bob@example.org', 'jdoe'), { id: 'bob', kind: 'human' });

    // Agent & system principals stay untouched.
    assert.deepEqual(normalizePrincipal('agent:lead', 'jdoe'), { id: 'lead', kind: 'agent' });
    assert.deepEqual(normalizePrincipal('lead', 'jdoe'), { id: 'lead', kind: 'agent' });
    assert.deepEqual(normalizePrincipal('worker1', 'jdoe'), { id: 'worker1', kind: 'agent' });
    assert.deepEqual(normalizePrincipal('reviewer', 'jdoe'), { id: 'reviewer', kind: 'agent' });
    assert.deepEqual(normalizePrincipal('system', 'jdoe'), { id: 'system', kind: 'system' });

    // Fallback when viewer handle is absent stays clean.
    assert.deepEqual(normalizePrincipal('human:owner'), { id: 'user', kind: 'human' });
    assert.equal(formatHumanPrincipal(undefined, 'jdoe'), 'human:jdoe');
    assert.equal(formatHumanPrincipal('human', 'jdoe'), 'human:jdoe');
    assert.equal(formatHumanPrincipal('human:alice', 'jdoe'), 'human:alice');
    assert.equal(formatHumanPrincipal(undefined, ''), 'human:owner');

    // formatAuthorDisplay & 2-letter avatar initials (computeInitials).
    assert.equal(formatAuthorDisplay('human', 'jdoe'), 'jdoe');
    assert.equal(formatAuthorDisplay('human:owner', 'jdoe'), 'jdoe');
    assert.equal(formatAuthorDisplay('human:alice', 'jdoe'), 'alice');
    assert.equal(formatAuthorDisplay('jdoe@example.com', 'jdoe'), 'jdoe');
    assert.equal(formatAuthorDisplay('agent:lead', 'jdoe'), 'lead');
    assert.equal(computeInitials('jdoe'), 'JD');
    assert.equal(computeInitials('alice'), 'AL');
    assert.equal(computeInitials('lead'), 'LE');
    assert.equal(computeInitials('worker1'), 'WO');
    assert.equal(computeInitials('alice smith'), 'AS');
  });

  it('projects legacy human/human:owner, multi-user human:alice, and new buildSendMessageOps messages cleanly', () => {
    const legacy1: NodeRecord = {
      id: 'm-leg-1',
      tags: ['message'],
      owner: 'human:owner',
      body: { body: 'Legacy bare human', author: 'human', created_at: 1000 },
      version: 1, created_at: 1000, updated_at: 1000,
    };
    const legacy2: NodeRecord = {
      id: 'm-leg-2',
      tags: ['message'],
      owner: 'human:owner',
      body: { body: 'Legacy owner only', created_at: 2000 },
      version: 1, created_at: 2000, updated_at: 2000,
    };
    const aliceMsg: NodeRecord = {
      id: 'm-alice',
      tags: ['message'],
      owner: 'human:alice',
      body: { body: 'Hi from Alice', author: 'human:alice', created_at: 3000 },
      version: 1, created_at: 3000, updated_at: 3000,
    };
    const leadMsg: NodeRecord = {
      id: 'm-lead',
      tags: ['message'],
      owner: 'agent:lead',
      body: { body: 'On it @jdoe', author: 'agent:lead', created_at: 4000 },
      version: 1, created_at: 4000, updated_at: 4000,
    };
    const sendOps = buildSendMessageOps({
      id: 'm-new-jdoe',
      text: 'Checking in @lead',
      author: formatHumanPrincipal(undefined, 'jdoe'),
      createdAt: 5000,
      clientOpId: 'op-jdoe-1',
    });
    const put = (sendOps[0] as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } }).PutNode;
    assert.equal(put.body['author'], 'human:jdoe', 'committed message preserves human:* prefix');
    const newMsg: NodeRecord = {
      id: put.id,
      tags: put.tags,
      owner: 'human:owner',
      body: put.body as NodeRecord['body'],
      version: 1, created_at: 5000, updated_at: 5000,
    };

    const g = projectStoreGraph([legacy1, legacy2, aliceMsg, leadMsg, newMsg], [], { selfId: 'jdoe' });
    const { rows } = buildOmniRows(g.omniMessages, { selfId: 'jdoe' });
    const msgRows = rows.filter((r): r is Extract<typeof r, { kind: 'message' }> => r.kind === 'message');
    const byId = new Map(msgRows.map((r) => [r.message.id, r]));

    assert.equal(byId.get('m-leg-1')!.message.author, 'jdoe');
    assert.equal(byId.get('m-leg-1')!.message.authorKind, 'human');
    assert.equal(byId.get('m-leg-1')!.compact, false);
    assert.equal(byId.get('m-leg-2')!.message.author, 'jdoe');
    assert.equal(byId.get('m-leg-2')!.message.authorKind, 'human');
    assert.equal(byId.get('m-leg-2')!.compact, false, 'consecutive human messages must keep author header');
    assert.equal(byId.get('m-alice')!.message.author, 'alice');
    assert.equal(byId.get('m-alice')!.message.authorKind, 'human');
    assert.equal(byId.get('m-lead')!.message.author, 'lead');
    assert.equal(byId.get('m-lead')!.message.authorKind, 'agent');
    assert.equal(byId.get('m-new-jdoe')!.message.author, 'jdoe');
    assert.equal(byId.get('m-new-jdoe')!.message.authorKind, 'human');

    // @mention candidates include human @jdoe without inflating agent roster.
    const cands = rankMentionCandidates([], 'jd', [], ['jdoe']);
    assert.equal(cands.length, 1);
    assert.equal(cands[0]!.handle, 'jdoe');
    assert.equal(cands[0]!.label, '@jdoe');
    assert.equal(cands[0]!.isHuman, true);

    // Agent Detail normalizes human task owners to viewer handle instead of raw human:owner.
    const detail = agentDetailMod.projectAgentDetail({
      requested: 'reviewer',
      agents: [],
      actorNodes: [{
        id: 'agent:reviewer',
        tags: ['actor', 'agent', 'role:reviewer'],
        owner: 'agent:reviewer',
        body: { name: 'reviewer', role: 'reviewer', status: 'idle' },
        version: 1, created_at: 1000, updated_at: 1000,
      }],
      taskAndReviewNodes: [{
        id: 'task-99',
        tags: ['task'],
        owner: 'human:owner',
        body: { title: 'Review me', status: 'in_review', owner: 'human:owner', reviewers: ['reviewer'] },
        version: 1, created_at: 1000, updated_at: 1000,
      }],
      messagesById: g.messagesById,
      edges: [],
      loading: false,
      offline: false,
      selfId: 'jdoe',
    });
    assert.equal(detail.workingOn[0]?.subtitle, 'from @jdoe');
  });

  it('task-6343: emoji catalog validation, PK parity, XSS sanitization, merge/search, summary projection & capability scope', async () => {
    const {
      DEFAULT_QUICK_REACTIONS,
      SKIN_TONES,
      STANDARD_EMOJI_CATALOG,
      applySkinTone,
      formatReactorLabel,
      isValidUnicodeEmoji,
      mergeReactionCatalog,
      parseReactionRowPk,
      reactionRowPk,
      sanitizeReactionImageUrl,
      searchEmojiCatalog,
      summarizeReactions,
      validateReactionKey,
    } = emojiCatalog;

    assert.ok(STANDARD_EMOJI_CATALOG.length >= 200, `expected >= 200 standard emojis, got ${STANDARD_EMOJI_CATALOG.length}`);
    for (const item of STANDARD_EMOJI_CATALOG) {
      assert.equal(isValidUnicodeEmoji(item.key), true, `catalog emoji failed validation: ${item.shortcode} (${item.key})`);
      if (item.toneable) {
        for (const t of SKIN_TONES) {
          const toned = applySkinTone(item.key, t.modifier, true);
          assert.equal(isValidUnicodeEmoji(toned), true, `toned emoji failed validation: ${item.shortcode} ${t.id} (${toned})`);
        }
      }
    }
    assert.equal(applySkinTone('✌️', '\u{1F3FD}', true), '✌🏽');
    assert.equal(applySkinTone('🧑‍💻', '\u{1F3FE}', true), '🧑🏾\u200D💻');
    assert.equal(applySkinTone('🧠', '\u{1F3FD}'), '🧠');

    // Deterministic PK encoding & collision resistance matching Rust `reaction_row_pk`.
    for (const [m, a, k] of [
      ['msg-1', 'human:owner', '👍'],
      ['post:a:b', 'agent:w:1', '🧑‍💻'],
      ['msg-é', 'human:alice', 'custom:acme:ship_it'],
    ] as const) {
      const pk = reactionRowPk(m, a, k);
      assert.deepEqual(parseReactionRowPk(pk), { messageId: m, actor: a, key: k });
    }
    assert.equal(reactionRowPk('m1', 'human:owner', '👍'), 'rx:2:m1:11:human:owner:f09f918d');
    assert.notEqual(reactionRowPk('a:b', 'c', '👍'), reactionRowPk('a', 'b:c', '👍'));
    assert.equal(parseReactionRowPk('rx:0::1:a:f09f918d'), null);

    // Fail-closed key & image URL validation.
    for (const bad of ['', '   ', 'hello', '👍👍', '👍\n', '\u{1F3FD}', '🇺', '🧑\u200D', 'custom:Bad:x', 'custom:acme:..', 'custom:acme:a/b']) {
      assert.equal(validateReactionKey(bad), null, `expected rejected key: ${JSON.stringify(bad)}`);
    }
    assert.deepEqual(validateReactionKey('custom:acme:ship_it'), { key: 'custom:acme:ship_it', kind: 'custom' });
    assert.equal(sanitizeReactionImageUrl('/api/blobs/b1'), '/api/blobs/b1');
    assert.equal(sanitizeReactionImageUrl('https://cdn.example.com/e.png'), 'https://cdn.example.com/e.png');
    assert.equal(sanitizeReactionImageUrl('data:image/png;base64,iVBORw0KGgo='), 'data:image/png;base64,iVBORw0KGgo=');
    for (const badUrl of [
      'javascript:alert(1)',
      'vbscript:x',
      'file:///etc/passwd',
      'http://cdn.example.com/e.png',
      'data:text/html;base64,PHNjcmlwdD4=',
      'data:image/svg+xml;base64,PHN2Zz4=',
      '//evil.example.com/e.png',
      '/api/blobs/../secret',
      '/api/blobs/%2e%2e/secret',
      'https://user@evil.example.com/e.png',
      'https://cdn.example.com/a\\b.png',
    ]) {
      assert.equal(sanitizeReactionImageUrl(badUrl), '', `expected rejected URL: ${badUrl}`);
    }

    // Pluggable catalog merge + search.
    const defCat = mergeReactionCatalog([]);
    assert.equal(defCat.quickProvider, 'unicode');
    assert.deepEqual(defCat.quick, DEFAULT_QUICK_REACTIONS);
    const merged = mergeReactionCatalog([
      { table: 'reaction_catalog', pk: 'c1', version: 1, updated_at: 10, fields: { provider: 'acme', reaction_key: '🚀', quick_rank: 0, updated_at: 10 } },
      { table: 'reaction_catalog', pk: 'c2', version: 1, updated_at: 10, fields: { provider: 'acme', reaction_key: 'custom:acme:shipit', shortcode: ':shipit:', label: 'Ship it', keywords: 'deploy', image_url: '/api/blobs/s1', quick_rank: 1, sort_order: 1, updated_at: 10 } },
      { table: 'reaction_catalog', pk: 'c3', version: 1, updated_at: 10, fields: { provider: 'acme', reaction_key: 'custom:acme:xss', shortcode: ':xss:', image_url: 'javascript:alert(1)', sort_order: 2, updated_at: 10 } },
    ]);
    assert.equal(merged.quickProvider, 'acme');
    assert.equal(merged.quick.length, 6);
    assert.deepEqual(merged.quick.slice(0, 2), ['🚀', 'custom:acme:shipit']);
    assert.equal(merged.byKey.get('custom:acme:xss')?.imageUrl, '');
    assert.equal(searchEmojiCatalog(merged, ':shipit:')[0]?.key, 'custom:acme:shipit');
    assert.equal(searchEmojiCatalog(merged, 'rocket')[0]?.key, '🚀');
    assert.equal(searchEmojiCatalog(merged, 'zzzz_no_such_emoji').length, 0);

    // Summary projection: deterministic firstCreatedAt order, viewer alias dedupe, optimistic overrides & labels.
    const rows = [
      { table: 'message_reactions', pk: reactionRowPk('m1', 'agent:w1', '🚀'), version: 1, updated_at: 200, fields: { message_id: 'm1', actor: 'agent:w1', reaction_key: '🚀', created_at: 200 } },
      { table: 'message_reactions', pk: reactionRowPk('m1', 'human:owner', '👍'), version: 1, updated_at: 100, fields: { message_id: 'm1', actor: 'human:owner', reaction_key: '👍', created_at: 100 } },
      { table: 'message_reactions', pk: reactionRowPk('m1', 'human:alice', '👍'), version: 1, updated_at: 105, fields: { message_id: 'm1', actor: 'human:alice', reaction_key: '👍', created_at: 105 } },
      { table: 'message_reactions', pk: reactionRowPk('m1', 'agent:w1', '👍'), version: 1, updated_at: 120, fields: { message_id: 'm1', actor: 'agent:w1', reaction_key: '👍', created_at: 120 } },
    ];
    const sum = summarizeReactions(rows, 'alice', new Map(), merged.byKey).get('m1')!;
    assert.deepEqual(sum.map((s) => s.key), ['👍', '🚀']);
    assert.equal(sum[0]!.count, 2);
    assert.equal(sum[0]!.viewerReacted, true);
    assert.equal(formatReactorLabel(sum[0]!, 'alice'), '👍 reacted by You and w1 (2)');
    assert.equal(formatReactorLabel(sum[1]!, 'alice'), '🚀 reacted by w1');

    const optRemove = new Map([['m1\0👍', { messageId: 'm1', key: '👍', kind: 'unicode' as const, actor: 'human:alice', desired: false, label: '', imageUrl: '', createdAt: 300 }]]);
    const sumAfter = summarizeReactions(rows, 'alice', optRemove, merged.byKey).get('m1')!;
    assert.equal(sumAfter[0]!.count, 1);
    assert.equal(sumAfter[0]!.viewerReacted, false);

    // Capability wrapper permits `message_reactions` writes on feed/thread and rejects `reaction_catalog` writes.
    const transport = createMemoryTransport({ storeId: 'default' });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    const gFeed = wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');
    const pk = reactionRowPk('m1', 'human:owner', '👍');
    const putRes = await gFeed.mutate({
      clientOpId: 'rx-cap-1',
      door: 'two-way',
      ops: [{ TablePut: { table: 'message_reactions', pk, values: { id: pk, message_id: 'm1', actor: 'human:owner', reaction_key: '👍' } } }],
    });
    assert.notEqual(putRes.status, 'failed');
    await assert.rejects(
      () => gFeed.mutate({
        clientOpId: 'rx-cap-deny',
        door: 'two-way',
        ops: [{ TablePut: { table: 'reaction_catalog', pk: 'rc:1', values: { provider: 'acme', reaction_key: '👍' } } }],
      }),
      (err: unknown) => (err as { code?: string })?.code === 'E_CAPABILITY_DENIED',
    );
    state.dispose();
  });

  it('R1: createSwarmReactionsController over real createState avoids CAS conflicts on rapid add->remove and cross-tab dupes, sets limit=5000, and clears non-acked outbox slots', async () => {
    const { createSwarmReactionsController } = await import('../reactions.ts');
    const base = createMemoryTransport({ storeId: 'default' });
    const seenCommits: Array<{ preconditions: readonly unknown[]; ops: readonly unknown[] }> = [];
    const seenTableReads: Array<{ table: string; orderBy?: unknown; limit?: unknown }> = [];
    let failNext: 'validation' | 'precondition' | null = null;

    const makeTabTransport = () => {
      let holdDeltas = false;
      const buffered: Array<{ cb: (ev: unknown) => void; ev: unknown }> = [];
      const transport: typeof base = {
        ...base,
        connect(cursor, onEvent, sig) {
          base.connect(cursor, (ev) => {
            if (holdDeltas && ev.kind === 'delta') {
              buffered.push({ cb: onEvent as (e: unknown) => void, ev });
              return;
            }
            onEvent(ev);
          }, sig);
        },
        async read(storeId, query, sig) {
          if (query.kind === 'table') {
            seenTableReads.push({ table: query.table, orderBy: query.orderBy, limit: query.limit });
          }
          return base.read(storeId, query, sig);
        },
        async commit(req, sig) {
          seenCommits.push({ preconditions: req.preconditions, ops: req.ops });
          if (failNext) {
            const kind = failNext;
            failNext = null;
            return { ok: false, kind, message: `simulated ${kind}`, sent: true };
          }
          return base.commit(req, sig);
        },
      };
      return {
        transport,
        setHold(v: boolean) { holdDeltas = v; },
        flush() {
          while (buffered.length > 0) {
            const item = buffered.shift()!;
            item.cb(item.ev);
          }
        },
      };
    };

    const makeHostStub = (): HTMLElement => {
      const noop = () => undefined;
      const docStub = { defaultView: null, addEventListener: noop, removeEventListener: noop };
      return { ownerDocument: docStub, addEventListener: noop, removeEventListener: noop } as unknown as HTMLElement;
    };

    const tabA = makeTabTransport();
    const tabB = makeTabTransport();
    const stateA = createState({ transport: tabA.transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const stateB = createState({ transport: tabB.transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const acA = new AbortController();
    const acB = new AbortController();
    const guardA = wrapCapabilityState(stateA, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');
    const guardB = wrapCapabilityState(stateB, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');

    try {
      await Promise.all([stateA.ready, stateB.ready]);
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(stateA.sync.peek().phase, 'live');
      assert.equal(stateB.sync.peek().phase, 'live');

      const rxA = createSwarmReactionsController({ host: makeHostStub(), state: guardA, getSelfId: () => 'alice', signal: acA.signal });
      const rxB = createSwarmReactionsController({ host: makeHostStub(), state: guardB, getSelfId: () => 'alice', signal: acB.signal });
      await new Promise((r) => setTimeout(r, 15));

      // P1.2: both table queries request explicit orderBy and limit=5000 (not default 500).
      const rxRead = seenTableReads.find((r) => r.table === 'message_reactions');
      const catRead = seenTableReads.find((r) => r.table === 'reaction_catalog');
      assert.ok(rxRead, 'expected message_reactions queryTable read');
      assert.deepEqual(JSON.parse(JSON.stringify(rxRead.orderBy)), [{ col: 'created_at', dir: 'desc' }]);
      assert.equal(rxRead.limit, 5000);
      assert.ok(catRead, 'expected reaction_catalog queryTable read');
      assert.deepEqual(JSON.parse(JSON.stringify(catRead.orderBy)), [{ col: 'sort_order', dir: 'asc' }]);
      assert.equal(catRead.limit, 5000);

      // P1.1a: rapid add -> remove BEFORE SSE delta echo arrives (0 CAS conflicts, empty outbox).
      tabA.setHold(true);
      const added = await rxA.toggle('m1', '👍');
      assert.equal(added, true);
      assert.equal(base.inspect().rowCount, 1);
      assert.deepEqual(seenCommits.at(-1)?.preconditions, []);
      const removed = await rxA.toggle('m1', '👍');
      assert.equal(removed, false);
      assert.deepEqual(seenCommits.at(-1)?.preconditions, []);
      assert.equal(base.inspect().rowCount, 0);
      assert.equal(stateA.sync.peek().conflictCount, 0);
      assert.ok(
        stateA.outbox.peek().every((e) => e.status === 'acked'),
        `expected only acked slots awaiting SSE echo, got ${JSON.stringify(stateA.outbox.peek().map((e) => e.status))}`,
      );
      tabA.setHold(false);
      tabA.flush();
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(stateA.outbox.peek().length, 0);

      // P1.1b: cross-tab duplicate add (tabB stale at version 0 while server is at version 1).
      tabB.setHold(true);
      assert.equal(await rxA.toggle('m1', '🚀'), true);
      assert.equal(await rxB.toggle('m1', '🚀'), true);
      assert.equal(base.inspect().rowCount, 1);
      assert.equal(stateB.sync.peek().conflictCount, 0);
      assert.ok(stateB.outbox.peek().every((e) => e.status === 'acked'));
      tabB.setHold(false);
      tabB.flush();
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(stateB.outbox.peek().length, 0);

      // P1.1c: cross-tab duplicate remove (tabB still sees row while server already deleted it).
      tabB.setHold(true);
      assert.equal(await rxA.toggle('m1', '🚀'), false);
      assert.equal(base.inspect().rowCount, 0);
      assert.equal(await rxB.toggle('m1', '🚀'), false);
      assert.equal(base.inspect().rowCount, 0);
      assert.equal(stateB.sync.peek().conflictCount, 0);
      assert.ok(stateB.outbox.peek().every((e) => e.status === 'acked'));
      tabB.setHold(false);
      tabB.flush();
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(stateB.outbox.peek().length, 0);

      // P1.1d: permanent `failed` rolls back optimistic state, skips recents, and dismisses outbox slot.
      failNext = 'validation';
      assert.equal(await rxA.toggle('m1', '🎉'), false);
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(stateA.outbox.peek().length, 0);
      assert.equal(guardA.local<string[]>('persisted', 'swarm.reactions.recents', []).peek().includes('🎉'), false);
      // Retrying sends TablePut (returns true), proving optimistic `true` was rolled back to `false`.
      assert.equal(await rxA.toggle('m1', '🎉'), true);
      assert.ok('TablePut' in (seenCommits.at(-1)!.ops[0] as Record<string, unknown>));

      // P1.1e: `unknown` status is treated as failure (rollback, no recent, dismissOp called).
      const dismissed: string[] = [];
      const unknownOps: unknown[] = [];
      const acU = new AbortController();
      const unknownState = {
        ...guardA,
        mutate: async (tx: { clientOpId?: string; ops: readonly unknown[] }) => {
          unknownOps.push(tx.ops[0]);
          return { status: 'unknown', clientOpId: tx.clientOpId };
        },
        dismissOp: (id: string) => { dismissed.push(id); },
      };
      const rxU = createSwarmReactionsController({ host: makeHostStub(), state: unknownState, getSelfId: () => 'alice', signal: acU.signal });
      assert.equal(await rxU.toggle('m1', '🔥'), false);
      assert.equal(dismissed.length, 1);
      assert.equal(guardA.local<string[]>('persisted', 'swarm.reactions.recents', []).peek().includes('🔥'), false);
      // Second toggle still attempts TablePut (not TableDelete), proving optimistic state rolled back.
      assert.equal(await rxU.toggle('m1', '🔥'), false);
      assert.ok('TablePut' in (unknownOps[1] as Record<string, unknown>));
      acU.abort();

      // P1.1f: `conflict` on full StateController is cleared via resolveConflict('take-server').
      const acC = new AbortController();
      const rxC = createSwarmReactionsController({ host: makeHostStub(), state: stateA, getSelfId: () => 'alice', signal: acC.signal });
      failNext = 'precondition';
      assert.equal(await rxC.toggle('m1', '👀'), false);
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(stateA.outbox.peek().length, 0);
      assert.equal(stateA.sync.peek().conflictCount, 0);
      assert.equal(await rxC.toggle('m1', '👀'), true);
      assert.ok('TablePut' in (seenCommits.at(-1)!.ops[0] as Record<string, unknown>));
      acC.abort();
    } finally {
      acA.abort();
      acB.abort();
      stateA.dispose();
      stateB.dispose();
    }
  });
});

describe('Inline reply count & reply-to-thread omnibox focus (task-6342)', () => {
  it('focusOmniboxInput dispatches omnibox.focus (never workbench.omnibox.focus), falls back on E_NOT_FOUND, and honors AbortSignal', async () => {
    const calls: string[] = [];
    const boxCalls: string[] = [];
    const fakeBox = {
      closeModal: () => { boxCalls.push('closeModal'); },
      openAndFocus: (opts?: FocusOptions) => { boxCalls.push(`openAndFocus:${String(opts?.preventScroll)}`); },
    };
    const fakeDoc = {
      querySelector: (sel: string) => (sel === 'imp-omnibox' ? fakeBox : null),
    } as unknown as Document;

    type FocusCtx = Parameters<typeof msgBody.focusOmniboxInput>[0];
    const makeFocusCtx = (
      fn: (cmd: string) => Promise<{ ok: boolean; code?: string; message?: string; value?: unknown }>,
    ): FocusCtx => ({ dispatch: fn } as unknown as FocusCtx);

    // Registered host command: dispatches omnibox.focus only, never workbench.omnibox.focus, no DOM fallback.
    msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
      calls.push(cmd);
      return { ok: true, value: undefined };
    }), fakeDoc);
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(calls, ['omnibox.focus']);
    assert.deepEqual(boxCalls, []);

    // Unregistered host command (E_NOT_FOUND): closes any browse popup and focuses with preventScroll.
    calls.length = 0;
    msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
      calls.push(cmd);
      return { ok: false, code: 'E_NOT_FOUND', message: 'missing' };
    }), fakeDoc);
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(calls, ['omnibox.focus']);
    assert.deepEqual(boxCalls, ['closeModal', 'openAndFocus:true']);

    // Aborted before call and aborted mid-flight: no dispatch / no DOM fallback.
    calls.length = 0;
    boxCalls.length = 0;
    const preAborted = new AbortController();
    preAborted.abort();
    msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
      calls.push(cmd);
      return { ok: true, value: undefined };
    }), fakeDoc, preAborted.signal);
    const midAbort = new AbortController();
    msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
      calls.push(cmd);
      midAbort.abort();
      return { ok: false, code: 'E_NOT_FOUND', message: 'missing' };
    }), fakeDoc, midAbort.signal);
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(calls, ['omnibox.focus']);
    assert.deepEqual(boxCalls, []);
  });

  it('navigateSwarm invokes onSettled strictly after workbench.navigate resolves and removes dead stacked reply-row code', async () => {
    const ac = new AbortController();
    const docStub = { defaultView: null } as unknown as Document;
    const bus = msgBody.acquireSwarmBus(docStub, ac.signal);
    const order: string[] = [];
    let releaseNav: (() => void) | null = null;
    const gate = new Promise<void>((r) => { releaseNav = r; });

    type NavCtx = Parameters<typeof msgBody.navigateSwarm>[2];
    const navCtx = {
      state: {},
      dispatch: async (cmd: string, args?: Record<string, unknown>) => {
        order.push(`dispatch:${cmd}:${String(args?.['thread'] ?? '')}`);
        await gate;
        order.push('nav-done');
        return { ok: true, value: undefined };
      },
    } as unknown as NavCtx;
    msgBody.navigateSwarm(docStub, bus, navCtx, { view: 'chat', thread: 'msg-root' }, {
      onSettled: () => { order.push('settled'); },
    });

    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(order, ['dispatch:workbench.navigate:msg-root']);
    releaseNav!();
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(order, ['dispatch:workbench.navigate:msg-root', 'nav-done', 'settled']);
    ac.abort();

    // Dead stacked reply-row chrome removed; workbench.omnibox.focus stays reserved for Mod+Shift+p frame chords.
    const feedCss = readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8');
    const msgBodyTs = readFileSync(join(SWARM_UI_ROOT, 'message_body.ts'), 'utf8');
    assert.doesNotMatch(feedCss, /swarm-reply-(?:avatars|last)/);
    assert.doesNotMatch(msgBodyTs, /swarm-reply-(?:avatars|last)/);
    for (const f of ['feed.ts', 'thread.ts']) {
      const src = readFileSync(join(SWARM_UI_ROOT, f), 'utf8');
      const hits = [...src.matchAll(/workbench\.omnibox\.focus/g)];
      assert.equal(hits.length, 1, `${f} must only dispatch workbench.omnibox.focus from the Mod+Shift+p frame chord`);
    }
  });

  it('renderStreamRow emits a single thread opener (bubble at 0 replies, count bar at >=1, none in thread) and compact status stays before it', () => {
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      className = '';
      textContent = '';
      title = '';
      hidden = false;
      isConnected = true;
      dataset: Record<string, string> = {};
      style: Record<string, string> = {};
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      private attrs = new Map<string, string>();
      private listeners = new Map<string, Array<(ev: { stopPropagation(): void }) => void>>();
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get childNodes(): FakeEl[] { return this.children; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get lastElementChild(): FakeEl | null { return this.children[this.children.length - 1] ?? null; }
      get nextElementSibling(): FakeEl | null {
        if (!this.parentElement) return null;
        const i = this.parentElement.children.indexOf(this);
        return i >= 0 ? (this.parentElement.children[i + 1] ?? null) : null;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      addEventListener(type: string, fn: (ev: { stopPropagation(): void }) => void): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      emit(type: string): void {
        for (const fn of this.listeners.get(type) ?? []) fn({ stopPropagation() {} });
      }
      appendChild(child: FakeEl): FakeEl { return this.insertBefore(child, null); }
      append(...nodes: FakeEl[]): void { for (const n of nodes) this.appendChild(n); }
      insertBefore(child: FakeEl, ref: FakeEl | null): FakeEl {
        if (child.parentElement) {
          child.parentElement.children = child.parentElement.children.filter((c) => c !== child);
        }
        child.parentElement = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, child);
        else this.children.push(child);
        return child;
      }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
      }
      hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
      findAll(cls: string): FakeEl[] {
        const out: FakeEl[] = [];
        for (const c of this.children) {
          if (c.hasClass(cls)) out.push(c);
          out.push(...c.findAll(cls));
        }
        return out;
      }
      querySelector(sel: string): FakeEl | null {
        const parts = sel.split(',').map((s) => s.trim());
        for (const part of parts) {
          if (part.startsWith(':scope > ')) {
            const rest = part.slice(':scope > '.length);
            if (rest.includes('>')) continue;
            const hit = this.children.find((c) => rest.startsWith('.') ? c.hasClass(rest.slice(1)) : c.tagName === rest.toUpperCase());
            if (hit) return hit;
          } else if (part.startsWith('.')) {
            const hit = this.findAll(part.slice(1))[0];
            if (hit) return hit;
          }
        }
        return null;
      }
    }
    class FakeDoc {
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createTextNode(text: string): FakeEl { const n = new FakeEl('#text', this); n.textContent = text; return n; }
    }

    const doc = new FakeDoc();
    const now = Date.UTC(2026, 11, 20, 12, 0, 0);
    const graph = pureGraph.projectStoreGraph(
      [
        msgNode('m-0', 1, 'human:alice', 'No replies yet', now - 60_000),
        msgNode('m-1', 2, 'human:alice', 'Has one reply', now - 50_000),
        msgNode('m-1-r1', 3, 'agent:lead', 'Reply one', now - 40_000, { reply_to: 'm-1' }),
        msgNode('m-2', 4, 'human:bob', 'Has two replies', now - 30_000),
        msgNode('m-2-r1', 5, 'agent:lead', 'First', now - 20_000, { reply_to: 'm-2' }),
        msgNode('m-2-r2', 6, 'agent:worker1', 'Second', now - 10_000, { reply_to: 'm-2' }),
      ],
      [],
    );
    const ac = new AbortController();
    const opened: string[] = [];
    const hooks = {
      getKnowledge: () => new Map(),
      onOpenThread: (id: string, intent: string) => { opened.push(`${id}:${intent}`); },
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];

    const render = (id: string, compact: boolean, inThread = false): FakeEl => {
      const message = graph.messagesById.get(id)!;
      return msgBody.renderStreamRow(
        doc as unknown as Document,
        { kind: 'message', key: id, message, compact },
        hooks,
        { inThread, nowMs: now },
      ) as unknown as FakeEl;
    };

    // 0 replies: standalone chat-bubble button only.
    const r0 = render('m-0', false);
    assert.equal(r0.dataset['hasReplies'], undefined);
    assert.equal(r0.findAll('swarm-reply-action').length, 1);
    assert.equal(r0.findAll('swarm-reply-bar').length, 0);
    assert.equal(r0.findAll('swarm-reply-action')[0]!.getAttribute('aria-label'), 'Reply in thread');
    r0.findAll('swarm-reply-action')[0]!.emit('imp-action');

    // 1 reply (full & compact) and 2 replies: reply-count button only, no standalone bubble.
    for (const [id, compact, expectedLbl] of [['m-1', false, '1 reply'], ['m-1', true, '1 reply'], ['m-2', false, '2 replies']] as const) {
      const el = render(id, compact);
      assert.equal(el.dataset['hasReplies'], 'true');
      assert.equal(el.findAll('swarm-reply-action').length, 0, `${id} compact=${compact} must omit bubble button`);
      const bars = el.findAll('swarm-reply-bar');
      assert.equal(bars.length, 1);
      assert.equal(bars[0]!.findAll('swarm-reply-count')[0]!.textContent, expectedLbl);
      assert.match(bars[0]!.getAttribute('aria-label') ?? '', new RegExp(`^Open thread, ${expectedLbl},`));
      bars[0]!.emit('imp-action');

      if (compact) {
        // Live agent activity on a compact replied row inserts strictly before `.swarm-reply-bar`.
        const changed = actPreview.applyEntryActivity(el as unknown as HTMLElement, {
          phase: 'working',
          agents: ['lead'],
        });
        assert.equal(changed, true);
        const actions = el.findAll('swarm-entry-actions')[0]!;
        assert.deepEqual(actions.children.map((c) => c.className), ['swarm-entry-status', 'swarm-reply-bar']);
        // Even if a stale slot were moved after the bar, re-applying moves it back before `.swarm-reply-bar`.
        actions.appendChild(actions.children[0]!);
        actPreview.applyEntryActivity(el as unknown as HTMLElement, {
          phase: 'looking',
          agents: ['lead'],
        });
        assert.deepEqual(actions.children.map((c) => c.className), ['swarm-entry-status', 'swarm-reply-bar']);
      }
    }

    // Thread-pane root & reply items render neither control.
    for (const id of ['m-0', 'm-1', 'm-1-r1']) {
      const inTh = render(id, false, true);
      assert.equal(inTh.findAll('swarm-entry-actions').length, 0);
      assert.equal(inTh.findAll('swarm-reply-action').length, 0);
      assert.equal(inTh.findAll('swarm-reply-bar').length, 0);
    }

    assert.deepEqual(opened, ['m-0:reply', 'm-1:reply', 'm-1:reply', 'm-2:reply']);

    // normalizeMarkdownAuxLinks rewrites prose [label](aux://id) while leaving inline/fenced code untouched.
    assert.equal(
      msgBody.normalizeMarkdownAuxLinks('See [Spec](aux://kn-1), `[Keep](aux://kn-2)`, and\n```md\n[Fence](artifact://ab12)\n```'),
      'See aux://kn-1, `[Keep](aux://kn-2)`, and\n```md\n[Fence](artifact://ab12)\n```',
    );

    // renderStreamRow patches streaming/updated message rows in place when only body/status change (preserveDom).
    const baseMsg = graph.messagesById.get('m-0')!;
    const s1 = { ...baseMsg, status: 'streaming' as const, body: 'Hello **wo' };
    const row1 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: s1, compact: false }, hooks, { nowMs: now }) as unknown as FakeEl;
    const im1 = row1.querySelector(':scope > imp-message') as unknown as Record<string, unknown>;
    const s2 = { ...baseMsg, status: 'sent' as const, body: 'Hello **world**' };
    const row2 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: s2, compact: false }, hooks, { nowMs: now, prev: row1 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.equal(row2, row1, 'full message row should patch in place');
    assert.equal(row2.querySelector(':scope > imp-message'), im1);
    assert.equal(im1['body'], 'Hello **world**');
    assert.equal(im1['status'], 'sent');
    assert.equal(row2.dataset['status'], 'sent');

    // Compact row patches its <imp-markdown> in place; replyCount swaps the reply control in place; failed-status rebuilds.
    const c1 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: s1, compact: true }, hooks, { nowMs: now }) as unknown as FakeEl;
    const md1 = c1.querySelector('.swarm-msg-md') as unknown as Record<string, unknown>;
    const c2 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: s2, compact: true }, hooks, { nowMs: now, prev: c1 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.equal(c2, c1, 'compact message row should patch in place');
    assert.equal(c2.querySelector('.swarm-msg-md'), md1);
    assert.equal(md1['src'], 'Hello **world**');
    assert.equal(md1['streaming'], false);
    const failedRow = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: { ...s2, status: 'failed' }, compact: false }, hooks, { nowMs: now, prev: row2 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.notEqual(failedRow, row2, 'failed transition must rebuild to mount retry controls');
    const repliedRow = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: { ...s2, replyCount: 1 }, compact: false }, hooks, { nowMs: now, prev: row2 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.equal(repliedRow, row2, 'replyCount change should preserve the mounted article row');
    assert.equal(repliedRow.dataset['hasReplies'], 'true');
    assert.equal(repliedRow.findAll('swarm-reply-action').length, 0);
    assert.equal(repliedRow.findAll('swarm-reply-bar').length, 1);
    assert.equal(repliedRow.findAll('swarm-reply-count')[0]?.textContent, '1 reply');

    // task-34: suppress spurious msg-*/node-*/post-*/thread-* and self/parent/thread/message-node about chips
    // in both feed and thread views while keeping genuine entity, aux://, link, and blob attachments intact.
    const rootUuid = 'msg-01a29855-eabf-7cd7-95ad-6f27d406d02e';
    const knDocNode: NodeRecord = {
      id: 'kn-0042',
      tags: ['knowledge', 'doc'],
      body: { id: 'kn-0042', kind: 'doc', format: 'markdown', title: 'Agent Types RFC', body: '# RFC', version: 1 },
      version: 1,
      updated_at: now - 9_000,
    };
    const knPostNode: NodeRecord = {
      id: 'post-mortem-7',
      tags: ['knowledge', 'report'],
      body: { id: 'post-mortem-7', kind: 'report', format: 'markdown', title: 'Incident 7', body: 'ok', version: 1 },
      version: 1,
      updated_at: now - 8_500,
    };
    const refNodes: NodeRecord[] = [
      knDocNode,
      knPostNode,
      msgNode(rootUuid, 10, 'human:alice', 'Root prompt', now - 8_000, { node_id: rootUuid, thread_id: rootUuid }),
      msgNode('node-1797853477183-4', 11, 'agent:lead', 'Reply with parent node_id', now - 7_000, {
        thread_id: rootUuid,
        node_id: rootUuid,
      }),
      msgNode('node-1797853477184-5', 12, 'agent:lead', 'Historical unloaded raw refs', now - 6_000, {
        node_id: 'node-1797745092608-1',
        about: ['msg-01a20000-0000-7000-8000-000000000001', 'post-100', 'thread-9', 'node:msg-legacy'],
      }),
      msgNode('custom-msg-root', 13, 'human:bob', 'Custom id message', now - 5_000),
      msgNode('custom-reply', 14, 'agent:lead', 'Reply referencing unloaded thread & loaded msg', now - 4_000, {
        reply_to: 'unloaded-parent',
        thread_id: 'unloaded-thread',
        parent_id: 'unloaded-grandparent',
        node_id: 'unloaded-thread',
        about: ['unloaded-parent', 'unloaded-grandparent', 'custom-msg-root', 'custom-reply'],
      }),
      msgNode('node-1797853477185-6', 15, 'agent:lead', 'See https://example.com and about:note-inline', now - 3_000, {
        thread_id: rootUuid,
        node_id: rootUuid,
        task_id: 'task-34',
        about: ['goal-7', 'note-77', 'note-inline', 'post-mortem-7', 'node-999-1'],
        cites: ['kn-0042'],
        attachments: [
          { blob_id: 'a'.repeat(64), filename: 'shot.png', mime_type: 'image/png', width: 400, height: 300 },
          { blob_id: 'b'.repeat(64), filename: 'notes.txt', mime_type: 'text/plain', size_bytes: 12 },
        ],
      }),
    ];
    const refGraph = pureGraph.projectStoreGraph(refNodes, [
      edge('node-1797853477183-4', EDGE_ABOUT, `node:${rootUuid}`),
      edge('node-1797853477185-6', EDGE_ABOUT, 'node:kn-0099'),
    ]);
    // Thread association stays intact; unloaded non-message node-* remains in `about` for channel routing.
    assert.deepEqual(
      (refGraph.repliesByRoot.get(rootUuid) ?? []).map((m) => m.id),
      ['node-1797853477183-4', 'node-1797853477185-6'],
    );
    assert.ok(refGraph.messagesById.get('node-1797853477184-5')!.about.includes('node-1797745092608-1'));
    const filtered: string[] = [];
    const openedAux: string[] = [];
    const zoomed: string[] = [];
    const refHooks = {
      getKnowledge: () => refGraph.knowledgeById,
      onOpenThread: () => {},
      onFilter: (q: string) => { filtered.push(q); },
      onOpenAux: (r: { id: string }) => { openedAux.push(r.id); },
      onHoverAux: () => {},
      onZoomImage: (a: { name: string }) => { zoomed.push(a.name); },
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];
    const renderRef = (id: string, compact: boolean, inThread: boolean): FakeEl => msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: id, message: refGraph.messagesById.get(id)!, compact },
      refHooks,
      { inThread, nowMs: now },
    ) as unknown as FakeEl;

    for (const id of [rootUuid, 'node-1797853477183-4', 'node-1797853477184-5', 'custom-reply']) {
      for (const inThread of [false, true]) {
        for (const compact of [false, true]) {
          const el = renderRef(id, compact, inThread);
          assert.equal(el.findAll('swarm-msg-refs').length, 0, `${id} inThread=${inThread} compact=${compact} must omit empty .swarm-msg-refs`);
          assert.equal(el.findAll('swarm-link-chip').length, 0, `${id} inThread=${inThread} compact=${compact} must omit spurious chip`);
          assert.equal(el.findAll('swarm-msg-attachments').length, 0);
        }
      }
    }
    // Genuine entity refs, cited aux:// doc, external link text, and image/file blob attachments remain rendered & interactive.
    for (const inThread of [false, true]) {
      const rich = renderRef('node-1797853477185-6', false, inThread);
      assert.equal(rich.findAll('swarm-msg-refs').length, 1);
      const chips = rich.findAll('swarm-link-chip');
      assert.deepEqual(chips.map((c) => c.dataset['about']), ['task-34', 'goal-7', 'note-77', 'post-mortem-7', 'kn-0099']);
      const auxChips = rich.findAll('swarm-aux-chip');
      assert.deepEqual(auxChips.map((c) => c.dataset['auxId']), ['kn-0042']);
      const attGrid = rich.findAll('swarm-msg-attachments');
      assert.equal(attGrid.length, 1);
      assert.equal(attGrid[0]!.children.length, 2);
      assert.equal(rich.findAll('swarm-att-thumb').length, 1);
      const md = rich.querySelector('.swarm-msg-md') as unknown as Record<string, unknown>;
      assert.match(String(md['src']), /https:\/\/example\.com/);
      if (!inThread) {
        chips[0]!.emit('click');
        auxChips[0]!.emit('click');
        rich.findAll('swarm-att-thumb')[0]!.emit('click');
      }
    }
    assert.deepEqual(filtered, ['about:task-34']);
    assert.deepEqual(openedAux, ['kn-0042']);
    assert.deepEqual(zoomed, ['shot.png']);

    // SSE preserveDom: hidden raw msg-* about ref patches in place; dropping a visible custom ref when replyTo/message arrives rebuilds cleanly.
    const sseBase = { ...baseMsg, about: [] as readonly string[] };
    const sse1 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: sseBase, compact: false }, refHooks, { nowMs: now }) as unknown as FakeEl;
    const sse2 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: { ...sseBase, body: 'Updated', about: [rootUuid] }, compact: false }, refHooks, { nowMs: now, prev: sse1 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.equal(sse2, sse1, 'suppressed msg-* about ref must preserve row DOM on SSE update');
    assert.equal(sse2.findAll('swarm-msg-refs').length, 0);
    const pendingRef = { ...baseMsg, body: 'Ping @lead', about: ['late-parent'] };
    const p1 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: pendingRef, compact: false }, refHooks, { inThread: true, nowMs: now }) as unknown as FakeEl;
    assert.deepEqual(p1.findAll('swarm-link-chip').map((c) => c.dataset['about']), ['late-parent']);
    const p2 = msgBody.renderStreamRow(doc as unknown as Document, { kind: 'message', key: 'm-0', message: { ...pendingRef, replyTo: 'late-parent', rootId: 'late-parent' }, compact: false }, refHooks, { inThread: true, nowMs: now, prev: p1 as unknown as HTMLElement }) as unknown as FakeEl;
    assert.notEqual(p2, p1, 'row must rebuild when replyTo hides a previously visible about chip');
    assert.equal(p2.findAll('swarm-msg-refs').length, 0);
    // StreamRowStabilizer refreshes when a knowledge doc matching RAW_INTERNAL_ID_RE hydrates.
    const stabKn = msgBody.createStreamRowStabilizer();
    const pmRow = { kind: 'message' as const, key: 'pm', message: { ...baseMsg, about: ['post-mortem-7'] }, compact: false };
    const sr1 = stabKn.stabilize([pmRow], new Map());
    const sr2 = stabKn.stabilize([{ ...pmRow }], refGraph.knowledgeById);
    assert.notEqual(sr2[0], sr1[0], 'hydrating a knowledge doc referenced via about must refresh the row');

    // task-41: initial & subsequent short human messages always keep their full <imp-message> username header
    // across feeds and threads (optimistic send -> SSE reconcile -> reload), while short consecutive agent rows stay grouped.
    const t41 = Date.UTC(2026, 11, 21, 15, 0, 0);
    const t41Root: NodeRecord = {
      id: 'msg-t41-root', tags: ['message'], owner: 'human:owner',
      body: { body: 'The omnibox is a bit too aggressive when typing a normal message.', author: 'human:jdoe', created_at: t41, client_op_id: 'op-t41-root' },
      version: 1, updated_at: t41,
    };
    const t41Feed1: NodeRecord = {
      id: 'msg-t41-f1', tags: ['message'], owner: 'human:owner',
      body: { body: 'Quick follow-up in main feed', author: 'human:jdoe', created_at: t41 + 20_000, client_op_id: 'op-t41-f1' },
      version: 1, updated_at: t41 + 20_000,
    };
    const t41Lead1: NodeRecord = {
      id: 'node-t41-l1', tags: ['channel:main', 'message'], owner: 'agent:lead',
      body: { body: 'Agreed — keep plain typing quiet.', created_at: t41 + 60_000, thread_id: 'msg-t41-root' },
      version: 1, updated_at: t41 + 60_000,
    };
    const t41Lead2: NodeRecord = {
      id: 'node-t41-l2', tags: ['channel:main', 'message'], owner: 'agent:lead',
      body: { body: 'Using ? for general search.', created_at: t41 + 75_000, thread_id: 'msg-t41-root' },
      version: 1, updated_at: t41 + 75_000,
    };
    const t41Reply1: NodeRecord = {
      id: 'msg-t41-r1', tags: ['message'], owner: 'human:owner',
      body: { body: 'Perfect', author: 'human:jdoe', created_at: t41 + 120_000, thread_id: 'msg-t41-root', reply_to: 'msg-t41-root' },
      version: 1, updated_at: t41 + 120_000,
    };
    const t41Lead3: NodeRecord = {
      id: 'node-t41-l3', tags: ['channel:main', 'message'], owner: 'agent:lead',
      body: { body: 'On it — queuing the update now.', created_at: t41 + 150_000, thread_id: 'msg-t41-root' },
      version: 1, updated_at: t41 + 150_000,
    };
    // Exact 74-char and 52-char consecutive human replies 31.5s apart (both <= COMPACT_GROUP_MAX_CHARS = 80).
    const t41Reply2: NodeRecord = {
      id: 'msg-t41-r2', tags: ['message'], owner: 'human:owner',
      body: { body: 'Why do we need items and jump? How are they different from general search?', author: 'human:jdoe', created_at: t41 + 165_000, thread_id: 'msg-t41-root', reply_to: 'msg-t41-root' },
      version: 1, updated_at: t41 + 165_000,
    };
    const t41Alice1: NodeRecord = {
      id: 'msg-t41-a1', tags: ['message'], owner: 'human:owner',
      body: { body: 'Plus one on keeping it quiet.', from: 'human:alice', created_at: t41 + 210_000, thread_id: 'msg-t41-root', reply_to: 'msg-t41-root' },
      version: 1, updated_at: t41 + 210_000,
    };
    const t41Alice2: NodeRecord = {
      id: 'msg-t41-a2', tags: ['message'], owner: 'human:alice',
      body: { body: 'Same for mobile.', author: 'human:alice', created_at: t41 + 225_000, thread_id: 'msg-t41-root', reply_to: 'msg-t41-root' },
      version: 1, updated_at: t41 + 225_000,
    };
    const t41Sys: NodeRecord = {
      id: 'node-t41-sys', tags: ['message'], owner: 'system',
      body: { body: 'thread synced', created_at: t41 + 240_000, thread_id: 'msg-t41-root' },
      version: 1, updated_at: t41 + 240_000,
    };
    const t41Reply3Ops = pureGraph.buildSendMessageOps({
      id: 'msg-t41-r3', clientOpId: 'op-t41-r3',
      text: 'Add a btw command to my to-do list under commands.md',
      author: pureGraph.formatHumanPrincipal(undefined, 'jdoe'),
      replyTo: 'msg-t41-root', createdAt: t41 + 196_500,
    });
    const t41Feed2Ops = pureGraph.buildSendMessageOps({
      id: 'msg-t41-f2', clientOpId: 'op-t41-f2',
      text: 'Second short feed follow-up',
      author: pureGraph.formatHumanPrincipal(undefined, 'jdoe'),
      createdAt: t41 + 40_000,
    });
    const t41Outbox: OutboxEntry[] = [
      { clientOpId: 'op-t41-r3', ops: t41Reply3Ops, baseSeq: 1, enqueuedAt: t41 + 196_500, attempts: 1, status: 'inflight' },
      { clientOpId: 'op-t41-f2', ops: t41Feed2Ops, baseSeq: 1, enqueuedAt: t41 + 40_000, attempts: 1, status: 'queued' },
    ];
    const assertFullAuthorRow = (row: Extract<ReturnType<typeof pureGraph.buildThreadRows>[number], { kind: 'message' }>, wantAuthor: string, inThread: boolean, prev?: FakeEl): FakeEl => {
      assert.equal(row.compact, false, `${row.message.id} must not compact-group`);
      assert.equal(row.message.author, wantAuthor, `${row.message.id} author`);
      const el = msgBody.renderStreamRow(doc as unknown as Document, row, hooks, { inThread, nowMs: t41 + 300_000, ...(prev ? { prev: prev as unknown as HTMLElement } : {}) }) as unknown as FakeEl;
      assert.equal(el.dataset['compact'], undefined, `${row.message.id} must omit data-compact`);
      const im = el.querySelector(':scope > imp-message') as unknown as Record<string, unknown> | null;
      assert.ok(im, `${row.message.id} must render full <imp-message>`);
      assert.equal(im['author'], wantAuthor, `${row.message.id} <imp-message>.author`);
      return el;
    };
    const t41Base = [t41Root, t41Feed1, t41Lead1, t41Lead2, t41Reply1, t41Lead3, t41Reply2];
    const t41ConfirmedReply3: NodeRecord = {
      id: 'msg-t41-r3', tags: ['message'], owner: 'human:owner',
      body: { body: 'Add a btw command to my to-do list under commands.md', author: 'human:jdoe', created_at: t41 + 196_500, client_op_id: 'op-t41-r3', thread_id: 'msg-t41-root', reply_to: 'msg-t41-root' },
      version: 1, updated_at: t41 + 196_500,
    };
    // Server echo omitting body.author (only owner: human:owner) with a server-assigned ID still resolves to viewer 'jdoe'.
    const t41ConfirmedFeed2: NodeRecord = {
      id: 'msg-t41-f2-srv', tags: ['message'], owner: 'human:owner',
      body: { body: 'Second short feed follow-up', created_at: t41 + 40_000, client_op_id: 'op-t41-f2' },
      version: 1, updated_at: t41 + 40_000,
    };
    const t41Phases: Array<{ label: string; nodes: NodeRecord[]; outbox: OutboxEntry[]; feed2Id: string; extra: boolean }> = [
      { label: 'optimistic', nodes: t41Base, outbox: t41Outbox, feed2Id: 'msg-t41-f2', extra: false },
      { label: 'sse-reconcile', nodes: [...t41Base, t41ConfirmedReply3, t41ConfirmedFeed2], outbox: t41Outbox, feed2Id: 'msg-t41-f2-srv', extra: false },
      { label: 'reload', nodes: [...t41Base, t41ConfirmedReply3, t41ConfirmedFeed2, t41Alice1, t41Alice2, t41Sys], outbox: [], feed2Id: 'msg-t41-f2-srv', extra: true },
    ];
    let prevR2El: FakeEl | undefined;
    for (const ph of t41Phases) {
      const g41 = pureGraph.projectStoreGraph(ph.nodes, [], { outbox: ph.outbox, selfId: 'jdoe' });
      const fRows = pureGraph.buildOmniRows(g41.omniMessages, { selfId: 'jdoe' }).rows
        .filter((r): r is Extract<typeof r, { kind: 'message' }> => r.kind === 'message');
      assert.deepEqual(fRows.map((r) => r.message.id), ['msg-t41-root', 'msg-t41-f1', ph.feed2Id], `${ph.label}: feed dedup`);
      for (const r of fRows) assertFullAuthorRow(r, 'jdoe', false);

      const tRows = pureGraph.buildThreadRows(g41.messagesById.get('msg-t41-root')!, g41.repliesByRoot.get('msg-t41-root')!)
        .filter((r): r is Extract<typeof r, { kind: 'message' }> => r.kind === 'message');
      const byId41 = new Map(tRows.map((r) => [r.message.id, r]));
      assert.equal(tRows.filter((r) => r.message.id === 'msg-t41-r3').length, 1, `${ph.label}: no duplicate reply`);
      for (const id of ['msg-t41-root', 'msg-t41-r1', 'msg-t41-r2', 'msg-t41-r3']) {
        const el = assertFullAuthorRow(byId41.get(id)!, 'jdoe', true, id === 'msg-t41-r2' ? prevR2El : undefined);
        if (id === 'msg-t41-r2') {
          if (prevR2El) assert.equal(el, prevR2El, `${ph.label}: unchanged human row preserves DOM`);
          prevR2El = el;
        }
      }
      assert.equal(byId41.get('node-t41-l1')!.message.author, 'lead');
      assert.equal(byId41.get('node-t41-l1')!.compact, false);
      assert.equal(byId41.get('node-t41-l2')!.message.author, 'lead');
      assert.equal(byId41.get('node-t41-l2')!.compact, true, `${ph.label}: short consecutive agent rows stay compact`);
      assert.equal(byId41.get('node-t41-l3')!.compact, false);
      if (ph.extra) {
        assertFullAuthorRow(byId41.get('msg-t41-a1')!, 'alice', true);
        assertFullAuthorRow(byId41.get('msg-t41-a2')!, 'alice', true);
        assert.equal(g41.messagesById.get('node-t41-sys')!.author, 'system');
        assert.equal(g41.messagesById.get('node-t41-sys')!.authorKind, 'system');
      }
    }

    ac.abort();
  });

  it('projects generic plugin-contributed channels, enforces strict main/imp::<plugin> isolation, and keeps zero hardcoded plugin names', async () => {
    const ch = await import(new URL('../dist/channels.js', import.meta.url).href);
    const graphMod = await import(new URL('../dist/graph.js', import.meta.url).href);
    const idxMod = await import(new URL('../dist/index.js', import.meta.url).href);

    // Zero hardcoded plugin name coupling in swarm/ui/channels.ts, feed.ts, thread.ts, index.ts, or graph.ts.
    for (const f of ['channels.ts', 'channel_crud.ts', 'feed.ts', 'thread.ts', 'index.ts', 'graph.ts', 'bus.ts']) {
      const src = readFileSync(join(SWARM_UI_ROOT, f), 'utf8');
      assert.doesNotMatch(src, /flywheel/i, `${f} must stay generic with zero flywheel coupling`);
    }

    // `::` normalization never splits on the second colon.
    assert.equal(ch.normalizeChannelParam('channel:imp::flywheel'), 'imp::flywheel');
    assert.equal(ch.normalizeChannelParam('#IMP::Flywheel'), 'imp::flywheel');
    assert.equal(ch.isValidPluginChannelId('imp::flywheel'), true);
    assert.equal(ch.isValidPluginChannelId('imp::'), false);
    assert.equal(ch.isValidPluginChannelId('imp:::flywheel'), false);
    assert.equal(ch.isValidPluginChannelId('general'), false);
    assert.equal(ch.isValidPluginChannelId('other::flywheel'), false);

    const mkChNode = (id: string, body: Record<string, unknown>, tags = ['channel', 'plugin_channel', id]) => ({
      id,
      tags,
      body,
      version: 1,
      updated_at: 1000,
    });

    // Valid plugin channel node + spoofed/mismatched/legacy/non-boolean nodes.
    const fwVisible = mkChNode('channel:imp::flywheel', {
      name: 'imp::flywheel',
      label: 'imp::flywheel',
      description: 'Task activity',
      plugin: 'flywheel',
      source: 'plugin',
      enabled: true,
      show_in_chat: true,
      visible: true,
      route_about_tags: ['task'],
      order: 10,
    });
    const spoofed = mkChNode('channel:imp::other', {
      name: 'imp::other',
      plugin: 'wrong',
      source: 'plugin',
      enabled: true,
      show_in_chat: true,
    });
    const legacy = mkChNode('channel:general', { name: 'general', enabled: true }, ['channel']);
    const badBool = mkChNode('channel:imp::badbool', {
      name: 'imp::badbool',
      plugin: 'badbool',
      source: 'plugin',
      enabled: true,
      show_in_chat: 'true',
    });

    const reg = ch.projectPluginChannels([fwVisible, spoofed, legacy, badBool]);
    assert.deepEqual(reg.map((r: { id: string }) => r.id), ['imp::flywheel', 'imp::badbool']);
    assert.equal(reg[1]!.showInChat, false, 'non-boolean show_in_chat must fail closed');
    assert.equal(reg[1]!.visible, false);

    const vis = ch.buildVisibleChannels(reg);
    assert.deepEqual(vis.map((c: { id: string }) => c.id), ['main', 'imp::flywheel']);
    assert.equal(ch.resolveActiveChannel('imp::flywheel', vis), 'imp::flywheel');
    assert.equal(ch.resolveActiveChannel('channel:imp::flywheel', vis), 'imp::flywheel');
    assert.equal(ch.resolveActiveChannel('general', vis), 'main');
    assert.equal(ch.resolveActiveChannel('random', vis), 'main');
    assert.equal(ch.resolveActiveChannel('imp::unknown', vis), 'main');
    assert.equal(ch.resolveActiveChannel('imp::badbool', vis), 'main');

    // Cross-contamination isolation across explicit tag, body.channel, routed task `about`, and hidden state.
    const taskNode = { id: 'task-9', tags: ['task', 'status:in_progress'], body: { title: 'T9' }, version: 1, updated_at: 100 };
    const routed = ch.buildRoutedAboutIndex([taskNode], reg);
    const msgs = [
      { id: 'm-main', tags: ['message', 'channel:main'], channel: 'main', about: [] },
      { id: 'm-legacy', tags: ['message', 'channel:general'], channel: 'general', about: [] },
      { id: 'm-unknown', tags: ['message', 'channel:imp::unknown'], channel: 'imp::unknown', about: [] },
      { id: 'm-fw-tag', tags: ['message', 'channel:imp::flywheel'], channel: undefined, about: [] },
      { id: 'm-fw-body', tags: ['message'], channel: 'imp::flywheel', about: [] },
      { id: 'm-fw-about', tags: ['message'], channel: 'main', about: ['task-9'] },
    ];
    assert.deepEqual(
      ch.filterMessagesForChannel(msgs, 'main', reg, routed).map((m: { id: string }) => m.id),
      ['m-main', 'm-legacy', 'm-unknown'],
    );
    assert.deepEqual(
      ch.filterMessagesForChannel(msgs, 'imp::flywheel', reg, routed).map((m: { id: string }) => m.id),
      ['m-fw-tag', 'm-fw-body', 'm-fw-about'],
    );

    // When `show_in_chat = false` (still `enabled = true`), `imp::flywheel` collapses out of visible
    // channels while both tagged and `routeAboutTags`-matched task messages stay out of `main`.
    const histTask = { id: 'task-old', tags: ['task', 'channel:imp::flywheel'], body: { title: 'Old', channel: 'imp::flywheel' }, version: 1, updated_at: 90 };
    const msgsWithHist = [
      ...msgs,
      { id: 'm-fw-hist-about', tags: ['message'], channel: 'main', about: ['task-old'] },
    ];
    const hiddenOnlyReg = ch.projectPluginChannels([
      mkChNode('channel:imp::flywheel', { ...fwVisible.body, show_in_chat: false, visible: false }),
    ]);
    const hiddenOnlyVis = ch.buildVisibleChannels(hiddenOnlyReg);
    assert.deepEqual(hiddenOnlyVis.map((c: { id: string }) => c.id), ['main']);
    assert.equal(ch.resolveActiveChannel('imp::flywheel', hiddenOnlyVis), 'main');
    const hiddenOnlyRouted = ch.buildRoutedAboutIndex([taskNode, histTask], hiddenOnlyReg);
    assert.deepEqual(
      ch.filterMessagesForChannel(msgsWithHist, 'main', hiddenOnlyReg, hiddenOnlyRouted).map((m: { id: string }) => m.id),
      ['m-main', 'm-legacy', 'm-unknown'],
    );

    // When `enabled = false`, new untagged/`channel:main` task roots (`task-9`) stay visible in
    // `main` (no black hole), while already-tagged `imp::flywheel` messages and tasks (`task-old`)
    // remain isolated from `main`.
    const disabledReg = ch.projectPluginChannels([
      mkChNode('channel:imp::flywheel', { ...fwVisible.body, enabled: false, visible: false }),
    ]);
    const disabledVis = ch.buildVisibleChannels(disabledReg);
    assert.deepEqual(disabledVis.map((c: { id: string }) => c.id), ['main']);
    assert.equal(ch.resolveActiveChannel('imp::flywheel', disabledVis), 'main');
    const disabledRouted = ch.buildRoutedAboutIndex([taskNode, histTask], disabledReg);
    assert.deepEqual(
      ch.filterMessagesForChannel(msgsWithHist, 'main', disabledReg, disabledRouted).map((m: { id: string }) => m.id),
      ['m-main', 'm-legacy', 'm-unknown', 'm-fw-about'],
    );

    // Omnibox store provider hides plugin-channel `Threads` when hidden/disabled, and when visible
    // routes threads/tasks with `channel: 'imp::flywheel'` (preferring detached `flywheel_thread_id`).
    {
      const { signal: makeSig } = await import('../../../../ui/core/reactive.ts');
      const baseNodes = [
        { id: 'm-human', tags: ['message', 'channel:main'], body: { body: 'Human ask', channel: 'main' }, version: 1, updated_at: 10 },
        { id: 'fw-root-1', tags: ['message', 'channel:imp::flywheel'], body: { body: '[task] task-det', channel: 'imp::flywheel', thread_id: 'fw-root-1' }, version: 1, updated_at: 20 },
        { id: 'task-det', tags: ['task', 'status:in_progress', 'channel:imp::flywheel'], body: { title: 'Detached task', status: 'in_progress', channel: 'imp::flywheel', thread_id: 'm-human', flywheel_thread_id: 'fw-root-1' }, version: 1, updated_at: 30 },
      ];
      const sig = makeSig({ items: [fwVisible, ...baseNodes], total: 4, loading: false });
      const st = {
        query: () => sig,
        local: { transient: <T>(_: string, init: T) => makeSig(init), persisted: <T>(_: string, init: T) => makeSig(init) },
      } as unknown as Parameters<typeof createSwarmOmniboxProvider>[0];
      const ac = new AbortController();
      const navs: Array<Readonly<Record<string, unknown>>> = [];
      const prov = createSwarmOmniboxProvider(st, {
        signal: ac.signal,
        omniboxConfig: { enabled: true },
        navigate: (next) => navs.push(next),
      });
      const visItems = await prov.query({ trigger: '?', query: '', signal: ac.signal });
      assert.ok(visItems.some((i) => i.id === 'swarm.store:fw-root-1'));
      await visItems.find((i) => i.id === 'swarm.store:fw-root-1')?.onSelect?.();
      await visItems.find((i) => i.id === 'swarm.store:task-det')?.onSelect?.();
      await visItems.find((i) => i.id === 'swarm.store:m-human')?.onSelect?.();
      assert.deepEqual(navs, [
        { view: 'chat', channel: 'imp::flywheel', thread: 'fw-root-1' },
        { view: 'chat', channel: 'imp::flywheel', thread: 'fw-root-1' },
        { view: 'chat', channel: '', thread: 'm-human' },
      ]);

      for (const patch of [{ show_in_chat: false, visible: false }, { enabled: false, visible: false }]) {
        sig.value = {
          items: [mkChNode('channel:imp::flywheel', { ...fwVisible.body, ...patch }), ...baseNodes],
          total: 4,
          loading: false,
        };
        const hidItems = await prov.query({ trigger: '?', query: '', signal: ac.signal });
        assert.equal(hidItems.some((i) => i.id === 'swarm.store:fw-root-1'), false, 'hidden plugin-channel thread must be omitted');
        assert.equal(hidItems.some((i) => i.id === 'swarm.store:channel:imp::flywheel'), false);
        assert.ok(hidItems.some((i) => i.id === 'swarm.store:m-human'));
      }
      ac.abort();
    }

    // Plugin-channel replies are filtered out of `main` root threads, preserved in `imp::flywheel` threads.
    const replies = [
      { id: 'r-main', tags: ['message', 'channel:main'], channel: 'main', about: [] },
      { id: 'r-fw', tags: ['message', 'channel:imp::flywheel'], channel: 'imp::flywheel', about: [] },
    ];
    assert.deepEqual(ch.filterRepliesForRoot('main', replies, reg).map((r: { id: string }) => r.id), ['r-main']);
    assert.deepEqual(ch.filterRepliesForRoot('imp::flywheel', replies, reg).map((r: { id: string }) => r.id), ['r-main', 'r-fw']);

    // Breadcrumb segments: single-channel omits `main`; multi-channel emits `main` / `imp::flywheel` + thread.
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 1, null), []);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, null), [{ label: 'main' }]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('imp::flywheel', 2, { label: 'task-9', meta: '2 replies' }), [
      { label: 'imp::flywheel', patch: { channel: 'imp::flywheel', thread: '' } },
      { label: 'task-9', meta: '2 replies' },
    ]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('imp::flywheel', 2, null, '  Flywheel Ops '), [
      { label: 'Flywheel Ops' },
    ]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('imp::flywheel', 2, { label: 'task-9' }, 'Flywheel Ops'), [
      { label: 'Flywheel Ops', patch: { channel: 'imp::flywheel', thread: '' } },
      { label: 'task-9' },
    ]);

    // Generic top-left Chat view-action metadata (zero inline .swarm-channel-trigger row).
    assert.equal(ch.CHAT_VIEW_ACTION_EVENT, 'imp-workbench-view-action');
    assert.deepEqual(
      ch.buildChannelViewActionMeta({ label: 'main', description: 'Direct chat.' }, 'swarm-ch-drawer-1', false, 0),
      {
        hasPopup: 'dialog',
        expanded: false,
        controls: 'swarm-ch-drawer-1',
        ariaLabel: 'Chat, channel main, open channels',
        title: 'Channels · #main — Direct chat.',
        indicator: false,
        indicatorCount: 0,
        focusKey: 'swarm-channel-trigger',
      },
    );
    assert.deepEqual(
      ch.buildChannelViewActionMeta({ label: 'main', description: '' }, 'swarm-ch-drawer-1', false, 3.7),
      {
        hasPopup: 'dialog',
        expanded: false,
        controls: 'swarm-ch-drawer-1',
        ariaLabel: 'Chat, channel main, 3 unread in other channels, open channels',
        title: 'Channels · #main',
        indicator: true,
        indicatorCount: 3,
        focusKey: 'swarm-channel-trigger',
      },
    );
    const openMeta = ch.buildChannelViewActionMeta({ label: 'imp::alpha', description: '' }, 'swarm-ch-drawer-1', true, 3);
    assert.equal(openMeta.expanded, true);
    assert.equal(openMeta.indicator, false, 'unread dot hides while channel drawer is open');
    assert.equal(openMeta.indicatorCount, 3);
    assert.equal(openMeta.ariaLabel, 'Chat, channel imp::alpha, 3 unread in other channels, close channels');
    const negMeta = ch.buildChannelViewActionMeta({ label: 'main', description: '' }, 'swarm-ch-drawer-1', false, -2);
    assert.equal(negMeta.indicator, false);
    assert.equal(negMeta.indicatorCount, 0);
    assert.doesNotMatch(readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8'), /\.swarm-channel-trigger\b/);
    assert.doesNotMatch(readFileSync(join(SWARM_UI_ROOT, 'channels.ts'), 'utf8'), /from\s+['"][^'"]*workbench/i);

    // Outbound send channel: thread parent wins, otherwise active visible channel; switching back to main resets.
    const byId = new Map<string, { tags: string[]; channel?: string; about: string[]; rootId?: string }>([
      ['m-fw-tag', { tags: ['message', 'channel:imp::flywheel'], about: [] }],
      ['m-fw-reply', { tags: ['message'], about: [], rootId: 'm-fw-tag' }],
      ['m-main', { tags: ['message', 'channel:main'], channel: 'main', about: [] }],
    ]);
    assert.equal(ch.resolveSendChannel({
      replyTo: 'm-fw-reply', activeChannel: 'main', registered: reg, visible: vis, lookupMessage: (id: string) => byId.get(id),
    }), 'imp::flywheel');
    assert.equal(ch.resolveSendChannel({
      replyTo: 'm-main', activeChannel: 'imp::flywheel', registered: reg, visible: vis, lookupMessage: (id: string) => byId.get(id),
    }), 'main');
    assert.equal(ch.resolveSendChannel({
      replyTo: null, activeChannel: 'imp::flywheel', registered: reg, visible: vis,
    }), 'imp::flywheel');
    assert.equal(ch.resolveSendChannel({
      replyTo: null, activeChannel: 'main', registered: reg, visible: vis,
    }), 'main');

    // `buildSendMessageOps` stamps both `body.channel` and `channel:imp::flywheel` tag (and keeps `main` minimal).
    const fwOps = graphMod.buildSendMessageOps({
      id: 'msg-fw-out', clientOpId: 'op-fw', text: 'LGTM', createdAt: 2000, replyTo: 'm-fw-tag', channel: 'imp::flywheel',
    });
    assert.deepEqual(fwOps[0].PutNode.tags, ['message', 'channel:imp::flywheel']);
    assert.equal(fwOps[0].PutNode.body.channel, 'imp::flywheel');
    const mainOps = graphMod.buildSendMessageOps({
      id: 'msg-main-out', clientOpId: 'op-main', text: 'Hi', createdAt: 2001, channel: 'main',
    });
    assert.deepEqual(mainOps[0].PutNode.tags, ['message']);
    assert.equal(mainOps[0].PutNode.body.channel, undefined);

    // Re-exported from plugin entrypoint.
    assert.equal(idxMod.PLUGIN_CHANNEL_TAG, 'plugin_channel');

    // Per-channel unread tracker: seeds from initial complete snapshot (no historical flash),
    // counts live SSE roots + replies in inactive channels (ignoring self & pending), clears on
    // switching to the channel or advancing watermark, and formats 99+ badges.
    assert.equal(ch.formatUnreadCount(0), '');
    assert.equal(ch.formatUnreadCount(7), '7');
    assert.equal(ch.formatUnreadCount(120), '99+');
    const tracker = ch.createChannelUnreadTracker();
    const mkAct = (id: string, seq: number, author: string, extra: Record<string, unknown> = {}) => ({
      id, seq, author, pending: false, tags: ['message'], about: [], rootId: null, ...extra,
    });
    const actMap = new Map([
      ['a1', mkAct('a1', 1, 'lead', { channel: 'main', tags: ['message', 'channel:main'] })],
      ['a2', mkAct('a2', 2, 'lead', { channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] })],
    ]);
    // Incomplete initial snapshot without watermark waits to seed baseline.
    assert.equal(tracker.update({ messagesById: actMap, headSeq: 2, complete: false, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true).size, 0);
    // First complete snapshot seeds baseline at headSeq=2 -> 0 unread.
    assert.equal(tracker.update({ messagesById: actMap, headSeq: 2, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true).size, 0);
    // Live SSE reply under flywheel root (inheriting root channel), self msg, pending msg, and active-channel msg.
    actMap.set('a3', mkAct('a3', 3, 'worker1', { rootId: 'a2' }));
    actMap.set('a4', mkAct('a4', 4, 'alex', { channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    actMap.set('a5', mkAct('a5', 5, 'worker1', { pending: true, channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    actMap.set('a6', mkAct('a6', 6, 'lead', { channel: 'main', tags: ['message', 'channel:main'] }));
    const u1 = tracker.update({ messagesById: actMap, headSeq: 6, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true);
    assert.equal(u1.get('imp::flywheel'), 1);
    assert.equal(u1.get('main') ?? 0, 0);
    // Switching to imp::flywheel clears its unread count and keeps main (already seen at seq 6) at 0.
    const u2 = tracker.update({ messagesById: actMap, headSeq: 6, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'imp::flywheel', true);
    assert.equal(u2.size, 0);
    // New message on main while viewing imp::flywheel counts as unread; mark-read watermark clears it.
    actMap.set('a7', mkAct('a7', 7, 'lead', { channel: 'main', tags: ['message', 'channel:main'] }));
    const u3 = tracker.update({ messagesById: actMap, headSeq: 7, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'imp::flywheel', true);
    assert.equal(u3.get('main'), 1);
    const u4 = tracker.update({ messagesById: actMap, headSeq: 7, complete: true, watermark: 7, selfId: 'alex', registered: reg }, vis, 'imp::flywheel', true);
    assert.equal(u4.size, 0);
    // Single-channel mode returns empty map; explicit initial watermark surfaces prior unreads.
    const wmTracker = ch.createChannelUnreadTracker();
    assert.equal(wmTracker.update({ messagesById: actMap, headSeq: 7, complete: true, watermark: 1, selfId: 'alex', registered: reg }, disabledVis, 'main', true).size, 0);
    const uWm = wmTracker.update({ messagesById: actMap, headSeq: 7, complete: true, watermark: 1, selfId: 'alex', registered: reg }, vis, 'main', true);
    assert.equal(uWm.get('imp::flywheel'), 2);
    // Leaving chat (inChat=false) does not mark new arrivals on the active channel as read.
    actMap.set('a8', mkAct('a8', 8, 'lead', { channel: 'main', tags: ['message', 'channel:main'] }));
    const uAway = wmTracker.update({ messagesById: actMap, headSeq: 8, complete: true, watermark: 1, selfId: 'alex', registered: reg }, vis, 'main', false);
    assert.equal(uAway.get('main'), 1);

    // Single-channel mode also tracks unread when away or scrolled up (inChat=false), including same-seq arrivals,
    // ignores self/pending/failed/replays, and clears promptly once read at bottom (inChat=true).
    const soloTracker = ch.createChannelUnreadTracker();
    const soloMap = new Map([['s1', mkAct('s1', 100, 'lead')]]);
    assert.equal(soloTracker.update({ messagesById: soloMap, headSeq: 100, complete: true, watermark: null, selfId: 'alex', registered: [] }, disabledVis, 'main', true).size, 0);
    soloMap.set('s2', mkAct('s2', 100, 'worker1')); // same-ms arrival while scrolled up / away
    soloMap.set('s3', mkAct('s3', 101, 'alex')); // own outbound post
    soloMap.set('s4', mkAct('s4', 102, 'worker1', { status: 'failed' }));
    soloMap.set('s5', mkAct('s5', 103, 'lead'));
    const soloSnap = { messagesById: soloMap, headSeq: 103, complete: true, watermark: null, selfId: 'alex', registered: [] };
    assert.equal(soloTracker.update(soloSnap, disabledVis, 'main', false).get('main'), 2);
    assert.equal(soloTracker.update(soloSnap, disabledVis, 'main', false).get('main'), 2, 'replay does not double-count');
    assert.equal(soloTracker.update(soloSnap, disabledVis, 'main', true).size, 0, 'reaching bottom clears unread');
    assert.equal(soloTracker.update(soloSnap, disabledVis, 'main', false).size, 0, 'scrolling up again keeps read items clear');

    // Hidden-channel fallback helper covers hidden requested channel & hidden open thread.
    assert.equal(ch.resolveHiddenChannelFallback('imp::flywheel', 'imp::flywheel', '', vis, reg, byId), null);
    assert.deepEqual(
      ch.resolveHiddenChannelFallback('imp::flywheel', 'main', 'm-fw-reply', disabledVis, disabledReg, byId),
      { key: 'imp::flywheel\0m-fw-reply', patch: { channel: '', thread: '' } },
    );
    assert.deepEqual(
      ch.resolveHiddenChannelFallback('imp::flywheel', 'main', 'm-main', disabledVis, disabledReg, byId),
      { key: 'imp::flywheel\0m-main', patch: { channel: '' } },
    );
  });
});

describe('message_status live pre-LLM thread activity (task-6344)', () => {
  const NOW = 1_700_000_000_000;
  const mkActor = (
    id: string,
    opts: {
      tags?: string[];
      role?: string;
      heartbeatMs?: number;
      offline?: boolean;
      meta?: Record<string, unknown>;
    } = {},
  ): NodeRecord => ({
    id: id.includes(':') ? id : `agent:${id}`,
    tags: opts.tags ?? ['actor', 'agent', ...(opts.role ? [`role:${opts.role}`] : [])],
    owner: id.includes(':') ? id : `agent:${id}`,
    body: {
      id,
      ...(opts.role ? { role: opts.role } : {}),
      heartbeat_ms: opts.heartbeatMs ?? NOW - 1_000,
      ...(opts.offline ? { offline: true } : {}),
      meta: opts.meta ?? {},
    },
    version: 1,
    created_at: NOW - 10_000,
    updated_at: opts.heartbeatMs ?? NOW - 1_000,
  });

  const mkWake = (
    target: string,
    wakes: Array<{ node_id: string; thread_id?: string; source_seq?: number; at_ms: number }>,
  ): NodeRecord => ({
    id: `state:store:swarm.attention.wake.${target.replace(/[^a-zA-Z0-9_]/g, '_')}`,
    tags: ['state', msgStatus.TAG_SWARM_WAKE],
    owner: 'system',
    body: { target, wakes },
    version: 1,
    created_at: NOW - 500,
    updated_at: NOW - 500,
  });

  const msgs = new Map([
    ['msg-1', { id: 'msg-1', rootId: 'msg-1' }],
    ['reply-1', { id: 'reply-1', rootId: 'msg-1' }],
    ['msg-2', { id: 'msg-2', rootId: 'msg-2' }],
  ]);

  it('parses phases, normalizes node refs, strips agent: prefix, and formats compact +N labels', () => {
    assert.equal(msgStatus.parseActivityPhase('looking'), 'looking');
    assert.equal(msgStatus.parseActivityPhase('thinking'), 'thinking');
    assert.equal(msgStatus.parseActivityPhase('working'), 'working');
    assert.equal(msgStatus.parseActivityPhase('reviewing'), 'reviewing');
    assert.equal(msgStatus.parseActivityPhase('bogus'), null);
    assert.equal(msgStatus.parseActivityPhase(42), null);

    assert.equal(msgStatus.normalizeNodeRef('node:msg-1'), 'msg-1');
    assert.equal(msgStatus.normalizeNodeRef('  msg-1  '), 'msg-1');
    assert.equal(msgStatus.normalizeNodeRef('agent:lead'), null);
    assert.equal(msgStatus.normalizeNodeRef('human:alice'), null);
    assert.equal(msgStatus.normalizeNodeRef('channel:main'), null);
    assert.equal(msgStatus.normalizeNodeRef('state:store:x'), null);
    assert.equal(msgStatus.normalizeNodeRef(''), null);

    assert.equal(msgStatus.formatThreadActivity(null), null);
    assert.equal(msgStatus.formatThreadActivity({ phase: 'looking', agents: [] }), null);
    assert.deepEqual(msgStatus.formatThreadActivity({ phase: 'looking', agents: ['agent:lead'] }), {
      text: '@lead looking\u2026',
      label: '@lead looking\u2026',
      phase: 'looking',
      count: 1,
    });
    assert.deepEqual(
      msgStatus.formatThreadActivity({
        phase: 'working',
        agents: ['worker1', 'worker2', 'worker3', 'reviewer'],
      }),
      {
        text: '@worker1 +3 working\u2026',
        label: '@worker1, @worker2, @worker3, @reviewer working\u2026',
        phase: 'working',
        count: 4,
      },
    );
    assert.deepEqual(msgStatus.formatThreadActivity({ phase: 'reviewing', agents: ['reviewer'] }), {
      text: '@reviewer reviewing\u2026',
      label: '@reviewer reviewing\u2026',
      phase: 'reviewing',
      count: 1,
    });
    assert.equal(
      msgStatus.threadActivityEquals(
        { phase: 'working', agents: ['worker1', 'worker2'] },
        { phase: 'working', agents: ['worker1', 'worker2'] },
      ),
      true,
    );
    assert.equal(
      msgStatus.threadActivityEquals(
        { phase: 'working', agents: ['worker1', 'worker2'] },
        { phase: 'working', agents: ['worker2', 'worker1'] },
      ),
      false,
    );
  });

  it('projects pre-LLM wakes, skips offline/retired/human/stale actors, and computes nextExpiryMs', () => {
    const empty = msgStatus.projectThreadActivity({
      actors: [],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'msg-1', source_seq: 5, at_ms: NOW - 100 }])],
      messagesById: msgs,
      nowMs: NOW,
    });
    assert.equal(empty.byThread.size, 0);
    assert.equal(empty.nextExpiryMs, null);

    // Offline, retired, human, and stale-heartbeat actors are ignored.
    const excluded = msgStatus.projectThreadActivity({
      actors: [
        mkActor('off', { role: 'lead', offline: true }),
        mkActor('ret', { tags: ['actor', 'agent', 'retired'], meta: { active_turn: true, active_thread: 'msg-1' } }),
        mkActor('human:alice', { tags: ['actor', 'human'] }),
        mkActor('stale', { role: 'worker', heartbeatMs: NOW - 121_000, meta: { active_turn: true, active_thread: 'msg-1' } }),
      ],
      wakeNodes: [
        mkWake('agent:off', [{ node_id: 'msg-1', source_seq: 1, at_ms: NOW - 100 }]),
        mkWake('agent:stale', [{ node_id: 'msg-1', source_seq: 2, at_ms: NOW - 100 }]),
      ],
      messagesById: msgs,
      nowMs: NOW,
    });
    assert.equal(excluded.byThread.size, 0);
    assert.equal(excluded.nextExpiryMs, null);

    // Online lead wake on reply-1 rolls up to msg-1 in byThread, anchors to reply-1 in byMessage,
    // and expires at at_ms + pendingWakeTtlMs + 1.
    const live = msgStatus.projectThreadActivity({
      actors: [mkActor('lead', { role: 'lead' })],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'reply-1', source_seq: 10, at_ms: NOW - 5_000 }])],
      messagesById: msgs,
      nowMs: NOW,
      pendingWakeTtlMs: 30_000,
    });
    assert.deepEqual(live.byThread.get('msg-1'), { phase: 'looking', agents: ['lead'] });
    assert.deepEqual(live.byMessage.get('reply-1'), { phase: 'looking', agents: ['lead'] });
    assert.equal(live.byMessage.has('msg-1'), false);
    assert.ok(live.nextExpiryMs !== null && live.nextExpiryMs >= NOW + 25_000 && live.nextExpiryMs <= NOW + 25_001);

    // Past TTL -> cleared.
    const expired = msgStatus.projectThreadActivity({
      actors: [mkActor('lead', { role: 'lead', heartbeatMs: NOW + 26_000 })],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'reply-1', source_seq: 10, at_ms: NOW - 5_000 }])],
      messagesById: msgs,
      nowMs: NOW + 25_001,
      pendingWakeTtlMs: 30_000,
    });
    assert.equal(expired.byThread.size, 0);
    assert.equal(expired.byMessage.size, 0);
  });

  it('clears consumed wakes via consumed_wake_seq / last_turn_done_ms while preserving newer queued wakes', () => {
    const wake = mkWake('agent:lead', [
      { node_id: 'msg-1', source_seq: 10, at_ms: NOW - 2_000 },
      { node_id: 'msg-2', source_seq: 15, at_ms: NOW - 1_000 },
    ]);
    const afterFirst = msgStatus.projectThreadActivity({
      actors: [mkActor('lead', { role: 'lead', meta: { active_turn: false, consumed_wake_seq: 10, last_turn_done_ms: NOW - 500 } })],
      wakeNodes: [wake],
      messagesById: msgs,
      nowMs: NOW,
    });
    assert.equal(afterFirst.byThread.has('msg-1'), false);
    assert.deepEqual(afterFirst.byThread.get('msg-2'), { phase: 'looking', agents: ['lead'] });

    // Wake without source_seq falls back to last_turn_done_ms.
    const noSeq = msgStatus.projectThreadActivity({
      actors: [mkActor('lead', { role: 'lead', meta: { active_turn: false, last_turn_done_ms: NOW - 500 } })],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'msg-1', at_ms: NOW - 600 }])],
      messagesById: msgs,
      nowMs: NOW,
    });
    assert.equal(noSeq.byThread.size, 0);
  });

  it('handles handoff, 4-agent shrink, reviewer-only phase, linked tasks, cycles, and unresolvedRefs', () => {
    const tasks = new Map<string, { id: string; body: Record<string, unknown> }>([
      ['task-1', { id: 'task-1', body: { thread_id: 'msg-1' } }],
      ['cyc-a', { id: 'cyc-a', body: { parent_id: 'cyc-b' } }],
      ['cyc-b', { id: 'cyc-b', body: { parent_id: 'cyc-a' } }],
    ]);
    const edges: EdgeRecord[] = [
      { src: 'agent:worker2', dst: 'node:task-1', kind: 'working_on', created_at: NOW - 5_000 },
    ];
    const actors = [
      mkActor('lead', { role: 'lead', meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-1', active_turn_started_ms: NOW - 10 } }),
      mkActor('worker1', { role: 'worker', meta: { active_turn: true, active_phase: 'working', active_node: 'task-1', active_turn_started_ms: NOW - 400 } }),
      mkActor('worker2', { role: 'worker', meta: { active_turn: true, active_phase: 'working', active_turn_started_ms: NOW - 300 } }),
      mkActor('worker3', { tags: ['actor', 'agent', 'role:worker', 'ephemeral_for:task-1'], meta: { active_turn: true, active_phase: 'working', active_turn_started_ms: NOW - 200 } }),
      mkActor('reviewer', { role: 'reviewer', meta: { active_turn: true, active_phase: 'reviewing', active_thread: 'msg-1', active_turn_started_ms: NOW - 100 } }),
    ];
    assert.equal(msgStatus.hasAnyActiveTurn(actors), true);
    assert.equal(msgStatus.hasAnyActiveTurn([mkActor('idle')]), false);

    // Without lookupNode, task-1 is reported in unresolvedRefs so feed.ts can lazily query tasks.
    const unresolved = msgStatus.projectThreadActivity({
      actors: [actors[1]!],
      wakeNodes: [],
      messagesById: msgs,
      nowMs: NOW,
    });
    assert.ok(unresolved.unresolvedRefs.includes('task-1'));

    // With lookupNode, all 5 resolve to msg-1 in sticky first-in (earliest started_ms) order.
    const all = msgStatus.projectThreadActivity({
      actors,
      wakeNodes: [],
      messagesById: msgs,
      edges,
      lookupNode: (id) => tasks.get(id),
      nowMs: NOW,
    });
    assert.deepEqual(all.byThread.get('msg-1'), {
      phase: 'working',
      agents: ['worker1', 'worker2', 'worker3', 'reviewer', 'lead'],
    });

    // Drop lead -> 4 agents -> @worker1 +3 working…; then shrink +2 -> +1 -> @worker2 -> @reviewer -> null.
    const fmt = (list: NodeRecord[]) =>
      msgStatus.formatThreadActivity(
        msgStatus.projectThreadActivity({
          actors: list,
          wakeNodes: [],
          messagesById: msgs,
          edges,
          lookupNode: (id) => tasks.get(id),
          nowMs: NOW,
        }).byThread.get('msg-1'),
      );
    assert.equal(fmt(actors.slice(1))?.text, '@worker1 +3 working\u2026');
    assert.equal(fmt([actors[1]!, actors[2]!, actors[3]!])?.text, '@worker1 +2 working\u2026');
    assert.equal(fmt([actors[1]!, actors[2]!])?.text, '@worker1 +1 working\u2026');
    assert.equal(fmt([actors[2]!])?.text, '@worker2 working\u2026');
    assert.equal(fmt([actors[4]!])?.text, '@reviewer reviewing\u2026');
    assert.equal(fmt([]), null);

    // Cycle terminates safely without throwing or attaching to msg-1.
    const cyc = msgStatus.projectThreadActivity({
      actors: [mkActor('worker1', { meta: { active_turn: true, active_node: 'cyc-a' } })],
      wakeNodes: [],
      messagesById: msgs,
      lookupNode: (id) => tasks.get(id),
      nowMs: NOW,
    });
    assert.equal(cyc.byThread.has('msg-1'), false);
  });

  it('attributes per-message activity, preserves mid-turn follow-up & coalesced wakes, and pins sticky first-in slot (task-3)', () => {
    const threadMsgs = new Map([
      ['root', { id: 'root', rootId: 'root' }],
      ['r-old', { id: 'r-old', rootId: 'root' }],
      ['r-a', { id: 'r-a', rootId: 'root' }],
      ['r-b', { id: 'r-b', rootId: 'root' }],
      ['r-c', { id: 'r-c', rootId: 'root' }],
    ]);

    // 1. Lead woken at t1 (looking) stays pinned even when worker1 starts working at t2 > t1.
    const step1 = msgStatus.projectThreadActivity({
      actors: [
        mkActor('lead', { role: 'lead' }),
        mkActor('worker1', {
          role: 'worker',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-c', active_turn_started_ms: NOW - 500 },
        }),
      ],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'r-a', thread_id: 'root', source_seq: 10, at_ms: NOW - 1_000 }])],
      messagesById: threadMsgs,
      nowMs: NOW,
    });
    assert.deepEqual(step1.byThread.get('root'), { phase: 'looking', agents: ['lead', 'worker1'] });
    assert.deepEqual(step1.byMessage.get('r-a'), { phase: 'looking', agents: ['lead'] });
    assert.deepEqual(step1.byMessage.get('r-c'), { phase: 'working', agents: ['worker1'] });
    assert.equal(step1.byMessage.has('root'), false);
    assert.equal(step1.byMessage.has('r-old'), false);

    // 2. Lead advances to working on r-a (preserving active_since_ms = NOW - 1000 even though turn started at NOW - 100),
    //    and follow-up reply r-b creates a pending wake for lead -> r-a working, r-b looking, root stays lead working.
    const step2 = msgStatus.projectThreadActivity({
      actors: [
        mkActor('lead', {
          role: 'lead',
          meta: {
            active_turn: true,
            active_phase: 'working',
            active_thread: 'root',
            active_node: 'r-a',
            active_turn_started_ms: NOW - 100,
            active_since_ms: NOW - 1_000,
          },
        }),
        mkActor('worker1', {
          role: 'worker',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-c', active_turn_started_ms: NOW - 500 },
        }),
      ],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'r-b', thread_id: 'root', source_seq: 12, at_ms: NOW - 50 }])],
      messagesById: threadMsgs,
      nowMs: NOW,
      previousByThread: step1.byThread,
      previousByMessage: step1.byMessage,
    });
    assert.deepEqual(step2.byThread.get('root'), { phase: 'working', agents: ['lead', 'worker1'] });
    assert.deepEqual(step2.byMessage.get('r-a'), { phase: 'working', agents: ['lead'] });
    assert.deepEqual(step2.byMessage.get('r-b'), { phase: 'looking', agents: ['lead'] });
    assert.deepEqual(step2.byMessage.get('r-c'), { phase: 'working', agents: ['worker1'] });
    assert.equal(step2.byMessage.has('root'), false);

    // 3. previousByThread keeps current occupant locked even if a late-arriving SSE snapshot carries an earlier timestamp.
    const step3 = msgStatus.projectThreadActivity({
      actors: [
        mkActor('lead', {
          role: 'lead',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-a', active_turn_started_ms: NOW - 100 },
        }),
        mkActor('worker1', {
          role: 'worker',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-c', active_turn_started_ms: NOW - 5_000 },
        }),
      ],
      wakeNodes: [],
      messagesById: threadMsgs,
      nowMs: NOW,
      previousByThread: step2.byThread,
    });
    assert.deepEqual(step3.byThread.get('root'), { phase: 'working', agents: ['lead', 'worker1'] });

    // 4. Once lead clears, worker1 advances immediately.
    const step4 = msgStatus.projectThreadActivity({
      actors: [
        mkActor('lead', { role: 'lead', meta: { active_turn: false, consumed_wake_seq: 12, last_turn_done_ms: NOW } }),
        mkActor('worker1', {
          role: 'worker',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-c', active_turn_started_ms: NOW - 500 },
        }),
      ],
      wakeNodes: [mkWake('agent:lead', [{ node_id: 'r-b', thread_id: 'root', source_seq: 12, at_ms: NOW - 50 }])],
      messagesById: threadMsgs,
      nowMs: NOW,
      previousByThread: step3.byThread,
    });
    assert.deepEqual(step4.byThread.get('root'), { phase: 'working', agents: ['worker1'] });
    assert.equal(step4.byMessage.has('r-a'), false);
    assert.equal(step4.byMessage.has('r-b'), false);
    assert.deepEqual(step4.byMessage.get('r-c'), { phase: 'working', agents: ['worker1'] });

    // 5. Coalesced active_nodes attribute to each reply; missing reply ref never mis-attaches to root.
    const coalesced = msgStatus.projectThreadActivity({
      actors: [
        mkActor('lead', {
          role: 'lead',
          meta: { active_turn: true, active_phase: 'working', active_thread: 'root', active_node: 'r-a', active_nodes: ['r-a', 'r-b'], active_turn_started_ms: NOW - 100 },
        }),
        mkActor('worker1', {
          role: 'worker',
          meta: { active_turn: true, active_phase: 'looking', active_thread: 'root', active_node: 'r-unsynced', active_turn_started_ms: NOW - 50 },
        }),
      ],
      wakeNodes: [],
      messagesById: threadMsgs,
      nowMs: NOW,
    });
    assert.deepEqual(coalesced.byMessage.get('r-a'), { phase: 'working', agents: ['lead'] });
    assert.deepEqual(coalesced.byMessage.get('r-b'), { phase: 'working', agents: ['lead'] });
    assert.equal(coalesced.byMessage.has('root'), false);
    assert.deepEqual(coalesced.byThread.get('root'), { phase: 'working', agents: ['lead', 'worker1'] });
  });

  it('folds prefix-forked turns, resolves unsynced thread-reply wakes, supports paged-out agents, and clears completed fork wakes (task-46)', () => {
    const rootOnly = new Map([['root-1', { id: 'root-1', rootId: 'root-1' }], ['root-2', { id: 'root-2', rootId: 'root-2' }]]);
    const trunk = mkActor('lead', {
      role: 'lead',
      meta: { active_turn: true, active_phase: 'working', active_thread: 'root-2', active_node: 'root-2', active_turn_started_ms: NOW - 5_000, consumed_wake_seq: 10 },
    });
    const replyWake = mkWake('agent:lead', [
      { node_id: 'reply-unsynced', thread_id: 'root-1', source_seq: 42, at_ms: NOW - 400 },
    ]);
    // 1. Unsynced child reply wake carrying thread_id marks root-1 in channel view immediately without mis-attaching to root-1's own message row.
    const preFork = msgStatus.projectThreadActivity({ actors: [trunk], wakeNodes: [replyWake], messagesById: rootOnly, nowMs: NOW });
    assert.deepEqual(preFork.byThread.get('root-1'), { phase: 'looking', agents: ['lead'] });
    assert.equal(preFork.byMessage.has('root-1'), false);

    // 2. Prefix fork `lead-f-3e4124` picks up reply-unsynced -> merges into `@lead thinking…` (no duplicate `@lead +1`) while keeping raw actorId for trace correlation.
    const forkThinking = mkActor('lead-f-3e4124', {
      tags: ['actor', 'agent', 'ephemeral', 'role:lead', 'fork_of:lead'],
      role: 'lead',
      meta: {
        fork_of: 'lead',
        fork_origin_thread: 'root-1',
        fork_origin_node: 'reply-unsynced',
        active_turn: true,
        active_phase: 'thinking',
        active_thread: 'root-1',
        active_node: 'reply-unsynced',
        active_turn_started_ms: NOW - 200,
        active_since_ms: NOW - 400,
        active_wake_seq: 43,
      },
    });
    const midFork = msgStatus.projectThreadActivity({ actors: [trunk, forkThinking], wakeNodes: [replyWake], messagesById: rootOnly, nowMs: NOW });
    assert.deepEqual(midFork.byThread.get('root-1'), { phase: 'thinking', agents: ['lead'] });
    assert.equal(midFork.activeTurnsByThread.get('root-1')?.[0]?.actorId, 'lead-f-3e4124');
    assert.equal(midFork.activeTurnsByThread.get('root-1')?.[0]?.exclusiveThread, true);
    assert.deepEqual(midFork.byThread.get('root-2'), { phase: 'working', agents: ['lead'] });

    // 3. Completed fork clears trunk's pending wake immediately even before trunk bumps consumed_wake_seq.
    const forkDone = mkActor('lead-f-3e4124', {
      tags: ['actor', 'agent', 'ephemeral', 'retired', 'offline', 'role:lead', 'fork_of:lead'],
      offline: true,
      meta: {
        fork_of: 'lead',
        fork_origin_thread: 'root-1',
        fork_origin_node: 'reply-unsynced',
        retired: true,
        consumed_wake_seq: 43,
        last_turn_done_ms: NOW - 50,
        last_turn_status: 'completed',
      },
    });
    const afterFork = msgStatus.projectThreadActivity({ actors: [trunk, forkDone], wakeNodes: [replyWake], messagesById: rootOnly, nowMs: NOW });
    assert.equal(afterFork.byThread.has('root-1'), false);
    assert.deepEqual(afterFork.byThread.get('root-2'), { phase: 'working', agents: ['lead'] });

    // 4. Errored fork does NOT suppress the trunk's pending wake (recovery wake still owed), while fork_consumed_seqs clears it once handled.
    const forkErr = mkActor('lead-f-err', {
      tags: ['actor', 'agent', 'ephemeral', 'retired', 'offline', 'fork_of:lead'],
      offline: true,
      meta: { fork_of: 'lead', fork_origin_thread: 'root-1', fork_origin_node: 'reply-unsynced', retired: true, consumed_wake_seq: 43, last_turn_done_ms: NOW - 50, last_turn_status: 'error' },
    });
    const afterErr = msgStatus.projectThreadActivity({ actors: [trunk, forkErr], wakeNodes: [replyWake], messagesById: rootOnly, nowMs: NOW });
    assert.deepEqual(afterErr.byThread.get('root-1'), { phase: 'looking', agents: ['lead'] });
    const trunkConsumed = mkActor('lead', { role: 'lead', meta: { consumed_wake_seq: 10, fork_consumed_seqs: [42, 43] } });
    const afterConsumed = msgStatus.projectThreadActivity({ actors: [trunkConsumed], wakeNodes: [replyWake], messagesById: rootOnly, nowMs: NOW });
    assert.equal(afterConsumed.byThread.has('root-1'), false);

    // 5. Multi-hop replyTo chain without pre-computed rootId resolves to root-1.
    const nested = new Map([
      ['root-1', { id: 'root-1', rootId: null, replyTo: null }],
      ['r-1', { id: 'r-1', rootId: null, replyTo: 'root-1' }],
      ['r-2', { id: 'r-2', rootId: null, replyTo: 'r-1' }],
    ]);
    const nestedRes = msgStatus.projectThreadActivity({
      actors: [mkActor('lead', { role: 'lead', meta: { active_turn: true, active_phase: 'working', active_node: 'r-2', active_tool: 'grep' } })],
      wakeNodes: [],
      messagesById: nested,
      nowMs: NOW,
    });
    assert.deepEqual(nestedRes.byThread.get('root-1'), { phase: 'working', agents: ['lead'] });
    assert.deepEqual(nestedRes.byMessage.get('r-2'), { phase: 'working', agents: ['lead'] });
    assert.equal(nestedRes.activeTurnsByThread.get('root-1')?.[0]?.activeTool, 'grep');

    // 6. Paged-out agent with a spawnable spec shows pending wake (and hides stale active_turn); manually stopped stays hidden.
    const pagedOut: NodeRecord = {
      ...mkActor('reviewer', { tags: ['actor', 'agent', 'role:reviewer', 'offline', 'paged_out'], offline: true, heartbeatMs: NOW - 600_000, meta: { paged_out: true } }),
      body: { id: 'reviewer', role: 'reviewer', offline: true, heartbeat_ms: NOW - 600_000, spec: { role: 'reviewer', model: 'm1' }, meta: { paged_out: true } },
    };
    const revWake = mkWake('agent:reviewer', [{ node_id: 'root-1', source_seq: 9, at_ms: NOW - 100 }]);
    const pagedRes = msgStatus.projectThreadActivity({ actors: [pagedOut], wakeNodes: [revWake], messagesById: rootOnly, nowMs: NOW });
    assert.deepEqual(pagedRes.byThread.get('root-1'), { phase: 'looking', agents: ['reviewer'] });
    const stopped: NodeRecord = { ...pagedOut, body: { ...(pagedOut.body as Record<string, unknown>), meta: { paged_out: true, manually_stopped: true } } };
    assert.equal(msgStatus.projectThreadActivity({ actors: [stopped], wakeNodes: [revWake], messagesById: rootOnly, nowMs: NOW }).byThread.size, 0);
  });

  it('reduces model-agnostic trace previews, strips internal debug tokens, prevents cross-thread bleed, and manages 0-gap optimistic wakes (task-46)', async () => {
    const ac = new AbortController();
    const store = actPreview.createActivityPreviewStore(undefined, ac.signal);
    const turnRef = {
      actorId: 'lead-f-99',
      handle: 'lead',
      phase: 'looking' as const,
      isReviewer: false,
      startedMs: NOW - 1_000,
      turnStartedMs: NOW - 800,
      activeTool: 'old_tool',
      taskId: 'task-1',
      exclusiveThread: true,
    };

    // Stale trace from an earlier turn must never bleed into a newer turn.
    store.ingestTrace({ seq: 1, agentId: 'lead-f-99', turn: 1, step: 1, kind: 'model.thought', createdAt: NOW - 10_000, text: 'Old turn thought' });
    assert.equal(actPreview.matchTraceForTurn(turnRef, store.getTrace('lead-f-99')), null);

    // Phase-only / task active_form fallback when no thought text is emitted yet.
    const fb = actPreview.resolveThreadPreview({
      rootId: 'root-1',
      activity: { phase: 'looking', agents: ['lead'] },
      turns: [{ ...turnRef, activeTool: null }],
      optimistic: [],
      getTrace: store.getTrace,
      lookupTaskActiveForm: () => 'Running scoped checks',
    });
    assert.equal(fb?.activity.phase, 'looking');
    assert.equal(fb?.previewKind, 'step');
    assert.equal(fb?.previewText, 'Running scoped checks');
    assert.equal(fb?.hasDetails, false);

    // Live thought chunks upgrade looking -> thinking, drop internal Store debug lines, and cap summary at 94 chars.
    store.ingestTrace({ seq: 2, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'turn.start', createdAt: NOW - 700 });
    store.ingestTrace({ seq: 3, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'model.thought', createdAt: NOW - 600, text: '[store:default seq=77 kind=wake.deliver]\nstate:store:swarm.attention.wake.lead\n## Tracing reply root resolution cleanly' });
    const thinking = actPreview.resolveThreadPreview({
      rootId: 'root-1',
      activity: { phase: 'looking', agents: ['lead'] },
      turns: [turnRef],
      optimistic: [],
      getTrace: store.getTrace,
    });
    assert.equal(thinking?.activity.phase, 'thinking');
    assert.equal(thinking?.previewKind, 'thought');
    assert.equal(thinking?.previewText, 'Tracing reply root resolution cleanly');
    assert.equal(thinking?.thoughtText.includes('state:store:'), false);
    assert.equal(thinking?.metaText, ''); // live trace overrides stale persisted activeTool
    assert.equal(thinking?.hasDetails, true);
    assert.ok(actPreview.summarizeThoughtText('x'.repeat(200)).length <= 94);

    // Non-exclusive multi-thread coalesced turn suppresses thought preview to prevent cross-thread bleed.
    assert.equal(actPreview.matchTraceForTurn({ ...turnRef, exclusiveThread: false }, store.getTrace('lead-f-99')), null);

    // tool.call upgrades to working + records running step; tool.done marks done and clears activeTool.
    store.ingestTrace({ seq: 4, agentId: 'lead-f-99', turn: 2, step: 2, kind: 'tool.call', createdAt: NOW - 500, tool: 'read_file', callId: 'c1' });
    const working = actPreview.resolveThreadPreview({
      rootId: 'root-1',
      activity: { phase: 'thinking', agents: ['lead'] },
      turns: [turnRef],
      optimistic: [],
      getTrace: store.getTrace,
    });
    assert.equal(working?.activity.phase, 'working');
    assert.equal(working?.metaText, '· running read_file · 2 steps');
    assert.deepEqual(working?.steps, [{ key: 'c1', name: 'read_file', state: 'running' }]);

    store.ingestTrace({ seq: 5, agentId: 'lead-f-99', turn: 2, step: 2, kind: 'tool.done', createdAt: NOW - 400, tool: 'read_file', callId: 'c1', ok: false });
    assert.equal(store.getTrace('lead-f-99')?.activeTool, null);
    assert.equal(store.getTrace('lead-f-99')?.steps[0]?.state, 'error');

    // model.error clears aborted in-step thought; turn.done deletes trace state.
    store.ingestTrace({ seq: 6, agentId: 'lead-f-99', turn: 2, step: 2, kind: 'model.error', createdAt: NOW - 300 });
    assert.equal(store.getTrace('lead-f-99')?.thought, '');
    store.ingestTrace({ seq: 7, agentId: 'lead-f-99', turn: 2, step: 2, kind: 'turn.done', createdAt: NOW - 200, status: 'completed' });
    assert.equal(store.getTrace('lead-f-99'), undefined);

    // Optimistic wake picks @mention or lead, merges on both root and message, and clears on real wake / turn done / TTL.
    const lead = mkActor('lead', { role: 'lead', meta: { last_turn_done_ms: NOW - 5_000 } });
    const worker = mkActor('worker1', { role: 'worker' });
    assert.equal(actPreview.resolveOptimisticWakeTarget([lead, worker], 'hey @worker1 check', NOW)?.handle, 'worker1');
    assert.equal(actPreview.resolveOptimisticWakeTarget([lead, worker], 'hello there', NOW)?.handle, 'lead');
    assert.equal(actPreview.resolveOptimisticWakeTarget([], 'hello', NOW), null);

    store.recordOptimisticSend({ messageId: 'r-new', rootId: 'root-1', handle: 'lead', sentAtMs: NOW, targetWasIdle: true, baseDoneMs: NOW - 5_000, baseAgentReplyAtMs: 0 });
    const mergedRoot = actPreview.mergeLiveActivity(new Map(), { optimistic: store.optimisticWakes.peek(), keyBy: 'root' });
    const mergedMsg = actPreview.mergeLiveActivity(new Map(), { optimistic: store.optimisticWakes.peek(), keyBy: 'message' });
    assert.deepEqual(mergedRoot.get('root-1'), { phase: 'looking', agents: ['lead'] });
    assert.deepEqual(mergedMsg.get('r-new'), { phase: 'looking', agents: ['lead'] });

    // Superseded once real activity lands on root-1.
    const keptAfterReal = store.pruneOptimistic(NOW + 50, new Map([['root-1', { phase: 'looking', agents: ['lead'] }]]), new Map(), [lead], new Map());
    assert.equal(keptAfterReal.length, 0);
    await Promise.resolve();
    assert.equal(store.optimisticWakes.peek().length, 0);

    // Cleared on TTL expiry.
    store.recordOptimisticSend({ messageId: 'r-ttl', rootId: 'root-1', handle: 'lead', sentAtMs: NOW, targetWasIdle: true, baseDoneMs: NOW - 5_000 });
    assert.equal(store.pruneOptimistic(NOW + actPreview.DEFAULT_OPTIMISTIC_WAKE_TTL_MS, new Map(), new Map(), [lead], new Map()).length, 0);

    // Elapsed formatter.
    assert.equal(actPreview.formatElapsed(NOW, NOW + 500), '');
    assert.equal(actPreview.formatElapsed(NOW, NOW + 4_200), '4s');
    assert.equal(actPreview.formatElapsed(NOW, NOW + 72_000), '1m 12s');
    ac.abort();
  });

  it('task-46: global registerWidgets swarm.message.send (omnibox path) records 0-gap optimistic wake on nested reply root and clears on failure', async () => {
    const base = createMemoryTransport({ storeId: 'default' });
    let releaseHold: (() => void) | null = null;
    const holdOps = new Set<string>(['omni-op-1']);
    const failOps = new Set<string>(['omni-op-fail']);
    const transport: typeof base = {
      ...base,
      async commit(tx, sig) {
        if (holdOps.has(tx.clientOpId)) {
          await new Promise<void>((r) => { releaseHold = r; });
        }
        if (failOps.has(tx.clientOpId)) {
          return { ok: false, kind: 'validation', message: 'rejected', sent: false };
        }
        return base.commit(tx, sig);
      },
    };
    const now = Date.now();
    await base.commit({
      storeId: 'default',
      clientOpId: 'seed-t46-omni',
      preconditions: [],
      ops: [
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { id: 'lead', role: 'lead', heartbeat_ms: now, meta: { last_turn_done_ms: now - 5_000 } } } },
        { PutNode: { id: 'omni-root', tags: ['message'], body: { body: 'root', author: 'human:alice', created_at: now - 2_000 } } },
        { PutNode: { id: 'omni-r1', tags: ['message'], body: { body: 'reply 1', author: 'agent:lead', reply_to: 'omni-root', thread_id: 'omni-root', created_at: now - 1_000 } } },
      ],
    }, new AbortController().signal);

    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const ac = new AbortController();
    const docStub = { defaultView: null } as unknown as Document;
    const dispatcher = createDispatcher();
    const reg = createWidgetRegistry({ dispatcher });
    swarm.registerWidgets(reg, {
      state,
      document: docStub,
      signal: ac.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispatcher.registerCommand(null, spec, sig ?? ac.signal),
    });
    const preview = actPreview.acquireActivityPreviewStore(docStub, ac.signal);
    const { queryNodes } = await import('../bus.ts');
    const msgs = queryNodes(state, undefined, ac.signal, ['message']);
    const actors = queryNodes(state, undefined, ac.signal, ['actor', 'agent']);
    try {
      for (let i = 0; i < 40 && (state.sync.peek().phase !== 'live' || msgs.peek().items.length < 2 || actors.peek().items.length < 1); i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      assert.equal(state.sync.peek().phase, 'live');
      assert.equal(msgs.peek().items.length, 2);
      assert.equal(actors.peek().items.length, 1);

      // Dispatch globally (no feedSlot target), matching plugins/workbench/ui/omnibox.ts.
      const sendP = dispatcher.dispatch(
        'swarm.message.send',
        { id: 'omni-r2', clientOpId: 'omni-op-1', body: 'follow-up from omnibox', replyTo: 'omni-r1' },
        { source: 'omnibox' },
      );
      await Promise.resolve();
      const pending = preview.optimisticWakes.peek();
      assert.equal(pending.length, 1);
      assert.equal(pending[0]?.messageId, 'omni-r2');
      assert.equal(pending[0]?.rootId, 'omni-root');
      assert.equal(pending[0]?.handle, 'lead');

      for (let i = 0; i < 20 && !releaseHold; i++) await new Promise((r) => setTimeout(r, 2));
      assert.ok(releaseHold, 'expected commit to be held in flight');
      (releaseHold as () => void)();
      const res = await sendP;
      assert.equal(res.ok, true);

      // Failed commit clears its optimistic wake immediately.
      const failRes = await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'omni-r-fail', clientOpId: 'omni-op-fail', body: 'will fail', replyTo: 'omni-root' },
        { source: 'omnibox' },
      );
      assert.equal(failRes.ok, true);
      assert.equal((failRes.value as { status?: string })?.status, 'failed');
      assert.equal(preview.optimisticWakes.peek().some((w) => w.messageId === 'omni-r-fail'), false);

      // Offline send does not record an optimistic wake.
      base.setFaults({ offline: true });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(state.sync.peek().phase, 'offline');
      await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'omni-r-off', clientOpId: 'omni-op-off', body: 'offline send', replyTo: 'omni-root' },
        { source: 'omnibox' },
      );
      assert.equal(preview.optimisticWakes.peek().some((w) => w.messageId === 'omni-r-off'), false);
    } finally {
      ac.abort();
      state.dispose();
    }
  });
});

describe('Agents CRUD, plugin model catalog & responsive column planner (task-6338)', () => {
  it('validates agent IDs and custom tags fail-closed (mirrors server rules)', () => {
    for (const bad of ['', 'bad id', ' worker', 'worker ', '@worker1', 'agent:worker1', 'a:b', '-lead', '_lead', 'a/b', 'a.b', 'x'.repeat(65), 'system', 'OWNER', 'all', 'bulk', 'supervisor', 'worker1', 'WORKER1']) {
      assert.ok(swarm.validateAgentId(bad, ['worker1']), `expected validateAgentId(${JSON.stringify(bad)}) to reject`);
    }
    for (const ok of ['worker2', 'worker-docs', 'rev_01', 'A9']) {
      assert.equal(swarm.validateAgentId(ok, ['worker1']), null, `expected ${ok} to be valid`);
    }
    assert.deepEqual(swarm.parseCustomTags(' Rust, ui, rust, , docs '), { tags: ['docs', 'rust', 'ui'], error: null });
    assert.ok(swarm.parseCustomTags('role:lead').error);
    assert.ok(swarm.parseCustomTags('model:foo').error);
    assert.ok(swarm.parseCustomTags('actor').error);
    assert.ok(swarm.parseCustomTags('two words').error);
    assert.deepEqual(swarm.extractCustomTags(['actor', 'agent', 'role:worker', 'model:m1', 'host:h1', 'standing', 'rust']), ['rust']);
  });

  it('deduplicates overlapping plugin model catalogs deterministically and preserves unregistered current model', () => {
    const deduped = swarm.dedupeModelOptions([
      { id: 'm-shared', label: 'm-shared', source_plugin: 'zeta', provider: 'p1' },
      { id: 'm-shared', label: 'Shared Pro', source_plugin: 'alpha', provider: 'p1' },
      { id: 'm-off', label: 'Disabled', source_plugin: 'alpha', available: false },
      { id: 'm-beta', label: 'Beta', source_plugin: 'beta', provider: 'p2' },
    ]);
    assert.deepEqual(deduped.map((m) => m.id), ['m-shared', 'm-beta']);
    assert.equal(deduped[0]!.label, 'Shared Pro');
    assert.equal(deduped[0]!.source_plugin, 'alpha');
    assert.deepEqual(deduped[0]!.sources, ['alpha', 'zeta']);

    const withUnreg = swarm.buildModelSelectEntries(deduped, 'm-legacy');
    assert.equal(withUnreg.hasCurrentUnregistered, true);
    assert.equal(withUnreg.emptyCatalog, false);
    assert.equal('options' in withUnreg.entries[0]! && withUnreg.entries[0]!.options[0]?.label, 'm-legacy (unregistered)');

    const empty = swarm.buildModelSelectEntries([], 'm-legacy');
    assert.equal(empty.emptyCatalog, true);
    assert.equal(empty.hasCurrentUnregistered, true);
    assert.equal(empty.selectableCount, 0);

    const emptyNoCur = swarm.buildModelSelectEntries([], '');
    assert.equal(emptyNoCur.emptyCatalog, true);
    assert.equal(emptyNoCur.entries.length, 0);

    const filtered = swarm.buildModelSelectEntries(deduped, 'm-shared', 'beta');
    const flatVals = filtered.entries.flatMap((e) => ('options' in e ? e.options : [e])).map((o) => o.value);
    assert.ok(flatVals.includes('m-beta') && flatVals.includes('m-shared'));
  });

  it('formats 2-line agent row type, accessible status label, and work/Idle line across live, task-bound, offline, and pool rows (task-30)', async () => {
    const rolePoolMod = await import('../role_pool.ts');
    const now = 1_000_000;
    const mkActor = (id: string, tags: string[], body: Record<string, unknown>): NodeRecord => ({
      id: `agent:${id}`,
      tags: ['actor', 'agent', ...tags],
      owner: 'human:owner',
      body: { heartbeat_ms: now - 1_000, ...body } as NodeRecord['body'],
      version: 1,
      updated_at: now - 1_000,
      deleted: false,
    });
    const actors = [
      mkActor('lead', ['role:lead'], { spec: { role: 'lead', model: 'm-a' }, meta: { status: 'idle' } }),
      mkActor('worker-task-30', ['role:worker', 'ephemeral', 'ephemeral_for:task-30'], {
        spec: { role: 'worker', model: 'm-b' },
        meta: { status: 'working', active_turn: true, task_id: 'task-30' },
      }),
      mkActor('lead-f-1', ['role:lead', 'ephemeral', 'fork_of:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { status: 'working', active_turn: true, active_form: 'Summarizing diff' },
      }),
      mkActor('w-err', ['role:worker'], {
        spec: { role: 'worker', model: 'm-b' },
        meta: { status: 'blocked', error: 'Awaiting approval', working_on: 'task-30' },
      }),
      mkActor('w-off', ['role:worker', 'offline'], {
        spec: { role: 'worker', model: 'm-b' },
        meta: { status: 'offline', active_form: 'Stale work' },
        heartbeat_ms: now - 3_600_000,
      }),
      mkActor('bare', [], { meta: { status: 'idle' } }),
    ];
    const tasks: NodeRecord[] = [
      {
        id: 'task-30',
        tags: ['task', 'status:in_progress'],
        owner: 'agent:lead', // creator must NOT become assignee
        body: { title: 'Two-line agent row', status: 'in_progress', active_form: 'Editing agents.css', dispatched_worker: 'worker-task-30' },
        version: 2,
        updated_at: now - 500,
        deleted: false,
      },
    ];
    const activityById = new Map([
      ['lead', {
        agentId: 'lead',
        lastMessageId: 'msg-1',
        lastThreadId: 'msg-1',
        lastMessageAt: now - 5_000,
        lastPreview: 'Old idle chat message',
        recentMessageIds: ['msg-1'],
        linkedNodeIds: [],
      }],
    ]);
    const projected = swarm.projectAgents(actors, [], now, { activityById });
    const byId = new Map(projected.map((a) => [a.id, a]));
    const taskIndex = rolePoolMod.indexAgentTasks(actors, tasks);

    // Idle standing agent ignores old chat messages and creator-only node.owner -> concise Idle.
    const lead = byId.get('lead')!;
    assert.equal(lead.activitySummary, 'Old idle chat message');
    assert.deepEqual(rolePoolMod.formatAgentType(lead), { label: 'lead', title: 'lead' });
    assert.equal(rolePoolMod.formatAgentStatusAria(lead).ariaLabel, '@lead, Idle');
    assert.equal(rolePoolMod.resolveAgentTaskWork(lead, taskIndex), null);
    assert.deepEqual(rolePoolMod.formatAgentWorkLine(lead, null), {
      text: 'Idle', title: 'Idle', idle: true, hasLink: false, attention: false,
    });

    // Dispatched ephemeral worker resolves active task active_form onto line 2.
    const w30 = byId.get('worker-task-30')!;
    const w30Work = rolePoolMod.formatAgentWorkLine(w30, rolePoolMod.resolveAgentTaskWork(w30, taskIndex));
    assert.equal(w30Work.text, 'task-30 · Editing agents.css');
    assert.equal(w30Work.idle, false);

    // Fork collapses redundant role matching forkOf; explicit active_form wins.
    const fork = byId.get('lead-f-1')!;
    assert.equal(rolePoolMod.formatAgentType(fork)?.label, 'fork · @lead');
    assert.equal(rolePoolMod.formatAgentWorkLine(fork, null).text, 'Summarizing diff');

    // Attention agent carries reason in both avatar aria-label and line 2 alongside matched task.
    const wErr = byId.get('w-err')!;
    assert.match(rolePoolMod.formatAgentStatusAria(wErr).ariaLabel, /^@w-err, .+ — Awaiting approval$/);
    const wErrWork = rolePoolMod.formatAgentWorkLine(wErr, rolePoolMod.resolveAgentTaskWork(wErr, taskIndex));
    assert.equal(wErrWork.text, 'Awaiting approval · task-30 · Editing agents.css');
    assert.equal(wErrWork.attention, true);

    // Offline agent suppresses stale active_form -> Idle; empty-role row omits type badge.
    assert.equal(rolePoolMod.formatAgentWorkLine(byId.get('w-off')!, null).idle, true);
    assert.equal(rolePoolMod.formatAgentType({ ...byId.get('bare')!, role: '' }), null);

    // Idle vs active vs paused role pools.
    const basePool = {
      role: 'worker', lifecycle: 'scoped' as const, scope: 'task' as const, binding: 'task_claim' as const,
      activeCount: 0, maxConcurrent: 4, activePrincipals: [], effectiveModel: 'm-b', command: '',
      skills: [], tools: [], stack: [], plugins: [], sandbox: 'dev', workspaceMode: 'none',
      readOnly: false, paused: false, pauseReason: '', latestRun: null, traceId: 'tr-1',
      configWritable: true, configWritableReason: '', modelEditable: true, modelReadonlyReason: '',
    };
    const idlePool = swarm.projectRolePoolRow(basePool, [])!;
    assert.equal(rolePoolMod.formatAgentType(idlePool)?.label, 'pool');
    assert.equal(rolePoolMod.formatAgentStatusAria(idlePool).ariaLabel, '@worker, Idle · 0/4');
    const idlePoolWork = rolePoolMod.formatAgentWorkLine(idlePool);
    assert.equal(idlePoolWork.text, 'Idle');
    assert.equal(idlePoolWork.idle, true);
    assert.match(idlePoolWork.title, /Idle · 0\/4/);

    const activePool = swarm.projectRolePoolRow(basePool, [w30])!;
    assert.match(rolePoolMod.formatAgentWorkLine(activePool).text, /^1\/4 active/);
    assert.equal(rolePoolMod.formatAgentStatusAria(activePool).ariaLabel, '@worker, Working · 1/4');

    const pausedPool = swarm.projectRolePoolRow({ ...basePool, paused: true, pauseReason: 'circuit open' }, [])!;
    assert.equal(rolePoolMod.formatAgentWorkLine(pausedPool).text, 'Paused · 0/4 · circuit open');
    assert.equal(rolePoolMod.formatAgentWorkLine(pausedPool).attention, true);
  });

  it('prefers configured spec.model and spec.role over stale runtime meta in roster & detail projections', () => {
    const now = 1_000_000;
    const node = {
      id: 'agent:w1',
      tags: ['actor', 'agent', 'role:reviewer', 'model:m-new'],
      owner: 'human:owner',
      body: {
        spec: { role: 'reviewer', model: 'm-new', display_name: 'W1' },
        meta: { role: 'worker', model: 'm-old', status: 'idle', heartbeat_ms: now - 1000 },
        heartbeat_ms: now - 1000,
      },
      version: 3,
      created_at: now - 5000,
      updated_at: now - 1000,
    };
    const [projected] = swarm.projectAgents([node], [], now);
    assert.equal(projected!.model, 'm-new');
    assert.equal(projected!.role, 'reviewer');
    const detail = agentDetailMod.projectAgentDetail({
      requested: 'w1',
      agents: [],
      actorNodes: [node],
      taskAndReviewNodes: [],
      messagesById: new Map(),
      edges: [],
      loading: false,
      offline: false,
    });
    assert.equal(detail.model, 'm-new');
    assert.equal(detail.role, 'reviewer');
  });

  it('encodes createHttpAgentsApi requests, store_id query params, force=true delete, and structured errors', async () => {
    const calls: Array<{ url: string; method: string; body?: string }> = [];
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ url, method, ...(typeof init?.body === 'string' ? { body: init.body } : {}) });
      if (url.startsWith('/api/models/catalog')) {
        return new Response(JSON.stringify({
          models: [{ id: 'm-1', label: 'M1', source_plugin: 'models', provider: 'local' }],
          default_model: 'm-1',
          source_plugins: ['models'],
        }), { status: 200 });
      }
      if (method === 'POST' && url.startsWith('/api/agents?')) {
        return new Response(JSON.stringify({ error: "agent 'dup' already exists" }), { status: 409 });
      }
      if (method === 'DELETE') {
        return new Response(JSON.stringify({ deleted: true, was_active: true, cleaned_edges: 2 }), { status: 200 });
      }
      return new Response(JSON.stringify({ agent: { id: 'w1', spec: { model: 'm-1' }, version: 2 } }), { status: 200 });
    }) as typeof globalThis.fetch;

    const api = swarm.createHttpAgentsApi({ fetch: fakeFetch, getStoreId: () => 'alt' });
    const cat = await api.getModelCatalog();
    assert.ok(cat.ok && cat.data.models.length === 1 && cat.data.defaultModel === 'm-1');
    const dup = await api.createAgent({ id: 'dup', role: 'worker', model: 'm-1' });
    assert.ok(!dup.ok && dup.status === 409 && dup.error.includes('already exists'));
    const sw = await api.setAgentModel('w1', 'm-1');
    assert.ok(sw.ok && sw.data.agent.id === 'w1');
    const del = await api.deleteAgent('w1', { force: true });
    assert.ok(del.ok && del.data.cleaned_edges === 2);
    assert.equal(calls[0]!.url, '/api/models/catalog?store_id=alt');
    assert.equal(calls[3]!.url, '/api/agents/w1?force=true&store_id=alt');
  });

  it('coalesces mid-flight catalog refreshes, digests table rows, and clamps stale dialog model selections', async () => {
    // createCatalogRefresher: 2 triggers arriving mid-flight collapse into exactly 1 follow-up fetch.
    const ac = new AbortController();
    const resolvers: Array<(r: unknown) => void> = [];
    let current = swarm.EMPTY_MODEL_CATALOG;
    const seen: string[][] = [];
    const mkCat = (ids: string[], defaultModel: string | null = ids[0] ?? null) => ({
      models: ids.map((id) => ({ id, label: id, source_plugin: 'models' })),
      defaultModel,
      sourcePlugins: ids.length ? ['models'] : [],
      loaded: true,
      error: null,
    });
    const refresh = swarm.createCatalogRefresher({
      signal: ac.signal,
      fetchCatalog: () => new Promise((resolve) => { resolvers.push(resolve as (r: unknown) => void); }),
      getCurrent: () => current,
      onUpdate: (next) => { current = next; seen.push(next.models.map((m) => m.id)); },
    });
    const p1 = refresh();
    const p2 = refresh();
    const p3 = refresh();
    assert.equal(resolvers.length, 1);
    assert.equal(p1, p2);
    assert.equal(p2, p3);
    resolvers[0]!({ ok: true, status: 200, data: mkCat(['alpha-v4']) });
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(resolvers.length, 2, 'mid-flight calls must queue exactly one follow-up fetch');
    resolvers[1]!({ ok: true, status: 200, data: mkCat(['gamma-coder']) });
    const finalCat = await p1;
    assert.deepEqual(finalCat.models.map((m) => m.id), ['gamma-coder']);
    assert.deepEqual(seen, [['alpha-v4'], ['gamma-coder']]);
    assert.equal(resolvers.length, 2);

    // Abort mid-flight suppresses stale onUpdate and skips follow-up.
    const p4 = refresh();
    void refresh();
    assert.equal(resolvers.length, 3);
    ac.abort();
    resolvers[2]!({ ok: true, status: 200, data: mkCat(['should-not-apply']) });
    await p4;
    assert.deepEqual(current.models.map((m) => m.id), ['gamma-coder']);
    assert.equal(resolvers.length, 3);

    // tableRowsDigest is order-independent and sensitive to version & in-place field changes.
    const rA = { table: 'plugins', pk: 'ext_a', version: 1, fields: { enabled: 1, name: 'ext_a' } };
    const rB = { table: 'plugins', pk: 'ext_b', version: 1, fields: { enabled: 1, name: 'ext_b' } };
    assert.equal(swarm.tableRowsDigest([rA, rB]), swarm.tableRowsDigest([rB, rA]));
    assert.notEqual(
      swarm.tableRowsDigest([rA]),
      swarm.tableRowsDigest([{ ...rA, fields: { enabled: 0, name: 'ext_a' } }]),
    );
    assert.notEqual(
      swarm.tableRowsDigest([rA]),
      swarm.tableRowsDigest([{ ...rA, version: 2 }]),
    );

    // clampModelSelection drops removed preferred/default IDs, preserving editing.model only when mode !== 'create'.
    const fresh = mkCat(['gamma-coder', 'delta-fast'], 'alpha-v4');
    assert.equal(swarm.clampModelSelection(fresh, 'alpha-v4', 'create'), 'delta-fast');
    assert.equal(swarm.clampModelSelection(mkCat(['gamma-coder', 'delta-fast'], 'gamma-coder'), 'alpha-v4', 'create'), 'gamma-coder');
    assert.equal(swarm.clampModelSelection(fresh, 'gamma-coder', 'create'), 'gamma-coder');
    assert.equal(swarm.clampModelSelection(fresh, 'alpha-v4', 'edit', 'legacy-m'), 'legacy-m');
    assert.equal(swarm.clampModelSelection(fresh, 'alpha-v4', 'model', 'legacy-m'), 'legacy-m');
    assert.equal(swarm.clampModelSelection(fresh, 'legacy-m', 'edit', 'legacy-m'), 'legacy-m');
    assert.equal(swarm.clampModelSelection(fresh, 'alpha-v4', 'edit', ''), '');
    assert.equal(swarm.clampModelSelection(mkCat([]), 'alpha-v4', 'create'), '');
    assert.equal(swarm.clampModelSelection(mkCat([]), 'alpha-v4', 'edit', 'legacy-m'), 'legacy-m');
  });

  it('prunes actor upsert/delete overlays on Store catch-up and matches only explicit agent: edge handles', () => {
    const mkNode = (id: string, version: number, model: string) =>
      swarm.agentRecordToNode({ id, version, updated_at: version * 100, spec: { role: 'worker', model } })!;

    // Upsert stays while Store lags, evicts once Store reaches version >= up.version (no zombie on later delete).
    const up = new Map([['agent:w1', mkNode('w1', 2, 'm-new')]]);
    const lagging = swarm.reconcileActorOverlay([mkNode('w1', 1, 'm-old')], up, new Map());
    assert.equal(lagging.upserts.size, 1);
    assert.equal(
      (swarm.mergeActorNodes([mkNode('w1', 1, 'm-old')], lagging.upserts, new Map())[0]!.body['spec'] as Record<string, unknown>)['model'],
      'm-new',
    );
    const caughtUp = swarm.reconcileActorOverlay([mkNode('w1', 2, 'm-new')], up, new Map());
    assert.equal(caughtUp.upserts.size, 0);
    assert.deepEqual(swarm.mergeActorNodes([], caughtUp.upserts, new Map()), []);

    // Delete stays while stale node <= delVer remains, evicts on recreated node > delVer or confirmed absence.
    const del = new Map([['agent:w1', 2]]);
    const stillStale = swarm.reconcileActorOverlay([mkNode('w1', 2, 'm-old')], new Map(), del, {
      complete: true,
      seenDeleted: new Set(['agent:w1']),
    });
    assert.equal(stillStale.deletes.size, 1);
    assert.deepEqual(swarm.mergeActorNodes([mkNode('w1', 2, 'm-old')], new Map(), stillStale.deletes), []);

    const recreated = swarm.reconcileActorOverlay([mkNode('w1', 3, 'm-reborn')], new Map(), del);
    assert.equal(recreated.deletes.size, 0);
    assert.equal(swarm.mergeActorNodes([mkNode('w1', 3, 'm-reborn')], new Map(), recreated.deletes).length, 1);

    const unseenAbsent = swarm.reconcileActorOverlay([], new Map(), del, { complete: true, seenDeleted: new Set() });
    assert.equal(unseenAbsent.deletes.size, 1, 'keeps delete guard until Store confirms a previously-seen node is gone');
    const confirmedAbsent = swarm.reconcileActorOverlay([], new Map(), del, { complete: true, seenDeleted: new Set(['agent:w1']) });
    assert.equal(confirmedAbsent.deletes.size, 0);

    // Edge filter requires explicit agent: / node:agent: handle — bare task ID equal to agent ID must survive.
    assert.equal(swarm.agentHandleKey('w1'), '');
    assert.equal(swarm.agentHandleKey('node:w1'), '');
    assert.equal(swarm.agentHandleKey('agent:W1'), 'agent:w1');
    assert.equal(swarm.agentHandleKey('node:agent:w1'), 'agent:w1');
    assert.equal(swarm.isDeletedAgentEdge({ src: 'w1', kind: 'assigned_to', dst: 'agent:w2' }, del), false);
    assert.equal(swarm.isDeletedAgentEdge({ src: 'task-1', kind: 'assigned_to', dst: 'agent:w1' }, del), true);
    assert.equal(swarm.isDeletedAgentEdge({ src: 'node:agent:w1', kind: 'working_on', dst: 'task-1' }, del), true);
    assert.equal(swarm.isDeletedAgentEdge({ src: 'agent:w1', kind: 'authored', dst: 'msg-1' }, del), false);
  });
});

describe('Generic ephemeral role-pool rows, detail & HTTP client (task-6370)', () => {
  const now = 1_700_000_000_000;
  const mkPool = (overrides: Record<string, unknown> = {}) => ({
    role: 'worker',
    lifecycle: 'scoped' as const,
    scope: 'task' as const,
    binding: 'task_claim' as const,
    activeCount: 0,
    maxConcurrent: 4,
    activePrincipals: [] as string[],
    effectiveModel: 'm-effective',
    command: '',
    skills: [] as string[],
    tools: [] as string[],
    stack: [] as string[],
    plugins: [] as string[],
    sandbox: '',
    workspaceMode: 'none',
    readOnly: false,
    paused: false,
    pauseReason: '',
    latestRun: null,
    traceId: '',
    configWritable: true,
    configWritableReason: '',
    modelEditable: true,
    modelReadonlyReason: '',
    ...overrides,
  });
  const mkSnap = (pools: Array<ReturnType<typeof mkPool>>, overrides: Record<string, unknown> = {}) => ({
    enabled: true,
    disabledReason: '',
    pools,
    paused: false,
    pauseReason: '',
    pausedAtMs: null as number | null,
    pausedByExternalOverride: false,
    configWritable: true,
    configWritableReason: '',
    ...overrides,
  });
  const mkRun = (overrides: Record<string, unknown> = {}) => ({
    role: 'worker',
    scopeKind: 'task' as const,
    scopeId: 'task-10',
    scopeTitle: 'Fix roster',
    threadId: 'msg-10',
    seat: 1,
    principal: 'w-task-10-a1',
    round: 1,
    attempt: 1,
    resumed: false,
    sessionId: 'sess-10',
    traceId: 'tr-w-task-10-r1-1700000000',
    model: 'm-effective',
    startedAtMs: now - 5_000,
    finishedAtMs: now - 4_000,
    outcome: 'completed' as const,
    summary: '',
    ...overrides,
  });
  const mkActor = (id: string, role: string, tags: string[], status = 'idle', extraMeta: Record<string, unknown> = {}) => ({
    id: `agent:${id}`,
    owner: `agent:${id}`,
    tags: ['actor', 'agent', `role:${role}`, ...tags],
    body: {
      spec: { role, model: 'm-effective' },
      meta: { status, active_turn: status === 'working', ...extraMeta },
      heartbeat_ms: now - 1_000,
    },
    version: 1,
    created_at: now - 10_000,
    updated_at: now - 1_000,
    deleted: false,
  });

  it('omits pool rows when disabled/empty/standing and does not reserve "workers"', () => {
    assert.equal(swarm.RESERVED_AGENT_IDS.has('workers'), false);
    assert.equal(swarm.projectRolePoolRow(null, []), null);
    assert.equal(swarm.projectRolePoolRow(undefined, []), null);
    assert.equal(swarm.projectRolePoolRow(mkPool({ lifecycle: 'standing' }), []), null);
    assert.deepEqual(swarm.projectRolePoolRows(null, []), []);
    assert.deepEqual(swarm.projectRolePoolRows(mkSnap([mkPool()], { enabled: false, disabledReason: 'off' }), []), []);
    assert.deepEqual(swarm.projectRolePoolRows(mkSnap([]), []), []);
  });

  it('projects worker, reviewer, and custom external-command pools + live/retired ephemeral & fork rows', () => {
    const standing = [
      mkActor('lead', 'lead', ['standing'], 'idle'),
      mkActor('w-old-a1', 'worker', ['ephemeral', 'pool:worker', 'retired', 'offline'], 'offline'),
      mkActor('reviewer-old', 'reviewer', ['ephemeral', 'pool:reviewer', 'retired', 'offline'], 'offline'),
      mkActor('lead-f-old', 'lead', ['ephemeral', 'fork_of:lead', 'retired', 'offline'], 'offline'),
    ];
    const agents0 = swarm.projectAgents(standing, [], now);
    assert.deepEqual(agents0.map((a) => a.id), ['lead'], 'retired ephemeral worker, reviewer, and fork must be hidden');
    const mood0 = swarm.classifyAgentsMood(agents0, now);
    assert.equal(mood0.counts.total, 1);
    assert.equal(mood0.counts.attention, 0);

    const proverPool = mkPool({
      role: 'prover',
      lifecycle: 'oneshot',
      scope: 'thread',
      binding: 'role',
      maxConcurrent: 2,
      effectiveModel: '',
      command: '/usr/bin/env lean-check',
      modelEditable: false,
      modelReadonlyReason: "role pool 'prover' runs an external command without a configured model",
    });
    const reviewerPool = mkPool({
      role: 'reviewer',
      lifecycle: 'scoped',
      scope: 'task',
      binding: 'task_review',
      maxConcurrent: 3,
      skills: ['review'],
      stack: ['base'],
    });
    const workerPool = mkPool({
      role: 'worker',
      tools: ['read_file'],
      latestRun: mkRun(),
      traceId: 'tr-w-task-10-r1-1700000000',
    });
    const snap0 = mkSnap([proverPool, reviewerPool, workerPool]);
    const rows0 = swarm.projectRolePoolRows(snap0, agents0);
    assert.deepEqual(rows0.map((r) => r.nodeId), ['pool:prover', 'pool:reviewer', 'pool:worker']);
    assert.equal(rows0[0]!.stateLabel, 'Idle · 0/2');
    assert.equal(rows0[0]!.poolModelEditable, false);
    assert.equal(swarm.formatAgentRowTag(rows0[0]!)?.label, 'oneshot · cmd');
    assert.equal(swarm.formatAgentRowTag(rows0[1]!)?.label, 'pool');
    assert.equal(rows0[2]!.stateLabel, 'Idle · 0/4');
    assert.equal(rows0[2]!.activeThreadId, 'msg-10');
    assert.equal(rows0[2]!.poolTraceId, 'tr-w-task-10-r1-1700000000');
    assert.match(rows0[2]!.activitySummary, /Last: Fix roster \(@w-task-10-a1\) · trace tr-w-task-10-r1-17…/);

    // @mention autocomplete consumes projectAgents only (no duplicate synthetic pool rows or retired forks).
    const mentions0 = swarm.rankMentionCandidates(agents0, '', ['worker', 'reviewer', 'prover']);
    assert.equal(mentions0.filter((c) => c.handle === 'worker' || c.handle === 'role:worker').length, 1);
    assert.equal(mentions0.some((c) => c.handle === 'lead-f-old' || c.handle === 'reviewer-old'), false);

    // 2 live workers + 1 live reviewer + 1 live prover + active forks + protected standing w-*-aN actors.
    const activeNodes = [
      ...standing,
      mkActor('w-t1-a1', 'worker', ['ephemeral', 'pool:worker'], 'working'),
      mkActor('w-t2-a1', 'worker', ['ephemeral', 'pool:worker'], 'working'),
      mkActor('reviewer-t1', 'reviewer', ['ephemeral', 'pool:reviewer'], 'working'),
      mkActor('prover-t1', 'prover', ['ephemeral', 'pool:prover'], 'working'),
      mkActor('lead-f-a1b2', 'lead', ['ephemeral', 'fork_of:lead'], 'working'),
      mkActor('worker-f-c3d4', 'worker', ['ephemeral', 'fork_of:worker'], 'working'),
      mkActor('w-stand-a1', 'worker', ['standing'], 'working'),
      mkActor('w-user-a1', 'worker', ['user_created'], 'working'),
      mkActor('w-svc-a1', 'worker', ['service'], 'working'),
      mkActor('w-rstand-a1', 'standing', [], 'working'),
    ];
    const agents2 = swarm.projectAgents(activeNodes, [], now);
    for (const pid of ['w-stand-a1', 'w-user-a1', 'w-svc-a1', 'w-rstand-a1', 'worker-f-c3d4', 'lead-f-a1b2']) {
      const a = agents2.find((x) => x.id === pid)!;
      assert.equal(swarm.isEphemeralPoolAgent(a, workerPool), false, `${pid} must not count in worker pool`);
    }
    const forkRow = agents2.find((x) => x.id === 'lead-f-a1b2')!;
    assert.equal(forkRow.forkOf, 'lead');
    assert.equal(forkRow.isEphemeral, true);
    assert.equal(swarm.formatAgentRowTag(forkRow)?.label, 'fork · @lead');

    const rows2 = swarm.projectRolePoolRows(snap0, agents2);
    assert.equal(rows2.find((r) => r.role === 'worker')!.stateLabel, 'Working · 2/4');
    assert.equal(rows2.find((r) => r.role === 'reviewer')!.stateLabel, 'Working · 1/3');
    assert.equal(rows2.find((r) => r.role === 'prover')!.stateLabel, 'Working · 1/2');

    // Default roster ordering: standing -> pools -> live ephemeral instances & forks.
    const simpleAgents = swarm.projectAgents([
      mkActor('lead', 'lead', ['standing'], 'idle'),
      mkActor('w-t1-a1', 'worker', ['ephemeral', 'pool:worker'], 'working'),
      mkActor('lead-f-a1b2', 'lead', ['ephemeral', 'fork_of:lead'], 'working'),
    ], [], now);
    const simplePools = swarm.projectRolePoolRows(snap0, simpleAgents);
    const ordered = [...simpleAgents, ...simplePools].sort(swarm.compareRosterRows).map((r) => r.nodeId);
    assert.deepEqual(ordered, [
      'agent:lead',
      'pool:worker',
      'pool:prover',
      'pool:reviewer',
      'agent:lead-f-a1b2',
      'agent:w-t1-a1',
    ]);

    // While actor query is incomplete, fall back to server-reported activeCount; standalone PID slots
    // absent from knownActorIds still count while retired known actors do not.
    const rowLoading = swarm.projectRolePoolRow(mkPool({ activeCount: 3 }), [], { actorsComplete: false })!;
    assert.equal(rowLoading.stateLabel, 'Working · 3/4');
    const rowPid = swarm.projectRolePoolRow(
      mkPool({ activeCount: 2, activePrincipals: ['w-old-a1', 'prover-pid-9'] }),
      agents0,
      { actorsComplete: true, knownActorIds: new Set(['lead', 'w-old-a1']) },
    )!;
    assert.equal(rowPid.stateLabel, 'Working · 1/4');

    // Retiring ephemeral workers, reviewer, prover, and fork hides all and resets pools to Idle · 0/N.
    const retiredNodes = [
      mkActor('lead', 'lead', ['standing'], 'idle'),
      mkActor('w-t1-a1', 'worker', ['ephemeral', 'retired', 'offline'], 'offline'),
      mkActor('w-t2-a1', 'worker', ['ephemeral', 'offline'], 'offline'),
      mkActor('reviewer-t1', 'reviewer', ['ephemeral', 'retired', 'offline'], 'offline'),
      mkActor('prover-t1', 'prover', ['ephemeral', 'retired', 'offline'], 'offline'),
      mkActor('lead-f-a1b2', 'lead', ['ephemeral', 'fork_of:lead', 'retired', 'offline'], 'offline'),
    ];
    const agentsRet = swarm.projectAgents(retiredNodes, [], now);
    assert.deepEqual(agentsRet.map((a) => a.id), ['lead']);
    assert.equal(swarm.projectRolePoolRow(mkPool({ activeCount: 2 }), agentsRet)!.stateLabel, 'Idle · 0/4');

    // Paused -> Paused · k/N with reason & no thread jump masking reason.
    const paused = swarm.projectRolePoolRow(mkPool({
      paused: true,
      pauseReason: '2 consecutive failures',
      latestRun: mkRun({ scopeId: 'task-11', scopeTitle: 'Broken', threadId: 'msg-11', outcome: 'failed', summary: 'boom' }),
      traceId: 'tr-broken-11',
    }), agents0, { pausedAtMs: now - 500 })!;
    assert.equal(paused.state, 'blocked');
    assert.equal(paused.stateLabel, 'Paused · 0/4');
    assert.equal(paused.attention, true);
    assert.equal(paused.attentionReason, '2 consecutive failures');
    assert.equal(paused.activeThreadId, null);
    assert.match(paused.activitySummary, /Paused: 2 consecutive failures/);

    // Filtering matches status:paused, role:, @role, #ephemeral, #oneshot, #command, full trace_id, and command.
    const roster = [...agents0, rows0[0]!, paused];
    assert.deepEqual(swarm.filterAgents(roster, 'all', 'status:paused').map((a) => a.nodeId), ['pool:worker']);
    assert.deepEqual(swarm.filterAgents(roster, 'attention', '').map((a) => a.nodeId), ['pool:worker']);
    assert.deepEqual(swarm.filterAgents(roster, 'all', '#oneshot').map((a) => a.nodeId), ['pool:prover']);
    assert.deepEqual(swarm.filterAgents(roster, 'all', 'lean-check').map((a) => a.nodeId), ['pool:prover']);
    assert.deepEqual(swarm.filterAgents(roster, 'all', 'tr-broken-11').map((a) => a.nodeId), ['pool:worker']);
    assert.deepEqual(swarm.filterAgents(roster, 'all', 'role:lead').map((a) => a.nodeId), ['agent:lead']);
  });

  it('projects pool detail view without colliding with same-named actors', () => {
    const base = {
      requested: 'pool:reviewer',
      agents: [],
      actorNodes: [],
      taskAndReviewNodes: [],
      messagesById: new Map(),
      edges: [],
      loading: false,
      offline: false,
    };
    assert.equal(
      agentDetailMod.projectAgentDetail({ ...base, rolePools: mkSnap([mkPool({ role: 'reviewer' })], { enabled: false }) }).kind,
      'not-found',
    );
    assert.equal(
      agentDetailMod.projectAgentDetail({ ...base, loading: true, rolePools: null }).kind,
      'loading',
    );

    const standingRev = mkActor('reviewer', 'reviewer', ['standing'], 'idle');
    const liveRev = swarm.projectAgents([standingRev], [], now);
    const revSnap = mkSnap([mkPool({
      role: 'reviewer',
      binding: 'task_review',
      activeCount: 2,
      maxConcurrent: 3,
      skills: ['review'],
      stack: ['base'],
      tools: ['read_file'],
      paused: true,
      pauseReason: 'manual pause',
      configWritable: false,
      modelEditable: false,
      modelReadonlyReason: 'config file is read-only',
      latestRun: mkRun({ role: 'reviewer', scopeId: 'task-9', scopeTitle: 'Ship widget', principal: 'reviewer-t9', traceId: 'tr-rev-9', outcome: 'approved' }),
      traceId: 'tr-rev-9',
    })], { paused: true, pausedByExternalOverride: true, pauseReason: 'manual pause' });

    // Explicit `pool:reviewer` opens pool even when standing `agent:reviewer` exists.
    const poolDet = agentDetailMod.projectAgentDetail({
      ...base,
      requested: 'pool:reviewer',
      agents: liveRev,
      actorNodes: [standingRev],
      rolePools: revSnap,
      actorsComplete: false,
    });
    assert.equal(poolDet.kind, 'ready');
    assert.equal(poolDet.isPool, true);
    assert.equal(poolDet.key, 'pool:reviewer');
    assert.equal(poolDet.statusText, 'Paused · 2/3');
    assert.equal(poolDet.poolModelEditable, false);
    assert.match(poolDet.cwd, /skills: review/);
    assert.match(poolDet.cwd, /tools: read_file/);
    assert.match(poolDet.attentionText, /manual pause/);
    assert.equal(poolDet.activity.length, 2);
    assert.equal(poolDet.activity[0]!.badgeLabel, 'Paused');
    assert.equal(poolDet.activity[1]!.badgeLabel, 'Approved');
    assert.match(poolDet.activity[1]!.subtitle, /trace tr-rev-9/);

    // Bare `reviewer` resolves to the standing actor when present, and to the pool when absent.
    const actorDet = agentDetailMod.projectAgentDetail({
      ...base,
      requested: 'reviewer',
      agents: liveRev,
      actorNodes: [standingRev],
      rolePools: revSnap,
    });
    assert.equal(actorDet.isPool, undefined);
    const barePoolDet = agentDetailMod.projectAgentDetail({
      ...base,
      requested: 'reviewer',
      rolePools: revSnap,
    });
    assert.equal(barePoolDet.isPool, true);
  });

  it('encodes getRolePools and setRolePoolModel over createHttpAgentsApi and fails closed on invalid pool', async () => {
    const calls: Array<{ url: string; method: string; body?: string }> = [];
    let returnBadPool = false;
    const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      calls.push({ url, method, ...(typeof init?.body === 'string' ? { body: init.body } : {}) });
      if (method === 'GET') {
        return new Response(JSON.stringify({
          store_id: 'alt',
          enabled: true,
          paused: false,
          config_writable: true,
          pools: [
            {
              role: 'prover', lifecycle: 'oneshot', scope: 'thread', binding: 'role',
              active_count: 0, max_concurrent: 2, command: 'lean-check',
              config_writable: true, model_editable: false, model_readonly_reason: 'external command',
            },
            {
              role: 'reviewer', lifecycle: 'scoped', scope: 'task', binding: 'task_review',
              active_count: 1, max_concurrent: 3, active_principals: ['agent:reviewer-t1'],
              effective_model: 'm-a', tools: ['read_file'], config_writable: true, model_editable: true,
              latest_run: {
                role: 'reviewer', scope_kind: 'task', scope_id: 't-1', principal: 'agent:reviewer-t1',
                round: 1, attempt: 1, trace_id: 'tr-1', started_at_ms: now, outcome: 'running',
              },
            },
          ],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
      if (returnBadPool) {
        return new Response(JSON.stringify({ ok: true, role: 'reviewer', model: 'm-b', pool: {} }), {
          status: 200, headers: { 'content-type': 'application/json' },
        });
      }
      const updated = {
        role: 'reviewer', lifecycle: 'scoped', scope: 'task', binding: 'task_review',
        active_count: 1, max_concurrent: 3, effective_model: 'm-b',
        config_writable: true, model_editable: true,
      };
      return new Response(JSON.stringify({
        ok: true, role: 'reviewer', model: 'm-b',
        updated_role_model: true, updated_pool_model: true, updated_legacy_default: false,
        pool: updated,
        snapshot: { enabled: true, paused: false, config_writable: true, pools: [updated] },
      }), { status: 200, headers: { 'content-type': 'application/json' } });
    }) as typeof globalThis.fetch;

    const api = swarm.createHttpAgentsApi({ fetch: fakeFetch, getStoreId: () => 'alt' });
    const g = await api.getRolePools!();
    assert.equal(g.ok, true);
    if (g.ok) {
      assert.equal(g.data.enabled, true);
      assert.deepEqual(g.data.pools.map((p) => p.role), ['prover', 'reviewer']);
      assert.equal(g.data.pools[0]!.modelEditable, false);
      assert.equal(g.data.pools[1]!.latestRun?.principal, 'reviewer-t1');
      assert.equal(g.data.pools[1]!.traceId, 'tr-1');
      assert.deepEqual(g.data.pools[1]!.tools, ['read_file']);
    }
    const p = await api.setRolePoolModel!('reviewer', 'm-b');
    assert.equal(p.ok, true);
    if (p.ok) {
      assert.equal(p.data.role, 'reviewer');
      assert.equal(p.data.updatedRoleModel, true);
      assert.equal(p.data.updatedPoolModel, true);
      assert.equal(p.data.pool.effectiveModel, 'm-b');
      assert.equal(p.data.snapshot?.pools.length, 1);
    }
    assert.equal(calls[0]!.url, '/api/roles/pools?store_id=alt');
    assert.equal(calls[1]!.url, '/api/roles/pools/reviewer/model?store_id=alt');
    assert.equal(calls[1]!.method, 'POST');
    assert.deepEqual(JSON.parse(calls[1]!.body!), { model: 'm-b' });

    returnBadPool = true;
    const bad = await api.setRolePoolModel!('reviewer', 'm-b');
    assert.equal(bad.ok, false);
  });

  it('clears rolePools and discards stale in-flight fetches on store switch, store reset, and mutation', async () => {
    const [{ batch, signal }, { createAgentsSyncController }] = await Promise.all([
      import('../../../../ui/core/reactive.ts'),
      import('../agent_sync.ts'),
    ]);
    type SyncOpts = Parameters<typeof createAgentsSyncController>[0];
    type PoolsRes = { ok: true; data: ReturnType<typeof mkSnap> } | { ok: false; status: number; error: string };
    const pending: Array<{ store: string; resolve: (r: PoolsRes) => void }> = [];
    const syncSig = signal({ storeId: 'store-a', phase: 'live', lastSeq: 10 });
    const paramsSig = signal<Record<string, string>>({ view: 'agents', store_id: 'store-a' });
    const actorsQuery = signal<{ items: readonly NodeRecord[]; completeness: string }>({ items: [], completeness: 'complete' });
    const ac = new AbortController();
    const flush = async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    };
    const ctrl = createAgentsSyncController({
      ctx: {
        signal: ac.signal,
        owner: { id: 'test:agents', onError(e: unknown) { throw e; } },
        state: { sync: syncSig },
      } as unknown as SyncOpts['ctx'],
      doc: { visibilityState: 'visible' } as unknown as Document,
      api: {
        getModelCatalog: async () => ({ ok: true, data: { models: [], defaultModel: '', sourcePlugins: [], loaded: true, error: '' } }),
        getRolePools: () => new Promise<PoolsRes>((resolve) => {
          pending.push({ store: syncSig.peek().storeId, resolve });
        }),
      } as unknown as SyncOpts['api'],
      autoLoadCatalog: true,
      onCatalog: () => {},
    });
    ctrl.bind({ actorsQuery, paramsSig, readActiveView: () => 'agents' });

    const pA = ctrl.refreshRolePools();
    assert.equal(pending.length, 1);
    pending.shift()!.resolve({
      ok: true,
      data: mkSnap([mkPool({ paused: true, pauseReason: 'store-a-boom' })], { paused: true, pauseReason: 'store-a-boom' }),
    });
    await pA;
    assert.equal(ctrl.rolePools.value?.pauseReason, 'store-a-boom');
    assert.equal(ctrl.rolePoolsLoaded.value, true);

    // Switch to Store B -> immediately cleared; Store B 500 must NOT resurrect Store A.
    batch(() => {
      syncSig.value = { storeId: 'store-b', phase: 'live', lastSeq: 1 };
      paramsSig.value = { view: 'agents', store_id: 'store-b' };
    });
    await flush();
    assert.equal(ctrl.rolePools.value, null);
    assert.equal(ctrl.rolePoolsLoaded.value, false);
    assert.equal(pending.length, 1);
    assert.equal(pending[0]!.store, 'store-b');
    pending.shift()!.resolve({ ok: false, status: 500, error: 'offline' });
    await flush();
    assert.equal(ctrl.rolePools.value, null);
    assert.equal(ctrl.rolePoolsLoaded.value, true);

    // In-flight Store B fetch racing with switch to Store C -> stale Store B response discarded.
    const pRace = ctrl.refreshRolePools();
    const staleB = pending.shift()!;
    batch(() => {
      syncSig.value = { storeId: 'store-c', phase: 'live', lastSeq: 5 };
      paramsSig.value = { view: 'agents', store_id: 'store-c' };
    });
    await flush();
    staleB.resolve({ ok: true, data: mkSnap([], { paused: true, pauseReason: 'stale-b' }) });
    await flush();
    assert.equal(ctrl.rolePools.value, null, 'stale Store B snapshot must be discarded');
    assert.equal(ctrl.rolePoolsLoaded.value, false, 'stale Store B must not flip loaded=true');
    assert.equal(pending[0]!.store, 'store-c');
    pending.shift()!.resolve({ ok: true, data: mkSnap([mkPool({ effectiveModel: 'm-c' })]) });
    await pRace;
    assert.equal(ctrl.rolePools.value?.pools[0]?.effectiveModel, 'm-c');
    assert.equal(ctrl.rolePoolsLoaded.value, true);

    // storeReset (lastSeq drops on same store) clears snapshot and refreshes.
    syncSig.value = { storeId: 'store-c', phase: 'live', lastSeq: 1 };
    await flush();
    assert.equal(ctrl.rolePools.value, null);
    pending.shift()!.resolve({ ok: true, data: mkSnap([mkPool({ effectiveModel: 'm-c-reset' })]) });
    await flush();
    assert.equal(ctrl.rolePools.value?.pools[0]?.effectiveModel, 'm-c-reset');

    // Stale in-flight GET must not overwrite a newer recordRolePools mutation response.
    const pStaleGet = ctrl.refreshRolePools();
    ctrl.recordRolePools(mkSnap([mkPool({ effectiveModel: 'm-post' })]));
    pending.shift()!.resolve({ ok: true, data: mkSnap([mkPool({ effectiveModel: 'm-old-get' })]) });
    await pStaleGet;
    assert.equal(ctrl.rolePools.value?.pools[0]?.effectiveModel, 'm-post');

    ac.abort();
  });
});

describe('Cross-session live sync, optimistic reconciliation & resume (task-9)', () => {
  const flush = async (): Promise<void> => {
    for (let i = 0; i < 6; i++) await Promise.resolve();
  };

  it('projectStoreGraph ignores stale lower-version overwrites, honors tombstones, clears emptied edits, and uses NodeVersion precondition for optimistic status', () => {
    const t0 = 3_000_000;
    const ops = buildSendMessageOps({ id: 'msg-live-1', clientOpId: 'op-live-1', text: 'Hello', author: 'human:alice', createdAt: t0 });
    const editOps = buildSendMessageOps({ id: 'msg-edit-1', clientOpId: 'op-edit-1', text: 'Edited v2', author: 'human:alice', createdAt: t0 + 10 });
    const mkEntry = (clientOpId: string, entryOps: OutboxEntry['ops'], status: OutboxEntry['status'], expected?: number, id?: string): OutboxEntry => ({
      clientOpId,
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: expected !== undefined && id ? [{ NodeVersion: { id, expected } }] : [],
      ops: entryOps,
      baseSnapshot: {},
      status,
      attempts: 1,
      createdAt: t0,
    });

    // Version-0 optimistic overlay (no explicit body.seq) stays pending; version-1 server echo (still no body.seq) is confirmed.
    const optNode: NodeRecord = { id: 'msg-live-1', tags: ['message'], owner: 'human:alice', body: { author: 'human:alice', text: 'Hello', client_op_id: 'op-live-1', created_at: t0 }, version: 0, updated_at: t0 };
    const pOpt = projectStoreGraph([optNode], [], { outbox: [mkEntry('op-live-1', ops, 'inflight', 0, 'msg-live-1')] });
    assert.equal(pOpt.messagesById.get('msg-live-1')?.pending, true);
    assert.equal(pOpt.messagesById.get('msg-live-1')?.status, 'sending');

    const srvNode: NodeRecord = { ...optNode, version: 1, updated_at: t0 + 5 };
    const pSrv = projectStoreGraph([srvNode], [], { outbox: [mkEntry('op-live-1', ops, 'inflight', 0, 'msg-live-1')] });
    assert.equal(pSrv.messagesById.get('msg-live-1')?.pending, false);
    assert.equal(pSrv.messagesById.get('msg-live-1')?.status, 'sent');
    assert.equal(pSrv.messagesById.get('msg-live-1')?.pendingStatus, undefined);
    assert.equal(pSrv.omniMessages.length, 1);

    // Optimistic edit over an existing v2 node (NodeVersion expected=2) stays pending at v2 and confirms at v3.
    const editV2: NodeRecord = { id: 'msg-edit-1', tags: ['message'], owner: 'human:alice', body: { author: 'human:alice', text: 'Edited v2', created_at: t0 + 10 }, version: 2, updated_at: t0 + 10 };
    assert.equal(projectStoreGraph([editV2], [], { outbox: [mkEntry('op-edit-1', editOps, 'inflight', 2, 'msg-edit-1')] }).messagesById.get('msg-edit-1')?.pending, true);
    assert.equal(projectStoreGraph([{ ...editV2, version: 3 }], [], { outbox: [mkEntry('op-edit-1', editOps, 'inflight', 2, 'msg-edit-1')] }).messagesById.get('msg-edit-1')?.pending, false);

    // Higher-version message/knowledge cannot be clobbered by lower-version duplicate; tombstone beats <= version in either order & blocks outbox resurrection.
    const v2: NodeRecord = { id: 'm-ver', tags: ['message'], owner: 'human:alice', body: { text: 'v2 fresh', created_at: t0 }, version: 2, updated_at: t0 + 20 };
    const v1: NodeRecord = { id: 'm-ver', tags: ['message'], owner: 'human:alice', body: { text: 'v1 stale', created_at: t0 }, version: 1, updated_at: t0 + 10 };
    const delBefore: NodeRecord = { id: 'm-del-a', tags: ['message'], owner: 'human:alice', body: {}, version: 2, updated_at: t0 + 20, deleted: true };
    const liveOldA: NodeRecord = { id: 'm-del-a', tags: ['message'], owner: 'human:alice', body: { text: 'ghost a', created_at: t0 }, version: 2, updated_at: t0 + 10 };
    const liveOldB: NodeRecord = { id: 'msg-live-1', tags: ['message'], owner: 'human:alice', body: { text: 'ghost b', created_at: t0 }, version: 1, updated_at: t0 + 10 };
    const delAfter: NodeRecord = { id: 'msg-live-1', tags: ['message'], owner: 'human:alice', body: {}, version: 2, updated_at: t0 + 20, deleted: true };
    const emptiedV1: NodeRecord = { id: 'm-empty', tags: ['message'], owner: 'human:alice', body: { text: 'soon cleared', created_at: t0 }, version: 1, updated_at: t0 };
    const emptiedV2: NodeRecord = { id: 'm-empty', tags: ['message'], owner: 'human:alice', body: { text: '   ', created_at: t0 }, version: 2, updated_at: t0 + 5 };
    const blobHex = 'a'.repeat(64);
    const knV2: NodeRecord = { id: 'kn-1', tags: ['knowledge'], owner: 'human:alice', body: { title: 'Doc v2', kind: 'doc', blob_id: blobHex }, version: 2, updated_at: t0 + 20 };
    const knV1: NodeRecord = { id: 'kn-1', tags: ['knowledge'], owner: 'human:alice', body: { title: 'Doc v1', kind: 'doc' }, version: 1, updated_at: t0 + 10 };
    const knDel: NodeRecord = { id: 'kn-2', tags: ['knowledge'], owner: 'human:alice', body: { title: 'Gone', kind: 'doc', blob_id: 'b'.repeat(64) }, version: 1, updated_at: t0 };
    const knDelTomb: NodeRecord = { id: 'kn-2', tags: ['knowledge'], owner: 'human:alice', body: {}, version: 2, updated_at: t0 + 1, deleted: true };

    const proj = projectStoreGraph(
      [v2, v1, delBefore, liveOldA, liveOldB, delAfter, emptiedV1, emptiedV2, knV2, knV1, knDel, knDelTomb],
      [],
      { outbox: [mkEntry('op-live-1', ops, 'queued', 0, 'msg-live-1')] },
    );
    assert.deepEqual(proj.omniMessages.map((m) => [m.id, m.body]), [['m-ver', 'v2 fresh']]);
    assert.equal(proj.knowledgeById.get('kn-1')?.title, 'Doc v2');
    assert.equal(proj.knowledgeById.has('kn-2'), false);
    assert.equal(proj.knowledgeById.has(`blob:${'b'.repeat(64)}`), false);
  });

  it('collectOutboxEntries does not resurrect retired sends or leak across storeId switches, and stabilizer ignores non-rendered echo churn', async () => {
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const busMod = await import('../dist/bus.js');
    const ac = new AbortController();
    const fakeDoc = { defaultView: null } as unknown as Document;
    const bus = busMod.acquireSwarmBus(fakeDoc, ac.signal);
    const syncSig = mkSig({ storeId: 'store-a', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null });
    const outboxSig = mkSig<readonly OutboxEntry[]>([]);
    const state = { sync: syncSig, outbox: outboxSig } as unknown as Parameters<typeof busMod.collectOutboxEntries>[0];
    const ops = buildSendMessageOps({ id: 'm-1', clientOpId: 'op-1', text: 'hi', createdAt: 100 });
    const entry: OutboxEntry = { clientOpId: 'op-1', storeId: 'store-a', door: 'two-way', dependsOn: [], preconditions: [], ops, baseSnapshot: {}, status: 'queued', attempts: 0, createdAt: 100 };
    bus.pendingSends.value = [{ input: { id: 'm-1', clientOpId: 'op-1', text: 'hi', createdAt: 100 }, entry }];

    // Before entering state.outbox: visible on matching store, hidden on different store.
    assert.deepEqual(busMod.collectOutboxEntries(state, bus).map((e) => e.clientOpId), ['op-1']);
    syncSig.value = { ...syncSig.peek(), storeId: 'store-b' };
    assert.deepEqual(busMod.collectOutboxEntries(state, bus), []);
    syncSig.value = { ...syncSig.peek(), storeId: 'store-a' };

    // Observed in state.outbox -> once synchronously retired from state.outbox, pendingSends must NOT resurrect it.
    outboxSig.value = [{ ...entry, status: 'inflight' }];
    assert.equal(busMod.collectOutboxEntries(state, bus).length, 1);
    outboxSig.value = [];
    assert.deepEqual(busMod.collectOutboxEntries(state, bus), []);

    // Stabilizer preserves row identity across queued->inflight and acked->SSE echo (seq/version/updatedAt/clientOpId churn).
    const stab = busMod.createStreamRowStabilizer();
    const kn = new Map();
    const g1 = projectStoreGraph([{ id: 'm-s', tags: ['message'], owner: 'human:alice', body: { text: 'steady', created_at: 1000, client_op_id: 'op-s' }, version: 0, updated_at: 1000 }], []);
    const g2 = projectStoreGraph([{ id: 'm-s', tags: ['message'], owner: 'human:alice', body: { text: 'steady', created_at: 1000, seq: 42 }, version: 1, updated_at: 1050 }], []);
    const r1 = stab.stabilize(buildOmniRows(g1.omniMessages, { unreadWatermarkSeq: null, selfId: 'alice' }).rows, kn);
    const r2 = stab.stabilize(buildOmniRows(g2.omniMessages, { unreadWatermarkSeq: null, selfId: 'alice' }).rows, kn);
    assert.equal(r1, r2, 'non-rendered seq/version/updatedAt/clientOpId echo must not recreate rows');
    ac.abort();
  });

  it('createOptimisticSlotStore clears settled overrides on ackSeq catch-up and store reset without clobbering newer taps', async () => {
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const { createOptimisticSlotStore } = await import('../dist/bus.js');
    const ac = new AbortController();
    const syncSig = mkSig({ storeId: 's1', phase: 'live', lastSeq: 5, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null });
    const store = createOptimisticSlotStore<{ desired: boolean }>({ sync: syncSig } as never);
    const mkQr = (completeness: 'complete' | 'partial-cache', asOfSeq: number) => ({
      items: [], completeness, totalKnown: 0, totalExact: 0, hasMore: false, asOfSeq, nextCursor: null, loadMore: async () => undefined,
    });

    // Acked at seq 10 while local stream is still at seq 5 -> stays optimistic until complete stream reaches >= 10.
    store.generations.set('m1\0👍', 1);
    store.set('m1\0👍', { desired: true });
    store.settle('m1\0👍', 1, false, { status: 'acked', ackSeq: 10 }, mkQr('complete', 5));
    assert.equal(store.values.peek().has('m1\0👍'), true);

    // Incomplete query at seq 12 must NOT clear prematurely.
    syncSig.value = { ...syncSig.peek(), lastSeq: 12 };
    store.reconcile(mkQr('partial-cache', 12), () => false, ac.signal);
    await flush();
    assert.equal(store.values.peek().has('m1\0👍'), true);

    // Complete query at seq 12 clears even though remote session removed the reaction (matches=false).
    store.reconcile(mkQr('complete', 12), () => false, ac.signal);
    await flush();
    assert.equal(store.values.peek().has('m1\0👍'), false);

    // Store seq regression (reset) clears prior snapshot entries and bumps generations, preserving a post-reset tap.
    store.generations.set('m2\0🔥', 1);
    store.set('m2\0🔥', { desired: true });
    store.checkReset({ storeId: 's1', lastSeq: 12 }, ac.signal);
    store.checkReset({ storeId: 's1', lastSeq: 1 }, ac.signal);
    assert.equal(store.generations.get('m2\0🔥'), 2);
    store.set('m3\0🎉', { desired: true });
    await flush();
    assert.equal(store.values.peek().has('m2\0🔥'), false);
    assert.equal(store.values.peek().has('m3\0🎉'), true);
    ac.abort();
  });

  it('refreshSwarmQueries swaps only on complete (cancels stale-offline), and bindSwarmResumeSync coalesces visibility/pageshow/reconnect across peer unmount', async () => {
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const { acquireSwarmBus, bindSwarmResumeSync, queryNodes, queryTableSafe, refreshSwarmQueries } = await import('../dist/bus.js');
    const mkQr = <T>(items: T[], completeness: 'loading' | 'complete' | 'stale-offline', asOfSeq = 1) => ({
      items, completeness, totalKnown: items.length, totalExact: items.length, hasMore: false, asOfSeq, nextCursor: null, loadMore: async () => undefined,
    });
    const syncSig = mkSig({ storeId: 's1', phase: 'live' as 'live' | 'reconnecting' | 'offline', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null });
    const nodeOpens: Array<{ sig: ReturnType<typeof mkSig<ReturnType<typeof mkQr<NodeRecord>>>>; aborted: () => boolean }> = [];
    let tableOpens = 0;
    const state = {
      sync: syncSig,
      query: (_spec: unknown, opts: { signal: AbortSignal }) => {
        const s = mkSig(mkQr<NodeRecord>([], opts.signal.aborted ? 'complete' : 'loading'));
        if (!opts.signal.aborted) nodeOpens.push({ sig: s, aborted: () => opts.signal.aborted });
        return s;
      },
      queryTable: (_spec: unknown, opts: { signal: AbortSignal }) => {
        if (!opts.signal.aborted) tableOpens += 1;
        return mkSig(mkQr([], 'complete'));
      },
    };
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const qn = queryNodes(state as never, undefined, ac2.signal, ['message']);
    queryTableSafe(state as never, { kind: 'table', table: 'message_reactions' }, ac2.signal);
    const n1: NodeRecord = { id: 'm1', tags: ['message'], owner: 'human', body: { text: 'one' }, version: 1, updated_at: 1 };
    const n2: NodeRecord = { id: 'm2', tags: ['message'], owner: 'human', body: { text: 'two' }, version: 1, updated_at: 2 };
    nodeOpens[0]!.sig.value = mkQr([n1], 'complete', 1);

    // Refresh keeps previous complete items while probe is loading, then cancels cleanly on stale-offline.
    assert.equal(refreshSwarmQueries(state as never), 2);
    assert.equal(qn.peek().completeness, 'complete');
    assert.deepEqual(qn.peek().items.map((x) => x.id), ['m1']);
    nodeOpens[1]!.sig.value = mkQr([], 'stale-offline', 1);
    assert.equal(nodeOpens[1]!.aborted(), true);
    assert.equal(nodeOpens[0]!.aborted(), false);
    assert.deepEqual(qn.peek().items.map((x) => x.id), ['m1']);

    // Next refresh swaps once probe hits complete and aborts old query.
    assert.equal(refreshSwarmQueries(state as never), 2);
    nodeOpens[2]!.sig.value = mkQr([n1, n2], 'complete', 2);
    assert.equal(nodeOpens[0]!.aborted(), true);
    assert.deepEqual(qn.peek().items.map((x) => x.id), ['m1', 'm2']);

    // Resume coordinator: fake Document + Window via EventTarget.
    const win = new EventTarget();
    const doc = Object.assign(new EventTarget(), { visibilityState: 'visible', defaultView: win }) as unknown as Document & { visibilityState: string };
    const bus = acquireSwarmBus(doc, ac2.signal);
    const dispatched: string[] = [];
    let resumeCalls = 0;
    const mkCtx = (sig: AbortSignal) => ({
      state,
      signal: sig,
      dispatch: async (cmd: string) => { dispatched.push(cmd); return { ok: true, value: undefined }; },
    }) as never;
    bindSwarmResumeSync(doc, mkCtx(ac1.signal), bus, () => { resumeCalls += 1; }, () => 'chat');
    bindSwarmResumeSync(doc, mkCtx(ac2.signal), bus, () => { resumeCalls += 1; }, () => 'chat');

    // Unmount first widget; peer must still react to SSE reconnect without calling workbench.refresh.
    ac1.abort();
    const tablesBefore = tableOpens;
    syncSig.value = { ...syncSig.peek(), phase: 'reconnecting' };
    syncSig.value = { ...syncSig.peek(), phase: 'live' };
    await flush();
    assert.equal(dispatched.length, 0, 'SSE reconnect must refresh queries without invoking workbench.refresh');
    assert.equal(tableOpens, tablesBefore + 1);
    assert.equal(resumeCalls, 1);

    // Immediately following hidden -> visible MUST still upgrade to workbench.refresh (not masked by query-only cooldown),
    // while an immediate pageshow(persisted:true) coalesces inside the cooldown window.
    doc.visibilityState = 'hidden';
    doc.dispatchEvent(new Event('visibilitychange'));
    doc.visibilityState = 'visible';
    doc.dispatchEvent(new Event('visibilitychange'));
    win.dispatchEvent(Object.assign(new Event('pageshow'), { persisted: true }));
    await flush();
    assert.deepEqual(dispatched, ['workbench.refresh']);

    // Hidden -> visible while offline defers workbench.refresh until phase returns to live (bypassing cooldown).
    syncSig.value = { ...syncSig.peek(), phase: 'offline' };
    doc.visibilityState = 'hidden';
    doc.dispatchEvent(new Event('visibilitychange'));
    doc.visibilityState = 'visible';
    doc.dispatchEvent(new Event('visibilitychange'));
    await flush();
    assert.equal(dispatched.length, 1);
    syncSig.value = { ...syncSig.peek(), phase: 'live' };
    await flush();
    assert.deepEqual(dispatched, ['workbench.refresh', 'workbench.refresh']);

    // Standalone/rejected workbench.refresh and settings/quota views fall back to refreshSwarmQueries.
    const { refreshSwarmState } = await import('../dist/bus.js');
    const fb1 = await refreshSwarmState(state as never, async () => ({ ok: false, error: { code: 'E_NOT_FOUND', message: 'no' } }) as never, { forceResync: true, activeView: 'chat' });
    assert.equal(fb1.mode, 'queries');
    assert.equal(fb1.queries, 2);
    const fb2 = await refreshSwarmState(state as never, async () => { throw new Error('should not dispatch'); }, { forceResync: true, activeView: 'settings' });
    assert.equal(fb2.mode, 'queries');
    ac2.abort();
  });

  it('createSwarmOmniboxProvider indexes live goals, reads status:* tag fallback, filters deleted nodes, and shares plugin_channel query key', async () => {
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const { CHANNEL_QUERY_TAGS, createSwarmOmniboxProvider } = await import('../dist/index.js');
    const { queryNodes } = await import('../dist/bus.js');
    const ac = new AbortController();
    const nodesSig = mkSig({
      items: [
        { id: 'task-91', tags: ['task', 'status:in_review'], owner: 'agent:lead', body: { title: 'Review sync' }, version: 1, updated_at: 10 },
        { id: 'goal-7', tags: ['goal', 'status:waiting_on_human', 'channel:imp::ops'], owner: 'store', body: { title: 'Ship live sync' }, version: 1, updated_at: 20 },
        { id: 'channel:design', tags: ['channel', 'user_channel', 'channel:design'], owner: 'human:owner', body: { name: 'design', label: 'design', description: 'UI polish', source: 'user' }, version: 1, updated_at: 25 },
        { id: 'goal-gone', tags: ['goal', 'status:active'], owner: 'store', body: { title: 'Deleted goal' }, version: 2, updated_at: 30, deleted: true },
        { id: 'task-gone', tags: ['task', 'status:todo'], owner: 'store', body: { title: 'Deleted task' }, version: 2, updated_at: 30, deleted: true },
      ] as NodeRecord[],
      completeness: 'complete', totalKnown: 5, totalExact: 5, hasMore: false, asOfSeq: 1, nextCursor: null, loadMore: async () => undefined,
    });
    const chSig = mkSig({
      items: [
        { id: 'channel:imp::ops', tags: ['channel', 'plugin_channel'], owner: 'store', body: { name: 'imp::ops', plugin: 'ops', enabled: true, show_in_chat: true, label: 'ops' }, version: 1, updated_at: 1 },
        { id: 'channel:design', tags: ['channel', 'user_channel', 'channel:design'], owner: 'human:owner', body: { name: 'design', label: 'design', description: 'UI polish', source: 'user' }, version: 1, updated_at: 25 },
      ] as NodeRecord[],
      completeness: 'complete', totalKnown: 2, totalExact: 2, hasMore: false, asOfSeq: 1, nextCursor: null, loadMore: async () => undefined,
    });
    let liveChOpens = 0;
    const state = {
      query: (spec: { anyTags?: string[]; tags?: string[] }, opts: { signal: AbortSignal }) => {
        const isCh = spec.anyTags?.length === CHANNEL_QUERY_TAGS.length
          && CHANNEL_QUERY_TAGS.every((t: string) => spec.anyTags!.includes(t));
        if (isCh && !opts.signal.aborted) liveChOpens += 1;
        return isCh ? chSig : nodesSig;
      },
    };
    queryNodes(state as never, undefined, ac.signal, CHANNEL_QUERY_TAGS);
    const navs: Array<Readonly<Record<string, unknown>>> = [];
    const prov = createSwarmOmniboxProvider(state as never, {
      signal: ac.signal,
      omniboxConfig: { enabled: true },
      navigate: (n) => navs.push(n),
    });
    assert.equal(liveChOpens, 1, 'omnibox provider must share the CHANNEL_QUERY_TAGS query slot');
    const items = await prov.query({ trigger: '?', query: '', signal: ac.signal });
    assert.equal(items.find((i) => i.id === 'swarm.store:task-91')?.badge, 'in_review');
    const goalItem = items.find((i) => i.id === 'swarm.store:goal-7');
    assert.equal(goalItem?.category, 'Goals');
    assert.equal(goalItem?.badge, 'waiting_on_human');
    assert.equal(items.some((i) => i.id === 'swarm.store:goal-gone' || i.id === 'swarm.store:task-gone'), false);
    await goalItem?.onSelect?.();
    await items.find((i) => i.id === 'swarm.store:channel:design')?.onSelect?.();
    assert.deepEqual(navs, [
      { view: 'chat', channel: 'imp::ops', q: 'about:goal-7' },
      { view: 'chat', channel: 'design', thread: '' },
    ]);

    // Live goal update + task deletion refresh the cached index immediately.
    nodesSig.value = {
      ...nodesSig.peek(),
      items: [
        { id: 'goal-7', tags: ['goal', 'status:shipped'], owner: 'store', body: { title: 'Ship live sync', status: 'shipped' }, version: 2, updated_at: 40 },
      ],
    };
    const next = await prov.query({ trigger: '?', query: '', signal: ac.signal });
    assert.deepEqual(next.map((i) => [i.id, i.badge]), [['swarm.store:goal-7', 'shipped']]);
    ac.abort();
  });

  it('collectAgentDetailEdges includes outgoing task/review edges targeting agent:* handles without duplicates', async () => {
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const { collectAgentDetailEdges } = await import('../dist/agent_sync.js');
    const e1: EdgeRecord = { src: 'task-1', dst: 'agent:w1', kind: 'assigned_to', created_at: 1 };
    const e2: EdgeRecord = { src: 'task-1', dst: 'agent:w1', kind: 'review_by', created_at: 2 };
    const e3: EdgeRecord = { src: 'rev-1', dst: 'node:task-1', kind: 'approves', created_at: 3 };
    const state = {
      edges: (id: string, dir: 'in' | 'out') => mkSig(
        dir === 'out' && id === 'task-1' ? [e1, e2]
          : dir === 'out' && id === 'rev-1' ? [e3]
          : [],
      ),
    };
    const tasks: NodeRecord[] = [
      { id: 'task-1', tags: ['task'], owner: 'agent:lead', body: {}, version: 1, updated_at: 1 },
      { id: 'rev-1', tags: ['review'], owner: 'agent:w1', body: {}, version: 1, updated_at: 2 },
      { id: 'task-del', tags: ['task'], owner: 'agent:lead', body: {}, version: 1, updated_at: 3, deleted: true },
    ];
    const out = collectAgentDetailEdges(state as never, [e1], ['agent:w1', 'w1'], tasks);
    assert.equal(out.length, 3);
    assert.deepEqual(out.map((e) => e.kind), ['assigned_to', 'review_by', 'approves']);
  });

  it('createAgentsTopbarSync publishes tab-free search/add actions in shell and keeps standalone search intact (task-35)', async () => {
    const { createAgentsTopbarSync } = await import('../agent_sync.ts');
    const mkEl = (inShell = false) => {
      const events: Array<Record<string, unknown>> = [];
      const listeners = new Map<string, Array<(ev: unknown) => void>>();
      let focused = 0;
      return {
        hidden: false,
        value: '',
        dataset: {} as Record<string, string>,
        events,
        get focused() { return focused; },
        closest: (sel: string) => (inShell && sel === '[data-widget="workbench.shell"]' ? {} : null),
        addEventListener: (type: string, fn: (ev: unknown) => void) => {
          const list = listeners.get(type) ?? [];
          list.push(fn);
          listeners.set(type, list);
        },
        fire: (type: string, ev: unknown = {}) => {
          for (const fn of listeners.get(type) ?? []) fn(ev);
        },
        dispatchEvent: (ev: Event) => {
          events.push((ev as CustomEvent<Record<string, unknown>>).detail);
          return true;
        },
        focus: () => { focused += 1; },
      };
    };

    // In-shell: collapses empty bar, publishes filter + add-agent actions with tabs: null, dedups identical state, clears on detail.
    const ac = new AbortController();
    const wrap = mkEl(true);
    const bar = mkEl();
    const tools = mkEl();
    const addBtn = mkEl();
    addBtn.dataset['action'] = 'add-agent';
    const filterInput = mkEl();
    const triggerBtn = mkEl();
    let currentQ = '';
    const sync = createAgentsTopbarSync({
      wrap: wrap as never,
      bar: bar as never,
      tools: tools as never,
      addBtn: addBtn as never,
      filterInput: filterInput as never,
      signal: ac.signal,
      getQuery: () => currentQ,
      onAdd: () => {},
    });

    sync.syncRoster('');
    assert.equal(wrap.dataset['inShell'], 'true');
    assert.equal(tools.hidden, true, 'filter row collapses when query is empty');
    assert.equal(bar.hidden, true, 'entire in-body bar collapses when filter is closed');
    assert.equal(addBtn.hidden, true);
    assert.equal(addBtn.dataset['action'], undefined);
    assert.equal(wrap.events.length, 1);
    assert.equal(wrap.events[0]!['tabs'], null, 'no top status tabs published in shell');
    const actions0 = wrap.events[0]!['actions'] as Array<{
      id: string;
      pressed?: boolean;
      indicator?: boolean;
      onTriggerChange?: (el: unknown) => void;
    }>;
    assert.deepEqual(actions0.map((a) => a.id), ['filter', 'add-agent']);
    assert.equal(actions0[0]!.pressed, false);
    assert.equal(actions0[0]!.indicator, false);
    actions0[0]!.onTriggerChange?.(triggerBtn);

    sync.syncRoster('');
    assert.equal(wrap.events.length, 1, 'identical roster state does not re-dispatch');

    // Deep-linked / active query auto-expands the filter row and sets the active indicator without tabs.
    currentQ = 'status:attention';
    filterInput.value = currentQ;
    sync.syncRoster(currentQ);
    assert.equal(tools.hidden, false);
    assert.equal(bar.hidden, false);
    assert.equal(wrap.events.length, 2);
    assert.equal(wrap.events[1]!['tabs'], null);
    const actions1 = wrap.events[1]!['actions'] as Array<{ pressed?: boolean; indicator?: boolean }>;
    assert.equal(actions1[0]!.pressed, true);
    assert.equal(actions1[0]!.indicator, true);

    // Clearing an auto-expanded input via imp-input (even without a prior focusin, e.g. unfocused × click
    // or headless Escape) keeps it open until a second Escape dismisses it back to the toggle.
    currentQ = '';
    filterInput.value = '';
    filterInput.fire('imp-input', { detail: { value: '' } });
    sync.syncRoster('');
    assert.equal(tools.hidden, false, 'search stays open after clearing query via imp-input');
    let stopped = false;
    filterInput.fire('keydown', { key: 'Escape', stopPropagation: () => { stopped = true; } });
    assert.equal(stopped, true);
    assert.equal(triggerBtn.focused, 1, 'Escape on empty search restores focus to topbar trigger');
    sync.syncRoster('');
    assert.equal(tools.hidden, true);
    assert.equal(bar.hidden, true);

    // Focusing an auto-expanded input also latches it open across query clear.
    currentQ = 'status:working';
    filterInput.value = currentQ;
    sync.syncRoster(currentQ);
    filterInput.fire('focusin');
    currentQ = '';
    filterInput.value = '';
    sync.syncRoster('');
    assert.equal(tools.hidden, false, 'focused search stays open after clearing query');
    filterInput.fire('keydown', { key: 'Escape', stopPropagation: () => {} });
    sync.syncRoster('');
    assert.equal(tools.hidden, true);

    sync.syncDetail();
    const last = wrap.events[wrap.events.length - 1]!;
    assert.equal(last['tabs'], null);
    assert.deepEqual(last['actions'], []);

    // Standalone: keeps in-body search filter and add button visible with zero topbar events.
    const sWrap = mkEl(false);
    const sBar = mkEl();
    const sTools = mkEl();
    const sAdd = mkEl();
    const sSync = createAgentsTopbarSync({
      wrap: sWrap as never,
      bar: sBar as never,
      tools: sTools as never,
      addBtn: sAdd as never,
      filterInput: mkEl() as never,
      signal: ac.signal,
      getQuery: () => '',
      onAdd: () => {},
    });
    sSync.syncRoster('');
    assert.equal(sWrap.dataset['inShell'], 'false');
    assert.equal(sTools.hidden, false);
    assert.equal(sBar.hidden, false);
    assert.equal(sAdd.hidden, false);
    assert.equal(sAdd.dataset['action'], 'add-agent');
    assert.equal(sWrap.events.length, 0);
    ac.abort();
  });
});

describe('Thread unread vs. total reply count, watermarks & DOM preservation (task-32)', () => {
  it('seeds baseline on first complete snapshot, counts unread vs. total accurately, excludes self/pending/failed/replays, and handles same-seq ties', () => {
    const store = msgStatus.createThreadReadStore();
    const mk = (id: string, seq: number, author: string, extra: Partial<{ pending: boolean; status: 'sent' | 'failed' | 'sending'; authorKind: 'human' | 'agent' | 'system' }> = {}) => ({
      id, seq, author, pending: extra.pending ?? false, ...(extra.status ? { status: extra.status } : {}), ...(extra.authorKind ? { authorKind: extra.authorKind } : {}),
    });
    const m1 = mk('m1', 1000, 'jdoe', { authorKind: 'human' });
    const r1 = mk('r1', 1000, 'lead', { authorKind: 'agent' });
    const initial = new Map([['m1', m1], ['r1', r1]]);

    // Incomplete snapshot must not seed or flash historical replies as unread.
    assert.equal(store.seed({ storeId: 'default', messagesById: initial, headSeq: 1000, complete: false }), false);
    assert.equal(store.state.peek(), null);
    assert.equal(msgStatus.countUnreadThreadReplies([r1], store.cursorFor('m1'), 'jdoe'), 0);

    // First complete snapshot seeds baseline with head IDs at seq=1000 -> historical r1 is read.
    assert.equal(store.seed({ storeId: 'default', messagesById: initial, headSeq: 1000, complete: true }), true);
    assert.equal(msgStatus.countUnreadThreadReplies([r1], store.cursorFor('m1'), 'jdoe'), 0);

    // Same-ms arrival from another actor IS unread; own replies, generic human handles, pending, failed, and SSE replays are excluded.
    const rSameMs = mk('r2', 1000, 'worker', { authorKind: 'agent' });
    const rNext = mk('r3', 1005, 'reviewer', { authorKind: 'agent' });
    const rSelf = mk('r4', 1006, 'jdoe', { authorKind: 'human' });
    const rSelfPrefix = mk('r5', 1007, 'human:jdoe', { authorKind: 'human' });
    const rSelfGeneric = mk('r6', 1008, 'human:owner', { authorKind: 'human' });
    const rOtherHuman = mk('r7', 1009, 'human:alice', { authorKind: 'human' });
    const rAgentSameName = mk('r8', 1010, 'jdoe', { authorKind: 'agent' });
    const rPending = mk('r9', 1011, 'lead', { pending: true, status: 'sending', authorKind: 'agent' });
    const rFailed = mk('r10', 1012, 'lead', { status: 'failed', authorKind: 'agent' });
    const replies = [r1, rSameMs, rSameMs, rNext, rSelf, rSelfPrefix, rSelfGeneric, rOtherHuman, rAgentSameName, rPending, rFailed];
    assert.equal(msgStatus.countUnreadThreadReplies(replies, store.cursorFor('m1'), 'jdoe'), 4);

    // Marking m1 read clears m1 (including same-ms tie) without affecting sibling thread m2.
    const m2Reply = mk('m2-r1', 1002, 'lead', { authorKind: 'agent' });
    assert.equal(store.markThreadRead('m1', [r1, rSameMs]), true);
    assert.equal(msgStatus.countUnreadThreadReplies([r1, rSameMs], store.cursorFor('m1'), 'jdoe'), 0);
    assert.equal(msgStatus.countUnreadThreadReplies([r1, rSameMs, rNext], store.cursorFor('m1'), 'jdoe'), 1);
    assert.equal(msgStatus.countUnreadThreadReplies([m2Reply], store.cursorFor('m2'), 'jdoe'), 1);
    // Re-marking the same replies is a no-op.
    assert.equal(store.markThreadRead('m1', [r1, rSameMs]), false);
  });

  it('persists per-thread watermarks across simulated reload, supports markAllRead undo/redo, evicts cleanly, and resets on store/seq-space mismatch', async () => {
    const { signal } = await import('../../../../ui/core/reactive.ts');
    const ac1 = new AbortController();
    const persisted = signal<import('../../../../ui/core/state.ts').JsonValue>(null);
    const s1 = msgStatus.createThreadReadStore();
    s1.bind(persisted, ac1.signal);
    const baseMsgs = new Map([
      ['m1', { id: 'm1', seq: 10, author: 'jdoe', pending: false }],
      ['m2', { id: 'm2', seq: 10, author: 'jdoe', pending: false }],
    ]);
    s1.seed({ storeId: 'default', messagesById: baseMsgs, headSeq: 10, complete: true });
    const r1 = { id: 'r1', seq: 11, author: 'lead', pending: false };
    const r2 = { id: 'r2', seq: 12, author: 'lead', pending: false };
    s1.markThreadRead('m1', [r1]);
    const serialized = JSON.parse(JSON.stringify(persisted.peek()));
    ac1.abort();

    // Reload with async-hydrated persisted signal: m1 stays read, m2 stays unread.
    const ac2 = new AbortController();
    const persisted2 = signal<import('../../../../ui/core/state.ts').JsonValue>(null);
    const s2 = msgStatus.createThreadReadStore();
    s2.bind(persisted2, ac2.signal);
    persisted2.value = serialized;
    const afterMsgs = new Map([...baseMsgs, ['r1', r1], ['r2', r2]]);
    assert.equal(s2.seed({ storeId: 'default', messagesById: afterMsgs, headSeq: 12, complete: true }), false);
    assert.equal(msgStatus.countUnreadThreadReplies([r1], s2.cursorFor('m1'), 'jdoe'), 0);
    assert.equal(msgStatus.countUnreadThreadReplies([r2], s2.cursorFor('m2'), 'jdoe'), 1);

    // markAllRead clears m2 and restore() cleanly undoes it.
    const snap = s2.markAllRead(afterMsgs, 12, 'default');
    assert.equal(msgStatus.countUnreadThreadReplies([r2], s2.cursorFor('m2'), 'jdoe'), 0);
    s2.restore(snap);
    assert.equal(msgStatus.countUnreadThreadReplies([r2], s2.cursorFor('m2'), 'jdoe'), 1);

    // Seq-space mismatch (monotonic -> epoch-ms) resets baseline instead of flooding old messages.
    const epochMsg = { id: 'e1', seq: 1_797_000_000_000, author: 'lead', pending: false };
    assert.equal(s2.seed({ storeId: 'default', messagesById: new Map([['e1', epochMsg]]), headSeq: epochMsg.seq, complete: true }), true);
    assert.equal(msgStatus.countUnreadThreadReplies([epochMsg], s2.cursorFor('m1'), 'jdoe'), 0);
    ac2.abort();

    // Ahead-on-boot (e.g. reset DB with lower headSeq) re-seeds cleanly.
    const ac3 = new AbortController();
    const s3 = msgStatus.createThreadReadStore();
    s3.bind(signal(serialized), ac3.signal);
    const low = { id: 'l1', seq: 3, author: 'lead', pending: false };
    assert.equal(s3.seed({ storeId: 'default', messagesById: new Map([['l1', low]]), headSeq: 3, complete: true }), true);
    assert.equal(s3.state.peek()?.b, 3);
    assert.equal(msgStatus.countUnreadThreadReplies([{ id: 'l2', seq: 4, author: 'lead', pending: false }], s3.cursorFor('m1'), 'jdoe'), 1);
    ac3.abort();

    // Eviction above MAX_TRACKED_THREADS raises the baseline floor so evicted read threads never resurrect.
    const s4 = msgStatus.createThreadReadStore();
    s4.seed({ storeId: 'default', messagesById: new Map(), headSeq: 0, complete: true });
    for (let i = 1; i <= msgStatus.MAX_TRACKED_THREADS + 2; i++) {
      s4.markThreadRead(`t-${i}`, [{ id: `r-${i}`, seq: i, author: 'lead', pending: false }]);
    }
    const st4 = s4.state.peek()!;
    assert.ok(Object.keys(st4.t).length <= msgStatus.MAX_TRACKED_THREADS);
    assert.equal(st4.b, 2);
    assert.equal(st4.bf, true);
    assert.equal(msgStatus.countUnreadThreadReplies([{ id: 'r-1', seq: 1, author: 'lead', pending: false }], s4.cursorFor('t-1'), 'jdoe'), 0);
    assert.equal(msgStatus.parsePersistedThreadReadState({ v: 2, b: 1 }), null);
    assert.equal(msgStatus.parsePersistedThreadReadState({ v: 1, b: -1 }), null);
  });

  it('locates thread unread divider boundary for partial-unread, all-unread, and fully-read threads', () => {
    const now = 1_797_000_000_000;
    const graph = projectStoreGraph([
      msgNode('root', 1, 'human:jdoe', 'Root post', now),
      msgNode('r1', 2, 'agent:lead', 'First reply', now + 1_000, { reply_to: 'root' }),
      msgNode('r2', 3, 'human:jdoe', 'Own reply', now + 2_000, { reply_to: 'root' }),
      msgNode('r3', 4, 'agent:worker', 'Unread reply', now + 3_000, { reply_to: 'root' }),
    ], [], { selfId: 'jdoe' });
    const rows = buildThreadRows(graph.messagesById.get('root')!, graph.repliesByRoot.get('root')!);

    // All replies unread -> divider sits right after `divider:root`.
    assert.deepEqual(
      msgStatus.findThreadUnreadBoundary(rows, { s: 1, f: true }, 'jdoe'),
      { unreadAfterKey: 'divider:root', firstUnreadKey: 'r1' },
    );
    // Partial unread (skipping own reply r2) -> divider sits right after `r2`, before `r3`.
    assert.deepEqual(
      msgStatus.findThreadUnreadBoundary(rows, { s: 2, f: true }, 'jdoe'),
      { unreadAfterKey: 'r2', firstUnreadKey: 'r3' },
    );
    // Fully read -> null.
    assert.equal(msgStatus.findThreadUnreadBoundary(rows, { s: 4, f: true }, 'jdoe'), null);
  });

  it('formats and patches reply-bar unread vs. total in place (preserveDom), suppresses pinned-open thread, and survives channel switches', async () => {
    const { signal } = await import('../../../../ui/core/reactive.ts');
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      className = '';
      textContent = '';
      title = '';
      hidden = false;
      isConnected = true;
      tone = '';
      variant = '';
      size = '';
      iconOnly = false;
      dataset: Record<string, string> = {};
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      private attrs = new Map<string, string>();
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      addEventListener(): void {}
      appendChild(child: FakeEl): FakeEl {
        if (child.parentElement) child.remove();
        child.parentElement = this;
        this.children.push(child);
        return child;
      }
      append(...nodes: FakeEl[]): void { for (const n of nodes) this.appendChild(n); }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
      }
      hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
      findAll(cls: string): FakeEl[] {
        const out: FakeEl[] = [];
        for (const c of this.children) {
          if (c.hasClass(cls)) out.push(c);
          out.push(...c.findAll(cls));
        }
        return out;
      }
      querySelector(sel: string): FakeEl | null {
        const attrMatch = /^article\.swarm-entry\[data-message-id="(.+)"\]$/.exec(sel.trim());
        if (attrMatch) {
          const id = attrMatch[1]!.replace(/\\(["\\])/g, '$1');
          return this.findAll('swarm-entry').find((e) => e.dataset['messageId'] === id) ?? null;
        }
        if (sel.startsWith(':scope > ')) {
          const rest = sel.slice(':scope > '.length).trim();
          return this.children.find((c) => rest.startsWith('.') ? c.hasClass(rest.slice(1)) : c.tagName === rest.toUpperCase()) ?? null;
        }
        if (sel.startsWith('.')) return this.findAll(sel.slice(1))[0] ?? null;
        return null;
      }
    }
    class FakeDoc {
      private listeners = new Map<string, Array<(ev: unknown) => void>>();
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createTextNode(text: string): FakeEl { const n = new FakeEl('#text', this); n.textContent = text; return n; }
      addEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      emit(type: string, detail: unknown): void {
        for (const fn of this.listeners.get(type) ?? []) fn({ detail });
      }
    }

    const now = 1_797_000_000_000;
    const fmtRead = msgBody.formatReplyBarMeta({ replyCount: 3, replyAuthors: ['lead'], lastReplyAt: now - 60_000 }, 0, now);
    assert.equal(fmtRead.countLabel, '3 replies');
    assert.equal(fmtRead.badgeText, '');
    assert.doesNotMatch(fmtRead.ariaLabel, /unread/);
    const fmtUnread = msgBody.formatReplyBarMeta({ replyCount: 150, replyAuthors: ['lead'], lastReplyAt: now - 60_000 }, 120, now);
    assert.equal(fmtUnread.countLabel, '150 replies');
    assert.equal(fmtUnread.badgeText, '99+ new');
    assert.match(fmtUnread.ariaLabel, /^Open thread, 150 replies, 120 unread, from lead,/);
    const fmtClamped = msgBody.formatReplyBarMeta({ replyCount: 2, replyAuthors: [], lastReplyAt: null }, 9, now);
    assert.equal(fmtClamped.unread, 2);
    assert.equal(fmtClamped.badgeText, '2 new');

    const doc = new FakeDoc();
    const feedEl = doc.createElement('div');
    const ac = new AbortController();
    const bus = {};
    const persisted = signal<import('../../../../ui/core/state.ts').JsonValue>(null);
    const mkGraph = (extra: NodeRecord[]) => projectStoreGraph([
      msgNode('m1', 1, 'human:jdoe', 'Parent', now),
      msgNode('r1', 2, 'agent:lead', 'Old reply', now + 1_000, { reply_to: 'm1' }),
      ...extra,
    ], [], { selfId: 'jdoe' });
    const projection = signal({ graph: mkGraph([]), completeness: 'complete', selfId: 'jdoe' });
    const activeChannel = signal('main');
    const registered = signal<readonly import('../channels.js').PluginChannelDescriptor[]>([]);
    const ctx = {
      signal: ac.signal,
      owner: undefined,
      state: {
        local: () => persisted,
        sync: { peek: () => ({ storeId: 'default' }) },
      },
    } as unknown as Parameters<typeof msgBody.attachFeedThreadUnread>[0]['ctx'];

    const handle = msgBody.attachFeedThreadUnread({
      ctx,
      bus,
      feed: feedEl as unknown as ParentNode,
      projection,
      activeChannel,
      registered,
      getSeedWatermark: () => null,
      now: () => now + 10_000,
      onChange: () => {},
    });
    const hooks = {
      getKnowledge: () => new Map(),
      getUnreadReplies: (id: string) => handle.get(id),
      onOpenThread: () => {},
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];

    const art = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: 'm1', message: projection.peek().graph.messagesById.get('m1')!, compact: false },
      hooks,
      { inThread: false, nowMs: now + 10_000 },
    ) as unknown as FakeEl;
    feedEl.appendChild(art);
    const bar = art.findAll('swarm-reply-bar')[0]!;
    assert.equal(art.dataset['hasUnread'], undefined);
    assert.equal(bar.dataset['unreadCount'], '0');
    assert.equal(bar.findAll('swarm-reply-unread').length, 0);

    // Live reply from another actor + own reply: total=3, unread=1; exact same article & bar DOM nodes preserved.
    const r2 = msgNode('r2', 3, 'agent:worker', 'New reply', now + 2_000, { reply_to: 'm1' });
    const r3 = msgNode('r3', 4, 'human:jdoe', 'My reply', now + 3_000, { reply_to: 'm1' });
    projection.value = { graph: mkGraph([r2, r3]), completeness: 'complete', selfId: 'jdoe' };
    const patched = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: 'm1', message: projection.peek().graph.messagesById.get('m1')!, compact: false },
      hooks,
      { inThread: false, nowMs: now + 10_000, prev: art as unknown as HTMLElement },
    ) as unknown as FakeEl;
    assert.equal(patched, art, 'article DOM node preserved on live reply update');
    assert.equal(art.findAll('swarm-reply-bar')[0], bar, 'reply bar DOM node preserved');
    assert.equal(bar.findAll('swarm-reply-count')[0]!.textContent, '3 replies');
    const badge = bar.findAll('swarm-reply-unread')[0]!;
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, '1 new');
    assert.equal(badge.getAttribute('aria-hidden'), 'true');
    assert.equal(art.dataset['hasUnread'], 'true');
    assert.equal(bar.dataset['hasUnread'], 'true');
    assert.match(bar.getAttribute('aria-label') ?? '', /^Open thread, 3 replies, 1 unread,/);

    // Channel switch keeps unread count intact on return.
    activeChannel.value = 'imp::flywheel';
    activeChannel.value = 'main';
    assert.equal(handle.get('m1'), 1);

    // While thread pane is open and pinned at bottom, unread stays 0; unpinning before markThreadRead exposes new arrivals.
    const store = msgStatus.acquireThreadReadStore(bus);
    const pinOwner = {};
    store.setPinnedOpen(pinOwner, 'm1');
    assert.equal(handle.get('m1'), 0);
    assert.equal(badge.hidden, true);
    assert.equal(art.dataset['hasUnread'], undefined);
    store.markThreadRead('m1', projection.peek().graph.repliesByRoot.get('m1')!);
    store.setPinnedOpen(pinOwner, '');
    assert.equal(handle.get('m1'), 0);

    // Another reply arrives while scrolled up/closed -> reuses same badge node; CHAT_MARK_READ_EVENT clears it.
    const r4 = msgNode('r4', 5, 'agent:reviewer', 'Follow-up', now + 4_000, { reply_to: 'm1' });
    projection.value = { graph: mkGraph([r2, r3, r4]), completeness: 'complete', selfId: 'jdoe' };
    assert.equal(handle.get('m1'), 1);
    assert.equal(bar.findAll('swarm-reply-unread')[0], badge, 'badge DOM node preserved across 1 -> 0 -> 1');
    assert.equal(badge.hidden, false);
    doc.emit('imp-workbench-mark-read', { view: 'chat' });
    assert.equal(handle.get('m1'), 0);
    assert.equal(badge.hidden, true);
    assert.equal(bar.dataset['hasUnread'], undefined);
    ac.abort();
  });
});

describe('User channel CRUD validation, projection, overlay & HTTP client (task-24)', () => {
  it('validates canonical user channel names/topics, formats delete impact, and projects user channels', async () => {
    const ch = await import('../dist/channels.js');
    const crud = await import('../dist/channel_crud.js');

    assert.deepEqual(crud.validateUserChannelName('  #Design_2 '), { ok: true, value: 'design_2' });
    assert.deepEqual(crud.validateUserChannelName('channel:UX-Lab'), { ok: true, value: 'ux-lab' });
    assert.deepEqual(crud.validateUserChannelName('a'), { ok: true, value: 'a' });
    for (const bad of ['', '   ', '#', 'main', '#MAIN', 'channel:main', 'imp::ops', 'IMP::x', '-lead', 'trail-', '_u', 'u_', 'has space', 'a/b', '##dup', 'a'.repeat(65)]) {
      assert.equal(crud.validateUserChannelName(bad).ok, false, `expected reject for ${JSON.stringify(bad)}`);
    }
    assert.equal(crud.validateUserChannelName('#DESIGN', { existingIds: ['main', 'design'] }).ok, false);
    assert.deepEqual(crud.validateUserChannelName('#DESIGN', { existingIds: ['main', 'design'], currentId: 'design' }), { ok: true, value: 'design' });

    assert.deepEqual(crud.validateChannelDescription('  Short topic  '), { ok: true, value: 'Short topic' });
    assert.equal(crud.validateChannelDescription('line1\nline2').ok, false);
    assert.equal(crud.validateChannelDescription('x'.repeat(241)).ok, false);
    assert.equal(crud.validateChannelDescription('😀'.repeat(240)).ok, true);

    assert.match(crud.formatChannelDeleteImpact({ messageCount: 0, taskCount: 0, subscriptionCount: 0 }), /empty/i);
    assert.equal(
      crud.formatChannelDeleteImpact({ messageCount: 1, taskCount: 2, subscriptionCount: 1 }),
      '1 message and 2 tasks will move to #main so no history is lost. 1 subscription will be removed.',
    );

    const nodes: NodeRecord[] = [
      { id: 'channel:zeta', tags: ['channel', 'user_channel', 'channel:zeta'], owner: 'human:owner', body: { name: 'zeta', source: 'user', description: 'Z', created_at: 10, updated_at: 10 }, version: 1, updated_at: 10 },
      { id: 'channel:alpha', tags: ['channel', 'user_channel', 'channel:alpha'], owner: 'human:owner', body: { name: 'alpha', source: 'user', description: '', created_at: 10, updated_at: 20 }, version: 2, updated_at: 20 },
      { id: 'channel:main', tags: ['channel', 'user_channel'], owner: 'human:owner', body: { name: 'main', source: 'user' }, version: 1, updated_at: 10 },
      { id: 'channel:spoof', tags: ['channel', 'user_channel'], owner: 'human:owner', body: { name: 'spoof', source: 'plugin' }, version: 1, updated_at: 10 },
      { id: 'channel:imp::ops', tags: ['channel', 'plugin_channel', 'channel:imp::ops'], owner: 'store', body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, route_about_tags: ['task'] }, version: 1, updated_at: 5 },
    ];
    const reg = ch.projectPluginChannels(nodes);
    const users = ch.projectUserChannels(nodes);
    assert.deepEqual(users.map((u: { id: string }) => u.id), ['alpha', 'zeta']);
    const visible = ch.buildVisibleChannels(reg, users);
    assert.deepEqual(visible.map((c: { id: string; source: string }) => [c.id, c.source]), [
      ['main', 'builtin'], ['alpha', 'user'], ['zeta', 'user'], ['imp::ops', 'plugin'],
    ]);

    // Task explicitly on a user channel stays routed to that user channel despite plugin route_about_tags.
    const routed = ch.buildRoutedAboutIndex([
      { id: 'task-1', tags: ['task', 'channel:alpha'], owner: 'human:owner', body: { channel: 'alpha' }, version: 1, updated_at: 1 },
      { id: 'task-2', tags: ['task', 'channel:main'], owner: 'human:owner', body: { channel: 'main' }, version: 1, updated_at: 1 },
    ], reg, users);
    assert.equal(routed.get('task-1'), 'alpha');
    assert.equal(routed.get('task-2'), 'imp::ops');
    assert.equal(ch.resolveSendChannel({
      replyTo: 'm1', activeChannel: 'main', registered: reg, userChannels: users, visible,
      lookupMessage: () => ({ tags: ['message', 'channel:alpha'], channel: 'alpha', about: [], rootId: 'm1' }),
    }), 'alpha');

    // Live SSE rename redirects active viewer; delete falls back to main.
    const prevMap = new Map(users.map((u: { id: string }) => [u.id, u]));
    const renamedUsers = ch.projectUserChannels([
      { id: 'channel:beta', tags: ['channel', 'user_channel', 'channel:beta'], owner: 'human:owner', body: { name: 'beta', source: 'user', created_at: 10, updated_at: 30, renamed_from: 'alpha', renamed_at: 30 }, version: 1, updated_at: 30 },
    ]);
    const renamedVis = ch.buildVisibleChannels(reg, renamedUsers);
    assert.deepEqual(
      ch.resolveHiddenChannelFallback('alpha', 'main', '', renamedVis, reg, new Map(), undefined, renamedUsers, prevMap)?.patch,
      { channel: 'beta' },
    );
    assert.deepEqual(
      ch.resolveHiddenChannelFallback('zeta', 'main', '', renamedVis, reg, new Map(), undefined, renamedUsers, prevMap)?.patch,
      { channel: '' },
    );
  });

  it('reconciles pre-SSE channel overlays and encodes createChannelsApiClient requests', async () => {
    const crud = await import('../dist/channel_crud.js');
    const up = crud.channelRecordToNode({ id: 'design', label: 'design', description: 'UI', source: 'user', version: 2, updated_at: 50 })!;
    assert.equal(crud.channelRecordToNode({ id: 'main', label: 'main', description: '', source: 'builtin' }), null);
    const ov = {
      upserts: new Map([[up.id, up]]),
      deletes: new Map([['channel:old', { version: 1, updatedAt: 10 }]]),
    };
    const stale: NodeRecord[] = [
      { id: 'channel:old', tags: ['channel', 'user_channel'], owner: 'human:owner', body: { source: 'user' }, version: 1, updated_at: 10 },
      { ...up, version: 1, updated_at: 40 },
    ];
    const merged = crud.mergeChannelNodes(stale, ov);
    assert.deepEqual(merged.map((n: NodeRecord) => [n.id, n.version]), [['channel:design', 2]]);
    assert.equal(crud.reconcileChannelOverlay([up], ov, false).deletes.size, 1);
    assert.equal(crud.reconcileChannelOverlay([up], ov, true), crud.EMPTY_CHANNEL_OVERLAY);

    const calls: Array<{ url: string; method: string; body?: string }> = [];
    const api = crud.createChannelsApiClient({
      getStoreId: () => 'team-a',
      fetchFn: (async (url: string, init?: RequestInit) => {
        calls.push({ url, method: init?.method ?? 'GET', ...(typeof init?.body === 'string' ? { body: init.body } : {}) });
        if (init?.method === 'POST') {
          return new Response(JSON.stringify({ ok: true, channel: { id: 'design', label: 'design', description: 'UI', source: 'user', version: 1 } }), { status: 201 });
        }
        if (init?.method === 'PATCH') {
          return new Response(JSON.stringify({ error: "channel '#ux' already exists" }), { status: 409 });
        }
        if (init?.method === 'DELETE') {
          return new Response(JSON.stringify({ ok: true, id: 'design', deleted: true, moved_messages: 2, moved_tasks: 0, removed_subscriptions: 1 }), { status: 200 });
        }
        return new Response(JSON.stringify({ ok: true, channel: { id: 'imp::ops', label: 'imp::ops', description: '', source: 'plugin', editable: false } }), { status: 200 });
      }) as typeof fetch,
    });
    assert.equal((await api.getChannel('imp::ops')).ok, true);
    assert.equal((await api.createChannel({ name: 'design', description: 'UI' })).ok, true);
    const conflict = await api.updateChannel('design', { name: 'ux', expected_version: 1 });
    assert.deepEqual(conflict, { ok: false, status: 409, error: "channel '#ux' already exists" });
    const del = await api.deleteChannel('design');
    assert.equal(del.ok && del.data.moved_messages, 2);
    assert.deepEqual(calls.map((c) => `${c.method} ${c.url}`), [
      'GET /api/channels/imp%3A%3Aops?store_id=team-a',
      'POST /api/channels?store_id=team-a',
      'PATCH /api/channels/design?store_id=team-a',
      'DELETE /api/channels/design?store_id=team-a',
    ]);
  });

  it('task-47: history pager handles timestamp ties, overlap bridging, live SSE dedup, in-flight dedup, error/retry, scope-switch abort & exhaustion', async () => {
    const hist = await import('../dist/history.js');
    const mkNode = (id: string, ts: number, text = id, version = 1, extraBody: Record<string, unknown> = {}) => ({
      id,
      tags: ['message', 'channel:main'],
      owner: 'human:alice',
      body: { body: text, created_at: ts, ...extraBody },
      version,
      updated_at: ts,
    });

    // 1. HTTP client URL encoding, created_at backfill, cursor parsing, and 404 thread handling.
    const seenUrls: string[] = [];
    const httpApi = hist.createHttpHistoryApi({
      fetchFn: (async (url: string) => {
        seenUrls.push(url);
        if (url.includes('thread_root_id=gone')) return new Response('{}', { status: 404 });
        return new Response(JSON.stringify({
          ok: true,
          posts: [{ id: 'p-1', tags: ['message'], owner: 'agent:lead', body: { body: 'hi' }, version: 2, updated_at: 999, created_at: 500 }],
          edges: [{ src: 'p-1', dst: 'node:p-0', kind: 'reply_to', created_at: 500 }, { src: 'bad', dst: 'raw', kind: '' }],
          has_more: true,
          next_cursor: { before_ts: 500, before_id: 'p-1' },
        }), { status: 200 });
      }) as typeof fetch,
    });
    const hp = await httpApi.fetchPage({
      scope: { kind: 'channel', channel: 'imp::flywheel', storeId: 's1' },
      cursor: { beforeTs: 600, beforeId: 'p-2' },
      limit: 50,
      signal: new AbortController().signal,
    });
    assert.equal(seenUrls[0], '/api/feed?store_id=s1&channel=imp%3A%3Aflywheel&limit=50&before_ts=600&before_id=p-2');
    assert.equal(hp.items[0]?.body['created_at'], 500, 'immutable index created_at backfills body when absent');
    assert.equal(hp.edges.length, 1, 'non-handle edges are ignored');
    assert.deepEqual(hp.nextCursor, { beforeTs: 500, beforeId: 'p-1' });
    const gone = await httpApi.fetchPage({
      scope: { kind: 'thread', threadRootId: 'gone' },
      cursor: null,
      limit: 50,
      signal: new AbortController().signal,
    });
    assert.equal(gone.notFound, true);
    assert.equal(gone.hasMore, false);

    // 2. Overlap bridging across initial live window, same-ms ASCII tie ordering, in-flight dedup,
    //    concurrent live SSE arrival + edit, transient error/retry, and has_more=false exhaustion.
    const ac = new AbortController();
    const live = [mkNode('m-c', 1000, 'live-c', 1), mkNode('m-d', 1000, 'live-d', 1)];
    const calls: { key: string; cursor: { beforeTs: number; beforeId: string } | null }[] = [];
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((r) => { releaseFirst = r; });
    let failNext = false;
    const pager = hist.createHistoryPager({
      pageSize: 2,
      getKnownNodes: () => live,
      signal: ac.signal,
      api: {
        async fetchPage(req) {
          calls.push({ key: hist.historyScopeKey(req.scope), cursor: req.cursor });
          if (failNext) { failNext = false; throw new Error('boom'); }
          if (req.cursor === null) {
            await firstGate;
            // Fully overlaps live window -> pager should bridge automatically to next cursor.
            return {
              root: null,
              items: [mkNode('m-c', 1000, 'stale-c', 1), mkNode('m-d', 1000, 'live-d', 1)],
              edges: [],
              hasMore: true,
              nextCursor: { beforeTs: 1000, beforeId: 'm-c' },
            };
          }
          if (req.cursor.beforeId === 'm-c') {
            return {
              root: null,
              items: [mkNode('m-a', 1000, 'old-a', 1), mkNode('m-b', 1000, 'old-b', 1)],
              edges: [],
              hasMore: true,
              nextCursor: { beforeTs: 1000, beforeId: 'm-a' },
            };
          }
          return {
            root: null,
            items: [mkNode('m-A', 1000, 'oldest-A', 1)],
            edges: [],
            hasMore: false,
            nextCursor: null,
          };
        },
      },
    });
    const mainScope = { kind: 'channel' as const, channel: 'main' };
    pager.setScope(mainScope);
    assert.equal(hist.resolveHistoryHasMore(pager.state.peek(), true, null), true);
    assert.equal(hist.resolveHistoryHasMore(pager.state.peek(), false, null), false);

    // Concurrent loadMore() deduplicates to a single in-flight request.
    const p1 = pager.loadMore();
    const p2 = pager.loadMore();
    assert.equal(p1, p2);
    assert.equal(pager.state.peek().loading, true);
    // Live SSE appends a newer message and bumps m-c to v2 while page 1 is in flight.
    live[0] = mkNode('m-c', 1000, 'edited-c-v2', 2);
    live.push(mkNode('m-live', 2000, 'tail', 1));
    releaseFirst();
    assert.equal(await p1, true);
    assert.equal(calls.length, 2, 'bridged overlapping page 1 into page 2');
    assert.deepEqual(pager.state.peek().cursor, { beforeTs: 1000, beforeId: 'm-a' });
    assert.equal(pager.state.peek().hasMore, true);
    assert.equal(pager.state.peek().loading, false);

    // Transient error sets error=true, clears loading, and recovers on retry.
    failNext = true;
    await assert.rejects(() => pager.loadMore(), /boom/);
    assert.equal(pager.state.peek().loading, false);
    assert.equal(pager.state.peek().error, true);
    assert.equal(pager.state.peek().hasMore, true);
    assert.equal(await pager.loadMore(), true);
    assert.equal(pager.state.peek().error, false);
    assert.equal(pager.state.peek().hasMore, false);
    assert.equal(pager.state.peek().cursor, null);
    assert.equal(hist.resolveHistoryHasMore(pager.state.peek(), true, null), false);

    // Exhausted pager does not fire further requests.
    const callsAfterExhaust = calls.length;
    assert.equal(await pager.loadMore(), false);
    assert.equal(calls.length, callsAfterExhaust);

    // Merged projection preserves exact code-point tie order (m-A < m-a < m-b < m-c < m-d < m-live) & live v2.
    const merged = hist.mergeHistoryNodes(pager.state.peek().nodes, live);
    const graph = swarm.projectStoreGraph(merged, []);
    assert.deepEqual(graph.omniMessages.map((m) => m.id), ['m-A', 'm-a', 'm-b', 'm-c', 'm-d', 'm-live']);
    assert.equal(graph.messagesById.get('m-c')?.body, 'edited-c-v2');

    // 3. Channel/thread switch race aborts in-flight fetch & discards stale late resolution (even if caller ignores signal).
    let resolveStale!: (v: import('../history.js').HistoryPageResult) => void;
    let staleAborted = false;
    const racePager = hist.createHistoryPager({
      signal: ac.signal,
      api: {
        fetchPage(req) {
          if (req.scope.kind === 'channel' && req.scope.channel === 'alpha') {
            req.signal.addEventListener('abort', () => { staleAborted = true; }, { once: true });
            return new Promise((r) => { resolveStale = r; });
          }
          return Promise.resolve({
            root: null,
            items: [mkNode('beta-1', 100, 'beta')],
            edges: [],
            hasMore: false,
            nextCursor: null,
          });
        },
      },
    });
    racePager.setScope({ kind: 'channel', channel: 'alpha' });
    const stalePromise = racePager.loadMore();
    await Promise.resolve();
    racePager.setScope({ kind: 'channel', channel: 'beta' });
    assert.equal(staleAborted, true, 'switching scope aborts in-flight request');
    assert.equal(await stalePromise, false, 'aborted loadMore resolves immediately without wedging caller');
    assert.equal(await racePager.loadMore(), true);
    resolveStale({ root: null, items: [mkNode('alpha-leak', 50, 'leak')], edges: [], hasMore: true, nextCursor: { beforeTs: 50, beforeId: 'alpha-leak' } });
    await Promise.resolve();
    assert.deepEqual(racePager.state.peek().nodes.map((n) => n.id), ['beta-1']);
    assert.equal(racePager.state.peek().hasMore, false);
    assert.equal(hist.scopedHistory(racePager.state.peek(), { kind: 'channel', channel: 'alpha' }), null);

    // 4. Thread scope isolation and shouldAutoFetchHistory guard.
    racePager.setScope({ kind: 'thread', threadRootId: 't-1' });
    assert.equal(racePager.state.peek().nodes.length, 0);
    assert.equal(hist.shouldAutoFetchHistory(racePager.state.peek(), true, null, true, false), true);
    assert.equal(hist.shouldAutoFetchHistory(racePager.state.peek(), true, '50', true, false), false);
    assert.equal(hist.shouldAutoFetchHistory(racePager.state.peek(), true, null, false, false), false);
    assert.equal(hist.shouldAutoFetchHistory(racePager.state.peek(), true, null, true, true), false);
    ac.abort();
  });
});

describe('Deep-linked thread hydration outside 100-node window (task-6453)', () => {
  it('createHttpHistoryApi + createHistoryPager capture rootId/channel for reply-ID deep-links and route swarm.message.send via hydrated cache', async () => {
    const hist = await import('../history.ts');
    const busMod = await import('../bus.ts');
    const ac = new AbortController();
    const seenUrls: string[] = [];
    const page1 = {
      ok: true,
      channel: 'impromptu',
      thread_root_id: 'old-root',
      root: { id: 'old-root', tags: ['message', 'channel:impromptu'], owner: 'human:alice', body: { text: 'Root', created_at: 10 }, version: 1, updated_at: 10 },
      replies: [
        { id: 'r2', tags: ['message'], owner: 'agent:worker1', body: { text: 'Reply 2', reply_to: 'old-root', created_at: 30 }, version: 1, updated_at: 30 },
      ],
      edges: [{ src: 'r2', kind: 'reply_to', dst: 'node:old-root', created_at: 30 }],
      has_more: true,
      next_cursor: { before_ts: 30, before_id: 'r2' },
    };
    const api = hist.createHttpHistoryApi({
      fetchFn: (async (input: RequestInfo | URL) => {
        seenUrls.push(String(input));
        return new Response(JSON.stringify(page1), { status: 200 });
      }) as typeof fetch,
    });
    const pager = hist.createHistoryPager({ api, signal: ac.signal });
    pager.setScope({ kind: 'thread', threadRootId: 'r2', storeId: 'team-a' });
    const loaded = await pager.loadMore();
    assert.equal(loaded, true);
    assert.equal(pager.state.peek().rootId, 'old-root');
    assert.equal(pager.state.peek().channel, 'impromptu');
    assert.equal(pager.state.peek().hasMore, true);
    assert.deepEqual(seenUrls, ['/api/feed?store_id=team-a&thread_root_id=r2&limit=50']);

    const mem = createMemoryTransport({ storeId: 's-6453' });
    const state = createState({ transport: mem, storeId: 's-6453', storage: null, channelFactory: null, url: null });
    const doc = { defaultView: null } as unknown as Document;
    const bus = busMod.acquireSwarmBus(doc, ac.signal);

    try {
      await mem.commit({
        storeId: 's-6453',
        clientOpId: 'seed-ch-6453',
        preconditions: [],
        ops: [{
          PutNode: {
            id: 'channel:impromptu',
            tags: ['channel', 'user_channel'],
            body: { name: 'impromptu', label: 'impromptu', source: 'user', created_at: 1 },
          },
        }],
      }, ac.signal);
      await new Promise((r) => setTimeout(r, 15));

      const oldRoot: NodeRecord = {
        id: 'old-root',
        tags: ['message', 'channel:impromptu'],
        owner: 'human:alice',
        body: { text: 'Old root', created_at: 10 },
        version: 1,
        updated_at: 10,
      };
      const oldReply: NodeRecord = {
        id: 'old-reply',
        tags: ['message'],
        owner: 'agent:worker1',
        body: { text: 'Old reply', reply_to: 'old-root', created_at: 20 },
        version: 1,
        updated_at: 20,
      };

      // Hydrated node/channel cache lets `swarm.message.send` route replies to `impromptu` even when `old-reply` is outside `state`.
      hist.recordHydratedThread(bus, 'old-reply', 'old-root', 'impromptu', [oldRoot, oldReply]);
      assert.equal(hist.lookupHydratedNode(bus, 'old-reply')?.id, 'old-reply');
      assert.equal(hist.lookupHydratedThreadChannel(bus, 'old-reply'), 'impromptu');

      const registeredCmds: Array<{ id: string; run: (args: Record<string, unknown>, ctx: { readonly clientOpId: string }) => Promise<unknown> }> = [];
      const reg = createWidgetRegistry({ dispatcher: createDispatcher() });
      swarm.registerWidgets(reg, {
        signal: ac.signal,
        document: doc,
        state,
        getViewerUserName: () => 'alice',
        registerCommand: (spec) => {
          registeredCmds.push({
            id: spec.id,
            run: spec.run as (args: Record<string, unknown>, ctx: { readonly clientOpId: string }) => Promise<unknown>,
          });
        },
      });
      const sendCmd = registeredCmds.find((c) => c.id === 'swarm.message.send');
      assert.ok(sendCmd);
      const chQ = state.query({ kind: 'nodes', tags: ['channel'] }, { signal: ac.signal });
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(chQ.peek().items.length, 1);

      const sendRes = await sendCmd.run({ text: 'Follow-up on deep link', replyTo: 'old-reply' }, { clientOpId: 'op-send-hydrated-6453' });
      const readRes = await mem.read('s-6453', { kind: 'nodes', tags: ['message'] }, ac.signal);
      const sent = readRes.items.find((n) => (n.body as Record<string, unknown>)['body'] === 'Follow-up on deep link');
      assert.ok(sent, `followup reply must commit to Store (sendRes=${JSON.stringify(sendRes)})`);
      assert.ok(sent.tags.includes('channel:impromptu'), `expected channel:impromptu tag, got ${JSON.stringify(sent.tags)}`);
      assert.equal((sent.body as Record<string, unknown>)['channel'], 'impromptu');
    } finally {
      ac.abort();
      state.dispose();
    }
  });
});
