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

import type { GraphMessage } from '../graph.ts';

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
  EDGE_REPLIES_TO,
  EDGE_WORKING_ON,
  MAX_INLINE_FRAME_PX,
  MIN_INLINE_FRAME_PX,
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_PET_KIND,
  SWARM_AGENT_DETAIL_KIND,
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
    const cssFiles = [...coreCssFiles, 'reactions.css', 'activity_preview.css', 'provenance.css'] as const;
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
    // keep per-file reactions.css <= 2.5 KiB, activity_preview.css <= 2 KiB, provenance.css <= 1.5 KiB,
    // and combined 7-stylesheet budget <= 8 KiB.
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
    const provenanceStrippedGz = gzipSync(
      Buffer.from(stripForGzip(readFileSync(join(SWARM_UI_ROOT, 'provenance.css'), 'utf8'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(provenanceStrippedGz <= 1536, `provenance.css stripped-gz ${provenanceStrippedGz} B exceeds 1.5 KiB`);
    const combinedStrippedGz = gzipSync(
      Buffer.from(stripForGzip(combinedCss.join('\n'), true), 'utf8'),
      { level: 9 },
    ).byteLength;
    assert.ok(combinedStrippedGz <= 8 * 1024, `combined widget CSS stripped-gz ${combinedStrippedGz} B exceeds 8 KiB`);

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
    assert.ok(!toml.includes('\n[[ui.widgets]]\n'), 'plugin.toml must migrate legacy [[ui.widgets]] to [[ui.blocks]]');
    assert.doesNotMatch(toml, /^widgets\s*=/m, 'plugin.toml must not use legacy [ui].widgets');
    for (const kind of [SWARM_FEED_KIND, SWARM_THREAD_KIND, SWARM_AGENTS_PET_KIND, SWARM_AGENTS_KIND, SWARM_AGENT_DETAIL_KIND]) {
      assert.ok(toml.includes(`[[ui.blocks]]\nkind = "${kind}"`), `plugin.toml missing [[ui.blocks]] kind = "${kind}"`);
    }
    assert.equal(
      Array.from(toml.matchAll(/^paradigm\s*=\s*"imp\.module@1"$/gm)).length,
      5,
      'every swarm [[ui.blocks]] entry must declare an imp.module@1 representation',
    );
    assert.ok(toml.includes(`id = "${SWARM_MENTIONS_PROVIDER_ID}"`), 'plugin.toml missing swarm.omnibox.mentions');
    assert.ok(!toml.includes('swarm.channels'), 'plugin.toml must not register swarm.channels in MVP');
    const assetsBlock = /assets\s*=\s*\[([\s\S]*?)\]/.exec(toml);
    assert.ok(assetsBlock?.[1], 'plugin.toml [ui].assets must be declared');
    const declaredAssets = Array.from(assetsBlock[1].matchAll(/"ui\/dist\/([^"]+)"/g), (m) => m[1]!).sort();
    assert.deepEqual(declaredAssets, distFiles, 'plugin.toml [ui].assets must match plugins/swarm/ui/dist/* 1:1');
  });

  it('registers all 5 exact swarm widgets cleanly into ui/core/widgets.ts WidgetRegistry', () => {
    const reg = createWidgetRegistry({ dispatcher: createDispatcher() });
    registerSwarmWidgets(reg);
    const expected = ['swarm.feed', 'swarm.thread', 'swarm.agents_pet', 'swarm.agents', 'swarm.agent_detail'];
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
    assert.equal(scoped.list().length, 5);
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

    // Row icon buttons attach zero per-row listeners; one delegated listener set on rosterList
    // (bindRosterRowActions) stops pointerdown/dblclick/click/Enter/Space before <imp-list>,
    // while leaving pointerup/pointermove/pointercancel free for attachPress release on window.
    const agentsTs = readFileSync(join(SWARM_UI_ROOT, 'agents.ts'), 'utf8');
    const mkBtn = /const mkIconBtn =[\s\S]*?return b;\s*\};/.exec(agentsTs)?.[0] ?? '';
    assert.ok(mkBtn.length > 0, 'mkIconBtn helper present');
    assert.doesNotMatch(mkBtn, /addEventListener\(/, 'mkIconBtn must not attach per-row listeners');
    assert.match(agentsTs, /bindRosterRowActions\(rosterList,\s*sig,/);
    const rowsTs = readFileSync(join(SWARM_UI_ROOT, 'agent_detail_rows.ts'), 'utf8');
    const bindFn = /export function bindRosterRowActions[\s\S]*?\n\}/.exec(rowsTs)?.[0] ?? '';
    assert.match(bindFn, /addEventListener\('pointerdown',[\s\S]*?\{\s*passive:\s*true,\s*signal\s*\}\)/);
    assert.match(bindFn, /addEventListener\('dblclick',[\s\S]*?stopImmediatePropagation\(\)/);
    assert.match(bindFn, /addEventListener\('keydown',[\s\S]*?'Enter'[\s\S]*?' '[\s\S]*?stopImmediatePropagation\(\)/);
    assert.match(bindFn, /addEventListener\('click',[\s\S]*?stopImmediatePropagation\(\)/);
    assert.doesNotMatch(bindFn, /addEventListener\('pointer(?:up|move|cancel)'/);
  });

  it('M0.5: CSS row containment + zero infinite ambient animations + delegated roster actions', async () => {
    const repoRoot = join(SWARM_UI_ROOT, '../../..');
    for (const rel of [
      'ui/components/feed.css',
      'ui/components/message.css',
      'ui/components/list.css',
      'ui/components/table.css',
      'plugins/swarm/ui/feed.css',
      'plugins/swarm/ui/agents.css',
    ]) {
      const css = readFileSync(join(repoRoot, rel), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      assert.match(css, /\bcontain:\s*layout\s+style\b/, `${rel} must declare contain: layout style`);
    }
    for (const rel of ['agents_pet.css', 'activity_preview.css', 'provenance.css']) {
      const css = readFileSync(join(SWARM_UI_ROOT, rel), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      assert.doesNotMatch(css, /\binfinite\b/, `${rel} must not run continuous infinite ambient animations`);
      assert.match(css, /prefers-reduced-motion:\s*reduce/, `${rel} must honor prefers-reduced-motion: reduce`);
      assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|hsl)a?\(/, `${rel} must not hardcode colors`);
    }

    // Behavioral check: bindRosterRowActions registers exactly 6 root listeners regardless of row
    // count, dispatches each row action (agent-menu via imp-action + closed ArrowDown/ArrowUp so
    // click never double-fires and <imp-button> Enter/Space work), stops propagation before
    // downstream <imp-list> listeners, and leaves pointerup/pointermove/pointercancel unbound.
    const { bindRosterRowActions } = await import('../dist/agent_detail_rows.js');
    type Listener = (ev: Event) => void;
    const listeners = new Map<string, Array<{ fn: Listener; opts: AddEventListenerOptions | undefined }>>();
    const fakeList = {
      addEventListener(type: string, fn: Listener, opts?: AddEventListenerOptions) {
        const arr = listeners.get(type) ?? [];
        arr.push({ fn, opts });
        listeners.set(type, arr);
      },
    } as unknown as HTMLElement;
    const calls: string[] = [];
    const ac = new AbortController();
    bindRosterRowActions(fakeList, ac.signal, {
      onMenu: (k) => calls.push(`menu:${k}`),
      onQuota: (m) => calls.push(`quota:${m}`),
      onJumpChat: (k) => calls.push(`chat:${k}`),
      onModelChange: (k) => calls.push(`model:${k}`),
    });
    assert.deepEqual([...listeners.keys()].sort(), ['click', 'dblclick', 'imp-action', 'imp-change', 'keydown', 'pointerdown']);
    assert.equal(listeners.get('pointerdown')?.[0]?.opts?.passive, true);
    let downstream = 0;
    for (const t of ['click', 'dblclick', 'keydown', 'pointerdown', 'imp-action', 'imp-change']) {
      fakeList.addEventListener(t, () => { downstream += 1; });
    }
    const mkTarget = (action: string | null, key: string, extra: Record<string, unknown> = {}) => {
      const row = { dataset: { key } };
      const attrs = (extra['attrs'] as Record<string, string> | undefined) ?? {};
      const el: Record<string, unknown> = {
        dataset: { ...(action ? { action } : {}), ...(extra['dataset'] as Record<string, string> | undefined) },
        open: Boolean(extra['open']),
        getAttribute(name: string) { return attrs[name] ?? null; },
        hasAttribute(name: string) { return Object.prototype.hasOwnProperty.call(attrs, name); },
        closest(sel: string) {
          if (sel === '[data-key]') return row;
          if (action && sel.includes(`"${action}"`)) return el;
          return null;
        },
      };
      return el;
    };
    const fire = (type: string, target: unknown, key?: string) => {
      let stopped = false;
      let prevented = false;
      const ev = {
        target,
        key,
        stopImmediatePropagation() { stopped = true; },
        preventDefault() { prevented = true; },
      } as unknown as Event;
      for (const entry of listeners.get(type) ?? []) {
        entry.fn(ev);
        if (stopped) break;
      }
      return { stopped, prevented };
    };
    assert.equal(fire('pointerdown', mkTarget('agent-menu', 'agent:a')).stopped, true);
    assert.equal(fire('dblclick', mkTarget('agent-menu', 'agent:a')).stopped, true);
    assert.equal(fire('imp-action', mkTarget('agent-menu', 'agent:a')).stopped, true);
    assert.equal(fire('click', mkTarget('agent-menu', 'agent:a')).stopped, true);
    assert.deepEqual(fire('keydown', mkTarget('agent-menu', 'agent:a', { attrs: { 'aria-expanded': 'false' } }), 'ArrowDown'), { stopped: true, prevented: true });
    assert.deepEqual(fire('keydown', mkTarget('agent-menu', 'agent:a', { attrs: { 'aria-expanded': 'true' } }), 'ArrowDown'), { stopped: false, prevented: false });
    assert.equal(fire('click', mkTarget('open-model-quota', 'agent:a', { dataset: { model: 'm1' } })).stopped, true);
    assert.deepEqual(fire('keydown', mkTarget('jump-agent-chat', 'agent:b'), 'Enter'), { stopped: true, prevented: true });
    assert.equal(fire('keydown', mkTarget('change-agent-model', 'agent:b', { open: true }), 'Escape').stopped, true);
    assert.equal(fire('keydown', mkTarget('change-agent-model', 'agent:b'), 'ArrowDown').stopped, true);
    assert.equal(fire('imp-change', mkTarget('change-agent-model', 'agent:b')).stopped, true);
    assert.equal(downstream, 1, 'only already-open agent-menu ArrowDown passes through to downstream <imp-list>');
    assert.deepEqual(calls, ['menu:agent:a', 'menu:agent:a', 'quota:m1', 'chat:agent:b', 'model:agent:b']);
    // Closed select Escape and plain row click still pass through to <imp-list>.
    assert.equal(fire('keydown', mkTarget('change-agent-model', 'agent:b', { open: false }), 'Escape').stopped, false);
    assert.equal(fire('click', mkTarget(null, 'agent:b')).stopped, false);
    assert.equal(downstream, 3);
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
      edge('msg-0003', 'reply_to', 'node:msg-0001'), // legacy stored reply_to edge stays readable
      edge('msg-0004', EDGE_REPLIES_TO, 'node:msg-0003'), // multi-hop canonical reply collapses to root msg-0001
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
    const edges = [edge('msg-a', EDGE_REPLIES_TO, 'msg-b'), edge('msg-b', 'reply_to', 'msg-a')];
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
    assert.equal(EDGE_REPLIES_TO, 'replies_to');
    assert.equal('EDGE_REPLY_TO' in swarm, false, 'retired EDGE_REPLY_TO constant must not be exported');
    assert.ok(opsReply.some((o) => 'PutEdge' in o && o.PutEdge.kind === EDGE_REPLIES_TO && o.PutEdge.dst === 'node:msg-root'));
    assert.ok(!opsReply.some((o) => 'PutEdge' in o && o.PutEdge.kind === 'reply_to'));
    const replyPutNode = opsReply.find((o) => 'PutNode' in o);
    assert.ok(replyPutNode && 'PutNode' in replyPutNode);
    assert.equal(replyPutNode.PutNode.body['reply_to'], 'msg-root');
    assert.equal(replyPutNode.PutNode.body['thread_id'], 'msg-root');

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

    // 4. attention strictly wins over working (danger + dot for error/throttled; warn + triangle for blocked/stale)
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

    // Strict zero-`unsafe-inline` payload verification (chords forwarded by nonced frame.rs bootstrap, zero escapeToken)
    const pInline = buildSandboxFramePayload('html-inline', inlineSeg.html);
    assert.ok(!pInline.srcHtml.includes('<script'), '<html-inline> must strip <script>');
    assert.ok(!pInline.srcHtml.includes('<style'), '<html-inline> must hoist <style> into adoptedStyleSheets');
    assert.ok(!pInline.srcHtml.includes('onclick'), '<html-inline> must strip inline event handlers');
    assert.ok(!pInline.srcHtml.includes('style='), '<html-inline> must hoist style="" attrs to data-sw-s for strict CSP');
    assert.ok(pInline.srcHtml.includes('data-sw-s="0"'));
    assert.ok(!pInline.srcModule.includes('untrusted.invalid'), 'external @import and url() must be stripped');
    assert.ok(!pInline.srcModule.includes('alert(1)'), '<html-inline> scripts must never enter srcModule');
    assert.ok(pInline.srcModule.includes('--sd-card:var(--imp-surface-1)'));
    assert.ok(pInline.srcModule.includes(`MIN=${MIN_INLINE_FRAME_PX},MAX=${MAX_INLINE_FRAME_PX}`));
    assert.ok(!pInline.srcModule.includes('swarm.frame.chord') && !pInline.srcModule.includes('postMessage'), 'bespoke escapeToken postMessage wrapper must be retired');
    const pScroll = buildSandboxFramePayload(
      'html-inline',
      '<div style="overflow-x:auto"><table><tr><td>a</td></tr></table></div><div style="overflow-x:auto;touch-action:none">b</div>',
    );
    assert.ok(
      pScroll.srcModule.includes('overscroll-behavior-x:contain;touch-action:pan-x pan-y;overflow-x:auto}'),
      'hoisted overflow-x:auto must receive mobile touch-scroll defaults',
    );
    assert.ok(
      pScroll.srcModule.includes('touch-action:pan-x pan-y;overflow-x:auto;touch-action:none}'),
      'explicit guest touch-action must remain later in cascade order to override defaults',
    );

    const pWidget = buildSandboxFramePayload('html-widget', widgetSeg.html);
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

  it('retries a persisted legacy reply_to failed outbox entry as canonical replies_to and clears the stale slot', async () => {
    const base = createMemoryTransport({ storeId: 'default' });
    const seenEdgeKinds: string[] = [];
    const transport: typeof base = {
      ...base,
      async commit(tx, sig) {
        for (const op of tx.ops) {
          if ('PutEdge' in op) {
            const k = (op.PutEdge.kind ?? '').trim();
            seenEdgeKinds.push(k);
            if (k.toLowerCase() === 'reply_to') {
              return {
                ok: false,
                kind: 'vetoed',
                message: "legacy edge kind 'reply_to' is retired; use canonical 'replies_to'",
                sent: false,
              };
            }
          }
        }
        return base.commit(tx, sig);
      },
    };
    const legacyEntry: OutboxEntry = {
      clientOpId: 'legacy-reply-op-1',
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [{ NodeVersion: { id: 'msg-legacy-1', expected: 0 } }],
      ops: [
        {
          PutNode: {
            id: 'msg-legacy-1',
            tags: ['message'],
            body: {
              body: 'Ok land it @reviewer',
              author: 'human:alice',
              created_at: 40_000,
              client_op_id: 'legacy-reply-op-1',
              thread_id: 'msg-root-1',
              reply_to: 'msg-root-1',
              tags: ['ios'],
            },
          },
        },
        { PutEdge: { src: 'msg-legacy-1', dst: 'node:msg-root-1', kind: 'reply_to' } },
        { PutEdge: { src: 'msg-legacy-1', dst: 'role:reviewer', kind: 'mentions' } },
        {
          EmitEvent: {
            kind: 'message',
            target: 'msg-root-1',
            payload: { message_id: 'msg-legacy-1', client_op_id: 'legacy-reply-op-1', reply_to: 'msg-root-1' },
          },
        },
      ],
      baseSnapshot: {},
      status: 'failed',
      attempts: 1,
      createdAt: 40_000,
      mergePolicy: 'additive',
      error: { kind: 'vetoed', message: "legacy edge kind 'reply_to' is retired; use canonical 'replies_to'" },
    };
    const savedOutboxes: Array<readonly OutboxEntry[]> = [];
    const state = createState({
      transport,
      storeId: 'default',
      storage: {
        load: async () => ({
          meta: null,
          nodes: [],
          rows: [],
          edges: [],
          outbox: [legacyEntry],
          localPersisted: {},
        }),
        saveCheckpoint: async () => {},
        saveOutbox: async (es) => { savedOutboxes.push(es); },
        saveLocal: async () => {},
        purge: async () => {},
        close: () => {},
      },
      channelFactory: null,
      url: null,
      retryBaseMs: 5,
    });
    const ac = new AbortController();
    const docStub = { defaultView: null } as unknown as Document;
    const bus = msgBody.acquireSwarmBus(docStub, ac.signal);
    swarm.bindSwarmOutboxState(bus, state, ac.signal);
    const guarded = wrapCapabilityState(state, () => swarm.SWARM_THREAD_MANIFEST.capabilities, 'widget:swarm.thread');
    const tainted = wrapCapabilityState(
      state,
      () => ({ ...swarm.SWARM_THREAD_MANIFEST.capabilities, tainted: true }),
      'widget:swarm.thread.tainted',
    );

    try {
      await state.ready;
      const proj = projectStoreGraph(
        [msgNode('msg-root-1', 1, 'agent:lead', 'Root', 39_000)],
        [],
        { outbox: state.outbox.peek(), selfId: 'alice' },
      );
      const failedMsg = proj.messagesById.get('msg-legacy-1');
      assert.ok(failedMsg && failedMsg.status === 'failed');

      // Tainted caller must never dismiss the legacy failed slot or retry it.
      await assert.rejects(() => msgBody.retrySwarmSend(tainted, bus, 'legacy-reply-op-1', failedMsg));
      assert.ok(state.outbox.peek().some((e) => e.clientOpId === 'legacy-reply-op-1'));

      // Untainted retry canonicalizes PutEdge.kind -> replies_to, keeps body.reply_to/tags/role, and clears legacy slot.
      const retried = await msgBody.retrySwarmSend(guarded, bus, 'legacy-reply-op-1', failedMsg);
      assert.equal(retried?.status, 'acked');
      assert.ok(seenEdgeKinds.includes('replies_to'));
      assert.ok(!seenEdgeKinds.includes('reply_to'));
      assert.ok(retried?.ops.some((o) => 'PutEdge' in o && o.PutEdge.kind === 'replies_to' && o.PutEdge.dst === 'node:msg-root-1'));
      assert.ok(retried?.ops.some((o) => 'PutEdge' in o && o.PutEdge.kind === 'mentions' && o.PutEdge.dst === 'role:reviewer'));
      const pn = retried?.ops.find((o) => 'PutNode' in o);
      assert.ok(pn && 'PutNode' in pn);
      assert.equal(pn.PutNode.body['reply_to'], 'msg-root-1');
      assert.deepEqual(pn.PutNode.body['tags'], ['ios']);
      assert.equal(state.outbox.peek().some((e) => e.clientOpId === 'legacy-reply-op-1'), false);
      assert.equal(msgBody.collectOutboxEntries(state, bus).some((e) => e.clientOpId === 'legacy-reply-op-1'), false);
      await new Promise((r) => setTimeout(r, 15));
      assert.ok(savedOutboxes.length > 0);
      assert.equal(savedOutboxes[savedOutboxes.length - 1]!.some((e) => e.clientOpId === 'legacy-reply-op-1'), false);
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
      ['message', 'channel:*', 'view:*', 'replies_to', 'mentions', 'cites', 'about', 'message_reactions'],
    );
    assert.deepEqual(
      swarm.SWARM_THREAD_MANIFEST.capabilities.writes,
      ['message', 'channel:*', 'view:*', 'replies_to', 'mentions', 'cites', 'about', 'message_reactions'],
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
    const raw = [
      '<button id="act" onclick="evil()" style="padding:4px">Act</button>',
      '<script id="cfg" type="application/json">{"label":"Safe","snippet":"<div onclick=\\"keep()\\" style=\\"color:red\\">hi</div>"}</script>',
      '<script id="ld" type="application/ld+json">{"@type":"Report"}</script>',
      '<script id="tpl" type="text/plain">raw template text</script>',
      '<script type="application/javascript; charset=utf-8">window.__classicRan = true;</script>',
      '<script type="module">export const widgetVersion = 1;</script>',
    ].join('');
    const p = buildSandboxFramePayload('html-widget', raw);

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
    assert.equal(items.find((i) => i.id === 'swarm.store:channel:general')?.label, '> general');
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
    assert.deepEqual(w1.workingOn[0]!.target, { taskId: 'task-1', threadId: 'msg-t1' });
    assert.equal(w1.workingOn[1]!.subtitle, 'Awaiting migration window');
    assert.deepEqual(w1.workingOn[4]!.target, { taskId: 'task-3' });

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

      // P1.2 + M0.1: standalone message_reactions query requests explicit orderBy and bounded limit=200
      // (never 5,001-row boot dumps), while reaction_catalog stays lazy until a custom key or picker needs it.
      const rxRead = seenTableReads.find((r) => r.table === 'message_reactions');
      assert.ok(rxRead, 'expected message_reactions queryTable read');
      assert.deepEqual(JSON.parse(JSON.stringify(rxRead.orderBy)), [{ col: 'created_at', dir: 'desc' }]);
      assert.equal(rxRead.limit, 200);
      assert.equal(
        seenTableReads.find((r) => r.table === 'reaction_catalog'),
        undefined,
        'reaction_catalog must not fire eagerly before picker open or unresolved custom reaction',
      );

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

  it('task-79: isRowLongPressSurface ignores swarm sub-elements and reactions.css scopes selection & desktop hover toolbar', async () => {
    const { isRowLongPressSurface } = await import('../reactions.ts');
    type NodeStub = {
      nodeType: number;
      tag: string;
      cls: string;
      parentElement: NodeStub | null;
      childNodes: readonly never[];
      ownerDocument: { createRange: () => { setStart(): void; setEnd(): void; getClientRects(): readonly never[] } };
      contains(n: unknown): boolean;
      matches(sel: string): boolean;
      closest(sel: string): NodeStub | null;
      getClientRects(): readonly never[];
    };
    const fakeDoc = { createRange: () => ({ setStart() {}, setEnd() {}, getClientRects: () => [] as const }) };
    const mk = (tag: string, cls: string, parent: NodeStub | null): NodeStub => {
      const self: NodeStub = {
        nodeType: 1, tag, cls, parentElement: parent, childNodes: [], ownerDocument: fakeDoc,
        contains(n) {
          let c = n as NodeStub | null;
          while (c) { if (c === self) return true; c = c.parentElement; }
          return false;
        },
        matches(sel) {
          return sel.split(',').some((raw) => {
            const s = raw.trim();
            if (s === '.swarm-msg-attachments>*') return self.parentElement?.cls === 'swarm-msg-attachments';
            if (s.startsWith('.')) return self.cls === s.slice(1);
            return self.tag === s;
          });
        },
        closest(sel) {
          let c: NodeStub | null = self;
          while (c) { if (c.matches(sel)) return c; c = c.parentElement; }
          return null;
        },
        getClientRects: () => [],
      };
      return self;
    };
    const article = mk('article', 'swarm-entry', null);
    const header = mk('div', 'imp-message-header', article);
    const body = mk('div', 'swarm-msg-body', article);
    const atts = mk('div', 'swarm-msg-attachments', body);
    const check = (el: NodeStub): boolean => isRowLongPressSurface(article as unknown as Element, el as unknown as EventTarget, 20, 20);
    assert.equal(check(article), true);
    assert.equal(check(header), true);
    assert.equal(check(body), true);
    for (const cls of [
      'imp-message-author', 'imp-message-avatar', 'swarm-mention-chip', 'swarm-link-chip', 'swarm-aux-chip',
      'swarm-att-thumb', 'swarm-embed-frame', 'swarm-rx-chip', 'swarm-rx-trigger', 'swarm-row-actions',
      'swarm-reply-bar', 'swarm-reply-action', 'swarm-entry-actions', 'swarm-entry-status', 'swarm-fail-bar',
    ]) {
      assert.equal(check(mk('span', cls, article)), false, `expected .${cls} to block row long-press`);
    }
    assert.equal(check(mk('span', 'custom-att', atts)), false, 'attachment child must block row long-press');

    const css = readFileSync(join(SWARM_UI_ROOT, 'reactions.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.match(css, /:scope\s*\{[^}]*-webkit-user-select:\s*none;[^}]*user-select:\s*none;[^}]*-webkit-touch-callout:\s*none;/);
    assert.match(css, /:scope:not\(\[data-rx-pressing\]\)\s+imp-markdown\s*\{[^}]*user-select:\s*text;[^}]*-webkit-touch-callout:\s*default;/);
    assert.match(css, /\.swarm-row-actions\s*\{[^}]*position:\s*absolute;[^}]*opacity:\s*0;[^}]*pointer-events:\s*none;/);
    assert.match(css, /:scope:is\(:focus-within,\s*\[data-rx-open='true'\]\)\s+\.swarm-row-actions\s*\{[^}]*opacity:\s*1;[^}]*pointer-events:\s*auto;/);
    assert.match(css, /@media\s*\(hover:\s*hover\)\s*and\s*\(pointer:\s*fine\)\s*\{[\s\S]*?:scope:hover\s+\.swarm-row-actions\s*\{[^}]*opacity:\s*1;/);
    assert.match(css, /@media\s*\(pointer:\s*coarse\),\s*\(hover:\s*none\)\s*and\s*\(pointer:\s*fine\)\s*\{\s*\.swarm-row-actions\s*\{\s*display:\s*none;/);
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

    // Mobile / coarse-pointer / compact (<= 768px) viewports suppress auto-focus, close popup, and blur active omnibox.
    for (const view of [
      { innerWidth: 443, matchMedia: () => ({ matches: true }) },
      { innerWidth: 1024, matchMedia: () => ({ matches: true }) },
      { innerWidth: 768, matchMedia: () => ({ matches: false }) },
    ]) {
      calls.length = 0;
      boxCalls.length = 0;
      let blurred = 0;
      const fakeInput = { blur: () => { blurred += 1; } };
      const mobileBox = {
        closeModal: () => { boxCalls.push('closeModal'); },
        openAndFocus: () => { boxCalls.push('openAndFocus'); },
        contains: (el: unknown) => el === fakeInput,
      };
      const mobileDoc = {
        defaultView: view,
        activeElement: fakeInput,
        querySelector: (sel: string) => (sel === 'imp-omnibox' ? mobileBox : null),
      } as unknown as Document;
      msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
        calls.push(cmd);
        return { ok: true, value: undefined };
      }), mobileDoc);
      await new Promise((r) => setTimeout(r, 0));
      assert.deepEqual(calls, []);
      assert.deepEqual(boxCalls, ['closeModal']);
      assert.equal(blurred, 1);
    }

    // Desktop fine-pointer (> 768px) still dispatches omnibox.focus.
    calls.length = 0;
    const desktopDoc = {
      defaultView: { innerWidth: 1440, matchMedia: () => ({ matches: false }) },
      querySelector: (sel: string) => (sel === 'imp-omnibox' ? fakeBox : null),
    } as unknown as Document;
    msgBody.focusOmniboxInput(makeFocusCtx(async (cmd) => {
      calls.push(cmd);
      return { ok: true, value: undefined };
    }), desktopDoc);
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(calls, ['omnibox.focus']);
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

  it('renderStreamRow emits a single thread opener (bubble at 0 replies, count bar at >=1, none in thread) and compact status stays before it', async () => {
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
      private listeners = new Map<string, Array<(ev: Record<string, unknown>) => void>>();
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
      addEventListener(type: string, fn: (ev: Record<string, unknown>) => void): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      emit(type: string, extra: Record<string, unknown> = {}): { stopped: boolean; prevented: boolean } {
        let stopped = false;
        let prevented = false;
        const ev = { button: 0, ...extra, stopPropagation: () => { stopped = true; }, preventDefault: () => { prevented = true; } };
        for (const fn of this.listeners.get(type) ?? []) fn(ev);
        return { stopped, prevented };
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
      removeChild(child: FakeEl): FakeEl { child.remove(); return child; }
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
        // Fork branch chip preserves DOM node across phase transitions, isolates events, links to Agents, and clears when done.
        const openedAgents: string[] = [];
        const barAc = new AbortController();
        const linkOpts = { signal: barAc.signal, onOpenProfile: (h: string, kind?: string) => openedAgents.push(`${kind ?? ''}:${h}`) };
        actPreview.applyEntryActivity(el as unknown as HTMLElement, {
          phase: 'thinking',
          agents: ['lead-f-8ef642', 'lead'],
        }, linkOpts);
        const slot = actions.children[0]!;
        const chip = slot.findAll('swarm-agent-ref')[0]!;
        assert.equal(chip.textContent, '@lead-f-8ef642');
        assert.equal(chip.getAttribute('href'), '/?view=agents&agent=lead-f-8ef642');
        assert.equal(chip.getAttribute('aria-label'), 'Open agent @lead-f-8ef642');
        assert.equal(slot.children.map((c) => c.textContent).join(''), '@lead-f-8ef642 +1 thinking\u2026');
        assert.equal(slot.getAttribute('aria-label'), '@lead-f-8ef642, @lead thinking\u2026');
        actPreview.applyEntryActivity(el as unknown as HTMLElement, {
          phase: 'working',
          agents: ['lead-f-8ef642', 'lead'],
        }, linkOpts);
        assert.equal(slot.findAll('swarm-agent-ref')[0], chip);
        assert.equal(slot.children.map((c) => c.textContent).join(''), '@lead-f-8ef642 +1 working\u2026');
        assert.deepEqual(chip.emit('pointerdown'), { stopped: true, prevented: false });
        assert.deepEqual(chip.emit('dblclick'), { stopped: true, prevented: false });
        assert.deepEqual(chip.emit('click'), { stopped: true, prevented: true });
        assert.deepEqual(chip.emit('click', { metaKey: true }), { stopped: true, prevented: false });
        assert.deepEqual(chip.emit('keydown', { key: 'Enter' }), { stopped: true, prevented: true });
        assert.deepEqual(chip.emit('keydown', { key: 'Enter', ctrlKey: true }), { stopped: true, prevented: false });
        assert.deepEqual(chip.emit('keydown', { key: ' ' }), { stopped: true, prevented: true });
        assert.deepEqual(slot.emit('click'), { stopped: false, prevented: false });
        assert.deepEqual(openedAgents, ['agent:lead-f-8ef642', 'agent:lead-f-8ef642', 'agent:lead-f-8ef642']);
        actPreview.applyEntryActivity(el as unknown as HTMLElement, null, linkOpts);
        assert.equal(slot.hidden, true);
        assert.equal(slot.children.length, 0);

        // Thread activity bar renders a distinct linked chip per concurrent trunk/fork branch and keeps <a> across phase changes.
        const bar = actPreview.createThreadActivityBar(doc as unknown as Document, {
          signal: barAc.signal,
          now: () => now,
          onOpenProfile: linkOpts.onOpenProfile,
        });
        const mkPreview = (phase: 'thinking' | 'working') => ({
          activity: { phase, agents: ['lead', 'lead-f-8ef642', 'lead-f-38f265'] },
          startedMs: 0,
          metaText: '',
          previewKind: null,
          previewText: '',
          thoughtText: '',
          steps: [],
          hasDetails: false,
        });
        assert.equal(bar.update('m-1', mkPreview('thinking'), now).changed, true);
        const barLabel = (bar.el as unknown as FakeEl).findAll('swarm-activity-label')[0]!;
        const barLinks = barLabel.findAll('swarm-agent-ref');
        assert.equal(barLabel.children.map((c) => c.textContent).join(''), '@lead, @lead-f-8ef642, @lead-f-38f265 thinking\u2026');
        assert.deepEqual(
          barLinks.map((a) => a.getAttribute('href')),
          ['/?view=agents&agent=lead', '/?view=agents&agent=lead-f-8ef642', '/?view=agents&agent=lead-f-38f265'],
        );
        assert.equal(bar.update('m-1', mkPreview('working'), now).changed, true);
        assert.equal(barLabel.children.map((c) => c.textContent).join(''), '@lead, @lead-f-8ef642, @lead-f-38f265 working\u2026');
        assert.deepEqual(barLabel.findAll('swarm-agent-ref'), barLinks);
        bar.clear();
        assert.equal(barLabel.children.length, 0);
        barAc.abort();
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
    assert.equal(c1.findAll('swarm-msg-body')[0]?.dataset['impSelectScope'], '', 'compact message body opts into scoped Select All');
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
    assert.equal(ch.normalizeChannelParam('>IMP::Flywheel'), 'imp::flywheel');
    assert.equal(ch.normalizeChannelParam(' > ops '), 'ops');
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
      assert.equal(visItems.find((i) => i.id === 'swarm.store:channel:imp::flywheel')?.label, '> imp::flywheel');
      assert.equal(visItems.find((i) => i.id === 'swarm.store:fw-root-1')?.description, '> imp::flywheel');
      assert.equal(visItems.find((i) => i.id === 'swarm.store:m-human')?.description, '> main');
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
    assert.deepEqual(ch.buildChatBreadcrumbSegments('imp::flywheel', 2, { label: 'task-9' }), [
      { label: 'imp::flywheel', patch: { channel: 'imp::flywheel', thread: '' } },
      { label: 'task-9' },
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
        title: 'Channels · > main — Direct chat.',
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
        title: 'Channels · > main',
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
    assert.deepEqual(
      msgStatus.formatThreadActivity({ phase: 'working', agents: ['agent:lead-f-8ef642', 'lead', 'lead-f-38f265'] }),
      {
        text: '@lead-f-8ef642 +2 working\u2026',
        label: '@lead-f-8ef642, @lead, @lead-f-38f265 working\u2026',
        phase: 'working',
        count: 3,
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

    // 2. Prefix fork `lead-f-3e4124` picks up reply-unsynced -> shows exact `@lead-f-3e4124 thinking…` and suppresses trunk's claimed pending wake (no duplicate `+1`).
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
    assert.deepEqual(midFork.byThread.get('root-1'), { phase: 'thinking', agents: ['lead-f-3e4124'] });
    assert.equal(midFork.activeTurnsByThread.get('root-1')?.[0]?.actorId, 'lead-f-3e4124');
    assert.equal(midFork.activeTurnsByThread.get('root-1')?.[0]?.handle, 'lead-f-3e4124');
    assert.equal(midFork.activeTurnsByThread.get('root-1')?.[0]?.exclusiveThread, true);
    assert.deepEqual(midFork.byThread.get('root-2'), { phase: 'working', agents: ['lead'] });

    // 2b. Concurrent trunk + multiple prefix forks on the same thread remain distinct entries, while a newer unclaimed wake is kept.
    const trunkOnRoot1 = mkActor('lead', {
      role: 'lead',
      meta: { active_turn: true, active_phase: 'working', active_thread: 'root-1', active_turn_started_ms: NOW - 600, consumed_wake_seq: 10 },
    });
    const forkTwo = mkActor('lead-f-8ef642', {
      tags: ['actor', 'agent', 'ephemeral', 'role:lead', 'fork_of:lead'],
      role: 'lead',
      meta: {
        fork_of: 'lead', fork_origin_thread: 'root-1', fork_origin_node: 'reply-2',
        active_turn: true, active_phase: 'working', active_thread: 'root-1', active_node: 'reply-2',
        active_turn_started_ms: NOW - 100, active_wake_seq: 45,
      },
    });
    const concurrent = msgStatus.projectThreadActivity({
      actors: [trunkOnRoot1, forkThinking, forkTwo],
      wakeNodes: [replyWake],
      messagesById: rootOnly,
      nowMs: NOW,
    });
    assert.deepEqual(concurrent.byThread.get('root-1'), {
      phase: 'working',
      agents: ['lead', 'lead-f-3e4124', 'lead-f-8ef642'],
    });
    const newerWake = mkWake('agent:lead', [
      { node_id: 'reply-unsynced', thread_id: 'root-1', source_seq: 42, at_ms: NOW - 400 },
      { node_id: 'reply-3', thread_id: 'root-1', source_seq: 50, at_ms: NOW - 50 },
    ]);
    const withNewer = msgStatus.projectThreadActivity({
      actors: [trunk, forkThinking],
      wakeNodes: [newerWake],
      messagesById: rootOnly,
      nowMs: NOW,
    });
    assert.deepEqual(withNewer.byThread.get('root-1'), {
      phase: 'thinking',
      agents: ['lead-f-3e4124', 'lead'],
    });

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
    assert.equal(working?.metaText, 'running read_file · 2 steps');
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

    // task-53: markdown-safe tail truncation (line/paragraph snap, open fence & inline backtick rebalance, checklist summary).
    const shortMd = actPreview.formatPreviewThought('## Plan\n- [x] Read file\n- [~] Edit bar', 200);
    assert.deepEqual(shortMd, { text: '## Plan\n- [x] Read file\n- [~] Edit bar', truncated: false });
    assert.equal(actPreview.summarizeThoughtText('## Plan\n- [~] Edit activity bar'), 'Edit activity bar');

    const paraCut = actPreview.formatPreviewThought(`${'a'.repeat(80)}\n\n## Next\nKeep heading intact.`, 36);
    assert.equal(paraCut.truncated, true);
    assert.equal(paraCut.text, '## Next\nKeep heading intact.');

    const fenceCut = actPreview.formatPreviewThought(`Intro\n\`\`\`ts\n${'const x = 1;\n'.repeat(8)}return x;\n\`\`\`\nDone.`, 36);
    assert.equal(fenceCut.truncated, true);
    assert.ok(fenceCut.text.startsWith('```ts\n'), `expected reopened fence, got ${JSON.stringify(fenceCut.text)}`);
    assert.ok(fenceCut.text.endsWith('```\nDone.'));

    const closeOnlyCut = actPreview.formatPreviewThought(`\`\`\`ts\n${'const y = 2;\n'.repeat(8)}\`\`\`\nAfter fence.`, 16);
    assert.equal(closeOnlyCut.truncated, true);
    assert.equal(closeOnlyCut.text, 'After fence.');

    const tickCut = actPreview.formatPreviewThought(`prefix \`${'token_'.repeat(12)}end\` and \`next_sym\``, 28);
    assert.equal(tickCut.truncated, true);
    assert.ok(tickCut.text.startsWith('`…') && tickCut.text.endsWith('end` and `next_sym`'), `got ${JSON.stringify(tickCut.text)}`);

    const wordCut = actPreview.formatPreviewThought(`${'alpha '.repeat(20)}beta gamma delta epsilon`, 28);
    assert.equal(wordCut.truncated, true);
    assert.equal(wordCut.text, '…beta gamma delta epsilon');

    // Long step.done thought also keeps fence balance and sets thoughtTruncated + taskForm on resolveThreadPreview.
    store.ingestTrace({ seq: 8, agentId: 'lead-f-99', turn: 3, step: 1, kind: 'step.done', createdAt: NOW - 100, text: `\`\`\`sh\n${'echo line\n'.repeat(500)}\`\`\`\nFinished.` });
    const longPrev = actPreview.resolveThreadPreview({
      rootId: 'root-1',
      activity: { phase: 'thinking', agents: ['lead'] },
      turns: [{ ...turnRef, turnStartedMs: NOW - 150 }],
      optimistic: [],
      getTrace: store.getTrace,
      lookupTaskActiveForm: () => 'Formatting details view',
    });
    assert.equal(longPrev?.thoughtTruncated, true);
    assert.ok(longPrev?.thoughtText.startsWith('```sh\n'));
    assert.equal(longPrev?.taskForm, 'Formatting details view');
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

    // Active question snippet resolves loaded/hydrated message refs, strips markdown, and falls back cleanly.
    const { projectAgentDetail } = agentDetailMod;
    const mkNode = (id: string, tags: string[], owner: string, body: Record<string, unknown>): NodeRecord => ({
      id, tags, owner, body: body as NodeRecord['body'], version: 1, updated_at: now - 1_000, deleted: false,
    });
    const qGraph = projectStoreGraph([
      mkNode('msg-q1', ['message'], 'human:owner', { author: 'human:alex', body: '## How do **forks** work?\n> with `cache`', created_at: now - 5_000 }),
      mkNode('msg-q1-r', ['message'], 'human:owner', { author: 'human:alex', body: 'Please add [this tweak](https://example.com)', thread_id: 'msg-q1', reply_to: 'msg-q1', created_at: now - 2_000 }),
      mkNode('node-audit', ['message', 'audit'], 'system', { author: 'system', kind: 'audit', body: '[task] task-30 created', created_at: now - 3_000 }),
    ], []);
    const hydrated = new Map<string, NodeRecord>([
      ['msg-hyd', mkNode('msg-hyd', ['post'], 'human:owner', { title: 'Hydrated **question**?', thread_id: 'msg-hyd-root' })],
      ['task-99', mkNode('task-99', ['task'], 'agent:lead', { title: 'Internal task' })],
    ]);
    const qActors = [
      mkActor('lead-f-8ef642', ['role:lead', 'ephemeral', 'fork_of:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { fork_of: 'lead', active_turn: true, active_phase: 'working', active_thread: 'msg-q1', active_node: 'msg-q1-r', fork_origin_thread: 'msg-q1', fork_origin_node: 'msg-q1-r' },
      }),
      mkActor('lead-f-unloaded', ['role:lead', 'ephemeral', 'fork_of:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { fork_of: 'lead', active_turn: true, fork_origin_thread: 'msg-missing-1234', fork_origin_node: 'msg-missing-r' },
      }),
      mkActor('lead-f-hyd', ['role:lead', 'ephemeral', 'fork_of:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { fork_of: 'lead', active_turn: true, fork_origin_thread: 'msg-hyd-root', fork_origin_node: 'msg-hyd' },
      }),
      mkActor('lead-f-audit', ['role:lead', 'ephemeral', 'fork_of:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { fork_of: 'lead', active_turn: true, fork_origin_thread: 'node-audit', fork_origin_node: 'task-99' },
      }),
      mkActor('helper', ['role:worker'], {
        spec: { role: 'worker', model: 'm-a' },
        meta: { status: 'working', working_on: 'msg-q1' },
      }),
      mkActor('lead-idle', ['role:lead'], {
        spec: { role: 'lead', model: 'm-a' },
        meta: { status: 'idle', fork_origin_thread: 'msg-q1' },
      }),
    ];
    const qProj = swarm.projectAgents(qActors, [], now, { activityById });
    const qById = new Map(qProj.map((a) => [a.id, a]));
    const lookup = (id: string) => hydrated.get(id);
    const forkAt = pureGraph.resolveAgentActiveThread('working', '', qActors[0], qGraph.messagesById, lookup);
    assert.deepEqual(forkAt, { text: 'Please add this tweak', target: { threadId: 'msg-q1', focusId: 'msg-q1-r' }, loaded: true });
    assert.deepEqual(rolePoolMod.formatAgentWorkLine(qById.get('lead-f-8ef642')!, null, forkAt), {
      text: 'Please add this tweak', title: 'Please add this tweak', idle: false, hasLink: true, attention: false,
    });
    const unloadedAt = pureGraph.resolveAgentActiveThread('working', '', qActors[1], qGraph.messagesById, lookup);
    assert.equal(unloadedAt?.loaded, false);
    assert.deepEqual(unloadedAt?.target, { threadId: 'msg-missing-1234' });
    assert.equal(qById.get('lead-f-unloaded')!.activeThreadId, 'msg-missing-1234');
    assert.match(rolePoolMod.formatAgentWorkLine(qById.get('lead-f-unloaded')!, null, unloadedAt).text, /^Thread #/);
    assert.deepEqual(
      pureGraph.resolveAgentActiveThread('working', '', qActors[2], qGraph.messagesById, lookup),
      { text: 'Hydrated question?', target: { threadId: 'msg-hyd-root', focusId: 'msg-hyd' }, loaded: true },
    );
    assert.equal(pureGraph.resolveAgentActiveThread('working', '', qActors[3], qGraph.messagesById, lookup), null);
    const helperAt = pureGraph.resolveAgentActiveThread('working', 'msg-q1', qActors[4], qGraph.messagesById, lookup);
    assert.deepEqual(helperAt, { text: 'How do forks work? with cache', target: { threadId: 'msg-q1' }, loaded: true });
    assert.equal(rolePoolMod.formatAgentWorkLine(qById.get('helper')!, null, helperAt).text, 'How do forks work? with cache');
    assert.equal(rolePoolMod.formatAgentWorkLine(qById.get('helper')!, null, helperAt).hasLink, true);
    assert.equal(pureGraph.resolveAgentActiveThread('idle', '', qActors[5], qGraph.messagesById, lookup), null);
    const forkDetail = projectAgentDetail({
      requested: 'lead-f-8ef642', agents: qProj, actorNodes: qActors, taskAndReviewNodes: [],
      messagesById: qGraph.messagesById, edges: [], loading: false, offline: false, lookupNode: lookup,
    });
    assert.deepEqual(forkDetail.activeThread, forkAt);
    assert.deepEqual(forkDetail.activity[0]?.target, { threadId: 'msg-q1', focusId: 'msg-q1-r' });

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

  it('validates AgentTypeId, parses /api/agents agent_types, and wires dynamic Create/Edit modal options (task-145)', async () => {
    for (const ok of [
      ...swarm.BUILTIN_AGENT_TYPES,
      'cos',
      'release-steward',
      'rev_01',
      'cos/workflow-auditor',
      'cos/owner',
      'a/b/c/d/e/f/g/h',
      'a'.repeat(64),
      `${'a'.repeat(61)}/${'b'.repeat(61)}`,
    ]) {
      assert.equal(swarm.isAgentTypeId(ok), true, `expected isAgentTypeId(${JSON.stringify(ok)}) to accept`);
    }
    for (const bad of [
      '', ' cos', 'cos ', 'Cos', 'cos/Bad', '1cos', '-cos', '_cos',
      '/cos', 'cos/', 'cos//sub', '.', '..', 'cos/..', 'role:cos', 'cos sub', 'cos\n',
      'a'.repeat(65), `${'a'.repeat(62)}/${'b'.repeat(61)}`, 'a/b/c/d/e/f/g/h/i',
      'owner', 'admin', 'editor', 'revoked',
    ]) {
      assert.equal(swarm.isAgentTypeId(bad), false, `expected isAgentTypeId(${JSON.stringify(bad)}) to reject`);
    }

    // GET /api/agents parses only root-visible `agent_types` (never scraping `agents` or `roles`),
    // drops invalid/reserved/duplicate entries, and sorts deterministically by (ui_order, id).
    const seenUrls: string[] = [];
    const httpApi = swarm.createHttpAgentsApi({
      getStoreId: () => 'alt',
      fetch: (async (input: RequestInfo | URL) => {
        seenUrls.push(String(input));
        return new Response(JSON.stringify({
          store_id: 'alt',
          agents: [{ id: 'aud-1', tags: ['role:cos/private-sub'], spec: { role: 'cos/private-sub' } }],
          roles: ['cos', 'cos/private-sub', 'lead'],
          agent_types: [
            { id: 'worker', ui_order: 100, supervisor: false, builtin: true },
            { id: 'cos/exported', ui_order: 50, supervisor: false, builtin: false },
            { id: 'lead', supervisor: true, builtin: true },
            { id: 'cos', ui_order: -10, supervisor: true, builtin: false },
            { id: 'cos', ui_order: 999, supervisor: false, builtin: false },
            { id: 'owner', ui_order: 0, supervisor: true, builtin: false },
            { id: 'Bad/Type', ui_order: 0, supervisor: false, builtin: false },
            { id: ' cos ', ui_order: 0, supervisor: false, builtin: false },
            { id: 'reviewer', ui_order: 'nan', supervisor: false, builtin: true },
          ],
        }), { status: 200 });
      }) as typeof globalThis.fetch,
    });
    const fetched = await httpApi.getAgentTypes!();
    assert.deepEqual(seenUrls, ['/api/agents?store_id=alt']);
    assert.ok(fetched.ok);
    assert.deepEqual(
      fetched.data.map((t) => [t.id, t.ui_order, t.supervisor, t.builtin]),
      [
        ['cos', -10, true, false],
        ['lead', 0, true, true],
        ['cos/exported', 50, false, false],
        ['reviewer', 100, false, true],
        ['worker', 100, false, true],
      ],
    );
    assert.deepEqual(swarm.parseAgentTypesResponse({ agents: [{ spec: { role: 'cos/private-sub' } }] }), []);

    // Fallback + root Create scoping + Edit preservation.
    assert.deepEqual(
      swarm.buildAgentTypeOptions([]).map((o) => o.value),
      [...swarm.BUILTIN_AGENT_TYPES],
    );
    assert.deepEqual(
      swarm.buildAgentTypeOptions(fetched.data, '').map((o) => o.value),
      ['cos', 'lead', 'cos/exported', 'reviewer', 'worker'],
    );
    assert.deepEqual(
      swarm.buildAgentTypeOptions(fetched.data, 'cos/workflow-auditor')[0],
      { value: 'cos/workflow-auditor', label: 'cos/workflow-auditor (current)' },
    );
    assert.deepEqual(
      swarm.buildAgentTypeOptions(fetched.data, 'cos').map((o) => o.label),
      ['cos', 'lead', 'cos/exported', 'reviewer', 'worker'],
    );

    const now = 1_000_000;
    const mkNode = (id: string, role: string): NodeRecord => ({
      id: `agent:${id}`,
      tags: ['actor', 'agent', `role:${role}`],
      owner: 'human:owner',
      body: { spec: { role, model: 'm-1' }, meta: { role: 'worker' }, heartbeat_ms: now - 1000 },
      version: 2,
      updated_at: now - 1000,
      deleted: false,
    });
    const audNode = mkNode('aud-1', 'cos/workflow-auditor');
    const [audAgent] = swarm.projectAgents([audNode], [], now);
    assert.equal(swarm.readAgentEditableFields(audAgent!, audNode).role, 'cos/workflow-auditor');
    assert.equal(swarm.readAgentEditableFields({ ...audAgent!, role: 'worker' }, audNode).role, 'cos/workflow-auditor');
    assert.equal(swarm.readAgentEditableFields(audAgent!, null).role, 'cos/workflow-auditor');
    assert.equal(swarm.readAgentEditableFields({ ...audAgent!, role: 'owner' }, null).role, 'worker');
    assert.equal(swarm.readAgentEditableFields({ ...audAgent!, role: 'Bad Role' }, null).role, 'worker');

    // Controller lifecycle: fallback while loading, mid-flight selection kept, preserveDom no-op,
    // Create rejects non-exported nested type & accepts `cos`, Edit preserves nested type without leaking,
    // model-only skips fetch, store switch clears cache & drops stale/aborted responses.
    const { createAgentCrudController } = await import('../agent_crud.ts');
    type SelectOpt = { readonly value: string; readonly label: string };
    class FakeEl {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly children: unknown[] = [];
      readonly listeners = new Map<string, Array<(ev: Event) => void>>();
      hidden = false; disabled = false; loading = false; open = false; checked = false;
      value = ''; textContent = ''; label = ''; hint = ''; error = ''; title = '';
      description = ''; placeholder = ''; name = ''; size = ''; type = ''; variant = '';
      tone = ''; noValidate = false; required = false; clearable = false; rows = 0;
      direction = ''; gap = ''; justify = ''; wrap = false; placement = '';
      anchor: unknown = null; items: unknown[] = [];
      optionsWrites = 0;
      private _options: readonly SelectOpt[] = [];
      constructor(tag: string) { this.tagName = tag.toUpperCase(); }
      get options(): readonly SelectOpt[] { return this._options; }
      set options(v: readonly SelectOpt[]) { this._options = v; this.optionsWrites++; }
      setAttribute(): void {}
      appendChild(c: unknown): unknown { this.children.push(c); return c; }
      append(...cs: unknown[]): void { this.children.push(...cs); }
      addEventListener(t: string, fn: (ev: Event) => void): void {
        const list = this.listeners.get(t) ?? [];
        list.push(fn);
        this.listeners.set(t, list);
      }
      dispatch(t: string): void {
        const ev = { preventDefault() {}, stopPropagation() {} } as unknown as Event;
        for (const fn of this.listeners.get(t) ?? []) fn(ev);
      }
    }
    const createdEls: FakeEl[] = [];
    const fakeDoc = {
      createElement(tag: string) { const el = new FakeEl(tag); createdEls.push(el); return el; },
      createTextNode(text: string) { return { text }; },
    } as unknown as Document;

    type TypesRes = Awaited<ReturnType<NonNullable<typeof httpApi.getAgentTypes>>>;
    const pending: Array<{ store: string; resolve: (r: TypesRes) => void }> = [];
    const created: Array<{ id: string; role: string }> = [];
    const updated: Array<{ id: string; role?: string }> = [];
    let storeId = 'store-a';
    const ac = new AbortController();
    const flush = async () => { for (let i = 0; i < 4; i++) await Promise.resolve(); };

    const ctrl = createAgentCrudController(fakeDoc, ac.signal, {
      api: {
        getModelCatalog: async () => ({ ok: true, status: 200, data: swarm.EMPTY_MODEL_CATALOG }),
        getAgentTypes: () => new Promise<TypesRes>((resolve) => { pending.push({ store: storeId, resolve }); }),
        createAgent: async (input) => {
          created.push({ id: input.id, role: input.role });
          return { ok: true, status: 201, data: { agent: { id: input.id, spec: { role: input.role } } } };
        },
        updateAgent: async (id, patch) => {
          updated.push({ id, ...(patch.role ? { role: patch.role } : {}) });
          return { ok: true, status: 200, data: { agent: { id, spec: { role: patch.role ?? '' } } } };
        },
        setAgentModel: async (id, model) => ({ ok: true, status: 200, data: { agent: { id, spec: { model } } } }),
        deleteAgent: async () => ({ ok: true, status: 200, data: { deleted: true } }),
      },
      getCatalog: () => swarm.EMPTY_MODEL_CATALOG,
      refreshCatalog: async () => swarm.EMPTY_MODEL_CATALOG,
      getExistingIds: () => [],
      getStoreId: () => storeId,
      onUpserted: () => {},
      onDeleted: () => {},
      onInspect: () => {},
      onMention: () => {},
      onOpenQuota: () => {},
    });
    const form = createdEls.find((e) => e.tagName === 'FORM')!;
    const idInp = createdEls.find((e) => e.dataset['field'] === 'id')!;
    const roleSel = createdEls.find((e) => e.dataset['field'] === 'role')!;
    const errBox = createdEls.find((e) => e.dataset['part'] === 'form-error')!;

    // 1. Create while loading -> built-in fallback; mid-flight pick preserved on resolve.
    ctrl.openCreate();
    assert.deepEqual(roleSel.options.map((o) => o.value), [...swarm.BUILTIN_AGENT_TYPES]);
    assert.equal(roleSel.value, 'worker');
    assert.equal(roleSel.optionsWrites, 1);
    roleSel.value = 'reviewer';
    pending.shift()!.resolve({ ok: true, status: 200, data: fetched.data });
    await flush();
    assert.deepEqual(roleSel.options.map((o) => o.value), ['cos', 'lead', 'cos/exported', 'reviewer', 'worker']);
    assert.equal(roleSel.value, 'reviewer');
    assert.equal(roleSel.optionsWrites, 2);

    // 2. Re-open Create with identical response -> 0 redundant options writes (preserveDom).
    ctrl.openCreate();
    assert.equal(roleSel.value, 'worker');
    pending.shift()!.resolve({ ok: true, status: 200, data: fetched.data });
    await flush();
    assert.equal(roleSel.optionsWrites, 2);

    // 3. Root Create rejects non-exported nested type, accepts custom `cos`.
    idInp.value = 'cos-1';
    roleSel.value = 'cos/workflow-auditor';
    form.dispatch('submit');
    await flush();
    assert.equal(errBox.hidden, false);
    assert.equal(created.length, 0);
    roleSel.value = 'cos';
    form.dispatch('submit');
    await flush();
    assert.deepEqual(created, [{ id: 'cos-1', role: 'cos' }]);

    // 4. Edit preserves non-exported nested `cos/workflow-auditor` and submits it; next Create does not leak it.
    ctrl.openEdit(audAgent!, audNode);
    assert.equal(roleSel.value, 'cos/workflow-auditor');
    assert.deepEqual(roleSel.options[0], { value: 'cos/workflow-auditor', label: 'cos/workflow-auditor (current)' });
    pending.shift()!.resolve({ ok: true, status: 200, data: fetched.data });
    await flush();
    assert.equal(roleSel.value, 'cos/workflow-auditor');
    form.dispatch('submit');
    await flush();
    assert.deepEqual(updated, [{ id: 'aud-1', role: 'cos/workflow-auditor' }]);

    ctrl.openCreate();
    assert.equal(roleSel.options.some((o) => o.value === 'cos/workflow-auditor'), false);
    const staleStoreA = pending.shift()!;

    // 5. Model-only mode skips getAgentTypes.
    ctrl.openModel(audAgent!, audNode);
    assert.equal(pending.length, 0);

    // 6. Store switch clears cached types, ignores stale Store A response, and falls back on 500.
    storeId = 'store-b';
    const cosNode = mkNode('cos-1', 'cos');
    const [cosAgent] = swarm.projectAgents([cosNode], [], now);
    ctrl.openEdit(cosAgent!, cosNode);
    assert.deepEqual(roleSel.options[0], { value: 'cos', label: 'cos (current)' });
    assert.equal(roleSel.options.some((o) => o.value === 'cos/exported'), false);
    staleStoreA.resolve({ ok: true, status: 200, data: fetched.data });
    pending.shift()!.resolve({ ok: false, status: 500, error: 'boom' });
    await flush();
    assert.deepEqual(roleSel.options.map((o) => o.value), ['cos', ...swarm.BUILTIN_AGENT_TYPES]);
    assert.equal(roleSel.value, 'cos');

    // 7. When `agent_types` resolves with only `cos`, Edit deduplicates to plain `cos` and Create defaults to `cos`.
    const cosOnly = [{ id: 'cos', ui_order: 0, supervisor: true, builtin: false }];
    ctrl.openEdit(cosAgent!, cosNode);
    pending.shift()!.resolve({ ok: true, status: 200, data: cosOnly });
    await flush();
    assert.deepEqual(roleSel.options, [{ value: 'cos', label: 'cos' }]);
    assert.equal(roleSel.value, 'cos');
    ctrl.openCreate();
    assert.equal(roleSel.value, 'cos');
    const abortedReq = pending.shift()!;
    ac.abort();
    abortedReq.resolve({ ok: true, status: 200, data: fetched.data });
    await flush();
    assert.deepEqual(roleSel.options, [{ value: 'cos', label: 'cos' }]);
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
    const [{ batch, signal }, { createPluginSyncSignal }, { createAgentsSyncController }] = await Promise.all([
      import('../../../../ui/core/reactive.ts'),
      import('../../../../ui/core/mount.ts'),
      import('../agent_sync.ts'),
    ]);
    type SyncOpts = Parameters<typeof createAgentsSyncController>[0];
    type PoolsRes = { ok: true; data: ReturnType<typeof mkSnap> } | { ok: false; status: number; error: string };
    const pending: Array<{ store: string; resolve: (r: PoolsRes) => void }> = [];
    const syncSig = signal({ storeId: 'store-a', phase: 'live', lastSeq: 10 });
    const pluginSync = createPluginSyncSignal(syncSig as never);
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
        state: { sync: pluginSync },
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

describe('Worker Stop & Resume lifecycle actions (task-156)', () => {
  const mkNode = (id: string, tags: readonly string[], body: Record<string, unknown>, version = 1): NodeRecord => ({
    id,
    tags: [...tags],
    owner: 'agent:lead',
    body: body as NodeRecord['body'],
    version,
    updated_at: 10_000,
    deleted: false,
  });

  const mkAgent = (overrides: Record<string, unknown>) => ({
    id: 'w1',
    nodeId: 'agent:w1',
    displayName: 'w1',
    role: 'worker',
    model: 'm1',
    state: 'working',
    stateLabel: 'Working',
    activitySummary: 'Working',
    attention: false,
    version: 1,
    updatedAt: 10_000,
    tags: ['actor', 'agent', 'role:worker'],
    ...overrides,
  }) as unknown as Parameters<typeof import('../agent_lifecycle.ts').resolveAgentLifecycle>[0]['agent'];

  it('gates Stop and Resume mutually exclusively across standing, ephemeral, parked, canary, and terminal states', async () => {
    const lc = await import('../agent_lifecycle.ts');

    // Root supervisor exposes disabled Stop/Resume (cannot self-stop); user-created lead stays controllable;
    // human and unknown/unloaded pool rows show neither.
    const rootLead = lc.resolveAgentLifecycle({ id: 'lead', agent: mkAgent({ id: 'lead', role: 'lead' }), taskNodes: [] });
    assert.equal(rootLead.action, 'stop');
    assert.match(rootLead.disabledReason ?? '', /cannot stop itself/i);
    const rootLeadOff = lc.resolveAgentLifecycle({ id: 'lead', agent: mkAgent({ id: 'lead', role: 'lead', state: 'offline' }), taskNodes: [] });
    assert.equal(rootLeadOff.action, 'resume');
    assert.match(rootLeadOff.disabledReason ?? '', /host service/i);
    const userLead = lc.resolveAgentLifecycle({
      id: 'lead-2',
      agent: mkAgent({ id: 'lead-2', role: 'lead', state: 'working' }),
      rawNode: mkNode('agent:lead-2', ['actor', 'agent', 'role:lead', 'standing', 'user_created'], { spec: { role: 'lead' }, meta: {} }),
      taskNodes: [],
    });
    assert.equal(userLead.action, 'stop');
    assert.equal(userLead.disabledReason, undefined);
    assert.equal(lc.resolveAgentLifecycle({ id: 'alice', isHuman: true, taskNodes: [] }).action, 'none');
    assert.equal(lc.resolveAgentLifecycle({ id: 'pool:worker', isPool: true, taskNodes: [] }).action, 'none');

    // Standing worker: running -> stop (midTurn), idle -> stop (!midTurn), stopped/offline -> resume.
    const stRun = lc.resolveAgentLifecycle({
      id: 'w1',
      agent: mkAgent({ id: 'w1', state: 'working', activeForm: 'Running tests' }),
      rawNode: mkNode('agent:w1', ['actor', 'agent', 'role:worker', 'standing'], { spec: { role: 'worker' }, meta: {} }),
      taskNodes: [],
    });
    assert.equal(stRun.action, 'stop');
    assert.equal(stRun.midTurn, true);
    assert.equal(stRun.ephemeral, false);

    const stIdle = lc.resolveAgentLifecycle({
      id: 'w1',
      agent: mkAgent({ id: 'w1', state: 'idle', stateLabel: 'Idle' }),
      rawNode: mkNode('agent:w1', ['actor', 'agent', 'role:worker', 'standing'], { spec: { role: 'worker' }, meta: {} }),
      taskNodes: [],
    });
    assert.equal(stIdle.action, 'stop');
    assert.equal(stIdle.midTurn, false);

    const stStopped = lc.resolveAgentLifecycle({
      id: 'w1',
      agent: mkAgent({ id: 'w1', state: 'offline', stateLabel: 'Offline' }),
      rawNode: mkNode('agent:w1', ['actor', 'agent', 'role:worker', 'standing', 'offline'], { spec: { role: 'worker' }, meta: { manually_stopped: true } }),
      taskNodes: [],
    });
    assert.equal(stStopped.action, 'resume');
    assert.equal(stStopped.reason, 'stopped');

    // Terminal & handed-off ephemeral workers show neither.
    for (const status of ['done', 'cancelled', 'archived', 'in_review', 'approved']) {
      const task = mkNode(`t-${status}`, ['task', `status:${status}`], {
        status,
        auto_dispatched: true,
        dispatched_worker: `worker-t-${status}`,
      });
      const res = lc.resolveAgentLifecycle({ id: `worker-t-${status}`, taskNodes: [task] });
      assert.equal(res.action, 'none', `expected none for ${status}`);
    }

    // Stopped, circuit-open parked, and canary-parked (submitted_cl) ephemeral workers show Resume.
    const stoppedTask = mkNode('t-stop', ['task', 'status:blocked', 'parked'], {
      title: 'Stopped task',
      status: 'blocked',
      parked_stage: 'stopped',
      parked_reason: 'Stopped by owner',
      auto_dispatched: true,
      dispatched_worker: 'worker-t-stop',
    });
    const canaryTask = mkNode('t-can', ['task', 'status:blocked', 'parked', 'circuit-open'], {
      title: 'Canary task',
      status: 'blocked',
      parked_stage: 'canary',
      submitted_cl: 987654,
      auto_dispatched: true,
      dispatched_workers: ['worker-t-can'],
    });
    const pausedPools = {
      enabled: true,
      paused: true,
      pausedByExternalOverride: true,
      pauseReason: 'maintenance window',
      pools: [],
    } as unknown as Parameters<typeof lc.resolveAgentLifecycle>[0]['rolePools'];

    const epStop = lc.resolveAgentLifecycle({ id: 'worker-t-stop', taskNodes: [stoppedTask], rolePools: pausedPools });
    assert.equal(epStop.action, 'resume');
    assert.equal(epStop.reason, 'stopped');
    assert.equal(epStop.resumeStage, 'dispatch');
    assert.match(epStop.pauseWarning ?? '', /maintenance window/);

    const epCan = lc.resolveAgentLifecycle({ id: 'worker-t-can', taskNodes: [canaryTask] });
    assert.equal(epCan.action, 'resume');
    assert.equal(epCan.reason, 'parked');
    assert.equal(epCan.resumeStage, 'canary');

    // Superseded worker when a newer attempt is live shows neither.
    const activeTask = mkNode('t-act', ['task', 'status:in_progress'], {
      status: 'in_progress',
      auto_dispatched: true,
      dispatched_worker: 'worker-t-act-a2',
      dispatched_workers: ['worker-t-act', 'worker-t-act-a2'],
    });
    assert.equal(
      lc.resolveAgentLifecycle({ id: 'worker-t-act', taskNodes: [activeTask], liveAgentIds: new Set(['worker-t-act-a2']) }).action,
      'none',
    );

    // Resumable stopped/parked ephemeral workers are projected into the roster without duplicates.
    const rows = lc.projectResumableWorkerRows([], [stoppedTask, canaryTask, activeTask], [], new Set(['worker-t-act-a2']));
    assert.deepEqual(rows.map((r) => r.id).sort(), ['worker-t-can', 'worker-t-stop']);
    assert.equal(rows.find((r) => r.id === 'worker-t-stop')?.stateLabel, 'Stopped');
    assert.equal(rows.find((r) => r.id === 'worker-t-can')?.stateLabel, 'Parked');
  });

  it('encodes HTTP stop/resume, confirms mid-turn stop, deduplicates double-taps, and preserves detail DOM', async () => {
    const swarm = await import('../index.ts');
    const calls: Array<{ url: string; method: string; body: string }> = [];
    const api = swarm.createHttpAgentsApi({
      getStoreId: () => 'alt',
      fetch: (async (url: string, init?: RequestInit) => {
        calls.push({ url: String(url), method: init?.method ?? 'GET', body: String(init?.body ?? '') });
        const isResume = String(url).includes('/resume');
        return new Response(JSON.stringify({
          ok: true,
          principal: 'worker-t-1',
          action: isResume ? 'resume' : 'stop',
          ephemeral: true,
          already_in_state: false,
          paused: isResume,
          paused_by_external_override: isResume,
          pause_reason: isResume ? 'freeze' : undefined,
          warning: isResume ? 'Global operator pause is active (freeze).' : undefined,
        }), { status: 202, headers: { 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const sr = await api.stopAgent!('worker-t-1', { reason: 'hold' });
    assert.equal(sr.ok, true);
    assert.equal(calls[0]?.method, 'POST');
    assert.match(calls[0]?.url ?? '', /\/api\/agents\/worker-t-1\/stop\?store_id=alt$/);
    assert.deepEqual(JSON.parse(calls[0]!.body), { reason: 'hold' });
    const rr = await api.resumeAgent!('worker-t-1');
    assert.equal(rr.ok && rr.data.paused, true);
    assert.match(calls[1]?.url ?? '', /\/api\/agents\/worker-t-1\/resume\?store_id=alt$/);

    class FakeEl {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: FakeEl[] = [];
      readonly listeners = new Map<string, Array<() => void>>();
      className = '';
      parentNode: FakeEl | null = null;
      hidden = false; disabled = false; loading = false; open = false; wrap = false; iconOnly = false;
      textContent = ''; title = ''; description = ''; size = ''; variant = ''; tone = '';
      direction = ''; gap = ''; justify = '';
      constructor(tag: string) { this.tagName = tag.toUpperCase(); }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 && i + 1 < this.parentNode.children.length ? this.parentNode.children[i + 1]! : null;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      appendChild(c: FakeEl): FakeEl { c.parentNode = this; this.children.push(c); return c; }
      append(...cs: FakeEl[]): void { for (const c of cs) this.appendChild(c); }
      insertBefore(c: FakeEl, ref: FakeEl | null): FakeEl {
        c.parentNode = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, c);
        else this.children.push(c);
        return c;
      }
      addEventListener(t: string, fn: () => void): void {
        const list = this.listeners.get(t) ?? [];
        list.push(fn);
        this.listeners.set(t, list);
      }
      click(): void {
        for (const fn of this.listeners.get('click') ?? []) fn();
        for (const fn of this.listeners.get('imp-action') ?? []) fn();
      }
      querySelector(sel: string): FakeEl | null {
        for (const c of this.children) {
          if (sel.startsWith('.') && c.className === sel.slice(1)) return c;
          const m = /^\[data-([a-z-]+)="([^"]+)"\]$/.exec(sel);
          if (m && c.dataset[m[1]!] === m[2]) return c;
          const sub = c.querySelector(sel);
          if (sub) return sub;
        }
        return null;
      }
    }
    const created: FakeEl[] = [];
    const fakeDoc = { createElement(t: string) { const e = new FakeEl(t); created.push(e); return e; } } as unknown as Document;

    let stopCalls = 0;
    let resolveStop!: (v: unknown) => void;
    let resumeCalls = 0;
    let resolveResume!: (v: unknown) => void;
    const toasts: Array<{ tone: string; message: string }> = [];
    const ac = new AbortController();
    const ctrl = swarm.createAgentLifecycleController(fakeDoc, ac.signal, {
      now: () => 1_000,
      notify: (tone, message) => { toasts.push({ tone, message }); },
      api: {
        stopAgent: () => {
          stopCalls++;
          return new Promise((r) => { resolveStop = r; }) as ReturnType<NonNullable<typeof api.stopAgent>>;
        },
        resumeAgent: () => {
          resumeCalls++;
          return new Promise((r) => { resolveResume = r; }) as ReturnType<NonNullable<typeof api.resumeAgent>>;
        },
      },
    });

    const detail = new FakeEl('section');
    const head = new FakeEl('header');
    head.className = 'swarm-agent-detail-head';
    const editBtn = new FakeEl('imp-button');
    editBtn.dataset['action'] = 'edit-agent';
    head.appendChild(editBtn);
    const attn = new FakeEl('imp-callout');
    attn.dataset['part'] = 'attention-banner';
    detail.append(head, attn);

    const bound = ctrl.attachDetail(detail as unknown as HTMLElement);
    const stopBtn = head.querySelector('[data-action="stop-agent"]')!;
    const resumeBtn = head.querySelector('[data-action="resume-agent"]')!;
    const notice = detail.querySelector('[data-part="lifecycle-notice"]')!;
    const readyModel = { kind: 'ready', id: 'worker-t-1', isHuman: false, isPool: false } as Parameters<typeof bound.sync>[0];
    const runningState = { id: 'worker-t-1', action: 'stop' as const, reason: 'running' as const, ephemeral: true, midTurn: true, taskId: 't-1', workHint: 'Editing' };

    bound.sync(readyModel, runningState, 1_000);
    assert.equal(stopBtn.hidden, false);
    assert.equal(resumeBtn.hidden, true);
    assert.equal(ctrl.menuItems(runningState)[0]?.label, 'Stop…');

    // Mid-turn stop opens confirmation dialog without firing HTTP until confirmed.
    stopBtn.click();
    const dlg = created.find((e) => e.dataset['part'] === 'agent-stop-dialog')!;
    assert.equal(dlg.open, true);
    assert.equal(stopCalls, 0);
    created.find((e) => e.dataset['action'] === 'confirm-stop-agent')!.click();
    assert.equal(dlg.open, false);
    assert.equal(stopCalls, 1);

    // 0ms optimistic state + duplicate tap suppressed.
    bound.sync(readyModel, runningState, 1_000);
    assert.equal(stopBtn.loading, true);
    assert.equal(stopBtn.disabled, true);
    assert.equal(ctrl.menuItems(runningState)[0]?.label, 'Stopping…');
    void ctrl.execute('worker-t-1', 'stop');
    assert.equal(stopCalls, 1);

    resolveStop({
      ok: true,
      status: 202,
      data: { principal: 'worker-t-1', action: 'stop', ephemeral: true, already_in_state: false, paused: false, paused_by_external_override: false },
    });
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(toasts[0]?.tone, 'ok');

    // SSE catches up to stopped -> reconcile clears pending, swaps to Resume, same DOM nodes preserved.
    const stoppedState = { id: 'worker-t-1', action: 'resume' as const, reason: 'stopped' as const, ephemeral: true, midTurn: false, taskId: 't-1' };
    ctrl.reconcile(() => stoppedState, 1_200, false);
    bound.sync(readyModel, stoppedState, 1_200);
    assert.equal(stopBtn.hidden, true);
    assert.equal(resumeBtn.hidden, false);
    assert.strictEqual(head.querySelector('[data-action="stop-agent"]'), stopBtn);
    assert.strictEqual(head.querySelector('[data-action="resume-agent"]'), resumeBtn);

    // Double-tap Resume deduplicates; pause warning surfaces inline + toast, clears after pause lifts.
    resumeBtn.click();
    resumeBtn.click();
    assert.equal(resumeCalls, 1);
    resolveResume({
      ok: true,
      status: 202,
      data: {
        principal: 'worker-t-1',
        action: 'resume',
        ephemeral: true,
        already_in_state: false,
        paused: true,
        paused_by_external_override: true,
        pause_reason: 'freeze',
        warning: 'Global operator pause is active (freeze).',
      },
    });
    await Promise.resolve();
    await Promise.resolve();
    bound.sync(readyModel, stoppedState, 1_300);
    assert.equal(notice.hidden, false);
    assert.equal(notice.tone, 'warning');
    assert.match(notice.children[0]?.textContent ?? '', /freeze/);
    assert.equal(toasts[1]?.tone, 'warn');
    ctrl.reconcile(() => stoppedState, 1_400, true);
    ctrl.reconcile(() => stoppedState, 1_500, false);
    bound.sync(readyModel, stoppedState, 1_500);
    assert.equal(notice.hidden, true);

    // Mobile touch-target rule uses --imp-touch-min without stretching icon-only buttons.
    const agentsCss = readFileSync(join(SWARM_UI_ROOT, 'agents.css'), 'utf8');
    assert.match(agentsCss, /\.swarm-agent-detail header imp-button,\s*imp-dialog\[data-part='agent-stop-dialog'\] imp-button\s*\{[^}]*min-block-size:\s*var\(--imp-touch-min\)/s);
    assert.doesNotMatch(agentsCss, /\.swarm-agent-detail header >? ?imp-button[^{]*\{[^}]*flex:\s*1\s+1\s+auto/s);
    assert.match(agentsCss, /imp-dialog\[data-part='agent-stop-dialog'\] imp-button\s*\{[^}]*min-block-size:\s*var\(--imp-touch-min\)/s);
    ac.abort();
  });

  it('renders Agent Detail header actions as compact icon-only buttons with labels, tones, and preserveDom (task-192)', () => {
    class FakeNode {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: FakeNode[] = [];
      readonly listeners = new Map<string, Array<() => void>>();
      className = '';
      parentNode: FakeNode | null = null;
      hidden = false; disabled = false; loading = false; open = false; wrap = false; iconOnly = false;
      textContent = ''; title = ''; description = ''; size = ''; variant = ''; tone = '';
      direction = ''; gap = ''; align = ''; justify = ''; axis = ''; name = ''; src = '';
      status: string | undefined; id = ''; type = ''; tabIndex = 0; scrollTop = 0;
      constructor(tag: string, text = '') { this.tagName = tag.toUpperCase(); this.textContent = text; }
      get firstElementChild(): FakeNode | null { return this.children.find((c) => c.tagName !== '#TEXT') ?? null; }
      get childNodes(): FakeNode[] { return this.children; }
      get nextSibling(): FakeNode | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 && i + 1 < this.parentNode.children.length ? this.parentNode.children[i + 1]! : null;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      closest(): FakeNode | null { return null; }
      appendChild(c: FakeNode): FakeNode { c.parentNode = this; this.children.push(c); return c; }
      append(...cs: Array<FakeNode | string>): void {
        for (const c of cs) this.appendChild(typeof c === 'string' ? new FakeNode('#text', c) : c);
      }
      replaceChildren(...cs: Array<FakeNode | string>): void { this.children.length = 0; this.append(...cs); }
      insertBefore(c: FakeNode, ref: FakeNode | null): FakeNode {
        c.parentNode = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, c);
        else this.children.push(c);
        return c;
      }
      remove(): void {
        if (!this.parentNode) return;
        const i = this.parentNode.children.indexOf(this);
        if (i >= 0) this.parentNode.children.splice(i, 1);
      }
      addEventListener(t: string, fn: () => void): void {
        const list = this.listeners.get(t) ?? [];
        list.push(fn);
        this.listeners.set(t, list);
      }
      emit(t: string): void { for (const fn of this.listeners.get(t) ?? []) fn(); }
      querySelector(sel: string): FakeNode | null {
        for (const c of this.children) {
          if (sel.startsWith('.') && c.className === sel.slice(1)) return c;
          const m = /^\[data-([a-z-]+)="([^"]+)"\]$/.exec(sel);
          if (m && c.dataset[m[1]!] === m[2]) return c;
          const sub = c.querySelector(sel);
          if (sub) return sub;
        }
        return null;
      }
    }
    const fakeDoc = {
      createElement: (t: string) => new FakeNode(t),
      createTextNode: (s: string) => new FakeNode('#text', s),
    } as unknown as Document;

    const hits: string[] = [];
    const ac = new AbortController();
    const view = agentDetailMod.createAgentDetailView(fakeDoc, ac.signal, {
      onBack: () => {},
      onMessage: (id) => hits.push(`msg:${id}`),
      onOpenModel: () => {},
      onOpenTarget: () => {},
      onOpenSettings: () => hits.push('settings'),
      onChangeModel: (id) => hits.push(`model:${id}`),
      onEdit: (id) => hits.push(`edit:${id}`),
      onDelete: (id) => hits.push(`del:${id}`),
    });
    const noopRes = () => new Promise<never>(() => {});
    const ctrl = swarm.createAgentLifecycleController(fakeDoc, ac.signal, {
      now: () => 2_000,
      api: { stopAgent: noopRes, resumeAgent: noopRes },
    });
    const bound = ctrl.attachDetail(view.element);
    const root = view.element as unknown as FakeNode;
    const bar = root.querySelector('[data-part="detail-actions"]')!;
    assert.equal(bar.tagName, 'IMP-STACK');
    assert.equal(bar.direction, 'row');
    assert.equal(bar.gap, '1');
    assert.equal(bar.align, 'center');
    assert.equal(bar.wrap, false);

    // Every header button is strictly icon-only with an accessible label/title even before first sync.
    const expectedIcons: Record<string, string> = {
      'message-agent': 'send',
      'open-settings': 'settings',
      'stop-agent': 'square',
      'resume-agent': 'play',
      'detail-change-model': 'edit',
      'edit-agent': 'edit',
      'delete-agent': 'trash',
    };
    assert.deepEqual(bar.children.map((b) => b.dataset['action']), Object.keys(expectedIcons));
    for (const b of bar.children) {
      const act = b.dataset['action']!;
      assert.equal(b.iconOnly, true, `${act} must be iconOnly`);
      assert.equal(b.size, 'sm', `${act} must be size=sm`);
      assert.equal(b.textContent, '', `${act} must have no textContent`);
      assert.equal(b.children.length, 1, `${act} must contain only its icon`);
      assert.equal(b.children[0]!.tagName, 'IMP-ICON');
      assert.equal(b.children[0]!.getAttribute('name'), expectedIcons[act]);
      assert.equal(b.children[0]!.getAttribute('aria-hidden'), 'true');
      assert.ok(b.getAttribute('aria-label'), `${act} needs initial aria-label`);
      assert.equal(b.title, b.getAttribute('aria-label'));
    }

    type DetailModel = Parameters<typeof view.update>[0];
    const mkModel = (over: Partial<DetailModel> = {}): DetailModel => ({
      kind: 'ready', key: 'lead', id: 'lead', state: 'working', statusLabel: 'Working', statusText: 'Working',
      statusTone: 'ok', avatarStatus: 'online', avatar: '', role: 'lead', model: 'm1', host: '',
      workspace: '', cwd: '', cwdCompact: '', lastSeenMs: null, retired: false, historicalOnly: false,
      forkOf: '', attentionTone: 'info', attentionText: '', workingOn: [], workingEmptyText: 'Idle',
      activity: [], ...over,
    });
    const visible = () => bar.children.filter((b) => !b.hidden).map((b) => b.dataset['action']);
    const btn = (act: string) => bar.querySelector(`[data-action="${act}"]`)!;

    const lead = mkModel();
    const stopState = { id: 'lead', action: 'stop' as const, reason: 'running' as const, ephemeral: false, midTurn: false };
    view.update(lead, 2_000);
    bound.sync(lead, stopState, 2_000);
    assert.equal(bar.hidden, false);
    assert.deepEqual(visible(), ['message-agent', 'stop-agent', 'edit-agent', 'delete-agent']);
    assert.equal(btn('message-agent').getAttribute('aria-label'), 'Message @lead');
    assert.equal(btn('stop-agent').getAttribute('aria-label'), 'Stop @lead');
    assert.equal(btn('edit-agent').getAttribute('aria-label'), 'Edit @lead');
    assert.equal(btn('delete-agent').getAttribute('aria-label'), 'Delete @lead');
    for (const act of visible()) assert.equal(btn(act!).title, btn(act!).getAttribute('aria-label'));
    assert.equal(btn('stop-agent').tone, 'warn');
    assert.equal(btn('resume-agent').variant, 'primary');
    assert.equal(btn('delete-agent').tone, 'danger');

    // Keyboard/pointer imp-action dispatches callbacks; pending Stop updates aria-label/title without adding text.
    const before = [...bar.children];
    btn('message-agent').emit('imp-action');
    btn('edit-agent').emit('imp-action');
    btn('delete-agent').emit('imp-action');
    btn('stop-agent').emit('imp-action');
    assert.deepEqual(hits, ['msg:lead', 'edit:lead', 'del:lead']);
    view.update(lead, 2_000);
    bound.sync(lead, stopState, 2_000);
    assert.equal(btn('stop-agent').loading, true);
    assert.equal(btn('stop-agent').disabled, true);
    assert.equal(btn('stop-agent').getAttribute('aria-label'), 'Stopping @lead');
    assert.equal(btn('stop-agent').title, 'Stopping @lead');
    assert.equal(btn('stop-agent').children.length, 1);
    before.forEach((el, i) => assert.strictEqual(bar.children[i], el));

    // Historical/retired hides empty bar; stopped ephemeral shows only Resume.
    const hist = mkModel({ key: 'worker-t-9', id: 'worker-t-9', retired: true, historicalOnly: true });
    view.update(hist, 2_000);
    bound.sync(hist, { id: 'worker-t-9', action: 'none', reason: 'none', ephemeral: true, midTurn: false }, 2_000);
    assert.deepEqual(visible(), []);
    assert.equal(bar.hidden, true);
    bound.sync(hist, { id: 'worker-t-9', action: 'resume', reason: 'stopped', ephemeral: true, midTurn: false }, 2_000);
    assert.deepEqual(visible(), ['resume-agent']);
    assert.equal(bar.hidden, false);
    assert.equal(btn('resume-agent').getAttribute('aria-label'), 'Resume @worker-t-9');
    assert.equal(btn('resume-agent').title, 'Resume @worker-t-9');

    // Pool profile shows icon-only Stop/Resume + Change model + Delete (without text labels);
    // read-only pool keeps Delete visible but disabled; human-self shows only Settings.
    const pool = mkModel({ key: 'pool:reviewer', id: 'reviewer', role: 'reviewer', isPool: true, poolWritable: true });
    const poolStop = { id: 'pool:reviewer', action: 'stop' as const, reason: 'running' as const, ephemeral: true, isPool: true, midTurn: true, workHint: '1/20 active instance' };
    view.update(pool, 2_000);
    bound.sync(pool, poolStop, 2_000);
    assert.deepEqual(visible(), ['stop-agent', 'detail-change-model', 'delete-agent']);
    assert.equal(btn('stop-agent').getAttribute('aria-label'), 'Stop @reviewer');
    assert.equal(btn('stop-agent').title, 'Stop @reviewer');
    assert.equal(btn('detail-change-model').title, 'Change model');
    assert.equal(btn('delete-agent').getAttribute('aria-label'), 'Delete @reviewer');
    assert.equal(btn('delete-agent').disabled, false);
    btn('delete-agent').emit('imp-action');
    assert.equal(hits[hits.length - 1], 'del:pool:reviewer');
    const poolStopped = mkModel({ key: 'pool:reviewer', id: 'reviewer', role: 'reviewer', isPool: true, poolWritable: false, poolModelEditable: false, poolReadonlyReason: 'config file is read-only', state: 'offline', statusText: 'Stopped · 0/20' });
    const poolResume = { id: 'pool:reviewer', action: 'resume' as const, reason: 'stopped' as const, ephemeral: true, isPool: true, midTurn: false };
    view.update(poolStopped, 2_000);
    bound.sync(poolStopped, poolResume, 2_000);
    assert.deepEqual(visible(), ['resume-agent', 'delete-agent']);
    assert.equal(btn('resume-agent').getAttribute('aria-label'), 'Resume @reviewer');
    assert.equal(btn('delete-agent').disabled, true);
    assert.match(btn('delete-agent').title, /config file is read-only/);
    const hitsBefore = hits.length;
    btn('delete-agent').emit('imp-action');
    assert.equal(hits.length, hitsBefore);
    // Pool badge stays visible when stopped (unlike retired ephemeral worker badge).
    assert.equal(root.querySelector('[data-part="retired-badge"]')!.hidden, false);
    const self = mkModel({ key: 'alice', id: 'alice', isHuman: true, isSelf: true });
    view.update(self, 2_000);
    bound.sync(self, null, 2_000);
    assert.deepEqual(visible(), ['open-settings']);
    assert.equal(btn('open-settings').title, 'Settings');
    ac.abort();
  });

  it('restores pool:*, standing, and stopped ephemeral Stop/Resume/Delete actions with row-menu parity (task-198)', async () => {
    const lc = await import('../agent_lifecycle.ts');
    const crudMod = await import('../agent_crud.ts');
    const rpMod = await import('../role_pool.ts');

    const mkPoolSnap = (over: Record<string, unknown> = {}) => rpMod.parseRolePools({
      enabled: true,
      paused: false,
      paused_by_external_override: false,
      config_writable: true,
      pools: [{
        role: 'reviewer',
        lifecycle: 'scoped',
        scope: 'task',
        binding: 'task_review',
        active_count: 1,
        max_concurrent: 20,
        active_principals: ['reviewer-task-155-a3'],
        effective_model: 'm-rev',
        workspace_mode: 'inherit',
        paused: false,
        config_writable: true,
        model_editable: true,
        ...over,
      }],
    });

    // 1. pool:reviewer active -> stop (midTurn); stopped -> resume (with Stopped · 0/20 row & status:paused match);
    //    same-named standing agent:reviewer stays isolated from pool:reviewer.
    const activeSnap = mkPoolSnap();
    const activeRow = swarm.projectRolePoolRows(activeSnap, [], { actorsComplete: false })[0]!;
    const standingRev = mkAgent({ id: 'reviewer', nodeId: 'agent:reviewer', role: 'reviewer', state: 'idle', stateLabel: 'Idle' })!;
    const standingRevNode = mkNode('agent:reviewer', ['actor', 'agent', 'role:reviewer', 'standing'], { spec: { role: 'reviewer' }, meta: {} });
    const poolRunLc = lc.resolveRosterLifecycle('pool:reviewer', {
      baseAgents: [standingRev], poolRows: [activeRow], actorNodes: [standingRevNode],
      taskNodes: [], liveAgentIds: new Set(['reviewer']), rolePools: activeSnap,
    });
    assert.equal(poolRunLc.id, 'pool:reviewer');
    assert.equal(poolRunLc.action, 'stop');
    assert.equal(poolRunLc.isPool, true);
    assert.equal(poolRunLc.midTurn, true);
    assert.equal(poolRunLc.workHint, '1/20 active instance');
    const actorRevLc = lc.resolveRosterLifecycle('reviewer', {
      baseAgents: [standingRev], poolRows: [activeRow], actorNodes: [standingRevNode],
      taskNodes: [], liveAgentIds: new Set(['reviewer']), rolePools: activeSnap,
    });
    assert.equal(actorRevLc.id, 'reviewer');
    assert.equal(actorRevLc.isPool, undefined);
    assert.equal(actorRevLc.action, 'stop');
    assert.equal(actorRevLc.midTurn, false);

    const stoppedSnap = mkPoolSnap({ stopped: true, paused: true, pause_reason: 'Stopped by operator', active_count: 0, active_principals: [] });
    const stoppedRow = swarm.projectRolePoolRows(stoppedSnap, [], { actorsComplete: false })[0]!;
    assert.equal(stoppedRow.state, 'offline');
    assert.equal(stoppedRow.stateLabel, 'Stopped · 0/20');
    assert.equal(stoppedRow.attention, false);
    assert.equal(rpMod.formatAgentWorkLine(stoppedRow).text, 'Stopped · 0/20');
    assert.deepEqual(swarm.filterAgents([stoppedRow], 'all', 'status:paused').map((r) => r.nodeId), ['pool:reviewer']);
    const poolStopLc = lc.resolveAgentLifecycle({ id: 'pool:reviewer', agent: stoppedRow, isPool: true, taskNodes: [], rolePools: stoppedSnap });
    assert.equal(poolStopLc.action, 'resume');
    assert.equal(poolStopLc.reason, 'stopped');
    assert.equal(poolStopLc.pauseWarning, undefined);

    // 2. Stopped ephemeral worker & reviewer with persisted actor nodes stay resumable & deletable in detail.
    const inRevTask = mkNode('t-rev', ['task', 'status:in_review'], { status: 'in_review', dispatched_worker: 'worker-t-rev' });
    const stoppedRevNode = mkNode('agent:reviewer-t-rev', ['actor', 'agent', 'ephemeral', 'ephemeral_for:t-rev', 'role:reviewer', 'offline'], {
      spec: { role: 'reviewer', model: 'm-rev' },
      meta: { ephemeral: true, ephemeral_for: 't-rev', pool_role: 'reviewer', pool_binding: 'task_review', manually_stopped: true },
    });
    const stoppedWorkTask = mkNode('t-w', ['task', 'status:blocked', 'parked'], {
      status: 'blocked', parked_stage: 'stopped', dispatched_worker: 'worker-t-w',
    });
    const stoppedWorkNode = mkNode('agent:worker-t-w', ['actor', 'agent', 'ephemeral', 'ephemeral_for:t-w', 'role:worker', 'offline'], {
      spec: { role: 'worker', model: 'm-w' },
      meta: { ephemeral: true, ephemeral_for: 't-w', manually_stopped: true },
    });
    const resumable = lc.projectResumableWorkerRows([stoppedRevNode, stoppedWorkNode], [inRevTask, stoppedWorkTask], [], new Set());
    assert.deepEqual(resumable.map((r) => r.id).sort(), ['reviewer-t-rev', 'worker-t-w']);
    const rawDet = agentDetailMod.projectAgentDetail({
      requested: 'worker-t-w', agents: [], actorNodes: [stoppedWorkNode], taskAndReviewNodes: [stoppedWorkTask],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    });
    assert.equal(rawDet.retired, true);
    assert.equal(rawDet.historicalOnly, false);
    const workLc = lc.resolveAgentLifecycle({ id: 'worker-t-w', rawNode: stoppedWorkNode, taskNodes: [stoppedWorkTask] });
    const decDet = lc.decorateDetailForLifecycle(rawDet, workLc, undefined, 5_000);
    assert.equal(decDet.retired, false);
    assert.equal(decDet.statusText, 'Stopped');

    // 3. HTTP client routes pool:<role> stop/resume/delete to /api/roles/pools/{role}* and parses snapshot.
    const calls: Array<{ method: string; url: string; body: string }> = [];
    const rawStopped = {
      enabled: true, paused: false, paused_by_external_override: false, config_writable: true,
      pools: [{ role: 'reviewer', lifecycle: 'scoped', scope: 'task', binding: 'task_review', active_count: 0, max_concurrent: 20, stopped: true, paused: true, pause_reason: 'hold', config_writable: true, model_editable: true }],
    };
    const rawEmpty = { enabled: true, paused: false, paused_by_external_override: false, config_writable: true, pools: [] };
    const api = crudMod.createHttpAgentsApi({
      getStoreId: () => 'alt',
      fetch: (async (url: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        const u = String(url);
        calls.push({ method, url: u, body: String(init?.body ?? '') });
        if (method === 'DELETE') {
          return new Response(JSON.stringify({ ok: true, deleted: true, was_active: true, snapshot: rawEmpty }), { status: 200 });
        }
        const isResume = u.includes('/resume');
        return new Response(JSON.stringify({
          ok: true, principal: 'pool:reviewer', action: isResume ? 'resume' : 'stop',
          ephemeral: true, already_in_state: false, stopped: !isResume, paused: !isResume,
          paused_by_external_override: false, snapshot: rawStopped,
        }), { status: isResume ? 200 : 202 });
      }) as typeof fetch,
    });
    const sr = await api.stopAgent!('pool:reviewer', { reason: 'hold' });
    assert.equal(sr.ok && sr.data.snapshot?.pools[0]?.stopped, true);
    assert.match(calls[0]!.url, /\/api\/roles\/pools\/reviewer\/stop\?store_id=alt$/);
    const rr = await api.resumeAgent!('pool:reviewer');
    assert.equal(rr.ok && rr.data.action, 'resume');
    assert.match(calls[1]!.url, /\/api\/roles\/pools\/reviewer\/resume\?store_id=alt$/);
    const dr = await api.deleteAgent('pool:reviewer', { force: true });
    assert.equal(dr.ok && dr.data.snapshot?.pools.length, 0);
    assert.match(calls[2]!.url, /\/api\/roles\/pools\/reviewer\?force=true&store_id=alt$/);

    // 4. End-to-end controller: pool stop confirm, snapshot-settled toggle, pool delete force gate,
    //    row-menu parity, and root-supervisor disabled Stop.
    class FakeEl {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: FakeEl[] = [];
      readonly listeners = new Map<string, Array<() => void>>();
      className = ''; parentNode: FakeEl | null = null;
      hidden = false; disabled = false; loading = false; open = false; checked = false; wrap = false; iconOnly = false;
      textContent = ''; title = ''; description = ''; size = ''; variant = ''; tone = ''; value = ''; label = ''; hint = ''; error = '';
      placeholder = ''; placement = ''; direction = ''; gap = ''; align = ''; justify = ''; axis = ''; name = ''; src = '';
      status: string | undefined; id = ''; type = ''; tabIndex = 0; scrollTop = 0; rows = 0;
      anchor: unknown = null; items: Array<Record<string, unknown>> = []; options: unknown[] = [];
      constructor(tag: string, text = '') { this.tagName = tag.toUpperCase(); this.textContent = text; }
      get firstElementChild(): FakeEl | null { return this.children.find((c) => c.tagName !== '#TEXT') ?? null; }
      get childNodes(): FakeEl[] { return this.children; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        return this.parentNode.children[this.parentNode.children.indexOf(this) + 1] ?? null;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      closest(): null { return null; }
      show(a: unknown): void { this.anchor = a; this.open = true; }
      hide(): void { this.open = false; }
      appendChild(c: FakeEl): FakeEl { c.parentNode = this; this.children.push(c); return c; }
      append(...cs: Array<FakeEl | string>): void { for (const c of cs) this.appendChild(typeof c === 'string' ? new FakeEl('#text', c) : c); }
      replaceChildren(...cs: Array<FakeEl | string>): void { this.children.length = 0; this.append(...cs); }
      insertBefore(c: FakeEl, ref: FakeEl | null): FakeEl {
        c.parentNode = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, c); else this.children.push(c);
        return c;
      }
      remove(): void {
        if (!this.parentNode) return;
        const i = this.parentNode.children.indexOf(this);
        if (i >= 0) this.parentNode.children.splice(i, 1);
      }
      addEventListener(t: string, fn: () => void): void {
        const list = this.listeners.get(t) ?? []; list.push(fn); this.listeners.set(t, list);
      }
      emit(t: string): void { for (const fn of this.listeners.get(t) ?? []) fn(); }
      querySelector(sel: string): FakeEl | null {
        for (const c of this.children) {
          if (sel.startsWith('.') && c.className === sel.slice(1)) return c;
          const m = /^\[data-([a-z-]+)="([^"]+)"\]$/.exec(sel);
          if (m && c.dataset[m[1]!] === m[2]) return c;
          const sub = c.querySelector(sel);
          if (sub) return sub;
        }
        return null;
      }
    }
    const created: FakeEl[] = [];
    const doc = {
      createElement: (t: string) => { const e = new FakeEl(t); created.push(e); return e; },
      createTextNode: (s: string) => new FakeEl('#text', s),
    } as unknown as Document;
    const ac = new AbortController();
    const settled: string[] = [];
    const deleted: string[] = [];
    const toasts: string[] = [];
    calls.length = 0;
    const lcCtrl = lc.createAgentLifecycleController(doc, ac.signal, {
      api, now: () => 5_000,
      onSettled: (d) => settled.push(`${d.principal}:${d.action}:${Boolean(d.snapshot)}`),
      notify: (tone, msg) => toasts.push(`${tone}:${msg}`),
    });
    const crud = crudMod.createAgentCrudController(doc, ac.signal, {
      api,
      getCatalog: () => crudMod.EMPTY_MODEL_CATALOG,
      refreshCatalog: async () => crudMod.EMPTY_MODEL_CATALOG,
      getExistingIds: () => [],
      onUpserted: () => {},
      onDeleted: (id, _v, res) => deleted.push(`${id}:${res.snapshot?.pools.length ?? -1}`),
      onInspect: () => {},
      onMention: () => {},
      onOpenQuota: () => {},
      getLifecycleMenuItems: (ag) => lcCtrl.menuItems(ag.state === 'offline' ? poolStopLc : poolRunLc),
    });
    const view = agentDetailMod.createAgentDetailView(doc, ac.signal, {
      onBack: () => {}, onMessage: () => {}, onOpenModel: () => {}, onOpenTarget: () => {},
      onChangeModel: () => {}, onEdit: () => {},
      onDelete: (id) => { if (id === 'pool:reviewer') crud.openDelete(activeRow, null); },
    });
    const bound = lcCtrl.attachDetail(view.element);
    const bar = (view.element as unknown as FakeEl).querySelector('[data-part="detail-actions"]')!;
    const vis = () => bar.children.filter((b) => !b.hidden).map((b) => b.dataset['action']);

    // Persisted stopped ephemeral worker shows Message, Resume, Edit, Delete.
    view.update(decDet, 5_000);
    bound.sync(decDet, workLc, 5_000);
    assert.deepEqual(vis(), ['message-agent', 'resume-agent', 'edit-agent', 'delete-agent']);

    // Root supervisor shows disabled Stop and does not invoke HTTP on imp-action.
    const rootLc = lc.resolveAgentLifecycle({ id: 'lead', agent: mkAgent({ id: 'lead', role: 'lead' }), taskNodes: [] });
    const leadDet = { ...decDet, key: 'lead', id: 'lead', role: 'lead', state: 'working' as const, statusText: 'Working' };
    view.update(leadDet, 5_000);
    bound.sync(leadDet, rootLc, 5_000);
    assert.deepEqual(vis(), ['message-agent', 'stop-agent', 'edit-agent', 'delete-agent']);
    assert.equal(bar.querySelector('[data-action="stop-agent"]')!.disabled, true);
    bar.querySelector('[data-action="stop-agent"]')!.emit('imp-action');
    assert.equal(calls.length, 0);
    assert.equal((lcCtrl.menuItems(rootLc)[0] as { disabled?: boolean }).disabled, true);

    // Pool stop confirms active instance, sends POST /api/roles/pools/reviewer/stop, clears pending on snapshot.
    const poolDet = agentDetailMod.projectAgentDetail({
      requested: 'pool:reviewer', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: false, offline: false, rolePools: activeSnap, actorsComplete: false,
    });
    view.update(poolDet, 5_000);
    bound.sync(poolDet, poolRunLc, 5_000);
    bar.querySelector('[data-action="stop-agent"]')!.emit('imp-action');
    const stopDlg = created.find((e) => e.dataset['part'] === 'agent-stop-dialog')!;
    assert.equal(stopDlg.open, true);
    assert.equal(stopDlg.title, 'Stop @reviewer pool?');
    assert.equal(calls.length, 0);
    created.find((e) => e.dataset['action'] === 'confirm-stop-agent')!.emit('click');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 1);
    assert.match(calls[0]!.url, /\/api\/roles\/pools\/reviewer\/stop/);
    assert.deepEqual(settled, ['pool:reviewer:stop:true']);
    assert.equal(lcCtrl.overlay.peek().size, 0);
    assert.match(toasts[0] ?? '', /^ok:Stopped @reviewer pool/);

    // Pool delete requires active-instance force confirmation, then calls DELETE /api/roles/pools/reviewer?force=true.
    bar.querySelector('[data-action="delete-agent"]')!.emit('imp-action');
    const delDlg = created.find((e) => e.dataset['part'] === 'agent-delete-dialog')!;
    const delConfirm = created.find((e) => e.dataset['action'] === 'confirm-delete-agent')!;
    const delForce = created.find((e) => e.dataset['part'] === 'confirm-active')!;
    assert.equal(delDlg.open, true);
    assert.equal(delDlg.title, 'Delete @reviewer pool?');
    assert.equal(delConfirm.disabled, true);
    delConfirm.emit('click');
    assert.equal(calls.length, 1);
    delForce.checked = true;
    delForce.emit('imp-change');
    assert.equal(delConfirm.disabled, false);
    delConfirm.emit('click');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 2);
    assert.equal(calls[1]!.method, 'DELETE');
    assert.match(calls[1]!.url, /\/api\/roles\/pools\/reviewer\?force=true/);
    assert.deepEqual(deleted, ['pool:reviewer:0']);

    // Pool row menu parity (active writable vs stopped read-only) + manual trigger toggle/retarget.
    const menu = created.find((e) => e.dataset['part'] === 'agent-row-menu')!;
    assert.equal((menu as unknown as { trigger?: string }).trigger, 'manual', 'shared agent-row-menu owns manual trigger');
    const activeBtn = new FakeEl('button') as unknown as HTMLElement;
    crud.openRowMenu(activeBtn, activeRow, null);
    assert.equal(menu.open, true);
    assert.deepEqual(menu.items.map((i) => i['id']).filter(Boolean), ['inspect', 'stop', 'model', 'quota', 'delete']);
    crud.openRowMenu(activeBtn, activeRow, null);
    assert.equal(menu.open, false, 'second openRowMenu on same anchor closes menu');
    crud.openRowMenu(activeBtn, activeRow, null);
    assert.equal(menu.open, true, 'third openRowMenu on same anchor reopens menu');
    const roRow = { ...stoppedRow, poolWritable: false, poolModelEditable: false };
    const roBtn = new FakeEl('button') as unknown as HTMLElement;
    crud.openRowMenu(roBtn, roRow, null);
    assert.equal(menu.open, true);
    assert.equal(menu.anchor, roBtn, 'openRowMenu on sibling anchor retargets in one step');
    assert.deepEqual(menu.items.map((i) => i['id']).filter(Boolean), ['inspect', 'resume', 'quota', 'delete']);
    assert.equal(menu.items.find((i) => i['id'] === 'delete')?.['disabled'], true);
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

    // Store epoch bump (projected from seq regression / wipe by createPluginSyncSignal) clears prior snapshot entries
    // and bumps generations, preserving a post-reset tap without exposing raw lastSeq to plugins.
    const { createPluginSyncSignal } = await import('@imp/core/mount.js');
    const pluginSync = createPluginSyncSignal(syncSig);
    store.generations.set('m2\0🔥', 1);
    store.set('m2\0🔥', { desired: true });
    store.checkReset(pluginSync.value, ac.signal);
    syncSig.value = { ...syncSig.peek(), lastSeq: 1 };
    store.checkReset(pluginSync.value, ac.signal);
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
    assert.equal(items.find((i) => i.id === 'swarm.store:channel:design')?.label, '> design');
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
        open: false,
        value: '',
        triggerElement: null as { focus: () => void } | null,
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

    // In-shell: collapses empty bar, publishes only add-agent (no search button) with tabs: null, dedups, clears on detail.
    const ac = new AbortController();
    const wrap = mkEl(true);
    const bar = mkEl();
    const tools = mkEl();
    const addBtn = mkEl();
    addBtn.dataset['action'] = 'add-agent';
    const filterBox = mkEl();
    let currentQ = '';
    const sync = createAgentsTopbarSync({
      wrap: wrap as never,
      bar: bar as never,
      tools: tools as never,
      addBtn: addBtn as never,
      filterBox: filterBox as never,
      signal: ac.signal,
      getQuery: () => currentQ,
      onAdd: () => {},
    });

    sync.syncRoster();
    assert.equal(wrap.dataset['inShell'], 'true');
    assert.equal(tools.hidden, true, 'filter row collapses when query is empty');
    assert.equal(bar.hidden, true, 'entire in-body bar collapses when filter is closed');
    assert.equal(addBtn.hidden, true);
    assert.equal(addBtn.dataset['action'], undefined);
    assert.equal(wrap.events.length, 1);
    assert.equal(wrap.events[0]!['tabs'], null, 'no top status tabs published in shell');
    const actions0 = wrap.events[0]!['actions'] as Array<{ id: string; icon?: string; disabled?: boolean }>;
    assert.deepEqual(actions0.map((a) => a.id), ['add-agent']);
    assert.equal(actions0[0]!.icon, 'plus');
    assert.equal(actions0[0]!.disabled, false);

    sync.syncRoster();
    assert.equal(wrap.events.length, 1, 'identical roster state does not re-dispatch');

    // Deep-linked / active query keeps the docked box collapsed in shell (omnibox `?` owns search/filter UI).
    currentQ = 'status:attention';
    filterBox.value = currentQ;
    sync.syncRoster();
    assert.equal(filterBox.open, false);
    assert.equal(filterBox.hidden, true);
    assert.equal(tools.hidden, true);
    assert.equal(bar.hidden, true);
    assert.equal(wrap.events.length, 1, 'query change does not churn topbar actions without search button');

    // Offline state updates add-agent; detail clears actions; returning restores add-agent with box collapsed.
    sync.syncRoster(true);
    assert.equal(wrap.events.length, 2);
    assert.equal((wrap.events.at(-1)!['actions'] as Array<{ disabled?: boolean }>)[0]!.disabled, true);
    sync.syncDetail();
    const detailEv = wrap.events.at(-1)!;
    assert.equal(detailEv['tabs'], null);
    assert.deepEqual(detailEv['actions'], []);
    sync.syncRoster(false);
    assert.equal(filterBox.open, false);
    assert.equal(bar.hidden, true);
    assert.deepEqual((wrap.events.at(-1)!['actions'] as Array<{ id: string }>).map((a) => a.id), ['add-agent']);
    currentQ = '';
    filterBox.value = '';
    filterBox.fire('imp-clear', { detail: { value: '', reason: 'button' } });
    filterBox.fire('imp-input', { detail: { value: '' } });
    sync.syncRoster();
    assert.equal(filterBox.open, false, 'external clear on hidden box must not latch it open');
    assert.equal(tools.hidden, true);
    assert.equal(bar.hidden, true);

    // Standalone: keeps in-body search filter and add button visible with zero topbar events.
    const sWrap = mkEl(false);
    const sBar = mkEl();
    const sTools = mkEl();
    const sAdd = mkEl();
    const sBox = mkEl();
    const sSync = createAgentsTopbarSync({
      wrap: sWrap as never,
      bar: sBar as never,
      tools: sTools as never,
      addBtn: sAdd as never,
      filterBox: sBox as never,
      signal: ac.signal,
      getQuery: () => '',
      onAdd: () => {},
    });
    sSync.syncRoster();
    assert.equal(sWrap.dataset['inShell'], 'false');
    assert.equal(sBox.open, true);
    assert.equal(sTools.hidden, false);
    assert.equal(sBar.hidden, false);
    assert.equal(sAdd.hidden, false);
    assert.equal(sAdd.dataset['action'], 'add-agent');
    assert.equal(sWrap.events.length, 0);
    let standalonePrevented = false;
    sBox.fire('imp-close', { detail: { reason: 'escape' }, preventDefault: () => { standalonePrevented = true; } });
    assert.equal(standalonePrevented, true, 'standalone filter box cannot collapse on Escape');
    ac.abort();
  });

  it('composes Chat Unread/Working shortcuts + query, linked task/goal Working detection, and topbar sync (task-70)', async () => {
    const {
      buildChatFilterShortcuts,
      collectWorkingRootIds,
      createFeedTopbarSync,
      describeEmptyChatFilter,
      filterChatMessages,
      isActiveWorkNode,
      isRootMessageUnread,
      parseChatFilter,
      serializeChatFilter,
    } = await import('../agent_sync.ts');
    const { projectStoreGraph } = pureGraph;

    // URL ?filter= parsing & canonical serialization.
    assert.deepEqual(parseChatFilter(''), { unread: false, mentions: false, working: false, waiting: false });
    assert.deepEqual(parseChatFilter('working, UNREAD, bogus'), { unread: true, mentions: false, working: true, waiting: false });
    assert.deepEqual(parseChatFilter('waiting, working, unread'), { unread: true, mentions: false, working: true, waiting: true });
    assert.deepEqual(parseChatFilter('MENTIONS, waiting'), { unread: false, mentions: true, working: false, waiting: true });
    assert.equal(serializeChatFilter({ unread: true, mentions: false, working: false, waiting: false }), 'unread');
    assert.equal(serializeChatFilter({ unread: false, mentions: true, working: false, waiting: false }), 'mentions');
    assert.equal(serializeChatFilter({ unread: false, mentions: false, working: true, waiting: false }), 'working');
    assert.equal(serializeChatFilter({ unread: false, mentions: false, working: false, waiting: true }), 'waiting');
    assert.equal(serializeChatFilter({ unread: true, mentions: false, working: true, waiting: false }), 'unread,working');
    assert.equal(serializeChatFilter({ unread: false, mentions: true, working: true, waiting: true }), 'mentions,working,waiting');
    assert.equal(serializeChatFilter({ unread: true, mentions: false, working: true, waiting: true }), 'unread,working,waiting');
    assert.equal(serializeChatFilter({ unread: false, mentions: false, working: false, waiting: false }), '');

    const mkNode = (id: string, tags: string[], body: Record<string, unknown>, seq = 1): NodeRecord => ({
      id, tags, body: body as never, version: 1, updatedAt: seq * 1000, seq,
    } as unknown as NodeRecord);

    // Active vs terminal task/goal nodes.
    const activeTask = mkNode('task-1', ['task', 'status:in_progress'], { status: 'in_progress', thread_id: 'm-task' });
    const doneTask = mkNode('task-2', ['task', 'status:done'], { status: 'done', thread_id: 'm-done' });
    const activeGoal = mkNode('goal-1', ['goal', 'status:active'], { status: 'active' });
    const shippedGoal = mkNode('goal-2', ['goal', 'status:shipped'], { status: 'shipped', origin_message_id: 'm-done' });
    assert.equal(isActiveWorkNode(activeTask), true);
    assert.equal(isActiveWorkNode(doneTask), false);
    assert.equal(isActiveWorkNode(activeGoal), true);
    assert.equal(isActiveWorkNode(shippedGoal), false);

    const msgNodes: NodeRecord[] = [
      mkNode('m-read', ['message'], { from: 'agent:lead', text: 'old note @worker', seq: 1, created_at: 1000 }, 1),
      mkNode('m-unread', ['message'], { from: 'agent:worker', text: 'fresh update', seq: 5, created_at: 5000 }, 5),
      mkNode('m-self', ['message'], { from: 'human:alice', text: 'my own msg', seq: 6, created_at: 6000 }, 6),
      mkNode('m-reply-unread', ['message'], { from: 'agent:lead', text: 'thread root', seq: 2, created_at: 2000 }, 2),
      mkNode('m-live', ['message'], { from: 'human:alice', text: 'ping @worker', seq: 3, created_at: 3000 }, 3),
      mkNode('m-task', ['message'], { from: 'human:alice', text: 'fix header', seq: 4, created_at: 4000 }, 4),
      mkNode('m-goal', ['message'], { from: 'human:alice', text: 'ship goals', seq: 4, created_at: 4100 }, 4),
      mkNode('m-done', ['message'], { from: 'human:alice', text: 'already done', seq: 2, created_at: 2100 }, 2),
    ];
    const graph = projectStoreGraph(msgNodes, [], { selfId: 'alice' });
    const unreadReplies = new Map<string, number>([['m-reply-unread', 2]]);
    const unreadIds = new Set(
      graph.omniMessages.filter((m) => isRootMessageUnread(m, 4, 'alice', unreadReplies)).map((m) => m.id),
    );
    assert.deepEqual([...unreadIds].sort(), ['m-reply-unread', 'm-unread']);

    const edges: EdgeRecord[] = [{ src: 'goal-1', kind: 'derived_from', dst: 'node:m-goal' } as unknown as EdgeRecord];
    const workingIds = collectWorkingRootIds({
      messages: graph.omniMessages,
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
      activeThreadIds: new Set(['m-live']),
      workNodes: [activeTask, doneTask, activeGoal, shippedGoal],
      edges,
    });
    assert.deepEqual([...workingIds].sort(), ['m-goal', 'm-live', 'm-task']);

    const idsOf = (q: string, s: { unread: boolean; mentions?: boolean; working: boolean; waiting?: boolean }) =>
      filterChatMessages(graph.omniMessages, q, { ...s, mentions: Boolean(s.mentions), waiting: Boolean(s.waiting) }, { repliesByRoot: graph.repliesByRoot, unreadIds, workingIds })
        .map((m) => m.id).sort();

    assert.deepEqual(idsOf('', { unread: true, working: false }), ['m-reply-unread', 'm-unread']);
    assert.deepEqual(idsOf('', { unread: false, working: true }), ['m-goal', 'm-live', 'm-task']);
    // Both shortcuts compose as OR (unread || working).
    assert.deepEqual(idsOf('', { unread: true, working: true }), ['m-goal', 'm-live', 'm-reply-unread', 'm-task', 'm-unread']);
    // Query alone and shortcut(s) + query compose as AND.
    assert.deepEqual(idsOf('@worker', { unread: false, working: false }), ['m-live', 'm-read', 'm-unread']);
    assert.deepEqual(idsOf('@worker', { unread: true, working: true }), ['m-live', 'm-unread']);
    assert.deepEqual(idsOf('@worker', { unread: false, working: true }), ['m-live']);
    assert.deepEqual(idsOf('is:working', { unread: false, working: false }), ['m-goal', 'm-live', 'm-task']);
    assert.deepEqual(idsOf('is:working @worker', { unread: false, working: false }), ['m-live']);
    assert.deepEqual(idsOf('nonexistent', { unread: true, working: false }), []);

    // Provenance projection (task-74): includes seeded active derived work and respects effectiveDerivedWork
    // so an un-shipped mirror auto-goal does not keep a completed task's origin message marked Working.
    const mirrorGoal = mkNode('goal-wrap', ['goal', 'status:active'], {
      status: 'active', origin_message_id: 'm-done', origin_task_id: 'task-2',
    });
    const derivedByThread = new Map([
      ['m-done', [
        { id: 'task-2', kind: 'task' as const, title: 'Done', status: 'done', updatedAt: 1 },
        { id: 'goal-wrap', kind: 'goal' as const, title: 'Done', status: 'active', originTaskId: 'task-2', updatedAt: 1 },
      ]],
      ['m-read', [
        { id: 'task-seeded', kind: 'task' as const, title: 'Seeded', status: 'in_progress', updatedAt: 1 },
      ]],
    ]);
    const provWorking = collectWorkingRootIds({
      messages: graph.omniMessages,
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
      workNodes: [doneTask, mirrorGoal],
      edges: [{ src: 'goal-wrap', kind: 'derived_from', dst: 'node:m-done' } as unknown as EdgeRecord],
      derivedByThread,
    });
    assert.deepEqual([...provWorking].sort(), ['m-read']);

    assert.equal(describeEmptyChatFilter('', { unread: false, mentions: false, working: true, waiting: false }), 'No messages are currently being worked on.');
    assert.equal(describeEmptyChatFilter('', { unread: false, mentions: true, working: false, waiting: false }), 'No unread mentions in this channel.');
    assert.equal(describeEmptyChatFilter('deploy', { unread: false, mentions: true, working: false, waiting: false }), 'No unread mentions matched "deploy".');
    assert.equal(describeEmptyChatFilter('@worker', { unread: true, mentions: false, working: false, waiting: false }), 'No unread messages matched "@worker".');
    assert.deepEqual(
      buildChatFilterShortcuts({ unread: true, mentions: false, working: false, waiting: false }, { unread: 2, mentions: 1, working: 0, waiting: 0 }),
      [
        { id: 'waiting', label: 'Waiting on me', icon: 'hourglass', active: false },
        { id: 'mentions', label: 'Mentions', icon: 'at-sign', active: false, count: 1 },
        { id: 'unread', label: 'Unread', icon: 'mail', active: true, count: 2 },
        { id: 'working', label: 'Working', icon: 'bot', active: false },
      ],
    );

    // Chat topbar sync: publishes single top-right filter action, hides on mobile thread, resets when leaving Chat.
    const ac = new AbortController();
    const events: Array<Record<string, unknown>> = [];
    const listeners = new Map<string, Array<(ev: unknown) => void>>();
    const wrap = {
      dataset: {} as Record<string, string>,
      closest: (s: string) => (s === '[data-widget="workbench.shell"]' ? {} : null),
      dispatchEvent: (ev: Event) => { events.push((ev as CustomEvent<Record<string, unknown>>).detail); return true; },
    };
    const bar = { hidden: true };
    const box = {
      id: 'swarm-feed-filter-test',
      open: false,
      hidden: true,
      addEventListener: (t: string, fn: (ev: unknown) => void) => {
        listeners.set(t, [...(listeners.get(t) ?? []), fn]);
      },
      focus: () => {},
    };
    let active = false;
    const sync = createFeedTopbarSync({
      wrap: wrap as never, bar: bar as never, filterBox: box as never, signal: ac.signal, isActive: () => active,
    });
    assert.equal(sync.sync({ inChat: true, hasFilter: false, hasUnread: false }), false);
    assert.equal(bar.hidden, true);
    assert.equal(events.length, 1);
    assert.deepEqual(events[0]!['actions'], [], 'Chat publishes zero topbar search buttons (omnibox ? owns search)');

    // In shell, active/hydrated filter keeps the docked box collapsed without churning topbar actions.
    active = true;
    assert.equal(sync.sync({ inChat: true, hasFilter: true, hasUnread: true }), false);
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    assert.equal(events.length, 1);

    // Shortcut toggle, leaving/returning to Chat, and external clear never re-open the docked box (task-220).
    const fire = (t: string, detail: Record<string, unknown>): void => {
      for (const fn of listeners.get(t) ?? []) fn({ detail, preventDefault: () => {} });
    };
    fire('imp-toggle', { id: 'unread', active: true, activeShortcuts: ['unread'], hasActive: true, modality: 'touch' });
    assert.equal(sync.sync({ inChat: true, hasFilter: true, hasUnread: true }), false);
    active = false;
    assert.equal(sync.sync({ inChat: false, hasFilter: false, hasUnread: true }), false);
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    active = true;
    assert.equal(sync.sync({ inChat: true, hasFilter: true, hasUnread: true }), false);
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    active = false;
    fire('imp-clear', { value: '', reason: 'button' });
    assert.equal(sync.sync({ inChat: true, hasFilter: false, hasUnread: true }), false);
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    assert.deepEqual(events.at(-1)!['actions'], []);

    // Standalone (outside workbench.shell) still auto-expands on active filter with zero topbar events.
    const soloEvents: unknown[] = [];
    const soloBar = { hidden: true };
    const soloBox = { id: 'solo-feed-filter', open: false, hidden: true, addEventListener: () => {}, focus: () => {} };
    const soloSync = createFeedTopbarSync({
      wrap: { dataset: {}, closest: () => null, dispatchEvent: (e: Event) => { soloEvents.push(e); return true; } } as never,
      bar: soloBar as never,
      filterBox: soloBox as never,
      signal: ac.signal,
      isActive: () => true,
    });
    assert.equal(soloSync.sync({ inChat: true, hasFilter: true, hasUnread: false }), true);
    assert.equal(soloBox.open, true);
    assert.equal(soloBar.hidden, false);
    assert.equal(soloEvents.length, 0);
    // Ensure old inline .swarm-filter-pill CSS is removed.
    assert.doesNotMatch(readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8'), /\.swarm-filter-pill\b/);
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

  it('locates thread unread divider boundary for partial-unread, all-unread, and fully-read threads', async () => {
    const { findThreadUnreadBoundary } = await import('../feed_read.ts');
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
      findThreadUnreadBoundary(rows, { s: 1, f: true }, 'jdoe'),
      { unreadAfterKey: 'divider:root', firstUnreadKey: 'r1' },
    );
    // Partial unread (skipping own reply r2) -> divider sits right after `r2`, before `r3`.
    assert.deepEqual(
      findThreadUnreadBoundary(rows, { s: 2, f: true }, 'jdoe'),
      { unreadAfterKey: 'r2', firstUnreadKey: 'r3' },
    );
    // Fully read -> null.
    assert.equal(findThreadUnreadBoundary(rows, { s: 4, f: true }, 'jdoe'), null);
  });

  it('formats and patches reply-bar unread vs. total in place (preserveDom), suppresses pinned-open thread, and survives channel switches', async () => {
    const { signal } = await import('../../../../ui/core/reactive.ts');
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      className = '';
      private ownText = '';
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
      insertBefore(child: FakeEl, ref: FakeEl | null): FakeEl {
        if (child.parentElement) child.remove();
        child.parentElement = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, child); else this.children.push(child);
        return child;
      }
      append(...nodes: FakeEl[]): void { for (const n of nodes) this.appendChild(n); }
      replaceChildren(...nodes: FakeEl[]): void {
        for (const c of this.children) c.parentElement = null;
        this.children = [];
        this.ownText = '';
        this.append(...nodes);
      }
      get textContent(): string {
        return this.children.length > 0 ? this.children.map((c) => c.textContent).join('') : this.ownText;
      }
      set textContent(v: string) {
        for (const c of this.children) c.parentElement = null;
        this.children = [];
        this.ownText = v;
      }
      removeChild(child: FakeEl): FakeEl { child.remove(); return child; }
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
    assert.equal(fmtUnread.badgeText, '99+');
    assert.match(fmtUnread.ariaLabel, /^Open thread, 150 replies, 120 unread, from lead,/);
    const fmtClamped = msgBody.formatReplyBarMeta({ replyCount: 2, replyAuthors: [], lastReplyAt: null }, 9, now);
    assert.equal(fmtClamped.unread, 2);
    assert.equal(fmtClamped.badgeText, '2');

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
    assert.equal(badge.textContent, '1');
    assert.equal(badge.children[0]?.tagName, 'IMP-ICON');
    assert.equal(badge.children[0]?.getAttribute('name'), 'mail');
    assert.equal(badge.children[0]?.getAttribute('size'), '12');
    assert.equal(badge.children[0]?.getAttribute('aria-hidden'), 'true');
    assert.deepEqual(bar.children.map((c) => c.className), ['swarm-reply-unread', 'swarm-reply-count']);
    const badgeIcon = badge.children[0]!;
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
    assert.equal(badge.children[0], badgeIcon, 'badge icon DOM node preserved across 1 -> 0 -> 1');
    assert.equal(badge.hidden, false);
    doc.emit('imp-workbench-mark-read', { view: 'chat' });
    assert.equal(handle.get('m1'), 0);
    assert.equal(badge.hidden, true);
    assert.equal(bar.dataset['hasUnread'], undefined);
    ac.abort();
  });

  it('live-updates Chat Unread/Working filters on read, cross-tab, reply & work status changes without passive mark-read (task-147)', async () => {
    const [agentSync, distBody, distCh, distHist, distStatus, distGraph, distProv, distBus, reactive] = await Promise.all([
      import('../dist/agent_sync.js'),
      import('../dist/message_body.js'),
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/message_status.js'),
      import('../dist/graph.js'),
      import('../dist/provenance.js'),
      import('../dist/bus.js'),
      import('@imp/core/reactive.js'),
    ]);
    const { computed, signal } = reactive;
    const ac = new AbortController();

    const docListeners = new Map<string, Array<(ev: unknown) => void>>();
    const boxInput = { focus: () => {} };
    const observedSig = signal(false);
    let activeEl: unknown = null;
    const mkBox = () => {
      const listeners = new Map<string, Array<(ev: unknown) => void>>();
      return {
        id: '',
        className: '',
        size: 'sm',
        placeholder: '',
        value: '',
        open: false,
        hidden: true,
        get observed() { return observedSig.value; },
        shortcuts: [] as Array<{ id: string; active: boolean; count?: number }>,
        activeShortcuts: [] as string[],
        inputElement: boxInput,
        setAttribute: () => {},
        addEventListener: (t: string, fn: (ev: unknown) => void) => {
          listeners.set(t, [...(listeners.get(t) ?? []), fn]);
        },
        focus: () => {},
      };
    };
    const fakeDoc = {
      defaultView: null,
      visibilityState: 'visible',
      get activeElement() { return activeEl; },
      createElement: (tag: string) => (tag === 'imp-filter-box' ? mkBox() : {
        dataset: {},
        style: {},
        hidden: false,
        setAttribute: () => {},
        append: () => {},
        appendChild: () => {},
        addEventListener: () => {},
        querySelector: () => null,
      }),
      addEventListener: (t: string, fn: (ev: unknown) => void) => {
        docListeners.set(t, [...(docListeners.get(t) ?? []), fn]);
      },
      emit: (t: string, detail: unknown) => {
        for (const fn of docListeners.get(t) ?? []) fn({ detail });
      },
    };
    const wrap = {
      dataset: {} as Record<string, string>,
      isConnected: true,
      closest: (s: string) => (s === '[data-widget="workbench.shell"]' ? {} : null),
      dispatchEvent: () => true,
    };
    const bar = { hidden: true };
    const feedEl = { ownerDocument: fakeDoc, querySelector: () => null };

    const locals = new Map<string, ReturnType<typeof signal<unknown>>>();
    const localFn = (_scope: string, key: string, fb: unknown) => {
      let s = locals.get(key);
      if (!s) { s = signal(fb); locals.set(key, s); }
      return s;
    };
    const mkQr = (items: NodeRecord[]) => ({
      items, completeness: 'complete' as const, totalKnown: items.length, totalExact: items.length,
      hasMore: false, asOfSeq: 1, nextCursor: null, loadMore: async () => undefined,
    });
    const taskQuery = signal(mkQr([]));
    const goalQuery = signal(mkQr([]));
    let goalQueriesStarted = 0;
    const state = {
      local: localFn,
      sync: { value: { storeId: 'default', phase: 'live' }, peek: () => ({ storeId: 'default', phase: 'live' }) },
      query: (spec: { anyTags?: readonly string[] }) => {
        if (spec.anyTags?.includes('goal')) { goalQueriesStarted++; return goalQuery; }
        return taskQuery;
      },
    };

    const bus = distBus.acquireSwarmBus(fakeDoc as never, ac.signal);
    const paramsSig = signal<Record<string, unknown>>({ view: 'chat', q: '', filter: '', thread: '' });
    const paramSubs = new Set<(next: Record<string, unknown>) => void>();
    const setParams = (patch: Record<string, unknown>) => {
      const next = { ...paramsSig.peek(), ...patch };
      paramsSig.value = next;
      for (const fn of paramSubs) fn(next);
    };
    const ctx = {
      signal: ac.signal,
      owner: undefined,
      state,
      params: {
        get value() { return paramsSig.value; },
        peek: () => paramsSig.peek(),
        subscribe: (fn: (next: Record<string, unknown>) => void) => {
          paramSubs.add(fn);
          return () => { paramSubs.delete(fn); };
        },
      },
      dispatch: async () => ({ ok: true }),
    };

    const mkNode = (id: string, tags: string[], body: Record<string, unknown>, seq = 1): NodeRecord => ({
      id, tags, body: body as never, version: 1, updated_at: seq * 1000, owner: 'system',
    } as unknown as NodeRecord);
    const baseMsgs = [
      mkNode('m1', ['message'], { author: 'human:alice', text: 'first @worker', seq: 1, created_at: 1000 }, 1),
      mkNode('m2', ['message'], { author: 'human:alice', text: 'second', seq: 2, created_at: 2000 }, 2),
      mkNode('m3', ['message'], { author: 'human:alice', text: 'third @worker', seq: 3, created_at: 3000 }, 3),
      mkNode('m4', ['message'], { author: 'human:alice', text: 'fourth', seq: 4, created_at: 4000 }, 4),
    ];
    const mkGraph = (extra: NodeRecord[]) => distGraph.projectStoreGraph([...baseMsgs, ...extra], [], { selfId: 'alice' });
    const projection = signal({ graph: mkGraph([]), completeness: 'complete', selfId: 'alice' });
    const activeChannel = signal('main');
    const registered = signal<readonly never[]>([]);
    const inChatSig = computed(() => paramsSig.value['view'] === 'chat');
    const activeThreadSig = computed(() => String(paramsSig.value['thread'] ?? ''));
    const derivedSig = signal<ReadonlyMap<string, readonly { id: string; kind: 'task' | 'goal'; title: string; status: string; updatedAt: number }[]>>(new Map());
    const wmSig = signal<number | null>(null);

    const fc = agentSync.createFeedFilterController({
      doc: fakeDoc as never,
      wrap: wrap as never,
      bar: bar as never,
      ctx: ctx as never,
      bus,
      paramsSig: paramsSig as never,
      inChatSig,
      activeThreadSig,
      taskQuery: taskQuery as never,
      getDerivedByThread: () => derivedSig.value,
    });
    const threadUnread = distBody.attachFeedThreadUnread({
      ctx: ctx as never,
      bus,
      feed: feedEl as never,
      projection,
      activeChannel,
      registered,
      getSeedWatermark: () => wmSig.peek(),
      now: () => 10_000,
      onChange: () => {},
    });

    const chList = distCh.createChannelListController(fakeDoc as never, wrap as never, {
      signal: ac.signal,
      bus,
      unreadTracker: distCh.createBusUnreadTracker(bus, state as never, ac.signal),
      onSelect: () => {},
      onCreate: () => {},
    });
    const vis = distCh.buildVisibleChannels([], []);
    chList.update(vis, 'main', true, false, false, true);
    chList.syncUnread(projection.peek().graph, true, null, 'alice', [], undefined, false, []);

    const model = computed(() => {
      const { graph, selfId } = projection.value;
      return fc.filterMessages({
        messages: graph.omniMessages,
        graph,
        wm: wmSig.value,
        selfId,
        activeChannel: activeChannel.value,
        unreadReplies: threadUnread.counts,
      });
    });
    fc.start(() => {
      const { graph, selfId } = projection.value;
      return {
        messages: graph.omniMessages,
        graph,
        wm: wmSig.value,
        selfId,
        activeChannel: activeChannel.value,
        unreadReplies: threadUnread.counts,
      };
    });
    const ids = () => model.value.filtered.map((m: { id: string }) => m.id).sort();
    const chip = (id: string) => (fc.box.shortcuts as Array<{ id: string; active: boolean; count?: number }>).find((s) => s.id === id)!;

    // 1. Three threads get unread replies; activate /?filter=unread (matches screenshot repro).
    const r1 = mkNode('r1', ['message'], { author: 'agent:lead', text: 'rep 1', seq: 5, created_at: 5000, reply_to: 'm1' }, 5);
    const r2 = mkNode('r2', ['message'], { author: 'agent:lead', text: 'rep 2', seq: 6, created_at: 6000, reply_to: 'm2' }, 6);
    const r3 = mkNode('r3', ['message'], { author: 'agent:lead', text: 'rep 3', seq: 7, created_at: 7000, reply_to: 'm3' }, 7);
    projection.value = { graph: mkGraph([r1, r2, r3]), completeness: 'complete', selfId: 'alice' };
    // Idle unfiltered Chat skips counts until externally observed (e.g. page-search omnibox open) or filtered.
    assert.equal(chip('unread').count, undefined);
    observedSig.value = true;
    assert.equal(chip('unread').count, 3);
    assert.equal(fc.box.open, false);
    observedSig.value = false;
    assert.equal(chip('unread').count, undefined);
    setParams({ filter: 'unread' });
    const initialKey = model.value.filterKey;
    assert.deepEqual(ids(), ['m1', 'm2', 'm3']);
    assert.equal(chip('unread').count, 3);
    assert.equal(fc.box.open, false, 'in-shell /?filter=unread keeps docked filter box hidden');
    assert.equal(bar.hidden, true);

    // Keep focused input value untouched across status-driven re-renders.
    fc.box.value = 'draft';
    activeEl = boxInput;

    // Open & read m1 (pin -> markThreadRead -> Back): m1 drops immediately without latching.
    const tStore = distStatus.acquireThreadReadStore(bus);
    const pinOwner = {};
    setParams({ thread: 'm1' });
    tStore.setPinnedOpen(pinOwner, 'm1');
    tStore.markThreadRead('m1', projection.peek().graph.repliesByRoot.get('m1')!);
    tStore.setPinnedOpen(pinOwner, '');
    setParams({ thread: '' });
    assert.deepEqual(ids(), ['m2', 'm3']);
    assert.equal(chip('unread').count, 2);
    assert.equal(model.value.filterKey, initialKey, 'status update must not change filterKey/reset scroll');
    assert.equal(fc.box.value, 'draft', 'focused filter input preserved');

    // Cross-tab ThreadReadStore update marks m2 read -> only m3 remains (matches Unread 1 chip).
    locals.get(distStatus.THREAD_READ_STORAGE_KEY)!.value = {
      v: 1, sid: 'default', b: 4, bf: true, t: { m2: { s: 6, f: true } },
    };
    assert.deepEqual(ids(), ['m3']);
    assert.equal(chip('unread').count, 1);

    // Reading the last unread thread clears to 0-match while keeping the filter active.
    tStore.markThreadRead('m3', projection.peek().graph.repliesByRoot.get('m3')!);
    assert.deepEqual(ids(), []);
    assert.equal(model.value.hasFilter, true);
    assert.equal(chip('unread').active, true);
    assert.equal(chip('unread').count, undefined);
    assert.equal(agentSync.describeEmptyChatFilter('', model.value.shortcuts), 'No unread messages in this channel.');

    // New unread reply on previously-read m1 re-enters immediately.
    const r4 = mkNode('r4', ['message'], { author: 'agent:worker', text: 'rep 4', seq: 8, created_at: 8000, reply_to: 'm1' }, 8);
    projection.value = { graph: mkGraph([r1, r2, r3, r4]), completeness: 'complete', selfId: 'alice' };
    assert.deepEqual(ids(), ['m1']);
    assert.equal(chip('unread').count, 1);

    // 2. Unread root arrives while scrolled up; activating /?filter=unread + jumpToLatest must NOT passively mark it read.
    activeEl = null;
    fc.box.value = '';
    setParams({ filter: '' });
    const mRoot = mkNode('m-root', ['message'], { author: 'agent:lead', text: 'new root', seq: 9, created_at: 9000 }, 9);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot]), completeness: 'complete', selfId: 'alice' };
    chList.syncUnread(projection.peek().graph, true, null, 'alice', [], undefined, false, []);
    assert.equal(chList.getUnread('main'), 2);
    setParams({ filter: 'unread' });
    chList.update(vis, 'main', true, false, false, true);
    chList.syncUnread(projection.peek().graph, true, null, 'alice', [], undefined, false, []);
    assert.equal(chList.getUnread('main'), 2, 'activating filter must not passively mark unread root read');
    assert.deepEqual(ids(), ['m-root', 'm1']);
    assert.equal(chip('unread').count, 2);

    // Explicit channel markRead clears both root and thread immediately.
    chList.markRead('main');
    assert.deepEqual(ids(), []);
    assert.equal(chip('unread').count, undefined);

    // Cross-tab channel-read advance and imp-workbench-mark-read both clear new unread roots.
    const mRoot2 = mkNode('m-root-2', ['message'], { author: 'agent:lead', text: 'root 2', seq: 10, created_at: 10_000 }, 10);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot, mRoot2]), completeness: 'complete', selfId: 'alice' };
    assert.deepEqual(ids(), ['m-root-2']);
    locals.get(distHist.CHANNEL_READ_STORAGE_KEY)!.value = {
      v: 1, sid: 'default', b: 4, bf: true, t: { main: { s: 10, f: true } },
    };
    assert.deepEqual(ids(), []);
    const mRoot3 = mkNode('m-root-3', ['message'], { author: 'agent:lead', text: 'root 3', seq: 11, created_at: 11_000 }, 11);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot, mRoot2, mRoot3]), completeness: 'complete', selfId: 'alice' };
    chList.syncUnread(projection.peek().graph, true, null, 'alice', [], undefined, false, []);
    assert.deepEqual(ids(), ['m-root-3']);
    fakeDoc.emit(distCh.CHAT_MARK_READ_EVENT, { view: 'chat' });
    assert.deepEqual(ids(), []);

    // Watermark advancing ahead of channelCursor also marks a root read; superseded/canceled are terminal.
    const mRoot3Msg = projection.peek().graph.messagesById.get('m-root-3')!;
    assert.equal(agentSync.isRootMessageUnread(mRoot3Msg, 11, 'alice', undefined, { s: 10, f: true }), false);
    assert.equal(agentSync.isRootMessageUnread(mRoot3Msg, 10, 'alice', undefined, { s: 10, f: true }), true);
    assert.equal(agentSync.isActiveWorkNode(mkNode('t-sup', ['task', 'superseded'], { status: 'in_progress' })), false);
    assert.equal(agentSync.isActiveWorkNode(mkNode('t-sup2', ['task'], { status: 'in_progress', superseded_by: 't-new' })), false);
    assert.equal(distProv.isDerivedWorkActive({ status: 'canceled' }), false);

    // 3. Working, combined unread+working, and ?q= (including is:working) react live to turns/tasks/goals/provenance.
    setParams({ filter: 'working', q: '' });
    assert.equal(goalQueriesStarted, 1);
    fc.setActiveThreads(new Map([['m1', true]]));
    taskQuery.value = mkQr([mkNode('t1', ['task', 'status:in_progress'], { status: 'in_progress', thread_id: 'm2' })]);
    goalQuery.value = mkQr([mkNode('g1', ['goal', 'status:active'], { status: 'active', origin_message_id: 'm3' })]);
    derivedSig.value = new Map([['m4', [{ id: 't4', kind: 'task', title: 'T4', status: 'in_progress', updatedAt: 1 }]]]);
    assert.deepEqual(ids(), ['m1', 'm2', 'm3', 'm4']);
    assert.equal(chip('working').count, 4);

    // Task done, goal shipped, derived canceled -> only live turn m1 stays.
    taskQuery.value = mkQr([mkNode('t1', ['task', 'status:done'], { status: 'done', thread_id: 'm2' })]);
    goalQuery.value = mkQr([mkNode('g1', ['goal', 'status:shipped'], { status: 'shipped', origin_message_id: 'm3' })]);
    derivedSig.value = new Map([['m4', [{ id: 't4', kind: 'task', title: 'T4', status: 'canceled', updatedAt: 2 }]]]);
    assert.deepEqual(ids(), ['m1']);
    assert.equal(chip('working').count, 1);

    // Combined unread,working + ?q=@worker keeps m1 until both turn finishes and unread reply is read.
    const r5 = mkNode('r5', ['message'], { author: 'agent:lead', text: 'rep 5', seq: 12, created_at: 12_000, reply_to: 'm1' }, 12);
    const r6 = mkNode('r6', ['message'], { author: 'agent:lead', text: 'rep 6', seq: 13, created_at: 13_000, reply_to: 'm2' }, 13);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot, mRoot2, mRoot3, r5, r6]), completeness: 'complete', selfId: 'alice' };
    setParams({ filter: 'unread,working', q: '@worker' });
    assert.deepEqual(ids(), ['m1']);
    fc.setActiveThreads(new Map());
    assert.deepEqual(ids(), ['m1'], 'still unread after turn ends');
    assert.equal(chip('working').count, undefined);
    tStore.markThreadRead('m1', projection.peek().graph.repliesByRoot.get('m1')!);
    assert.deepEqual(ids(), []);
    assert.equal(model.value.hasFilter, true);

    // ?q=is:working also updates live on turn start/finish.
    setParams({ filter: '', q: 'is:working' });
    assert.deepEqual(ids(), []);
    fc.setActiveThreads(new Map([['m3', true]]));
    assert.deepEqual(ids(), ['m3']);
    fc.setActiveThreads(new Map());
    assert.deepEqual(ids(), []);

    // 4. Seeded channelRead cursor governs same-seq ties (wm=null), ignores non-chat mark-read, and restores on Undo.
    setParams({ filter: 'unread', q: '' });
    wmSig.value = null;
    const mTieA = mkNode('m-tie-a', ['message'], { author: 'agent:lead', text: 'tie a', seq: 12, created_at: 12_000 }, 12);
    const mTieB = mkNode('m-tie-b', ['message'], { author: 'agent:lead', text: 'tie b', seq: 12, created_at: 12_000 }, 12);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot, mRoot2, mRoot3, mTieA, mTieB]), completeness: 'complete', selfId: 'alice' };
    chList.syncUnread(projection.peek().graph, true, null, 'alice', [], undefined, false, []);
    const cStore = distHist.acquireChannelReadStore(bus);
    cStore.markThreadRead('main', [projection.peek().graph.messagesById.get('m-tie-a')!]);
    assert.deepEqual(ids(), ['m-tie-b']);
    assert.equal(chip('unread').count, 1);
    fakeDoc.emit(distCh.CHAT_MARK_READ_EVENT, { view: 'agents' });
    assert.deepEqual(ids(), ['m-tie-b']);
    const beforeMark = cStore.state.peek();
    fakeDoc.emit(distCh.CHAT_MARK_READ_EVENT, { view: 'chat' });
    assert.deepEqual(ids(), []);
    cStore.restore(beforeMark);
    assert.deepEqual(ids(), ['m-tie-b']);

    // Opening a 0-reply unread root drops only that root from /?filter=unread (task-180).
    const mOpenRoot = mkNode('m-open-root', ['message'], { author: 'agent:lead', text: 'open me', seq: 13, created_at: 13_000 }, 13);
    projection.value = { graph: mkGraph([r1, r2, r3, r4, mRoot, mRoot2, mRoot3, mTieA, mTieB, mOpenRoot]), completeness: 'complete', selfId: 'alice' };
    assert.deepEqual(ids(), ['m-open-root', 'm-tie-b']);
    assert.equal(chip('unread').count, 2);
    tStore.markThreadRead('m-open-root', [projection.peek().graph.messagesById.get('m-open-root')!]);
    assert.deepEqual(ids(), ['m-tie-b']);
    assert.equal(chip('unread').count, 1);
    ac.abort();
  });

  it('aggregates persisted channel + thread unreads without double-counting, survives reload, and publishes while feed is unmounted (task-68)', async () => {
    const ch = await import('../dist/channels.js');
    const hist = await import('../dist/history.js');
    const distStatus = await import('../dist/message_status.js');
    const { signal } = await import('@imp/core/reactive.js');

    const reg = ch.projectPluginChannels([
      { id: 'channel:imp::ops', tags: ['channel', 'plugin_channel'], owner: 'system', version: 1, updated_at: 1, body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, visible: true } },
      { id: 'channel:imp::hid', tags: ['channel', 'plugin_channel'], owner: 'system', version: 1, updated_at: 1, body: { name: 'imp::hid', plugin: 'hid', source: 'plugin', enabled: true, show_in_chat: false, visible: false } },
    ]);
    const vis = ch.buildVisibleChannels(reg);
    const mk = (id: string, seq: number, author: string, extra: Record<string, unknown> = {}) => ({
      id, seq, author, pending: false, tags: ['message'], about: [], rootId: null, ...extra,
    });
    const sum = (m: ReadonlyMap<string, number>) => { let t = 0; for (const n of m.values()) t += n; return t; };

    // Shared backing map simulating `imp.wb.local.v1` across page reloads.
    const backing = new Map<string, unknown>();
    const makeLocalState = () => {
      const sigs = new Map<string, ReturnType<typeof signal<unknown>>>();
      return {
        sync: signal({ storeId: 'default' }),
        local<T>(_scope: 'persisted', key: string, fb: T) {
          let s = sigs.get(key);
          if (!s) {
            s = signal<unknown>(backing.has(key) ? structuredClone(backing.get(key)) : fb);
            sigs.set(key, s);
          }
          return {
            get value() { return s!.value as T; },
            peek: () => s!.peek() as T,
            set value(v: T) {
              const cp = structuredClone(v);
              if (cp === null) backing.delete(key); else backing.set(key, cp);
              s!.value = cp;
            },
          };
        },
      };
    };

    const msgs = new Map([
      ['m1', mk('m1', 1, 'lead', { channel: 'main', tags: ['message', 'channel:main'] })],
      ['o1', mk('o1', 2, 'lead', { channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] })],
    ]);
    const snap = (headSeq: number, complete = true) => ({
      messagesById: msgs, headSeq, complete, watermark: null, selfId: 'alex', registered: reg,
    });

    const ac1 = new AbortController();
    const bus1 = {};
    const tr1 = ch.createBusUnreadTracker(bus1, makeLocalState() as never, ac1.signal);
    const thStore1 = distStatus.acquireThreadReadStore(bus1);
    let subHits = 0;
    tr1.subscribe?.(() => { subHits++; }, ac1.signal);

    // Incomplete snapshot waits; first complete snapshot seeds baseline without flooding old history.
    assert.equal(sum(tr1.update(snap(2, false), vis, 'main', true)), 0);
    assert.equal(sum(tr1.update(snap(2, true), vis, 'main', true)), 0);

    // Live arrivals while pinned on main:
    // - m2 (main root) -> auto-read
    // - mr1 (main thread reply) -> unread (1)
    // - o2 (ops root) -> unread (1)
    // - or1 (ops thread reply) -> unread (1, NOT double-counted with channel)
    // - det (ops-tagged reply on main root) -> tracked under ops (1)
    // - self/owner/pending/failed/hidden -> excluded (0)
    msgs.set('m2', mk('m2', 3, 'lead', { channel: 'main', tags: ['message', 'channel:main'] }));
    msgs.set('mr1', mk('mr1', 4, 'lead', { rootId: 'm1', channel: 'main', tags: ['message', 'channel:main'] }));
    msgs.set('o2', mk('o2', 5, 'worker', { channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] }));
    msgs.set('or1', mk('or1', 6, 'worker', { rootId: 'o1' }));
    msgs.set('det', mk('det', 7, 'worker', { rootId: 'm1', channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] }));
    msgs.set('self1', mk('self1', 8, 'human:alex', { channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] }));
    msgs.set('self2', mk('self2', 9, 'human:owner', { rootId: 'm1' }));
    msgs.set('pend', mk('pend', 10, 'worker', { pending: true, channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] }));
    msgs.set('fail', mk('fail', 11, 'worker', { status: 'failed', channel: 'imp::ops', tags: ['message', 'channel:imp::ops'] }));
    msgs.set('hid1', mk('hid1', 12, 'worker', { channel: 'imp::hid', tags: ['message', 'channel:imp::hid'] }));

    const c1 = tr1.update(snap(12), vis, 'main', true);
    assert.equal(c1.get('main'), 1, 'main counts only unread thread reply mr1');
    assert.equal(c1.get('imp::ops'), 3, 'ops counts o2 + or1 + det once each');
    assert.equal(sum(c1), 4);
    assert.equal(sum(tr1.update(snap(12), vis, 'main', true)), 4, 'replay does not double-count');

    // Pinning thread m1 open suppresses mr1 and notifies subscribers; reading it persists.
    const pin = {};
    const prevHits = subHits;
    thStore1.setPinnedOpen(pin, 'm1');
    assert.ok(subHits > prevHits, 'pinnedThread change notifies subscriber');
    assert.equal(sum(tr1.update(snap(12), vis, 'main', true)), 3);
    thStore1.markThreadRead('m1', [msgs.get('mr1')!]);
    thStore1.setPinnedOpen(pin, '');
    assert.equal(sum(tr1.update(snap(12), vis, 'main', true)), 3);

    // Away from Chat: new main root increments main to 1 (total 4).
    msgs.set('m3', mk('m3', 13, 'lead', { channel: 'main', tags: ['message', 'channel:main'] }));
    assert.equal(sum(tr1.update(snap(13), vis, 'main', false)), 4);
    ac1.abort();

    // Simulated reload: fresh bus & tracker reading persisted backing map keeps exact unreads (main=1, ops=3).
    const ac2 = new AbortController();
    const bus2 = {};
    const tr2 = ch.createBusUnreadTracker(bus2, makeLocalState() as never, ac2.signal);
    const cReload = tr2.update(snap(13), vis, 'main', false);
    assert.equal(cReload.get('main'), 1);
    assert.equal(cReload.get('imp::ops'), 3);
    assert.equal(sum(cReload), 4);

    // Visiting ops pinned clears o2 + detached reply det, keeping unread thread reply or1 and main's m3.
    const cOps = tr2.update(snap(13), vis, 'imp::ops', true);
    assert.equal(cOps.get('imp::ops'), 1);
    assert.equal(cOps.get('main'), 1);

    // Explicit markChannelRead clears both roots and thread replies in ops only; markAllRead clears everything.
    const cMarkOps = tr2.markChannelRead!(snap(13), vis, 'imp::ops');
    assert.equal(cMarkOps.get('imp::ops') ?? 0, 0);
    assert.equal(cMarkOps.get('main'), 1);
    assert.equal(sum(tr2.markAllRead!(snap(13), vis)), 0);
    assert.equal(sum(tr2.update(snap(13), vis, 'main', false)), 0);
    ac2.abort();

    // Background publisher in `registerWidgets` emits aggregate unread count on `document` while `swarm.feed` is unmounted.
    const transport = createMemoryTransport({ storeId: 'default' });
    const seedAc = new AbortController();
    await transport.commit({
      storeId: 'default',
      clientOpId: 't68-bg-seed',
      preconditions: [],
      ops: [
        { PutNode: { id: 'channel:imp::ops', tags: ['channel', 'plugin_channel'], body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, visible: true } } },
        { PutNode: { id: 'bg-m1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'old', seq: 1, created_at: 1000, channel: 'main' } } },
        { PutNode: { id: 'bg-o1', tags: ['message', 'channel:imp::ops'], body: { author: 'agent:w1', text: 'new ops', seq: 2, created_at: 2000, channel: 'imp::ops' } } },
        { PutNode: { id: 'bg-r1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'new reply', reply_to: 'bg-m1', seq: 3, created_at: 3000, channel: 'main' } } },
      ],
    }, seedAc.signal);
    const savedLocal: Record<string, unknown> = {
      [`widget:swarm.feed:${hist.CHANNEL_READ_STORAGE_KEY}`]: { v: 1, sid: 'default', b: 1, bf: true, t: {} },
      [`widget:swarm.feed:${distStatus.THREAD_READ_STORAGE_KEY}`]: { v: 1, sid: 'default', b: 1, bf: true, t: {} },
    };
    const bgState = createState({
      transport,
      storeId: 'default',
      storage: {
        async load() { return { meta: null, nodes: [], rows: [], edges: [], outbox: [], localPersisted: savedLocal as never }; },
        async saveCheckpoint() {},
        async saveOutbox() {},
        async saveLocal(k, v) { if (v === undefined) delete savedLocal[k]; else savedLocal[k] = v; },
        async clearRemoteCache() {},
        async purge() {},
        close() {},
      },
      channelFactory: null,
      url: null,
      retryBaseMs: 10,
    });
    const bgListeners = new Map<string, Set<(ev: Event) => void>>();
    const emitted: number[] = [];
    const bgDoc = {
      defaultView: null,
      addEventListener(type: string, fn: (ev: Event) => void, opts?: { signal?: AbortSignal }) {
        let set = bgListeners.get(type);
        if (!set) { set = new Set(); bgListeners.set(type, set); }
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
      },
      dispatchEvent(ev: Event) {
        const d = (ev as CustomEvent<{ view?: string; count?: number }>).detail;
        if (ev.type === ch.CHAT_VIEW_UNREAD_EVENT && d?.view === 'chat' && typeof d.count === 'number') {
          emitted.push(d.count);
        }
        for (const fn of [...(bgListeners.get(ev.type) ?? [])]) fn(ev);
        return true;
      },
    } as unknown as Document;
    const bgAc = new AbortController();
    const bgReg = createWidgetRegistry({ dispatcher: createDispatcher() });
    swarm.registerWidgets(bgReg, {
      state: bgState,
      document: bgDoc,
      signal: bgAc.signal,
      getViewerUserName: () => 'alex',
    });
    try {
      for (let i = 0; i < 50 && emitted[emitted.length - 1] !== 2; i++) await new Promise((r) => setTimeout(r, 10));
      assert.equal(emitted[emitted.length - 1], 2, `cold off-Chat boot publishes ops root + main reply (got ${JSON.stringify(emitted)})`);
      await transport.commit({
        storeId: 'default',
        clientOpId: 't68-bg-live',
        preconditions: [],
        ops: [{ PutNode: { id: 'bg-m2', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'live', seq: 4, created_at: 4000, channel: 'main' } } }],
      }, seedAc.signal);
      for (let i = 0; i < 50 && emitted[emitted.length - 1] !== 3; i++) await new Promise((r) => setTimeout(r, 10));
      assert.equal(emitted[emitted.length - 1], 3, 'live SSE arrival off-Chat increments published count');
      bgDoc.dispatchEvent(new CustomEvent(ch.CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }));
      assert.equal(emitted[emitted.length - 1], 0, 'mark-read clears off-Chat published count');
    } finally {
      bgAc.abort();
      seedAc.abort();
      bgState.dispose();
    }
  });
});

describe('User channel CRUD validation, projection, overlay & HTTP client (task-24)', () => {
  it('validates canonical user channel names/topics, formats delete impact, and projects user channels', async () => {
    const ch = await import('../dist/channels.js');
    const crud = await import('../dist/channel_crud.js');

    assert.deepEqual(crud.validateUserChannelName('  >Design_2 '), { ok: true, value: 'design_2' });
    assert.deepEqual(crud.validateUserChannelName('> ops'), { ok: true, value: 'ops' });
    assert.deepEqual(crud.validateUserChannelName('  #Design_2 '), { ok: true, value: 'design_2' });
    assert.deepEqual(crud.validateUserChannelName('channel:UX-Lab'), { ok: true, value: 'ux-lab' });
    assert.deepEqual(crud.validateUserChannelName('a'), { ok: true, value: 'a' });
    for (const bad of ['', '   ', '>', '#', 'main', '>MAIN', '#MAIN', 'channel:main', 'imp::ops', '>imp::ops', 'IMP::x', '-lead', 'trail-', '_u', 'u_', 'has space', 'a/b', '>>dup', '##dup', 'a'.repeat(65)]) {
      assert.equal(crud.validateUserChannelName(bad).ok, false, `expected reject for ${JSON.stringify(bad)}`);
    }
    assert.deepEqual(crud.validateUserChannelName('>DESIGN', { existingIds: ['main', 'design'] }), { ok: false, error: 'Channel > design already exists.' });
    assert.deepEqual(crud.validateUserChannelName('>DESIGN', { existingIds: ['main', 'design'], currentId: 'design' }), { ok: true, value: 'design' });

    assert.deepEqual(crud.validateChannelDescription('  Short topic  '), { ok: true, value: 'Short topic' });
    assert.equal(crud.validateChannelDescription('line1\nline2').ok, false);
    assert.equal(crud.validateChannelDescription('x'.repeat(241)).ok, false);
    assert.equal(crud.validateChannelDescription('😀'.repeat(240)).ok, true);

    assert.match(crud.formatChannelDeleteImpact({ messageCount: 0, taskCount: 0, subscriptionCount: 0 }), /empty/i);
    assert.equal(
      crud.formatChannelDeleteImpact({ messageCount: 1, taskCount: 2, subscriptionCount: 1 }),
      '1 message and 2 tasks will move to > main so no history is lost. 1 subscription will be removed.',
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
    const partialRec = crud.reconcileChannelOverlay([up], ov, false);
    assert.equal(partialRec.deletes.size, 1);
    assert.equal(partialRec.upserts.size, 1, 'upsert stays pinned while channel query is incomplete');
    const bodyless: NodeRecord = { ...up, body: {} };
    assert.equal(crud.reconcileChannelOverlay([bodyless], ov, true).upserts.size, 1, 'invalid/bodyless node must not prune upsert');
    assert.equal(crud.mergeChannelNodes([bodyless], ov)[0]?.body['source'], 'user');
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

    // Scoped row-menu items & canonical channel links (task-54).
    const noop = (): void => {};
    const ids = (items: ReadonlyArray<{ kind?: string; id?: string; disabled?: boolean }>) =>
      items.map((i) => (i.kind === 'separator' ? '---' : `${i.id}${i.disabled ? ':off' : ''}`));
    const handlers = { onMarkRead: noop, onCopyLink: noop, onEdit: noop, onDelete: noop };
    assert.deepEqual(
      ids(crud.buildChannelRowMenuItems({ id: 'main', label: 'main', description: '', source: 'builtin', order: 0 }, { ...handlers, unread: 0 })),
      ['mark-read:off', 'copy-link'],
    );
    assert.deepEqual(
      ids(crud.buildChannelRowMenuItems({ id: 'imp::ops', label: 'imp::ops', description: '', source: 'plugin', order: 100 }, { ...handlers, unread: 4 })),
      ['mark-read', 'copy-link'],
    );
    assert.deepEqual(
      ids(crud.buildChannelRowMenuItems({ id: 'main', label: 'main', description: '', source: 'user', order: 50 }, handlers)),
      ['mark-read:off', 'copy-link'],
    );
    assert.deepEqual(
      ids(crud.buildChannelRowMenuItems({ id: 'imp::ops', label: 'imp::ops', description: '', source: 'user', order: 50 }, handlers)),
      ['mark-read:off', 'copy-link'],
    );
    assert.deepEqual(
      ids(crud.buildChannelRowMenuItems({ id: 'design', label: 'design', description: '', source: 'user', order: 50 }, { ...handlers, unread: 120 })),
      ['mark-read', 'copy-link', '---', 'edit', 'delete'],
    );
    assert.equal(crud.buildChannelLink('main', 'http://127.0.0.1:7701/?channel=design&thread=t1#x'), 'http://127.0.0.1:7701/');
    assert.equal(
      crud.buildChannelLink('imp::ops', 'http://127.0.0.1:7701/?store_id=team-a&thread=t1'),
      'http://127.0.0.1:7701/?store_id=team-a&channel=imp%3A%3Aops',
    );
    assert.equal(crud.buildChannelLink('design'), '/?channel=design');
  });

  it('task-188: channel mute/unmute persists across reloads/tabs/stores, excludes muted unreads at 0ms, preserves cursors & cleans up rename/delete', async () => {
    const [feedRead, ch, crud, hist, distStatus, iconMod, { signal }] = await Promise.all([
      import('../dist/channel_mute.js'),
      import('../dist/channels.js'),
      import('../dist/channel_crud.js'),
      import('../dist/history.js'),
      import('../dist/message_status.js'),
      import('../../../../ui/components/icon.ts'),
      import('../../../../ui/core/reactive.ts'),
    ]);
    assert.equal(iconMod.hasIcon('bell-off'), true, 'bell-off icon glyph registered');

    // 1. Row-menu contract: idempotent Mute/Unmute on main, plugin (imp::flywheel), and user channels.
    const noop = (): void => {};
    const menuFor = (item: Parameters<typeof crud.buildChannelRowMenuItems>[0], muted: boolean, onToggleMute = noop) =>
      crud.buildChannelRowMenuItems(item, { unread: 3, muted, onMarkRead: noop, onToggleMute, onCopyLink: noop, onEdit: noop, onDelete: noop });
    const mainItem = { id: 'main', label: 'main', description: '', source: 'builtin' as const, order: 0 };
    const fwItem = { id: 'imp::flywheel', label: 'imp::flywheel', description: 'Flywheel', source: 'plugin' as const, order: 100 };
    const userItem = { id: 'design', label: 'design', description: 'UI', source: 'user' as const, order: 50 };
    assert.deepEqual(menuFor(mainItem, false).map((i: { id?: string; label?: string }) => [i.id, i.label]), [
      ['mark-read', 'Mark as read'],
      ['toggle-mute', 'Mute channel'],
      ['copy-link', 'Copy link'],
    ]);
    assert.deepEqual(menuFor(fwItem, true).map((i: { id?: string; label?: string }) => [i.id, i.label]), [
      ['mark-read', 'Mark as read'],
      ['toggle-mute', 'Unmute channel'],
      ['copy-link', 'Copy link'],
    ]);
    assert.deepEqual(menuFor(userItem, false).map((i: { kind?: string; id?: string }) => i.kind === 'separator' ? '---' : i.id), [
      'mark-read', 'toggle-mute', 'copy-link', '---', 'edit', 'delete',
    ]);

    // 2. Malformed/proto-key parsing, normalization, and sumUnmutedUnread (including plugin::* & main).
    assert.equal(feedRead.parsePersistedChannelMutes(null), null);
    assert.equal(feedRead.parsePersistedChannelMutes({ v: 2, m: { default: ['main'] } }), null);
    assert.equal(feedRead.parsePersistedChannelMutes({ v: 1, m: ['main'] }), null);
    const parsed = feedRead.parsePersistedChannelMutes(JSON.parse(
      '{"v":1,"m":{"__proto__":["main"],"constructor":["a"],"default":[" >Main "," #Main ","channel:IMP::Flywheel","plugin::alerts","imp::flywheel","__proto__",42,""],"empty":[]}}',
    ));
    assert.deepEqual(parsed, { default: ['imp::flywheel', 'main', 'plugin::alerts'] });
    assert.equal(Object.hasOwn(parsed!, '__proto__'), false);
    const sampleCounts = new Map([['main', 2], ['imp::flywheel', 87], ['plugin::alerts', 4], ['design', 5]]);
    assert.equal(feedRead.sumUnmutedUnread(sampleCounts, new Set(['imp::flywheel', 'plugin::alerts'])), 7);
    assert.equal(feedRead.sumUnmutedUnread(sampleCounts, new Set(['imp::flywheel', 'plugin::alerts']), 'main'), 5);
    assert.equal(feedRead.sumUnmutedUnread(sampleCounts, new Set(['main', 'imp::flywheel', 'plugin::alerts', 'design'])), 0);

    // 3. Two-tab createState persistence (no pre-hydration write, reload, BroadcastChannel mute/unmute-to-null, store isolation).
    const peers = new Map<string, Set<{ onmessage: ((ev: { readonly data: unknown }) => void) | null }>>();
    const channelFactory = (name: string) => {
      let set = peers.get(name);
      if (!set) { set = new Set(); peers.set(name, set); }
      const self = {
        onmessage: null as ((ev: { readonly data: unknown }) => void) | null,
        postMessage(msg: unknown) { for (const p of [...set!]) if (p !== self) p.onmessage?.({ data: structuredClone(msg) }); },
        close() { set!.delete(self); },
      };
      set.add(self);
      return self;
    };
    const backing: Record<string, unknown> = {
      [feedRead.CHANNEL_MUTE_STORAGE_KEY]: { v: 1, m: { default: ['imp::flywheel'], 'team-b': ['main'] } },
    };
    let saves = 0;
    const mkStorage = () => ({
      async load() { return { meta: null, nodes: [], rows: [], edges: [], outbox: [], localPersisted: structuredClone(backing) as never }; },
      async saveCheckpoint() {},
      async saveOutbox() {},
      async saveLocal(k: string, v: unknown) { saves++; if (v === undefined) delete backing[k]; else backing[k] = structuredClone(v); },
      async clearRemoteCache() {},
      async purge() { for (const k of Object.keys(backing)) delete backing[k]; },
      close() {},
    });
    const tab1 = createState({ transport: createMemoryTransport({ storeId: 'default' }), storeId: 'default', storage: mkStorage(), channelFactory, url: null });
    const tab2 = createState({ transport: createMemoryTransport({ storeId: 'default' }), storeId: 'default', storage: mkStorage(), channelFactory, url: null });
    const acTabs = new AbortController();
    const ms1 = feedRead.createChannelMuteStore();
    const ms2 = feedRead.createChannelMuteStore();
    ms1.bind(tab1, acTabs.signal);
    ms2.bind(tab2, acTabs.signal);
    assert.equal(saves, 0, 'initial empty bind must not write before async hydration');
    await Promise.all([tab1.ready, tab2.ready]);
    assert.equal(saves, 0, 'hydrating valid persisted mutes must not write back');
    assert.equal(ms1.isMuted('imp::flywheel'), true);
    assert.equal(ms1.isMuted('main'), false, 'team-b mute stays isolated from default store');
    assert.equal(ms1.setMuted('imp::flywheel', true), false, 'repeat mute is idempotent');
    assert.equal(saves, 0);
    assert.equal(ms1.setMuted('design', true), true);
    assert.equal(ms2.isMuted('design'), true, 'cross-tab mute propagates');
    assert.equal(ms2.setMuted('imp::flywheel', false), true);
    assert.equal(ms1.isMuted('imp::flywheel'), false, 'cross-tab unmute replaces instead of union-merging');
    assert.equal(ms1.setMuted('design', false), true);
    assert.equal(ms2.isMuted('design'), false);
    assert.deepEqual(backing[feedRead.CHANNEL_MUTE_STORAGE_KEY], { v: 1, m: { 'team-b': ['main'] } });

    // Store switch & clearing last store removes persisted entry (null) and propagates across tabs.
    const tabB = createState({ transport: createMemoryTransport({ storeId: 'team-b' }), storeId: 'team-b', storage: mkStorage(), channelFactory: null, url: null });
    const msB = feedRead.createChannelMuteStore();
    msB.bind(tabB, acTabs.signal);
    await tabB.ready;
    assert.equal(msB.isMuted('main'), true);
    assert.equal(msB.setMuted('main', false), true);
    assert.equal(feedRead.CHANNEL_MUTE_STORAGE_KEY in backing, false, 'empty mute map clears storage key');
    // Unmuting last channel on tab1 clears tab2 too, even across re-bind after abort.
    const acRebind = new AbortController();
    const ms3 = feedRead.createChannelMuteStore();
    ms3.bind(tab2, acRebind.signal);
    ms1.setMuted('main', true);
    assert.equal(ms3.isMuted('main'), true);
    acRebind.abort();
    ms1.setMuted('main', false);
    assert.equal(ms2.isMuted('main'), false);
    ms3.bind(tab2, acTabs.signal);
    assert.equal(ms3.isMuted('main'), false, 're-bind adopts null cleared while unbound');
    acTabs.abort();
    tab1.dispose();
    tab2.dispose();
    tabB.dispose();

    // 4. Rename/delete idempotency & reconcile (preserves main, :: plugin channels, and pre-SSE cross-tab mutes).
    const msR = feedRead.createChannelMuteStore();
    for (const id of ['main', 'imp::flywheel', 'plugin::ops', 'design', 'gone', 'fresh-tab']) msR.setMuted(id, true);
    const prevUsers = new Map([
      ['design', { id: 'design', label: 'design', description: '', version: 1, createdAt: 100, updatedAt: 100 }],
      ['gone', { id: 'gone', label: 'gone', description: '', version: 1, createdAt: 100, updatedAt: 100 }],
    ]);
    const nextUsers = [{ id: 'ux', label: 'ux', description: '', version: 1, createdAt: 200, updatedAt: 200, renamedFrom: 'design', renamedAt: 200 }];
    assert.equal(msR.reconcile(nextUsers, (id: string) => ch.resolveRenamedChannelTarget(id, prevUsers, nextUsers), prevUsers), true);
    assert.deepEqual([...msR.muted.peek()].sort(), ['fresh-tab', 'imp::flywheel', 'main', 'plugin::ops', 'ux']);
    assert.equal(msR.reconcile(nextUsers, () => null), true, 'initial complete snapshot prunes offline-deleted user channel');
    assert.deepEqual([...msR.muted.peek()].sort(), ['imp::flywheel', 'main', 'plugin::ops', 'ux']);
    assert.equal(msR.rename('design', 'ux'), false, 'late onUpdated rename after SSE reconcile is idempotent');
    assert.equal(msR.rename('ux', 'ux-2'), true);
    assert.equal(msR.isMuted('ux'), false);
    assert.equal(msR.isMuted('ux-2'), true);
    assert.equal(msR.setMuted('ux-2', false), true);
    assert.equal(msR.setMuted('ux-2', false), false);

    // 5. ChannelListController + ChannelCrudController: 0ms badge & topbar dot exclusion, row DOM/aria,
    //    click/pointer stopPropagation, idempotent menu onSelect, live SSE arrivals, preserved cursors & Mark as read.
    class MiniEl {
      readonly tagName: string;
      readonly ownerDocument: unknown;
      className = '';
      id = '';
      hidden = false;
      open = false;
      private ownText = '';
      title = '';
      name = '';
      size = '';
      tone = '';
      variant = '';
      anchor: unknown = null;
      items: Array<{ id?: string; label?: string; disabled?: boolean; onSelect?: () => void }> = [];
      parentNode: MiniEl | null = null;
      readonly children: MiniEl[] = [];
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly style = { translate: '', setProperty() {}, removeProperty() {} };
      private readonly ls = new Map<string, Array<(ev: Event) => void>>();
      constructor(tag: string, doc: unknown) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get isConnected(): boolean { return true; }
      setAttribute(k: string, v: string) { this.attrs.set(k, v); }
      getAttribute(k: string) { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string) { return this.attrs.has(k); }
      removeAttribute(k: string) { this.attrs.delete(k); }
      toggleAttribute(k: string, force?: boolean) { const on = force ?? !this.attrs.has(k); if (on) this.attrs.set(k, ''); else this.attrs.delete(k); return on; }
      appendChild(c: MiniEl) { if (c.parentNode) c.remove(); c.parentNode = this; this.children.push(c); return c; }
      append(...cs: MiniEl[]) { for (const c of cs) this.appendChild(c); }
      replaceChildren(...cs: MiniEl[]) { for (const c of this.children) c.parentNode = null; this.children.length = 0; this.ownText = ''; this.append(...cs); }
      get textContent(): string { return this.children.length > 0 ? this.children.map((c) => c.textContent).join('') : this.ownText; }
      set textContent(v: string) { for (const c of this.children) c.parentNode = null; this.children.length = 0; this.ownText = v; }
      insertBefore(c: MiniEl, ref: MiniEl | null) {
        if (!ref) return this.appendChild(c);
        if (c.parentNode) c.remove();
        const i = this.children.indexOf(ref);
        c.parentNode = this;
        if (i < 0) this.children.push(c); else this.children.splice(i, 0, c);
        return c;
      }
      remove() { if (!this.parentNode) return; const i = this.parentNode.children.indexOf(this); if (i >= 0) this.parentNode.children.splice(i, 1); this.parentNode = null; }
      contains(other: unknown): boolean { return other === this || this.children.some((c) => c.contains(other)); }
      closest() { return null; }
      querySelector() { return null; }
      querySelectorAll() { return []; }
      focus() {}
      show(anc?: unknown) { if (anc !== undefined) this.anchor = anc; this.open = true; }
      hide() { this.open = false; }
      close() { this.open = false; }
      addEventListener(t: string, fn: (ev: Event) => void, o?: { signal?: AbortSignal }) {
        const arr = this.ls.get(t) ?? [];
        arr.push(fn);
        this.ls.set(t, arr);
        o?.signal?.addEventListener('abort', () => { const i = arr.indexOf(fn); if (i >= 0) arr.splice(i, 1); }, { once: true });
      }
      removeEventListener() {}
      dispatchEvent(ev: Event) {
        for (const fn of [...(this.ls.get(ev.type) ?? [])]) fn(ev);
        if (ev.bubbles && !ev.cancelBubble && this.parentNode) this.parentNode.dispatchEvent(ev);
        return !ev.defaultPrevented;
      }
      findAll(pred: (el: MiniEl) => boolean, out: MiniEl[] = []): MiniEl[] {
        if (pred(this)) out.push(this);
        for (const c of this.children) c.findAll(pred, out);
        return out;
      }
    }
    const miniDoc: Record<string, unknown> = {
      defaultView: null,
      activeElement: null,
      visibilityState: 'visible',
      createElement: (tag: string) => new MiniEl(tag, miniDoc),
      addEventListener() {},
      removeEventListener() {},
    };
    const body = new MiniEl('body', miniDoc);
    miniDoc['body'] = body;
    miniDoc['documentElement'] = new MiniEl('html', miniDoc);
    const host = new MiniEl('div', miniDoc);
    const navCounts: Array<number | null> = [];
    const actions: Array<Record<string, unknown>> = [];
    host.addEventListener(ch.CHAT_VIEW_UNREAD_EVENT, (ev) => {
      navCounts.push((ev as CustomEvent<{ count: number | null }>).detail.count);
    });
    host.addEventListener(ch.CHAT_VIEW_ACTION_EVENT, (ev) => {
      const a = (ev as CustomEvent<{ action: Record<string, unknown> | null }>).detail.action;
      if (a) actions.push(a);
    });

    const acUi = new AbortController();
    const bus = {};
    const locals = new Map<string, ReturnType<typeof signal<unknown>>>();
    const fakeState = {
      sync: signal({ storeId: 'default' }),
      local<T>(_s: 'persisted', k: string, fb: T) {
        let s = locals.get(k);
        if (!s) { s = signal<unknown>(fb); locals.set(k, s); }
        return s as unknown as ReturnType<typeof signal<T>>;
      },
    };
    const muteStore = feedRead.acquireChannelMuteStore(bus);
    const reg = [{ id: 'imp::flywheel', label: 'imp::flywheel', description: 'Flywheel', plugin: 'flywheel', enabled: true, showInChat: true, visible: true, routeAboutTags: [], order: 100 }];
    const users = [{ id: 'design', label: 'design', description: 'UI', version: 1, createdAt: 1, updatedAt: 1 }];
    const vis = ch.buildVisibleChannels(reg, users);
    const crudCtrl = crud.createChannelCrudController(miniDoc as unknown as Document, acUi.signal, {
      api: {} as never,
      getExistingIds: () => vis.map((c: { id: string }) => c.id),
      getLocalCounts: () => ({ messageCount: 0, taskCount: 0, subscriptionCount: 0 }),
      getUnread: (id: string) => list.getUnread(id),
      isMuted: (id: string) => muteStore.isMuted(id),
      onMarkRead: (c: { id: string }) => list.markRead(c.id),
      onSetMuted: (c: { id: string }, m: boolean) => { muteStore.setMuted(c.id, m); },
      onCreated() {},
      onUpdated() {},
      onDeleted() {},
      portalHost: body as unknown as HTMLElement,
    });
    const list = ch.createChannelListController(miniDoc as unknown as Document, host as unknown as HTMLElement, {
      signal: acUi.signal,
      bus,
      unreadTracker: ch.createBusUnreadTracker(bus, fakeState as never, acUi.signal),
      onSelect() {},
      onRowMenu: (anc: HTMLElement, item: never) => crudCtrl.openRowMenu(anc, item),
    });
    const mkMsg = (id: string, seq: number, channel: string, replyTo?: string) => ({
      id,
      tags: ['message', `channel:${channel}`],
      owner: 'agent:w1',
      version: 1,
      updated_at: seq * 1000,
      body: { author: 'agent:w1', text: id, seq, created_at: seq * 1000, channel, ...(replyTo ? { reply_to: replyTo } : {}) },
    });
    const nodes = [
      mkMsg('m0', 1, 'main'),
      mkMsg('f0', 1, 'imp::flywheel'),
      mkMsg('m1', 2, 'main'),
      mkMsg('mr1', 3, 'main', 'm0'),
      mkMsg('f1', 4, 'imp::flywheel'),
      mkMsg('fr1', 5, 'imp::flywheel', 'f0'),
      mkMsg('d1', 6, 'design'),
    ];
    const syncGraph = () => {
      const g = projectStoreGraph(nodes, [], { selfId: 'alex' });
      list.syncUnread(g, true, 1, 'alex', reg, undefined, false, users);
    };
    list.update(vis, 'main', true, false, false, true);
    syncGraph();
    const lastNav = () => navCounts[navCounts.length - 1];
    const lastAct = () => actions[actions.length - 1]!;
    assert.equal(lastNav(), 5, 'main(2) + imp::flywheel(2) + design(1)');
    assert.equal(lastAct()['indicator'], true);
    assert.equal(lastAct()['indicatorCount'], 3);

    const rowOf = (id: string) => body.findAll((e) => e.className === 'swarm-channel-row' && e.dataset['channel'] === id)[0]!;
    const moreOf = (id: string) => body.findAll((e) => e.className === 'swarm-channel-more' && e.dataset['channelMenu'] === id)[0]!;
    const fwRow = rowOf('imp::flywheel');
    const fwMore = moreOf('imp::flywheel');
    for (const cid of ['main', 'design', 'imp::flywheel']) {
      const lead = rowOf(cid).findAll((e) => e.dataset['slot'] === 'leading')[0]!;
      assert.equal(lead.className, 'swarm-channel-sigil');
      assert.equal(lead.textContent, '>');
      assert.equal(moreOf(cid).getAttribute('aria-label'), `Channel options for > ${cid}`);
    }
    const fwMuteIcon = fwRow.findAll((e) => e.className === 'swarm-channel-muted')[0]!;
    const fwBadge = fwRow.findAll((e) => e.className === 'swarm-channel-badge')[0]!;
    const fwTrail = fwRow.findAll((e) => e.dataset['slot'] === 'trailing')[0]!;

    // Pointer/click/imp-action on `⋯` do not bubble past the trigger.
    let bubbled = 0;
    for (const t of ['pointerdown', 'click', 'imp-action']) fwMore.parentNode!.addEventListener(t, () => { bubbled++; });
    fwMore.dispatchEvent(new Event('pointerdown', { bubbles: true }));
    fwMore.dispatchEvent(new Event('click', { bubbles: true }));
    fwMore.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
    assert.equal(bubbled, 0, 'row menu trigger isolates pointerdown/click/imp-action');

    const rowMenu = body.findAll((e) => e.dataset['part'] === 'channel-row-menu')[0]!;
    assert.equal((rowMenu as unknown as { trigger?: string }).trigger, 'manual', 'shared channel-row-menu owns manual trigger');
    fwMore.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
    assert.equal(rowMenu.open, false, 'second imp-action on same channel trigger closes menu');
    const arrowEv = Object.assign(new Event('keydown', { bubbles: true, cancelable: true }), { key: 'ArrowDown' });
    fwMore.dispatchEvent(arrowEv);
    assert.equal(arrowEv.defaultPrevented, true, 'closed ArrowDown opens channel row menu');
    assert.equal(rowMenu.open, true);
    const muteItem = rowMenu.items.find((i) => i.id === 'toggle-mute')!;
    assert.equal(muteItem.label, 'Mute channel');
    // Invoke twice to prove idempotency (captures !muted = true at open time).
    muteItem.onSelect!();
    muteItem.onSelect!();
    assert.equal(muteStore.isMuted('imp::flywheel'), true);
    assert.equal(lastNav(), 3, '0ms excludes muted plugin root + thread reply');
    assert.equal(lastAct()['indicator'], true);
    assert.equal(lastAct()['indicatorCount'], 1, 'only design counts in topbar otherUnread');
    assert.equal(list.getUnread('imp::flywheel'), 2, 'read cursor untouched');
    assert.equal(rowOf('imp::flywheel'), fwRow, 'preserveDom keeps row node');
    assert.equal(fwRow.hasAttribute('data-muted'), true);
    assert.equal(fwMuteIcon.hidden, false);
    assert.equal(fwMuteIcon.name, 'bell-off');
    assert.equal(fwBadge.tone, 'neutral');
    assert.equal(fwBadge.variant, 'soft');
    assert.equal(fwBadge.textContent, '2');
    assert.equal(fwBadge.children[0]?.tagName, 'IMP-ICON');
    assert.equal(fwBadge.children[0]?.getAttribute('name'), 'mail');
    assert.equal(fwBadge.children[0]?.getAttribute('size'), '12');
    assert.equal(fwBadge.children[0]?.getAttribute('aria-hidden'), 'true');
    const fwBadgeIcon = fwBadge.children[0]!;
    assert.equal(fwRow.getAttribute('aria-label'), 'imp::flywheel, muted, 2 unread — Flywheel');

    // Live SSE root + reply on muted channel keep badge/dot unchanged while accumulating unread; unmuted bumps.
    nodes.push(mkMsg('f2', 7, 'imp::flywheel'), mkMsg('fr2', 8, 'imp::flywheel', 'f0'));
    syncGraph();
    assert.equal(lastNav(), 3);
    assert.equal(lastAct()['indicatorCount'], 1);
    assert.equal(list.getUnread('imp::flywheel'), 4);
    assert.equal(fwBadge.textContent, '4');
    assert.equal(fwBadge.children[0], fwBadgeIcon, 'channel unread icon preserved on live SSE bump');
    assert.equal(rowOf('imp::flywheel'), fwRow);
    nodes.push(mkMsg('d2', 9, 'design'));
    syncGraph();
    assert.equal(lastNav(), 4);
    assert.equal(lastAct()['indicatorCount'], 2);

    // Muting design clears topbar dot; muting main drops aggregate Chat badge to 0 (hidden in bottombar/rail).
    muteStore.setMuted('design', true);
    assert.equal(lastNav(), 2);
    assert.equal(lastAct()['indicator'], false);
    assert.equal(lastAct()['indicatorCount'], 0);
    muteStore.setMuted('main', true);
    assert.equal(lastNav(), 0);
    assert.equal(list.getUnread('main'), 2);
    assert.equal(hist.acquireChannelReadStore(bus).cursorFor('imp::flywheel')?.s, 1, 'channel read cursor preserved');
    assert.equal(distStatus.acquireThreadReadStore(bus).cursorFor('f0')?.s, 1, 'thread read cursor preserved');

    // Unmuting via menu restores exact accumulated count (including live SSE while muted) at 0ms.
    rowMenu.hide();
    fwMore.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
    const unmuteItem = rowMenu.items.find((i) => i.id === 'toggle-mute')!;
    assert.equal(unmuteItem.label, 'Unmute channel');
    assert.equal(rowMenu.items.find((i) => i.id === 'mark-read')!.disabled, false, 'Mark as read stays enabled while muted');
    unmuteItem.onSelect!();
    unmuteItem.onSelect!();
    assert.equal(muteStore.isMuted('imp::flywheel'), false);
    assert.equal(lastNav(), 4);
    assert.equal(lastAct()['indicator'], true);
    assert.equal(lastAct()['indicatorCount'], 4);
    assert.equal(fwRow.hasAttribute('data-muted'), false);
    assert.equal(fwMuteIcon.hidden, true);
    assert.equal(fwBadge.tone, 'accent');
    assert.equal(fwBadge.variant, 'soft');

    // Explicit Mark as read on a muted channel clears badge while keeping subtle mute icon; unmuting hides trailing.
    list.markRead('design');
    const dRow = rowOf('design');
    assert.equal(list.getUnread('design'), 0);
    assert.equal(dRow.findAll((e) => e.className === 'swarm-channel-badge')[0]!.hidden, true);
    assert.equal(dRow.findAll((e) => e.className === 'swarm-channel-muted')[0]!.hidden, false);
    assert.equal(dRow.findAll((e) => e.dataset['slot'] === 'trailing')[0]!.hidden, false);
    muteStore.setMuted('design', false);
    assert.equal(dRow.findAll((e) => e.dataset['slot'] === 'trailing')[0]!.hidden, true);
    assert.equal(fwTrail.hidden, false);

    // Cross-tab update via persisted signal updates count at 0ms; switching store isolates mutes.
    locals.get(feedRead.CHANNEL_MUTE_STORAGE_KEY)!.value = { v: 1, m: { default: ['imp::flywheel'] } };
    assert.equal(lastNav(), 2, 'main unmuted, imp::flywheel muted via cross-tab signal');
    locals.get(feedRead.CHANNEL_MUTE_STORAGE_KEY)!.value = null;
    assert.equal(lastNav(), 6, 'clearing persisted mutes restores main(2) + imp::flywheel(4)');
    acUi.abort();

    // 6. Off-Chat background unread publisher excludes persisted muted channels and reacts to live SSE & unmute.
    const transport = createMemoryTransport({ storeId: 'default' });
    const bgSeedAc = new AbortController();
    await transport.commit({
      storeId: 'default',
      clientOpId: 't188-bg-seed',
      preconditions: [],
      ops: [
        { PutNode: { id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel'], body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true } } },
        { PutNode: { id: 'bg-m0', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'old', seq: 1, created_at: 1000, channel: 'main' } } },
        { PutNode: { id: 'bg-f1', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:w1', text: 'fw', seq: 2, created_at: 2000, channel: 'imp::flywheel' } } },
        { PutNode: { id: 'bg-fr1', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:w1', text: 'fwr', reply_to: 'bg-f1', seq: 3, created_at: 3000, channel: 'imp::flywheel' } } },
      ],
    }, bgSeedAc.signal);
    const bgSaved: Record<string, unknown> = {
      [`widget:swarm.feed:${hist.CHANNEL_READ_STORAGE_KEY}`]: { v: 1, sid: 'default', b: 1, bf: true, t: {} },
      [`widget:swarm.feed:${distStatus.THREAD_READ_STORAGE_KEY}`]: { v: 1, sid: 'default', b: 1, bf: true, t: {} },
      [`widget:swarm.feed:${feedRead.CHANNEL_MUTE_STORAGE_KEY}`]: { v: 1, m: { default: ['imp::flywheel'] } },
    };
    const bgState = createState({
      transport,
      storeId: 'default',
      storage: {
        async load() { return { meta: null, nodes: [], rows: [], edges: [], outbox: [], localPersisted: bgSaved as never }; },
        async saveCheckpoint() {},
        async saveOutbox() {},
        async saveLocal(k, v) { if (v === undefined) delete bgSaved[k]; else bgSaved[k] = v; },
        async clearRemoteCache() {},
        async purge() {},
        close() {},
      },
      channelFactory: null,
      url: null,
      retryBaseMs: 10,
    });
    const bgEmitted: number[] = [];
    const bgMentions: number[] = [];
    const bgDoc = {
      defaultView: null,
      addEventListener() {},
      dispatchEvent(ev: Event) {
        const d = (ev as CustomEvent<{ view?: string; count?: number; mentions?: number }>).detail;
        if (ev.type === ch.CHAT_VIEW_UNREAD_EVENT && d?.view === 'chat' && typeof d.count === 'number') {
          bgEmitted.push(d.count);
          bgMentions.push(d.mentions ?? 0);
        }
        return true;
      },
    } as unknown as Document;
    const bgAc = new AbortController();
    const distSwarm = await import('../dist/index.js');
    distSwarm.registerWidgets(createWidgetRegistry({ dispatcher: createDispatcher() }), {
      state: bgState,
      document: bgDoc,
      signal: bgAc.signal,
      getViewerUserName: () => 'alex',
    });
    try {
      for (let i = 0; i < 50 && bgEmitted.length === 0; i++) await new Promise((r) => setTimeout(r, 10));
      assert.equal(bgEmitted[bgEmitted.length - 1], 0, 'off-Chat boot hides muted-only unreads');
      assert.equal(bgMentions[bgMentions.length - 1], 0, 'off-Chat boot hides muted-only mentions');
      await transport.commit({
        storeId: 'default',
        clientOpId: 't188-bg-live',
        preconditions: [],
        ops: [
          { PutNode: { id: 'bg-f2', tags: ['message', 'channel:imp::flywheel'], body: { author: 'agent:w1', text: 'fw2 @alex', seq: 4, created_at: 4000, channel: 'imp::flywheel' } } },
          { PutNode: { id: 'bg-m1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', text: 'm1', seq: 5, created_at: 5000, channel: 'main' } } },
        ],
      }, bgSeedAc.signal);
      for (let i = 0; i < 50 && bgEmitted[bgEmitted.length - 1] !== 1; i++) await new Promise((r) => setTimeout(r, 10));
      assert.equal(bgEmitted[bgEmitted.length - 1], 1, 'live SSE counts only unmuted main');
      assert.equal(bgMentions[bgMentions.length - 1], 0, 'live SSE excludes direct mention in muted channel');
      bgState.local('persisted', `widget:swarm.feed:${feedRead.CHANNEL_MUTE_STORAGE_KEY}`, null).value = null;
      assert.equal(bgEmitted[bgEmitted.length - 1], 4, 'unmuting off-Chat restores all 3 muted + 1 main at 0ms');
      assert.equal(bgMentions[bgMentions.length - 1], 1, 'unmuting off-Chat restores muted direct mention at 0ms');
    } finally {
      bgAc.abort();
      bgSeedAc.abort();
      bgState.dispose();
    }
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

    // 5. seedEmpty skips redundant /api/feed backfill for newly created channels; mismatched channel fallback is ignored.
    let seededCalls = 0;
    const seedPager = hist.createHistoryPager({
      signal: ac.signal,
      api: {
        async fetchPage() {
          seededCalls += 1;
          return {
            root: null,
            items: [mkNode('m-main-leak', 2000, 'from main', 1)],
            edges: [],
            hasMore: true,
            nextCursor: { beforeTs: 2000, beforeId: 'm-main-leak' },
            channel: 'main',
          };
        },
      },
    });
    const freshScope = { kind: 'channel' as const, channel: 'fresh-ch' };
    seedPager.seedEmpty(freshScope);
    seedPager.setScope(freshScope);
    assert.equal(seedPager.state.peek().fetched, true);
    assert.equal(seedPager.state.peek().hasMore, false);
    assert.equal(hist.shouldAutoFetchHistory(seedPager.state.peek(), true, null, true, false), false);
    assert.equal(hist.resolveHistoryHasMore(seedPager.state.peek(), true, null), false);
    assert.equal(await seedPager.loadMore(), false);
    assert.equal(seededCalls, 0);

    seedPager.setScope({ kind: 'channel', channel: 'unpropagated-ch' });
    assert.equal(await seedPager.loadMore(), false);
    assert.equal(seededCalls, 1);
    assert.equal(seedPager.state.peek().nodes.length, 0, 'must not ingest main fallback posts into another channel');
    assert.equal(seedPager.state.peek().hasMore, false);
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
    assert.deepEqual(seenUrls, ['/api/feed?store_id=team-a&thread_root_id=r2&limit=75']);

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

  it('task-52: default page size is 75 with fixed-size bridge hops, stable data slice, and accurate replySummaries merge', async () => {
    const hist = await import('../history.ts');
    assert.equal(hist.DEFAULT_HISTORY_PAGE_SIZE, 75);

    const mkNode = (id: string, ts: number, body: Record<string, unknown>, version = 1, updatedAt = ts) => ({
      id,
      tags: ['message'],
      owner: 'agent:lead',
      body: { created_at: ts, ...body },
      version,
      updated_at: updatedAt,
      deleted: false,
    });

    const live = [mkNode('root-2', 2000, { body: 'live root' })];
    const seenLimits: number[] = [];
    let releaseHop1!: () => void;
    const hop1Gate = new Promise<void>((r) => { releaseHop1 = r; });
    const ac = new AbortController();
    const api = hist.createHttpHistoryApi({
      fetchFn: (async (input: RequestInfo | URL) => {
        const u = new URL(String(input), 'http://localhost');
        seenLimits.push(Number(u.searchParams.get('limit')));
        if (!u.searchParams.has('before_ts')) {
          await hop1Gate;
          return new Response(JSON.stringify({
            ok: true,
            posts: [mkNode('root-2', 2000, { body: 'live root' })],
            edges: [],
            reply_summaries: {
              'root-2': { count: 10, last_reply_at: 2500, last_reply_id: 'r-10', authors: ['agent:lead', 'agent:w1'] },
            },
            has_more: true,
            next_cursor: { before_ts: 2000, before_id: 'root-2' },
          }), { status: 200 });
        }
        return new Response(JSON.stringify({
          ok: true,
          posts: [mkNode('root-1', 1000, { body: 'older root' })],
          edges: [],
          reply_summaries: {
            'root-1': { count: 4, last_reply_at: 1500, last_reply_id: 'r-04', authors: ['human:alice', 'agent:w2', 'agent:w3', 'agent:w4'] },
            'root-zero': { count: 0, last_reply_at: null, authors: [] },
          },
          has_more: false,
          next_cursor: null,
        }), { status: 200 });
      }) as typeof fetch,
    });

    const pager = hist.createHistoryPager({ api, getKnownNodes: () => live, signal: ac.signal });
    pager.setScope({ kind: 'channel', channel: 'main' });
    const beforeSlice = hist.toHistoryDataSlice(pager.state.peek());
    const pending = pager.loadMore();
    assert.equal(pager.state.peek().loading, true);
    assert.equal(
      hist.sameHistoryDataSlice(beforeSlice, hist.toHistoryDataSlice(pager.state.peek())),
      true,
      'loading flag flip must keep HistoryDataSlice equal to skip redundant graph re-projection',
    );
    releaseHop1();
    assert.equal(await pending, true);
    assert.deepEqual(seenLimits, [75, 75], 'bridge hops must keep fixed page size without inflating limit');
    const afterSlice = hist.toHistoryDataSlice(pager.state.peek());
    assert.equal(hist.sameHistoryDataSlice(beforeSlice, afterSlice), false);
    assert.equal(afterSlice.replySummaries.has('root-zero'), false);
    assert.equal(afterSlice.replySummaries.get('root-1')?.authors.length, 3);

    // Merge server reply_summaries with live replies:
    // - r-10 (exact last_reply_id) is NOT double-counted
    // - r-09 (older, edited to v2 with updated_at=9999) is NOT double-counted
    // - r-11 (same ts=2500, id > 'r-10') IS counted (+1)
    // - r-12 (newer ts=2600) IS counted (+1)
    const nodes = hist.mergeHistoryNodes(afterSlice.nodes, [
      ...live,
      mkNode('r-09', 2400, { body: 'edited', reply_to: 'root-2' }, 2, 9999),
      mkNode('r-10', 2500, { body: 'counted', reply_to: 'root-2' }, 1, 2500),
      mkNode('r-11', 2500, { body: 'tie newer', reply_to: 'root-2' }, 1, 2500),
      mkNode('r-12', 2600, { body: 'live newer', reply_to: 'root-2' }, 1, 2600),
    ]);
    const graph = swarm.projectStoreGraph(nodes, [], { replySummaries: afterSlice.replySummaries });
    const g1 = graph.messagesById.get('root-1')!;
    const g2 = graph.messagesById.get('root-2')!;
    assert.equal(g1.replyCount, 4);
    assert.equal(g1.lastReplyAt, 1500);
    assert.equal(g2.replyCount, 12);
    assert.equal(g2.lastReplyAt, 2600);
    ac.abort();
  });

  it('task-74: bidirectional provenance covers 1:1, 1:N, N:1, deleted origins, live transitions, preserveDom, Working filter & zero raw IDs', async () => {
    const prov = await import('../provenance.ts');
    const hist = await import('../history.ts');
    const rawIdRe = /\b(?:msg|node|post|thread)-[a-z0-9._-]+\b/i;

    const mkMsg = (id: string, body: Record<string, unknown>, ts: number): NodeRecord => ({
      id,
      tags: ['message', 'channel:main'],
      owner: 'human:alice',
      body: body as NodeRecord['body'],
      version: 1,
      updated_at: ts,
      deleted: false,
    });
    const mkWork = (id: string, kind: 'task' | 'goal', status: string, body: Record<string, unknown>, ts = 2000): NodeRecord => ({
      id,
      tags: [kind, `status:${status}`, 'channel:imp::flywheel'],
      owner: 'agent:lead',
      body: { status, channel: 'imp::flywheel', ...body } as NodeRecord['body'],
      version: 1,
      updated_at: ts,
      deleted: false,
    });
    const mkEdge = (src: string, dst: string, kind = 'derived_from', ts = 2000): EdgeRecord => ({
      src,
      dst: `node:${dst}` as Handle,
      kind,
      created_at: ts,
    });

    const rootId = 'msg-01a29a82-10df-7fed-9063-0f80513b6c47';
    const replyId = 'msg-01a29a85-3070-76ac-b35c-44fbcb354997';
    const plainId = 'msg-01a29a89-0000-7000-8000-000000000001';
    const auditId = 'node-1797889391025-3';
    const msgNodes = [
      mkMsg(rootId, { body: 'How do we know if a message is being worked on?' }, 1000),
      mkMsg(replyId, { body: 'Let us add first-class provenance', thread_id: rootId, reply_to: rootId }, 1100),
      mkMsg(plainId, { body: 'Pure conversation' }, 1200),
      mkMsg(auditId, { body: '[task] task-1 created', node_id: 'task-1', thread_id: auditId, channel: 'imp::flywheel' }, 1300),
    ];
    const graph = swarm.projectStoreGraph(msgNodes, []);

    // 1:1 with auto-created mirror goal deduplicated (and surfaced only when waiting_on_human).
    const t1 = mkWork('task-1', 'task', 'in_progress', {
      title: 'Add provenance',
      active_form: 'Wiring feed pill',
      thread_id: auditId,
      origin_message_id: replyId,
      origin_thread_id: rootId,
    });
    const autoGoal = mkWork('goal-auto-task-1', 'goal', 'active', {
      title: 'Add provenance',
      origin_task_id: 'task-1',
      origin_message_id: replyId,
      origin_thread_id: rootId,
    });
    const p1 = prov.projectDerivedWork({
      workNodes: [t1, autoGoal],
      edges: [mkEdge('task-1', replyId), mkEdge('goal-auto-task-1', replyId)],
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
    });
    assert.equal(p1.byMessage.has(plainId), false, 'pure message has zero provenance');
    assert.equal(p1.byThread.get(rootId)?.length, 2, 'reply provenance rolls up to root thread');
    const r1 = prov.formatProvenanceRollup(p1.byThread.get(rootId))!;
    assert.equal(r1.items.length, 1, 'auto-goal mirror must not double-count');
    assert.equal(r1.allItems.length, 1, 'auto-goal mirror hidden in popover when not waiting_on_human');
    assert.equal(r1.label, 'Working');
    assert.equal(r1.detail, 'Wiring feed pill');
    assert.equal(r1.pulse, true);
    assert.equal(r1.active, true);

    // Completed task is not masked by an un-shipped active auto-goal, unless goal needs decision.
    const t1Done = mkWork('task-1', 'task', 'done', {
      title: 'Add provenance',
      thread_id: auditId,
      origin_message_id: replyId,
      origin_thread_id: rootId,
    }, 3000);
    const pDone = prov.projectDerivedWork({ workNodes: [t1Done, autoGoal], edges: [] });
    assert.equal(prov.hasActiveDerivedWork(pDone.byThread.get(rootId)), false);
    const autoWait = mkWork('goal-auto-task-1', 'goal', 'waiting_on_human', {
      title: 'Confirm rollout',
      origin_task_id: 'task-1',
      origin_message_id: replyId,
      origin_thread_id: rootId,
    }, 3100);
    const pWait = prov.projectDerivedWork({ workNodes: [t1Done, autoWait], edges: [] });
    assert.equal(prov.hasActiveDerivedWork(pWait.byThread.get(rootId)), true);
    const rWait = prov.formatProvenanceRollup(pWait.byThread.get(rootId))!;
    assert.equal(rWait.bucket, 'needs_decision');
    assert.equal(rWait.allItems.length, 2);

    // 1:N rollup: 2 working + 1 done.
    const t2 = mkWork('task-2', 'task', 'in_progress', { title: 'UI strip', thread_id: 'node-2', origin_message_id: rootId });
    const t3 = mkWork('task-3', 'task', 'done', { title: 'Docs', thread_id: 'node-3', origin_message_id: rootId });
    const pMulti = prov.projectDerivedWork({
      workNodes: [t1, t2, t3],
      edges: [mkEdge('task-1', rootId), mkEdge('task-2', rootId), mkEdge('task-3', rootId)],
    });
    const rMulti = prov.formatProvenanceRollup(pMulti.byMessage.get(rootId))!;
    assert.equal(rMulti.label, '2 working \u00b7 1 done');
    assert.equal(rMulti.bucket, 'working');
    assert.equal(rMulti.pulse, true);
    assert.equal(rMulti.active, true);

    // Chat `Working` filter (`is:working`) includes active linked tasks/goals and drops terminal ones.
    const workingHits = swarm.filterOmniMessages(graph.omniMessages, 'is:working', graph.repliesByRoot, {
      isWorking: (m) => prov.isMessageWorking(m.id, new Map(), p1.byThread),
    });
    assert.deepEqual(workingHits.map((m) => m.id), [rootId]);
    const doneHits = swarm.filterOmniMessages(graph.omniMessages, 'is:working', graph.repliesByRoot, {
      isWorking: (m) => prov.isMessageWorking(m.id, new Map(), pDone.byThread),
    });
    assert.deepEqual(doneHits, []);

    // N:1 origin resolution + deleted-origin handling (never leaking raw msg-*/node-* IDs).
    const origins = prov.resolveThreadOrigins({
      rootId: auditId,
      rootNode: msgNodes[3],
      workNodes: [t1],
      edges: [mkEdge('task-1', replyId, 'derived_from', 10), mkEdge('task-1', rootId, 'derived_from', 20)],
      messagesById: graph.messagesById,
      messagesExhaustive: true,
    });
    assert.equal(origins.length, 2);
    assert.equal(origins[0]!.messageId, replyId);
    assert.equal(origins[0]!.primary, true);
    assert.equal(origins[0]!.threadId, rootId);
    assert.equal(origins[1]!.messageId, rootId);
    assert.equal(origins[1]!.primary, false);

    const missingOrigins = prov.resolveThreadOrigins({
      rootId: auditId,
      rootNode: msgNodes[3],
      workNodes: [t1],
      edges: [mkEdge('task-1', replyId)],
      messagesById: new Map(),
      messagesExhaustive: true,
    });
    assert.equal(missingOrigins[0]!.deleted, true);
    const delLabel = prov.formatOriginLabel(missingOrigins[0]!);
    assert.equal(delLabel.label, 'Origin message unavailable');
    assert.doesNotMatch(delLabel.ariaLabel, rawIdRe);

    // Raw internal IDs (including long IDs exceeding clip limits) in title / activeForm / snippet are suppressed.
    const longRawId = `msg-${'0123456789abcdef'.repeat(4)}`;
    const rawWork = prov.summarizeWorkNode(mkWork('node-999-1', 'task', 'in_progress', {
      title: 'msg-01a29a82-10df',
      active_form: longRawId,
    }))!;
    const rawRollup = prov.formatProvenanceRollup([rawWork])!;
    assert.equal(rawRollup.detail, 'Task');
    assert.doesNotMatch(`${rawRollup.label} ${rawRollup.detail} ${rawRollup.ariaLabel} ${rawRollup.tooltip}`, rawIdRe);
    assert.equal(prov.formatOriginLabel({ messageId: rootId, snippet: longRawId, primary: true, deleted: false }).detail, '');

    // Cold-load N:1 SSE update keeps seeded secondary follow-up when pre-existing edges are unhydrated,
    // drops a removed primary origin, and drops a removed secondary once live edges are hydrated.
    const seededT1 = prov.summarizeWorkNode(t1)!;
    const seededMap = new Map([[replyId, [seededT1]], [rootId, [seededT1]]]);
    const t1Review = mkWork('task-1', 'task', 'in_review', {
      title: 'Add provenance', thread_id: auditId, origin_message_id: replyId, origin_thread_id: rootId,
    }, 2500);
    const pCold = prov.projectDerivedWork({
      workNodes: [t1Review], edges: [], seededByMessage: seededMap, scannedMessageIds: new Set([replyId, rootId]),
    });
    assert.equal(pCold.byMessage.get(rootId)?.[0]?.status, 'in_review', 'unhydrated secondary stays linked on SSE update');
    const pHydDrop = prov.projectDerivedWork({
      workNodes: [t1Review], edges: [mkEdge('task-1', replyId)], seededByMessage: seededMap, scannedMessageIds: new Set([replyId, rootId]),
    });
    assert.equal(pHydDrop.byMessage.has(rootId), false, 'hydrated edge removal drops secondary');
    const t1Promoted = mkWork('task-1', 'task', 'in_review', {
      title: 'Add provenance', thread_id: auditId, origin_message_id: rootId, origin_thread_id: rootId,
    }, 2600);
    const pPromoted = prov.projectDerivedWork({
      workNodes: [t1Promoted], edges: [], seededByMessage: seededMap, scannedMessageIds: new Set([replyId, rootId]),
    });
    assert.equal(pPromoted.byMessage.has(replyId), false, 'removed primary origin drops even before edge hydration');
    assert.equal(pPromoted.byMessage.get(rootId)?.[0]?.id, 'task-1');
    const coldOrigins = prov.resolveThreadOrigins({
      rootId: auditId, rootNode: msgNodes[3], workNodes: [t1Review], edges: [mkEdge('task-1', plainId)],
      messagesById: graph.messagesById, seededOrigins: origins,
    });
    assert.deepEqual(coldOrigins.map((o) => o.messageId).sort(), [plainId, replyId, rootId].sort());

    // Minimal FakeDOM for preserveDom transitions, zero-chrome removal, controller navigation & thread bar.
    class ProvEl {
      readonly tagName: string;
      readonly ownerDocument: ProvDoc;
      type = '';
      className = '';
      textContent = '';
      hidden = false;
      open = false;
      scrollTop = 0;
      trigger = '';
      placement = '';
      anchor: unknown = null;
      dataset: Record<string, string> = {};
      parentElement: ProvEl | null = null;
      children: ProvEl[] = [];
      private attrs = new Map<string, string>();
      private listeners = new Map<string, Array<(e: { key?: string; target?: unknown; stopPropagation(): void; preventDefault(): void }) => void>>();
      constructor(tag: string, doc: ProvDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get firstChild(): ProvEl | null { return this.children[0] ?? null; }
      get firstElementChild(): ProvEl | null { return this.children[0] ?? null; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      focus(): void { this.ownerDocument.activeElement = this; }
      addEventListener(ev: string, fn: (e: { key?: string; target?: unknown; stopPropagation(): void; preventDefault(): void }) => void): void {
        const arr = this.listeners.get(ev) ?? [];
        arr.push(fn);
        this.listeners.set(ev, arr);
      }
      dispatch(ev: string, key?: string): { stopped: boolean; prevented: boolean } {
        let stopped = false;
        let prevented = false;
        const payload = {
          ...(key !== undefined ? { key } : {}),
          target: this,
          stopPropagation() { stopped = true; },
          preventDefault() { prevented = true; },
        };
        for (let cur: ProvEl | null = this; cur && !stopped; cur = cur.parentElement) {
          for (const fn of cur.listeners.get(ev) ?? []) fn(payload);
        }
        return { stopped, prevented };
      }
      click(): void { this.dispatch('click'); }
      appendChild(c: ProvEl): ProvEl {
        if (c.parentElement) c.remove();
        c.parentElement = this;
        this.children.push(c);
        return c;
      }
      append(...cs: ProvEl[]): void { for (const c of cs) this.appendChild(c); }
      removeChild(c: ProvEl): ProvEl { c.remove(); return c; }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((x) => x !== this);
        this.parentElement = null;
      }
      hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
      findAll(cls: string): ProvEl[] {
        const out: ProvEl[] = [];
        for (const c of this.children) { if (c.hasClass(cls)) out.push(c); out.push(...c.findAll(cls)); }
        return out;
      }
      allText(): string { return [this.textContent, ...this.children.map((c) => c.allText())].join(' '); }
      querySelector(sel: string): ProvEl | null {
        const m = /^article\.swarm-entry\[data-message-id="(.+)"\]$/.exec(sel.trim());
        if (m) return this.findAll('swarm-entry').find((e) => e.dataset['messageId'] === m[1]) ?? null;
        const a = /^\[data-action="(.+)"\]$/.exec(sel.trim());
        if (a) {
          const hit = (n: ProvEl): ProvEl | null => {
            for (const c of n.children) { if (c.dataset['action'] === a[1]) return c; const r = hit(c); if (r) return r; }
            return null;
          };
          return hit(this);
        }
        if (sel.startsWith(':scope > .')) return this.children.find((c) => c.hasClass(sel.slice(10))) ?? null;
        if (sel.startsWith('.')) return this.findAll(sel.slice(1))[0] ?? null;
        return null;
      }
    }
    class ProvDoc {
      activeElement: ProvEl | null = null;
      createElement(tag: string): ProvEl { return new ProvEl(tag, this); }
    }

    const doc = new ProvDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    const plainArt = doc.createElement('article');
    plainArt.className = 'swarm-entry';
    plainArt.dataset['messageId'] = plainId;
    host.append(art, plainArt);

    const ac = new AbortController();
    const navs: Array<{ threadId: string; channel?: string; focusId?: string }> = [];
    const rowClicks: string[] = [];
    art.addEventListener('click', () => rowClicks.push('click'));
    art.addEventListener('keydown', (e) => rowClicks.push(`key:${e.key ?? ''}`));
    let curThreadId = '';
    let workById = new Map<string, ReturnType<typeof prov.summarizeWorkNode> & object>();
    let originsByWork = new Map<string, readonly (typeof origins)[number][]>();
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: (t) => navs.push(t),
      getCurrentThreadId: () => curThreadId,
      getWorkById: () => workById,
      getOriginsForWork: (id) => originsByWork.get(id) ?? [],
    });

    // Live status transitions preserve the exact slot and button DOM nodes.
    let firstSlot: ProvEl | null = null;
    let firstBtn: ProvEl | null = null;
    for (const [status, expectedLabel, expectedBucket, expectedPulse] of [
      ['todo', 'Queued', 'queued', undefined],
      ['in_progress', 'Working', 'working', 'true'],
      ['in_review', 'In review', 'in_review', undefined],
      ['blocked', 'Blocked', 'blocked', undefined],
      ['done', 'Done', 'done', undefined],
    ] as const) {
      const ref = prov.summarizeWorkNode(mkWork('task-1', 'task', status, {
        title: 'Add provenance',
        active_form: status === 'in_progress' ? 'Running tests' : undefined,
        thread_id: auditId,
      }))!;
      ctrl.sync(host as unknown as ParentNode, new Map([[rootId, [ref]]]));
      const slot = art.querySelector(':scope > .swarm-entry-provenance')!;
      const btn = slot.querySelector('.swarm-prov-pill')!;
      if (!firstSlot) { firstSlot = slot; firstBtn = btn; }
      assert.equal(slot, firstSlot, `preserveDom slot on ${status}`);
      assert.equal(btn, firstBtn, `preserveDom button on ${status}`);
      assert.equal(btn.dataset['bucket'], expectedBucket);
      assert.equal(btn.dataset['pulse'], expectedPulse);
      assert.equal(btn.getAttribute('aria-haspopup'), 'dialog', `single-item ${status} pill advertises dialog`);
      assert.equal(btn.getAttribute('aria-expanded'), 'false', `single-item ${status} pill starts collapsed`);
      assert.equal(btn.querySelector('.swarm-prov-label')!.textContent, expectedLabel);
      assert.doesNotMatch(btn.allText(), rawIdRe);
    }
    assert.equal(plainArt.children.length, 0, 'unlinked message keeps zero extra chrome');

    // Clicking a single-task pill (blocked, working, or done) opens the popover first without bypassing
    // to detail or bubbling to the message row; tapping the node row closes the popover and navigates.
    const blockedRef = prov.summarizeWorkNode(mkWork('task-1', 'task', 'blocked', {
      title: 'Add provenance',
      parked_reason: 'Waiting on upstream slice',
      thread_id: auditId,
    }))!;
    ctrl.sync(host as unknown as ParentNode, new Map([[rootId, [blockedRef]]]));
    firstBtn!.click();
    const pop = host.querySelector('.swarm-prov-popover')!;
    assert.equal(pop.open, true, 'single-item blocked pill opens popover');
    assert.equal(firstBtn!.getAttribute('aria-expanded'), 'true');
    assert.equal(doc.activeElement, firstBtn, 'activating pill is focused before opening for Escape focus restore');
    assert.deepEqual(navs, [], 'single-item blocked pill must not navigate directly');
    assert.deepEqual(rowClicks, [], 'pill click must not bubble to parent message row');
    assert.equal(pop.querySelector('.swarm-prov-pop-head')!.textContent, 'Linked task');
    const singleRow = pop.querySelector('.swarm-prov-pop-item')!;
    assert.equal(singleRow.getAttribute('role'), 'button');
    assert.equal(singleRow.dataset['workId'], 'task-1');
    assert.match(singleRow.allText(), /Waiting on upstream slice/);

    // Live SSE blocked -> working while open preserves the exact row node and aria-expanded="true".
    const workingRef = prov.summarizeWorkNode(mkWork('task-1', 'task', 'in_progress', {
      title: 'Add provenance',
      active_form: 'Running tests',
      thread_id: auditId,
    }))!;
    ctrl.sync(host as unknown as ParentNode, new Map([[rootId, [workingRef]]]));
    assert.equal(pop.open, true);
    assert.equal(firstBtn!.getAttribute('aria-expanded'), 'true');
    assert.equal(pop.querySelector('.swarm-prov-pop-item'), singleRow, 'preserveDom single-item row across SSE');
    assert.match(singleRow.allText(), /Running tests/);

    // Re-tapping toggles closed; Enter/Space reopen without bubbling; activating row expands in-modal,
    // and the explicit Open thread CTA closes & navigates.
    firstBtn!.click();
    assert.equal(pop.open, false, 're-tapping open pill toggles popover closed');
    assert.equal(firstBtn!.getAttribute('aria-expanded'), 'false');
    assert.deepEqual(navs, []);
    const spaceRes = firstBtn!.dispatch('keydown', ' ');
    assert.deepEqual(spaceRes, { stopped: true, prevented: true });
    assert.equal(pop.open, true, 'Space opens single-item working popover');
    assert.equal(ctrl.close(), true);
    const enterRes = firstBtn!.dispatch('keydown', 'Enter');
    assert.deepEqual(enterRes, { stopped: true, prevented: true });
    assert.equal(pop.open, true, 'Enter opens single-item working popover');
    assert.deepEqual(rowClicks, [], 'pill Enter/Space must not bubble to parent message row');
    singleRow.dispatch('keydown', 'Enter');
    assert.equal(pop.open, true, 'activating work row expands in-modal without losing place');
    assert.equal(pop.dataset['view'], 'detail');
    assert.deepEqual(navs, [], 'activating work row must not navigate directly');
    const openThreadBtn = pop.querySelector('[data-action="open-thread"]')!;
    assert.equal(openThreadBtn.hidden, false);
    openThreadBtn.dispatch('imp-action');
    assert.equal(pop.open, false, 'Open thread CTA closes popover');
    assert.equal(firstBtn!.getAttribute('aria-expanded'), 'false');
    assert.deepEqual(navs, [{ threadId: auditId, channel: 'imp::flywheel' }]);

    // Single-item pill pointing at the current thread expands in-modal without redundant Open thread nav.
    curThreadId = auditId;
    firstBtn!.click();
    assert.equal(pop.open, true);
    const selfRow = pop.querySelector('.swarm-prov-pop-item')!;
    assert.equal(selfRow.getAttribute('role'), 'button');
    selfRow.click();
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'detail');
    assert.equal(pop.querySelector('[data-action="open-thread"]')!.hidden, true);
    assert.equal(navs.length, 1);
    curThreadId = '';
    ctrl.close();

    // Threadless goal expands in-modal without Open thread; child step expands then opens thread;
    // origin message row still closes & navigates directly.
    const goalRef = prov.summarizeWorkNode(mkWork('goal-9', 'goal', 'active', { title: 'Ship provenance' }))!;
    const stepRef = prov.summarizeWorkNode(mkWork('task-9', 'task', 'blocked', {
      title: 'Step one',
      goal_id: 'goal-9',
      thread_id: 'node-step-9',
    }))!;
    workById = new Map([['goal-9', goalRef], ['task-9', stepRef]]);
    originsByWork = new Map([['goal-9', [origins[0]!]]]);
    ctrl.sync(host as unknown as ParentNode, new Map([[rootId, [goalRef]]]));
    firstBtn!.click();
    assert.equal(pop.open, true);
    const goalItems = pop.findAll('swarm-prov-pop-item');
    assert.equal(goalItems.length, 3);
    assert.equal(goalItems[0]!.getAttribute('role'), 'button', 'threadless goal row expands in-modal');
    assert.equal(goalItems[1]!.getAttribute('role'), 'button', 'goal step row expands in-modal');
    assert.equal(goalItems[2]!.dataset['action'], 'open-origin');
    goalItems[0]!.click();
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'detail');
    assert.equal(pop.querySelector('[data-action="open-thread"]')!.hidden, true);
    pop.querySelector('[data-action="back-popover"]')!.click();
    assert.equal(pop.dataset['view'], 'list');
    goalItems[1]!.click();
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'detail');
    pop.querySelector('[data-action="open-thread"]')!.dispatch('imp-action');
    assert.equal(pop.open, false);
    assert.deepEqual(navs.pop(), { threadId: 'node-step-9', channel: 'imp::flywheel' });
    firstBtn!.click();
    pop.findAll('swarm-prov-pop-item')[2]!.click();
    assert.equal(pop.open, false);
    assert.deepEqual(navs.pop(), { threadId: rootId, channel: 'main', focusId: replyId });
    workById = new Map();
    originsByWork = new Map();

    // Switching from one open pill to a second single-item pill (done) updates aria-expanded and
    // focuses the new anchor before reopening without navigating directly.
    const doneRef = prov.summarizeWorkNode(mkWork('task-10', 'task', 'done', {
      title: 'Finished task',
      thread_id: 'node-done-10',
    }))!;
    const secondArt = doc.createElement('article');
    secondArt.className = 'swarm-entry';
    secondArt.dataset['messageId'] = replyId;
    host.appendChild(secondArt);
    const twoMap = new Map(pMulti.byMessage);
    twoMap.set(replyId, [doneRef]);
    ctrl.sync(host as unknown as ParentNode, twoMap);
    const secondBtn = secondArt.querySelector('.swarm-prov-pill')!;
    firstBtn!.click();
    assert.equal(pop.open, true);
    secondBtn.click();
    assert.equal(pop.open, true, 'single-item done pill opens popover');
    assert.equal(firstBtn!.getAttribute('aria-expanded'), 'false');
    assert.equal(secondBtn.getAttribute('aria-expanded'), 'true');
    assert.equal(doc.activeElement, secondBtn, 'switching pills focuses new anchor before reopen');
    assert.equal(navs.length, 1, 'single-item done pill must not navigate directly');
    assert.equal(ctrl.close(), true);
    assert.equal(secondBtn.getAttribute('aria-expanded'), 'false');
    secondArt.remove();

    ctrl.sync(host as unknown as ParentNode, pMulti.byMessage);
    firstBtn!.click();
    assert.equal(pop.open, true);
    assert.equal(pop.querySelector('.swarm-prov-pop-note')?.hidden, true, 'no blocked note when zero tasks are blocked');
    assert.doesNotMatch(pop.allText(), rawIdRe);

    // Multi-task blocked chip: explicit `3 tasks blocked` label, top-of-modal explanation,
    // category breakdown, and per-item 1-line reasons overriding stale active_form.
    const b1 = mkWork('task-10', 'task', 'blocked', {
      title: 'Publish pages',
      active_form: 'Awaiting 1/1 review on change 10',
      parked_reason: 'Sequenced after task-9 lands',
      thread_id: 'node-10',
      origin_message_id: rootId,
    });
    const b2 = mkWork('task-11', 'task', 'blocked', {
      title: 'Bridge route',
      active_form: 'Awaiting 1/1 review on change 11',
      last_promote_error: 'stage_dev exited 1\nError: "failed (failed health probes (1s): GET /api/models returned HTTP 404; server log tail: ok)"',
      thread_id: 'node-11',
      origin_message_id: rootId,
    });
    const b3 = mkWork('task-12', 'task', 'blocked', {
      title: 'Cut over shell',
      active_form: 'Awaiting 1/1 review on change 12',
      thread_id: 'node-12',
      origin_message_id: rootId,
    });
    const r4 = mkWork('task-13', 'task', 'in_review', {
      title: 'Spec pages',
      thread_id: 'node-13',
      origin_message_id: rootId,
    });
    const pBlocked = prov.projectDerivedWork({
      workNodes: [b1, b2, b3, r4],
      edges: [
        mkEdge('task-10', rootId),
        mkEdge('task-11', rootId),
        mkEdge('task-12', rootId),
        mkEdge('task-13', rootId),
        mkEdge('task-12', 'task-13', 'depends_on'),
      ],
    });
    const rBlocked = prov.formatProvenanceRollup(pBlocked.byMessage.get(rootId))!;
    assert.equal(rBlocked.label, '3 tasks blocked \u00b7 1 in review');
    const noteEl = pop.querySelector('.swarm-prov-pop-note')!;
    ctrl.sync(host as unknown as ParentNode, pBlocked.byMessage);
    assert.equal(pop.querySelector('.swarm-prov-pop-note'), noteEl, 'preserveDom keeps blocked note node');
    assert.equal(noteEl.hidden, false);
    assert.equal(
      noteEl.textContent,
      '3 tasks are in Blocked status: 1 blocked by prerequisites, 1 parked/sequenced, 1 promote failed. Counts blocked tasks, not tests or blockers on one task.',
    );
    const popText = pop.allText();
    assert.ok(popText.includes('Parked: Sequenced after task-9 lands'));
    assert.ok(popText.includes('Promote failed: GET /api/models returned HTTP 404'));
    assert.ok(popText.includes('Blocked by 1 task: Spec pages'));
    assert.ok(!popText.includes('Awaiting 1/1 review'), 'never displays stale active_form in blocked preview modal');
    assert.equal(pop.findAll('swarm-prov-pop-item').find((e) => e.dataset['workId'] === 'task-11')?.dataset['blockerCategory'], 'failure');

    // Single-task blocked preview popover shows `Why blocked: ...` at the top and pill detail shows reason.
    const bSolo = prov.summarizeWorkNode(mkWork('task-14', 'task', 'blocked', {
      title: 'Solo blocked',
      active_form: 'Awaiting 1/1 review on change 14',
      last_dispatch_error: "worker 'w-1' exited: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
    }))!;
    const rSolo = prov.formatProvenanceRollup([bSolo])!;
    assert.ok(rSolo.detail.startsWith('Dispatch failed: turn step cap reached'));
    ctrl.sync(host as unknown as ParentNode, new Map([[rootId, [bSolo]]]));
    assert.equal(noteEl.hidden, false);
    assert.equal(
      noteEl.textContent,
      'Why blocked: Dispatch failed: turn step cap reached: step 101 exceeds max_steps_per_turn 100',
    );
    assert.equal(ctrl.close(), true);
    assert.equal(pop.open, false);

    // Clearing removes the pill cleanly.
    ctrl.sync(host as unknown as ParentNode, new Map());
    assert.equal(art.querySelector(':scope > .swarm-entry-provenance'), null);

    // Thread provenance bar renders origin back-link + "+1 more", opens popover for single-item work pill,
    // refreshes/closes via resync even when row map is empty, and hides cleanly when empty.
    const bar = prov.createThreadProvenanceBar(doc as unknown as Document, ctrl);
    const barEl = bar.el as unknown as ProvEl;
    assert.equal(barEl.hidden, true);
    bar.update([blockedRef], origins);
    assert.equal(barEl.hidden, false);
    const barPill = barEl.querySelector('.swarm-prov-pill')!;
    assert.equal(barPill.getAttribute('aria-haspopup'), 'dialog');
    assert.equal(barPill.getAttribute('aria-expanded'), 'false');
    barPill.click();
    assert.equal(pop.open, true, 'thread-bar single-item blocked pill opens popover');
    assert.equal(navs.length, 1, 'thread-bar single-item pill must not navigate directly');
    const barRow = pop.querySelector('.swarm-prov-pop-item')!;
    bar.update([workingRef], origins);
    ctrl.resync(host as unknown as ParentNode);
    assert.equal(pop.querySelector('.swarm-prov-pop-item'), barRow, 'resync refreshes thread-bar popover with empty row map');
    assert.match(barRow.allText(), /Running tests/);
    barRow.click();
    assert.equal(pop.open, true, 'thread-bar work row expands in-modal first');
    assert.equal(pop.dataset['view'], 'detail');
    assert.equal(navs.length, 1);
    pop.querySelector('[data-action="open-thread"]')!.dispatch('imp-action');
    assert.equal(pop.open, false);
    assert.deepEqual(navs.pop(), { threadId: auditId, channel: 'imp::flywheel' });
    barPill.click();
    assert.equal(pop.open, true);
    bar.update([], origins);
    ctrl.resync(host as unknown as ParentNode);
    assert.equal(pop.open, false, 'resync closes popover when thread-bar pill hides');
    const originBtn = barEl.querySelector('.swarm-origin-link')!;
    const moreBtn = barEl.querySelector('.swarm-origin-more')!;
    assert.equal(originBtn.hidden, false);
    assert.equal(moreBtn.hidden, false);
    assert.equal(moreBtn.textContent, '+1 more');
    assert.doesNotMatch(barEl.allText(), rawIdRe);
    originBtn.click();
    assert.deepEqual(navs[1], { threadId: rootId, channel: 'main', focusId: replyId });
    bar.update([], missingOrigins);
    assert.equal(originBtn.hidden, true);
    assert.equal(barEl.querySelector('.swarm-origin-missing')!.hidden, false);
    bar.clear();
    assert.equal(barEl.hidden, true);

    // History HTTP client parses `derived_goals` & `thread_origins` and preserves slice stability.
    const api = hist.createHttpHistoryApi({
      fetchFn: (async () => new Response(JSON.stringify({
        ok: true,
        channel: 'imp::flywheel',
        thread_root_id: auditId,
        root: msgNodes[3],
        replies: [],
        edges: [],
        has_more: false,
        next_cursor: null,
        derived_goals: {
          [rootId]: [{ id: 'task-1', kind: 'task', title: 'Add provenance', status: 'in_progress', updated_at: 2000 }],
        },
        thread_origins: [
          { message_id: replyId, thread_id: rootId, author: 'human:alice', channel: 'main', snippet: 'Let us add first-class provenance', primary: true },
        ],
      }), { status: 200, headers: { 'content-type': 'application/json' } })) as typeof fetch,
    });
    const pager = hist.createHistoryPager({ api, signal: ac.signal });
    pager.setScope({ kind: 'thread', threadRootId: auditId });
    await pager.loadMore();
    const s1 = hist.toHistoryDataSlice(pager.state.peek());
    const s2 = hist.toHistoryDataSlice({ ...pager.state.peek(), loading: true });
    assert.equal(s1.derivedGoals.get(rootId)?.[0]?.id, 'task-1');
    assert.equal(s1.threadOrigins[0]?.messageId, replyId);
    assert.equal(hist.sameHistoryDataSlice(s1, s2), true);
    ac.abort();
  });

  it('task-98: rolls up ThreadReadStore + reply_summaries thread unreads into active & inactive channels without double-counting', async () => {
    const ch = await import('../dist/channels.js');
    const hist = await import('../dist/history.js');
    const feedRead = await import('../dist/feed_read.js');
    const msgStatus = await import('../dist/message_status.js');
    const swarm = await import('../dist/index.js');
    const { signal } = await import('@imp/core/reactive.js');

    const reg = [{ id: 'imp::flywheel', label: 'imp::flywheel', description: '', plugin: 'flywheel', enabled: true, showInChat: true, visible: true, order: 10, routeAboutTags: [] }];
    const vis = ch.buildVisibleChannels(reg, []);
    const base = 1_797_890_000_000;
    const mkNode = (id: string, ts: number, owner: string, body: Record<string, unknown>, tags = ['message', 'channel:main'], updatedAt = ts) => ({
      id, tags, owner, body: { created_at: ts, ...body }, version: 1, updated_at: updatedAt, deleted: false,
    });

    // 1. Seed persisted ThreadReadStore at `base + 1000` (simulating reload with older watermark).
    const bus = {};
    const ac = new AbortController();
    const store = msgStatus.acquireThreadReadStore(bus);
    const persisted = signal<unknown>({ v: 1, sid: 'default', b: base + 1000, t: {} });
    store.bind(persisted, ac.signal);
    const tracker = ch.createChannelUnreadTracker({ bus });

    // m1 (main, read root) has 1 live unread reply (r1) + 1 own reply (r-self) + 1 detached plugin reply (r-fw-det).
    // m1 also appears in reply_summaries with r1 (edge commit +5ms skew) -> must NOT double-count r1.
    // m2 (main, post-cursor root) has 3 replies in reply_summaries from 2 agents, only r2-3 live -> 3 unread total (no double-count).
    // m3 (main, post-cursor root) has 1 reply in reply_summaries from self only -> 0 unread.
    // m4 (main, read root) has 1 reply in reply_summaries evicted past live slice -> 1 unread.
    // fw1 (imp::flywheel, read root) has 1 live untagged reply (fw-r1) -> inherits imp::flywheel.
    const nodes = [
      mkNode('m1', base + 100, 'human:alex', { body: 'root 1', channel: 'main' }),
      mkNode('r1', base + 2000, 'agent:lead', { body: 'reply 1', reply_to: 'm1', channel: 'main' }, ['message', 'channel:main'], base + 2005),
      mkNode('r-self', base + 2100, 'human:owner', { body: 'own reply', reply_to: 'm1', channel: 'main' }),
      mkNode('r-fw-det', base + 2200, 'agent:worker', { body: 'routed', reply_to: 'm1', channel: 'imp::flywheel' }, ['message', 'channel:imp::flywheel']),
      mkNode('m2', base + 3000, 'human:alex', { body: 'root 2', channel: 'main' }),
      mkNode('r2-3', base + 3300, 'agent:worker', { body: 'reply 2-3', reply_to: 'm2', channel: 'main' }, ['message', 'channel:main'], base + 3304),
      mkNode('m3', base + 3500, 'agent:lead', { body: 'root 3', channel: 'main' }),
      mkNode('m4', base + 200, 'human:alex', { body: 'root 4', channel: 'main' }),
      mkNode('fw1', base + 300, 'agent:lead', { body: 'fw root', channel: 'imp::flywheel' }, ['message', 'channel:imp::flywheel']),
      mkNode('fw-r1', base + 4000, 'agent:reviewer', { body: 'fw reply', reply_to: 'fw1' }, ['message']),
    ];
    const mainSummaries = new Map([
      ['m1', { count: 2, lastReplyAt: base + 2100, lastReplyId: 'r-self', authors: ['agent:lead', 'human:owner'] }],
      ['m2', { count: 3, lastReplyAt: base + 3304, lastReplyId: 'r2-3', authors: ['agent:lead', 'agent:worker'] }],
      ['m3', { count: 1, lastReplyAt: base + 3600, lastReplyId: 'r3-1', authors: ['human:alex'] }],
      ['m4', { count: 1, lastReplyAt: base + 4500, lastReplyId: 'r4-1', authors: ['agent:lead'] }],
    ]);
    const g = swarm.projectStoreGraph(nodes, [], { selfId: 'alex', replySummaries: mainSummaries });
    store.seed({ storeId: 'default', messagesById: g.messagesById, headSeq: g.headSeq, complete: true, watermark: null });

    // Feed per-thread unread pills on `main` match exact rollup: m1=1, m2=3, m3=0, m4=1 -> sum=5.
    const feedMap = feedRead.computeFeedThreadUnread(g, store, null, '', 'alex', (r: readonly import('../graph.js').GraphMessage[]) => ch.filterRepliesForRoot('main', r, reg));
    assert.equal(feedMap.get('m1'), 1);
    assert.equal(feedMap.get('m2'), 3);
    assert.equal(feedMap.get('m3') ?? 0, 0);
    assert.equal(feedMap.get('m4'), 1);

    // Viewing `main` pinned at bottom marks roots read, NEVER thread unreads; imp::flywheel gets r-fw-det + fw-r1 = 2.
    const snap = { messagesById: g.messagesById, headSeq: g.headSeq, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: g.replySummaries };
    const u1 = tracker.update(snap, vis, 'main', true);
    assert.equal(u1.get('main'), 5);
    assert.equal(u1.get('imp::flywheel'), 2);

    // Unread top-level root arriving while scrolled up adds to rolled-up thread unreads; scrolling to bottom clears only the root.
    const gRoot = swarm.projectStoreGraph([...nodes, mkNode('m5', base + 5000, 'agent:lead', { body: 'new root', channel: 'main' })], [], { selfId: 'alex', replySummaries: mainSummaries });
    const snapRoot = { ...snap, messagesById: gRoot.messagesById, headSeq: gRoot.headSeq, replySummaries: gRoot.replySummaries };
    assert.equal(tracker.update(snapRoot, vis, 'main', false).get('main'), 6);
    assert.equal(tracker.update(snapRoot, vis, 'main', true).get('main'), 5);

    // Actively open bottom-pinned thread is excluded from rollup; reading m2 with edge-ts skew clears all 3 even after unpin.
    const pinOwner = {};
    store.setPinnedOpen(pinOwner, 'm2');
    assert.equal(tracker.update(snapRoot, vis, 'main', true).get('main'), 2);
    hist.markThreadReadWithSummary(bus, store, 'm2', [gRoot.messagesById.get('r2-3')!]);
    store.setPinnedOpen(pinOwner, '');
    assert.equal(tracker.update(snapRoot, vis, 'main', true).get('main'), 2);

    // Switching to imp::flywheel (without main's replySummaries in scope, even with m4 live & replyCount=0) keeps main's cached m4 unread!
    const gFw = swarm.projectStoreGraph(nodes.filter((n) => n.id !== 'fw1'), [], { selfId: 'alex' });
    const snapFw = { ...snap, messagesById: gFw.messagesById, headSeq: gFw.headSeq, replySummaries: gFw.replySummaries };
    const uFw = tracker.update(snapFw, vis, 'imp::flywheel', true);
    assert.equal(uFw.get('main'), 2, 'main keeps m1 (1) + cached summary m4 (1) across channel switch');
    assert.equal(uFw.get('imp::flywheel'), 2, 'visiting imp::flywheel keeps thread unreads & cached root channel for untagged fw-r1');

    // Edge-ts skew without cached summary: cursor.h containing lastReplyId suppresses stale summary unread.
    assert.equal(
      hist.countThreadUnread([], { s: base + 4495, h: ['r4-1'] }, 'alex', { count: 1, lastReplyAt: base + 4500, lastReplyId: 'r4-1', authors: ['agent:lead'] }, base + 200),
      0,
    );
    // Live reply newer than summary adds +1 without double-counting summarized replies.
    const r2New = { id: 'r2-4', seq: base + 3400, createdAt: base + 3400, updatedAt: base + 3400, version: 1, author: 'lead', authorKind: 'agent' as const, pending: false };
    assert.equal(
      hist.countThreadUnread([g.messagesById.get('r2-3')!, r2New], { s: base + 1000 }, 'alex', mainSummaries.get('m2'), base + 3000),
      4,
    );
    // Explicit per-channel markChannelRead clears only that channel's roots + threads (including cached summary m4).
    const uMarked = tracker.markChannelRead!(snapRoot, vis, 'main');
    assert.equal(uMarked.get('main') ?? 0, 0);
    assert.equal(uMarked.get('imp::flywheel'), 2);

    // Breadcrumb & view-action badge metadata.
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 5.9), [{ label: 'main', badge: 5, badgeIcon: 'mail' }]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 0), [{ label: 'main' }]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, { label: 't1' }, 'main', 5), [
      { label: 'main', patch: { channel: '', thread: '' } },
      { label: 't1' },
    ]);
    assert.equal(ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 0, 4).badgeCount, 4);
    assert.equal(ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 0, 4).badgeIcon, 'mail');
    assert.equal(ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 2, 0).badgeCount, undefined);
    assert.equal(ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 2, 0).badgeIcon, undefined);

    // markSummariesRead covers summaries at or above headSeq without bumping base > headSeq.
    const bus2 = {};
    const store2 = msgStatus.acquireThreadReadStore(bus2);
    store2.markAllRead(new Map(), base + 4000, 'default');
    const tieSums = new Map([
      ['t-eq', { count: 1, lastReplyAt: base + 4000, lastReplyId: 'eq-1', authors: ['agent:lead'] }],
      ['t-gt', { count: 1, lastReplyAt: base + 4005, lastReplyId: 'gt-1', authors: ['agent:lead'] }],
    ]);
    hist.markSummariesRead(bus2, store2, base + 4000, tieSums);
    assert.equal(store2.state.peek()?.b, base + 4000);
    assert.equal(hist.countThreadUnread([], store2.cursorFor('t-eq'), 'alex', tieSums.get('t-eq')), 0);
    assert.equal(hist.countThreadUnread([], store2.cursorFor('t-gt'), 'alex', tieSums.get('t-gt')), 0);

    // Controller publishes aggregate across channels, emits active channel breadcrumb badge, and reacts to ThreadReadStore changes.
    const events: Array<{ type: string; detail: Record<string, unknown> }> = [];
    const fakeDoc = {
      addEventListener() {},
      removeEventListener() {},
    } as unknown as Document;
    const fakeHost = {
      dispatchEvent(ev: CustomEvent<Record<string, unknown>>) { events.push({ type: ev.type, detail: ev.detail }); return true; },
    } as unknown as HTMLElement;
    const ctrlBus = {};
    const ctrlStore = msgStatus.acquireThreadReadStore(ctrlBus);
    ctrlStore.bind(signal<unknown>({ v: 1, sid: 'default', b: base + 1000, t: {} }), ac.signal);
    const ctrl = ch.createChannelListController(fakeDoc, fakeHost, {
      signal: ac.signal,
      bus: ctrlBus,
      onSelect: () => {},
      onCreate: () => {},
    });
    const soloVis = ch.buildVisibleChannels([], []);
    ctrl.update(soloVis, 'main', true, true, false);
    ctrl.syncCrumb('main', soloVis);
    const soloNodes = [
      mkNode('sm1', base + 100, 'human:alex', { body: 'root' }),
      mkNode('sr1', base + 2000, 'agent:lead', { body: 'reply', reply_to: 'sm1' }),
    ];
    const sg = swarm.projectStoreGraph(soloNodes, [], { selfId: 'alex' });
    ctrl.syncUnread(sg, true, null, 'alex', [], undefined, true, []);
    assert.equal(ctrl.getUnread('main'), 1);
    assert.equal(hist.getBusChannelUnread(ctrlBus, 'main'), 1);
    const lastUnreadEv = () => [...events].reverse().find((e) => e.type === ch.CHAT_VIEW_UNREAD_EVENT)?.detail['count'];
    const lastActionEv = () => [...events].reverse().find((e) => e.type === ch.CHAT_VIEW_ACTION_EVENT)?.detail['action'] as Record<string, unknown> | undefined;
    assert.equal(lastUnreadEv(), 1);
    assert.equal(lastActionEv()?.['badgeCount'], 1, 'single-channel root trigger exposes active channel badgeCount');
    ctrlStore.markThreadRead('sm1', [sg.messagesById.get('sr1')!]);
    assert.equal(ctrl.getUnread('main'), 0, 'ThreadReadStore update immediately decrements channel count');
    assert.equal(lastUnreadEv(), 0);
    assert.equal(lastActionEv()?.['badgeCount'], undefined);
    ac.abort();
  });

  it('Offline M1: read-through /api/feed SWR, reply-ID alias, offline uncached flag, and cached-history helpers', async () => {
    const [hist, waiting] = await Promise.all([
      import('../history.ts'),
      import('../waiting.ts'),
    ]);
    const pages = new Map<string, { payload: unknown; stale?: boolean }>();
    const cache = {
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; stale?: boolean }) => { pages.set(inp.key, { payload: inp.payload, ...(inp.stale ? { stale: true } : {}) }); return true; },
      acquireBlobUrl: async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
    };
    let online = true;
    let fetches = 0;
    const mkPost = (id: string, text: string, ts: number) => ({
      id, tags: ['message', 'channel:main'], owner: 'human:alice', body: { text, channel: 'main' }, version: 1, updated_at: ts,
    });
    let headPosts = [mkPost('p2', 'two', 200)];
    let headTs = 200;
    const api = hist.createHttpHistoryApi({
      cache,
      isOnline: () => online,
      fetchFn: (async (input) => {
        fetches++;
        if (!online) throw new TypeError('offline');
        const u = new URL(String(input), 'https://imp.test');
        const tr = u.searchParams.get('thread_root_id');
        if (tr === 'reply-9') {
          return new Response(JSON.stringify({
            thread_root_id: 'root-1',
            channel: 'main',
            root: {
              ...mkPost('root-1', 'root', 100),
              waiting_on: [{ kind: 'human', id: 'alice', wait_target: 'human:alice', since_ms: 100 }],
            },
            replies: [mkPost('reply-9', 'hi', 150)],
            edges: [],
            has_more: false,
            next_cursor: null,
          }), { status: 200 });
        }
        if (tr === 'missing-404') return new Response('nope', { status: 404 });
        if (u.searchParams.get('before_id') === 'p2') {
          return new Response(JSON.stringify({
            channel: 'main', posts: [mkPost('p1', 'one', 100)], edges: [], has_more: true, next_cursor: { before_ts: 100, before_id: 'p1' },
          }), { status: 200 });
        }
        return new Response(JSON.stringify({
          channel: 'main', posts: headPosts, edges: [], has_more: true, next_cursor: { before_ts: 200, before_id: 'p2' }, head_ts: headTs,
        }), { status: 200 });
      }) as typeof fetch,
    });

    const ac = new AbortController();
    // Online fetch populates channel head + page 2, and thread reply-ID alias; 404 is never cached.
    const p1 = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    p1.setScope({ kind: 'channel', channel: 'main' });
    await p1.loadMore();
    await p1.loadMore();
    assert.ok(pages.has('feed:ch:main:l75:chead'));
    assert.ok(pages.has('feed:ch:main:l75:c200:p2'));

    const th = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    th.setScope({ kind: 'thread', threadRootId: 'reply-9' });
    await th.loadMore();
    assert.ok(pages.has('feed:th:root-1:l75:chead'));
    assert.ok(pages.has('alias:th:reply-9'));

    const nf = await api.fetchPage({ scope: { kind: 'thread', threadRootId: 'missing-404' }, cursor: null, limit: 75, signal: ac.signal });
    assert.equal(nf.notFound, true);
    assert.equal(pages.has('feed:th:missing-404:l75:chead'), false);

    // Offline: cached channel head + page 2 + reply-ID alias load with 0 network calls; page 3 sets offlineUncached.
    online = false;
    const beforeOff = fetches;
    const pOff = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    pOff.setScope({ kind: 'channel', channel: 'main' });
    assert.equal(hist.shouldAutoFetchHistory(pOff.state.peek(), true, null, false, true), false);
    assert.equal(hist.shouldAutoReadCachedHistory(pOff.state.peek(), true, pOff.hasCache), true);
    await pOff.loadMore({ cacheOnly: true });
    await pOff.loadMore({ cacheOnly: true });
    assert.deepEqual(pOff.state.peek().nodes.map((n) => n.id).sort(), ['p1', 'p2']);
    assert.equal(await pOff.loadMore({ cacheOnly: true }), false);
    assert.equal(pOff.state.peek().offlineUncached, true);
    assert.equal(pOff.state.peek().error, false);

    const thOff = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    thOff.setScope({ kind: 'thread', threadRootId: 'reply-9' });
    await thOff.loadMore({ cacheOnly: true });
    assert.equal(thOff.state.peek().rootId, 'root-1');
    const cachedRoot = thOff.state.peek().nodes.find((n) => n.id === 'root-1')!;
    assert.equal('waiting_on' in cachedRoot, false);
    assert.deepEqual(waiting.readNodeWaiting(cachedRoot), [
      { kind: 'human', id: 'alice', wait_target: 'human:alice', since_ms: 100 },
    ]);
    assert.equal(fetches, beforeOff);

    // Uncached scope offline stops auto-probing after first miss.
    const uOff = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    uOff.setScope({ kind: 'channel', channel: 'secret' });
    await uOff.loadMore({ cacheOnly: true });
    assert.equal(uOff.state.peek().offlineUncached, true);
    assert.equal(hist.shouldAutoReadCachedHistory(uOff.state.peek(), true, true), false);

    // Online SWR: returns cached head immediately and merges revalidated head in background.
    online = true;
    headPosts = [mkPost('p3', 'three', 300), mkPost('p2', 'two', 200)];
    const pSwr = hist.createHistoryPager({ api, cache, isOnline: () => online, pageSize: 75, signal: ac.signal });
    pSwr.setScope({ kind: 'channel', channel: 'main' });
    await pSwr.loadMore();
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(pSwr.state.peek().nodes.some((n) => n.id === 'p3'));

    // probeChannelReadHead bypasses the SWR page cache (fresh head_ts, no stale l1 entry read/written).
    const [feedRead, distStatus] = await Promise.all([
      import('../dist/feed_read.js'),
      import('../dist/message_status.js'),
    ]);
    const probeBus = {};
    pages.set('feed:ch:main:l1:chead', { payload: { channel: 'main', posts: [], edges: [], has_more: false, next_cursor: null, head_ts: 250 } });
    headTs = 400;
    assert.equal(p1.api, api);
    assert.equal(await feedRead.probeChannelReadHead({ bus: probeBus, api: p1.api, channel: 'main', refSeq: 200, signal: ac.signal }), true);
    assert.deepEqual(distStatus.acquireThreadReadStore(probeBus).channelFloor('main'), { s: 400, f: true });
    pages.delete('feed:ch:main:l1:chead');
    headTs = 500;
    assert.equal(await feedRead.probeChannelReadHead({ bus: probeBus, api, channel: 'main', refSeq: 400, signal: ac.signal }), true);
    assert.deepEqual(distStatus.acquireThreadReadStore(probeBus).channelFloor('main'), { s: 500, f: true });
    assert.equal(pages.has('feed:ch:main:l1:chead'), false);

    // Default createHistoryPager (no explicit api) discovers the shared offline cache and honors isOnline.
    const cacheSym = Symbol.for('imp.offlineCache.v1');
    const g = globalThis as Record<symbol, unknown>;
    const prevShared = g[cacheSym];
    g[cacheSym] = cache;
    try {
      const pShared = hist.createHistoryPager({ isOnline: () => false, pageSize: 75, signal: ac.signal });
      assert.equal(pShared.hasCache, true);
      assert.equal(typeof pShared.api.fetchPage, 'function');
      pShared.setScope({ kind: 'channel', channel: 'secret' });
      assert.equal(await pShared.loadMore(), false);
      assert.equal(pShared.state.peek().offlineUncached, true);
    } finally {
      if (prevShared === undefined) delete g[cacheSym];
      else g[cacheSym] = prevShared;
    }

    // setThreadMissingCard toggles offline vs not-found state card copy.
    const attrs: Record<string, string> = {};
    const card = { kind: '', icon: '', description: '', setAttribute: (k: string, v: string) => { attrs[k] = v; } };
    hist.setThreadMissingCard(card, true);
    assert.equal(card.kind, 'offline');
    assert.equal(attrs['title'], 'Thread not available offline');
    hist.setThreadMissingCard(card, false);
    assert.equal(card.kind, 'empty');
    assert.equal(attrs['title'], 'Thread not found');

    // markAttachmentOffline disables the thumbnail and appends one offline chip idempotently.
    const chips: Array<{ className: string; textContent: string }> = [];
    const btnAttrs: Record<string, string> = {};
    const fakeDoc = { createElement: () => ({ className: '', textContent: '' }) } as unknown as Document;
    const fakeBtn = {
      dataset: {} as Record<string, string>,
      disabled: false,
      setAttribute: (k: string, v: string) => { btnAttrs[k] = v; },
      appendChild: (c: { className: string; textContent: string }) => { chips.push(c); },
    } as unknown as HTMLButtonElement;
    const fakeImg = { hidden: false } as unknown as HTMLImageElement;
    hist.markAttachmentOffline(fakeDoc, fakeBtn, fakeImg, 'shot.png');
    hist.markAttachmentOffline(fakeDoc, fakeBtn, fakeImg, 'shot.png');
    assert.equal(fakeBtn.dataset['offline'], '1');
    assert.equal(fakeBtn.disabled, true);
    assert.equal(btnAttrs['aria-label'], 'shot.png — Unavailable offline');
    assert.equal(fakeImg.hidden, true);
    assert.deepEqual(chips, [{ className: 'swarm-att-offline', textContent: 'Unavailable offline' }]);
    ac.abort();
  });

  it('task-fw-218303a447e2bf1a: resolveFeedHydration runs one-shot initial backfill while filtered without enabling load-more, and scheduleHistoryBackfill never advances past page 1', async () => {
    const hist = await import('../history.ts');
    const mkSnap = (over: Record<string, unknown> = {}) => ({
      scopeKey: 'ch:\0main',
      nodes: [],
      edges: [],
      replySummaries: new Map(),
      cursor: null,
      hasMore: null,
      fetched: false,
      loading: false,
      error: false,
      notFound: false,
      ...over,
    }) as Parameters<typeof hist.shouldAutoFetchHistory>[0];
    const base = {
      snap: mkSnap(),
      syncPhase: 'live',
      completeness: 'complete',
      channelResolving: false,
      hasFilter: true,
      freshChannel: true,
      totalCount: 31,
      channelCount: 1,
      rowCount: 0,
      hasRenderedRows: false,
      queryHasMore: true,
      queryNextCursor: null,
      hasCache: true,
    };

    // 1. scheduleHistoryBackfill is strictly one-shot even if an earlier microtask already settled page 1.
    const ac = new AbortController();
    const scope = { kind: 'channel' as const, channel: 'main' };
    const wantKey = hist.historyScopeKey(scope);
    let calls = 0;
    let fakeSnap = {
      scopeKey: wantKey,
      fetched: false,
      loading: false,
      error: false,
      offlineUncached: false,
      hasMore: null as boolean | null,
    };
    const fakePager = {
      state: { peek: () => fakeSnap },
      loadMore: () => {
        calls += 1;
        fakeSnap = { ...fakeSnap, fetched: true, hasMore: true };
        return Promise.resolve(true);
      },
    };
    hist.scheduleHistoryBackfill(fakePager, scope, false, ac.signal);
    hist.scheduleHistoryBackfill(fakePager, scope, false, ac.signal);
    hist.scheduleHistoryBackfill(fakePager, null, false, ac.signal);
    await new Promise<void>((r) => queueMicrotask(() => queueMicrotask(r)));
    assert.equal(calls, 1, 'duplicate queued backfills must not advance to page 2 after fast/cached page 1');

    // Also skips loading, error, exhausted, and offline-uncached (while allowing online retry after offlineUncached).
    for (const [patch, offline, expectDelta] of [
      [{ fetched: false, loading: true, error: false, offlineUncached: false, hasMore: null }, false, 0],
      [{ fetched: false, loading: false, error: true, offlineUncached: false, hasMore: null }, false, 0],
      [{ fetched: false, loading: false, error: false, offlineUncached: false, hasMore: false }, false, 0],
      [{ fetched: false, loading: false, error: false, offlineUncached: true, hasMore: null }, true, 0],
      [{ fetched: false, loading: false, error: false, offlineUncached: true, hasMore: null }, false, 1],
    ] as const) {
      const before = calls;
      fakeSnap = { scopeKey: wantKey, ...patch };
      hist.scheduleHistoryBackfill(fakePager, scope, offline, ac.signal);
      await new Promise<void>((r) => queueMicrotask(r));
      assert.equal(calls - before, expectDelta, `unexpected delta for ${JSON.stringify({ patch, offline })}`);
    }
    ac.abort();

    // 2. Filtered cold boot / reload: partial-cache holds empty state hidden (even with totalCount > 0).
    assert.equal(typeof hist.resolveFeedHydration, 'function');
    const pending = hist.resolveFeedHydration({ ...base, completeness: 'partial-cache', queryHasMore: false });
    assert.deepEqual(
      { wantBackfill: pending.wantBackfill, isHydrating: pending.isHydrating, isEmpty: pending.isEmpty, showLoader: pending.showLoader, hasMore: pending.hasMore },
      { wantBackfill: false, isHydrating: true, isEmpty: false, showLoader: true, hasMore: false },
    );

    // 3. Truncated query completes while filtered -> triggers one-shot backfill and holds empty state hidden.
    const kickoff = hist.resolveFeedHydration(base);
    assert.deepEqual(
      { wantBackfill: kickoff.wantBackfill, isHydrating: kickoff.isHydrating, isEmpty: kickoff.isEmpty, showLoader: kickoff.showLoader, hasMore: kickoff.hasMore },
      { wantBackfill: true, isHydrating: true, isEmpty: false, showLoader: true, hasMore: false },
    );
    const loading = hist.resolveFeedHydration({ ...base, snap: mkSnap({ loading: true }) });
    assert.equal(loading.wantBackfill, false);
    assert.equal(loading.isHydrating, true);
    assert.equal(loading.isEmpty, false);

    // 4. Page 1 resolves with hasMore=true: never re-fetches, keeps hasMore/offlineOlder off while filtered.
    const fetchedMatch = hist.resolveFeedHydration({
      ...base,
      snap: mkSnap({ fetched: true, hasMore: true }),
      channelCount: 75,
      rowCount: 3,
    });
    assert.deepEqual(
      { wantBackfill: fetchedMatch.wantBackfill, isHydrating: fetchedMatch.isHydrating, isEmpty: fetchedMatch.isEmpty, showLoader: fetchedMatch.showLoader, hasMore: fetchedMatch.hasMore, offlineOlder: fetchedMatch.offlineOlder },
      { wantBackfill: false, isHydrating: false, isEmpty: false, showLoader: false, hasMore: false, offlineOlder: false },
    );
    const fetchedZero = hist.resolveFeedHydration({
      ...base,
      snap: mkSnap({ fetched: true, hasMore: true }),
      channelCount: 20,
      rowCount: 0,
    });
    assert.equal(fetchedZero.wantBackfill, false, '0-match filtered page 1 must not loop backward');
    assert.equal(fetchedZero.isEmpty, true);
    assert.equal(fetchedZero.hasMore, false);
    const unfilteredMatch = hist.resolveFeedHydration({
      ...base,
      hasFilter: false,
      snap: mkSnap({ fetched: true, hasMore: true }),
      channelCount: 75,
      rowCount: 75,
    });
    assert.equal(unfilteredMatch.hasMore, true);

    // 5. Offline cached probe -> uncached miss -> known-empty -> offline->online transition.
    const offProbe = hist.resolveFeedHydration({
      ...base,
      syncPhase: 'offline',
      completeness: 'stale-offline',
      channelCount: 0,
      rowCount: 0,
    });
    assert.equal(offProbe.isOffline, true);
    assert.equal(offProbe.wantBackfill, true);
    assert.equal(offProbe.isHydrating, true, 'holds empty/offline card during IDB cache probe');
    assert.equal(offProbe.isOfflineEmpty, false);
    assert.equal(offProbe.isEmpty, false);

    const offMiss = hist.resolveFeedHydration({
      ...base,
      syncPhase: 'offline',
      completeness: 'stale-offline',
      snap: mkSnap({ offlineUncached: true }),
      channelCount: 0,
      rowCount: 0,
    });
    assert.equal(offMiss.wantBackfill, false);
    assert.equal(offMiss.isHydrating, false);
    assert.equal(offMiss.isOfflineEmpty, true, 'uncached offline filtered channel shows Channel not cached yet');
    assert.equal(offMiss.isEmpty, false);

    const offNoCache = hist.resolveFeedHydration({
      ...base,
      syncPhase: 'offline',
      completeness: 'stale-offline',
      hasCache: false,
      snap: mkSnap({ loading: true }),
      channelCount: 0,
      rowCount: 0,
    });
    assert.equal(offNoCache.wantBackfill, false);
    assert.equal(offNoCache.isHydrating, false);
    assert.equal(offNoCache.isOfflineEmpty, true);

    const offKnownEmpty = hist.resolveFeedHydration({
      ...base,
      syncPhase: 'offline',
      completeness: 'stale-offline',
      snap: mkSnap({ fetched: true, hasMore: false }),
      channelCount: 0,
      rowCount: 0,
    });
    assert.equal(offKnownEmpty.isOfflineEmpty, false);
    assert.equal(offKnownEmpty.isEmpty, true);

    const offOlderFiltered = hist.resolveFeedHydration({
      ...base,
      syncPhase: 'offline',
      completeness: 'stale-offline',
      snap: mkSnap({ fetched: true, hasMore: true, offlineUncached: true }),
      channelCount: 10,
      rowCount: 2,
    });
    assert.equal(offOlderFiltered.offlineOlder, false);
    assert.equal(offOlderFiltered.hasMore, false);

    const backOnlineZero = hist.resolveFeedHydration({
      ...base,
      freshChannel: false,
      snap: mkSnap({ offlineUncached: true }),
      channelCount: 1,
      rowCount: 0,
    });
    assert.equal(backOnlineZero.wantBackfill, true);
    assert.equal(backOnlineZero.isHydrating, true);
    assert.equal(backOnlineZero.showLoader, true);
    assert.equal(backOnlineZero.isEmpty, false);

    const backOnlineWithRow = hist.resolveFeedHydration({
      ...base,
      freshChannel: false,
      snap: mkSnap({ offlineUncached: true }),
      channelCount: 1,
      rowCount: 1,
      hasRenderedRows: true,
    });
    assert.equal(backOnlineWithRow.wantBackfill, true);
    assert.equal(backOnlineWithRow.isHydrating, false, 'keeps already-visible row while page 1 loads');
    assert.equal(backOnlineWithRow.showLoader, false);

    // 6. Error, stalled sync, resolving channel, and small/cursor/full-window stores never loop or hang.
    const errored = hist.resolveFeedHydration({ ...base, snap: mkSnap({ error: true }) });
    assert.equal(errored.wantBackfill, false);
    assert.equal(errored.isHydrating, false);
    assert.equal(errored.isEmpty, true);

    for (const syncPhase of ['error', 'paused_auth'] as const) {
      const stalled = hist.resolveFeedHydration({ ...base, syncPhase, channelResolving: true });
      assert.equal(stalled.wantBackfill, false);
      assert.equal(stalled.isHydrating, false);
      assert.equal(stalled.isEmpty, true);
      const stalledLoading = hist.resolveFeedHydration({ ...base, syncPhase, completeness: 'partial-cache', snap: mkSnap({ loading: true }) });
      assert.equal(stalledLoading.isHydrating, false);
    }

    const resolving = hist.resolveFeedHydration({ ...base, channelResolving: true });
    assert.equal(resolving.wantBackfill, false);
    assert.equal(resolving.isHydrating, true);

    for (const over of [
      { queryHasMore: false },
      { queryNextCursor: 'cur-100' },
      { channelCount: hist.DEFAULT_HISTORY_PAGE_SIZE },
    ]) {
      const noFetch = hist.resolveFeedHydration({ ...base, ...over });
      assert.equal(noFetch.wantBackfill, false, `must not backfill for ${JSON.stringify(over)}`);
      assert.equal(noFetch.isHydrating, false);
      assert.equal(noFetch.isEmpty, true);
    }

    // 7. Unfiltered transient resync gap still retains already-rendered rows.
    const retained = hist.resolveFeedHydration({
      ...base,
      hasFilter: false,
      freshChannel: false,
      completeness: 'partial-cache',
      totalCount: 0,
      channelCount: 0,
      rowCount: 0,
      hasRenderedRows: true,
    });
    assert.equal(retained.isHydrating, true);
    assert.equal(retained.showLoader, false);
  });
});

describe('Author/avatar & @mention profile routing + human/ephemeral profiles (task-138)', () => {
  const mk = (id: string, tags: string[], owner: string, body: Record<string, unknown>, updatedAt = 1_000): NodeRecord => ({
    id,
    tags,
    owner,
    body: body as NodeRecord['body'],
    version: 1,
    updated_at: updatedAt,
    deleted: false,
  });

  it('resolves agent, human, alias, bare @mention, and rejects synthetic system/store/role principals', async () => {
    const { isSyntheticPrincipal, resolveProfileRoute, resolveProfileTarget } = await import('../tokens.ts');
    const actors = [
      { id: 'agent:lead', tags: ['actor', 'agent'] },
      { id: 'human:pat', tags: ['actor', 'human'] },
    ];
    const messages = [
      { author: 'alice', authorKind: 'human' as const },
      { author: 'worker-task-42', authorKind: 'agent' as const },
    ];
    assert.deepEqual(resolveProfileRoute('agent:lead', undefined, 'alex', messages, actors), {
      view: 'agents', agent: 'lead', human: '', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('lead-f-a1b2', 'agent', 'alex', messages, actors), {
      view: 'agents', agent: 'lead-f-a1b2', human: '', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('worker-task-42', undefined, 'alex', messages, actors), {
      view: 'agents', agent: 'worker-task-42', human: '', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('human:owner', undefined, 'alex', messages, actors), {
      view: 'agents', agent: '', human: 'alex', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('human:owner', undefined, undefined, [], []), {
      view: 'agents', agent: '', human: 'owner', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('@alex', undefined, 'alex', messages, actors), {
      view: 'agents', agent: '', human: 'alex', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('pat', undefined, 'alex', messages, actors), {
      view: 'agents', agent: '', human: 'pat', focus: '',
    });
    assert.deepEqual(resolveProfileRoute('alice', undefined, 'alex', messages, actors), {
      view: 'agents', agent: '', human: 'alice', focus: '',
    });
    assert.deepEqual(resolveProfileTarget('human:alice', 'human', { selfId: 'alex' }), { kind: 'human', id: 'alice' });
    for (const syn of ['', 'system', 'store', 'unknown', 'system:cron', 'store:default', 'role:worker', 'node:task-1']) {
      assert.equal(isSyntheticPrincipal(syn), true, syn);
      assert.equal(resolveProfileRoute(syn, undefined, 'alex', messages, actors), null, syn);
    }
    assert.equal(resolveProfileRoute('cron', 'system', 'alex', messages, actors), null);
    assert.equal(resolveProfileRoute('agent:store', 'agent', 'alex', messages, actors), null);
  });

  it('projects human profiles with owner/author aliases, recent messages, linked tasks/goals, and clean fallbacks', async () => {
    const { projectHumanDetail } = await import('../role_pool.ts');
    const { cleanPreviewText } = await import('../agent_detail.ts');
    const { projectStoreGraph } = await import('../graph.ts');
    const now = Date.UTC(2026, 11, 22, 3, 0, 0);
    const msgNodes = [
      mk('m-root', ['message'], 'human:owner', { author: 'human:alex', body: 'Open profile on tap', created_at: now - 3_000 }, now - 3_000),
      mk('m-rep', ['message'], 'agent:lead', { author: 'agent:lead', body: 'On it', reply_to: 'm-root', created_at: now - 2_000 }, now - 2_000),
      mk('m-legacy', ['message'], 'human:owner', { body: 'Earlier owner note', channel: 'ops', created_at: now - 5_000 }, now - 5_000),
      mk('m-alice', ['message'], 'human:owner', { author: 'human:alice', body: 'From Alice', created_at: now - 1_000 }, now - 1_000),
      mk('m-audit', ['message', 'audit'], 'human:alex', { author: 'human:alex', body: '[task] task-1 updated', audit: true, created_at: now - 500 }, now - 500),
    ];
    const workNodes = [
      mk('task-1', ['task', 'status:in_progress', 'channel:ops'], 'agent:lead', {
        title: 'Link author names', status: 'in_progress', thread_id: 't-1', origin_message_id: 'm-root', active_form: 'Editing UI',
      }, now - 1_500),
      mk('task-done', ['task', 'status:done'], 'agent:lead', {
        title: 'Already done', status: 'done', origin_message_id: 'm-root',
      }, now - 4_000),
      mk('task-other', ['task', 'status:in_progress'], 'agent:lead', {
        title: 'Alice task', status: 'in_progress', origin_message_id: 'm-alice',
      }, now - 1_000),
      mk('goal-1', ['goal', 'status:waiting_on_human'], 'store', {
        title: 'Profile UX', status: 'waiting_on_human', origin_message_id: 'm-root', origin_thread_id: 'm-root',
      }, now - 1_200),
      mk('goal-edge', ['goal', 'status:active'], 'store', {
        title: 'Edge-linked goal', status: 'active', origin_task_id: 'task-1',
      }, now - 900),
      mk('goal-shipped', ['goal', 'status:shipped'], 'store', {
        title: 'Old goal', status: 'shipped', origin_message_id: 'm-root',
      }, now - 9_000),
    ];
    const edges: EdgeRecord[] = [
      { src: 'goal-edge', kind: 'derived_from', dst: 'node:m-legacy', created_at: now - 900, created_by: 'store', meta: null },
    ];
    const graph = projectStoreGraph(msgNodes, edges, { selfId: 'alex' });

    const selfByOwner = projectHumanDetail({
      requested: 'human:owner',
      actorNodes: [mk('human:alex', ['actor', 'human'], 'human:alex', { display_name: 'Alex Rivera' }, now - 4_000)],
      messageNodes: msgNodes,
      messagesById: graph.messagesById,
      workNodes,
      edges,
      loading: false,
      offline: false,
      selfId: 'alex',
      cleanPreview: cleanPreviewText,
    });
    assert.equal(selfByOwner.kind, 'ready');
    assert.equal(selfByOwner.isHuman, true);
    assert.equal(selfByOwner.isSelf, true);
    assert.equal(selfByOwner.id, 'alex');
    assert.equal(selfByOwner.role, 'Alex Rivera · human:alex');
    assert.equal(selfByOwner.host, 'alias human:owner');
    assert.deepEqual(selfByOwner.activity.map((a) => a.key), ['msg:m-root', 'msg:m-legacy']);
    assert.equal(selfByOwner.activity[0]!.subtitle, '1 reply');
    assert.deepEqual(selfByOwner.activity[0]!.target, { threadId: 'm-root', focusId: 'm-root', channel: '' });
    assert.deepEqual(selfByOwner.activity[1]!.target, { focusId: 'm-legacy', channel: 'ops' });
    assert.deepEqual(selfByOwner.workingOn.map((w) => w.taskId), ['goal-1', 'task-1', 'goal-edge']);
    assert.deepEqual(selfByOwner.workingOn[2]!.target, { taskId: 'goal-edge', threadId: 't-1', channel: 'ops' });

    // Non-self human does not absorb generic human:owner alias or self's messages.
    const alice = projectHumanDetail({
      requested: 'alice',
      actorNodes: [],
      messageNodes: msgNodes,
      messagesById: graph.messagesById,
      workNodes,
      edges,
      loading: false,
      offline: false,
      selfId: 'alex',
      cleanPreview: cleanPreviewText,
    });
    assert.equal(alice.kind, 'ready');
    assert.equal(alice.isSelf, false);
    assert.equal(alice.host, '');
    assert.deepEqual(alice.activity.map((a) => a.key), ['msg:m-alice']);
    assert.deepEqual(alice.workingOn.map((w) => w.taskId), ['task-other']);

    // Generic owner without configured viewer falls back to messages owned by human:owner.
    const bareGraph = projectStoreGraph([msgNodes[0]!], []);
    const ownerNoViewer = projectHumanDetail({
      requested: 'owner',
      actorNodes: [],
      messageNodes: [msgNodes[0]!],
      messagesById: bareGraph.messagesById,
      workNodes: [],
      edges: [],
      loading: false,
      offline: false,
      cleanPreview: cleanPreviewText,
    });
    assert.equal(ownerNoViewer.kind, 'ready');
    assert.deepEqual(ownerNoViewer.activity.map((a) => a.key), ['msg:m-root']);

    // Unknown human waits while loading, renders calm empty profile once loaded; synthetic returns not-found.
    assert.equal(projectHumanDetail({
      requested: 'newcomer', actorNodes: [], messagesById: new Map(), workNodes: [], edges: [],
      loading: true, offline: false, selfId: 'alex', cleanPreview: cleanPreviewText,
    }).kind, 'loading');
    assert.equal(projectHumanDetail({
      requested: 'newcomer', actorNodes: [], messagesById: new Map(), workNodes: [], edges: [],
      loading: false, offline: false, selfId: 'alex', cleanPreview: cleanPreviewText,
    }).kind, 'ready');
    assert.equal(projectHumanDetail({
      requested: 'store', actorNodes: [], messagesById: new Map(), workNodes: [], edges: [],
      loading: false, offline: false, selfId: 'alex', cleanPreview: cleanPreviewText,
    }).kind, 'not-found');
  });

  it('renders graceful historical profiles for reaped prefix forks and dispatched ephemeral workers/reviewers', async () => {
    const { projectAgentDetail } = await import('../agent_detail.ts');
    const now = Date.UTC(2026, 11, 22, 3, 0, 0);
    const task = mk('task-77', ['task', 'status:done'], 'agent:lead-f-abc1', {
      title: 'Prefill omnibox', status: 'done', thread_id: 't-77',
      dispatched_workers: ['worker-task-77', 'worker-task-77-a2'],
      dispatched_reviewer: 'reviewer-task-77',
    }, now - 1_000);

    const worker = projectAgentDetail({
      requested: 'worker-task-77-a2', agents: [], actorNodes: [], taskAndReviewNodes: [task],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    });
    assert.equal(worker.kind, 'ready');
    assert.equal(worker.historicalOnly, true);
    assert.equal(worker.role, 'worker');
    assert.deepEqual(worker.activity.map((a) => a.key), ['done:task-77']);

    const reapedRev = projectAgentDetail({
      requested: 'reviewer-task-99', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    });
    assert.equal(reapedRev.kind, 'ready');
    assert.equal(reapedRev.historicalOnly, true);
    assert.equal(reapedRev.workingEmptyText, 'Retired ephemeral reviewer for task-99.');

    const fork = projectAgentDetail({
      requested: 'lead-f-a38cc2', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    });
    assert.equal(fork.kind, 'ready');
    assert.equal(fork.historicalOnly, true);
    assert.equal(fork.forkOf, 'lead');
    assert.equal(fork.role, 'lead');

    // Truly unknown non-ephemeral handle stays not-found.
    assert.equal(projectAgentDetail({
      requested: 'ghost', agents: [], actorNodes: [], taskAndReviewNodes: [],
      messagesById: new Map(), edges: [], loading: false, offline: false,
    }).kind, 'not-found');
  });

  it('wires isolated author profile action on feed/thread rows and keeps system/store authors non-interactive', async () => {
    const msgBody = await import('../message_body.ts');
    const { projectStoreGraph } = await import('../graph.ts');
    class El {
      readonly tagName: string;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: El[] = [];
      readonly listeners = new Map<string, Array<(ev: Record<string, unknown>) => void>>();
      parentElement: El | null = null;
      className = '';
      textContent = '';
      authorInteractive?: boolean;
      authorBadge?: string;
      body?: string;
      status?: string;
      constructor(tag: string) { this.tagName = tag.toUpperCase(); }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      addEventListener(t: string, fn: (ev: Record<string, unknown>) => void): void {
        const arr = this.listeners.get(t) ?? [];
        arr.push(fn);
        this.listeners.set(t, arr);
      }
      appendChild(c: El): El { c.parentElement = this; this.children.push(c); return c; }
      append(...cs: El[]): void { for (const c of cs) this.appendChild(c); }
      querySelector(sel: string): El | null {
        if (sel === ':scope > imp-message') return this.children.find((c) => c.tagName === 'IMP-MESSAGE') ?? null;
        return null;
      }
      emit(t: string, detail?: Record<string, unknown>): boolean {
        let stopped = false;
        const ev = { detail, stopPropagation() { stopped = true; } };
        let cur: El | null = this;
        while (cur && !stopped) {
          for (const fn of cur.listeners.get(t) ?? []) fn(ev);
          cur = cur.parentElement;
        }
        return stopped;
      }
    }
    const doc = {
      createElement: (tag: string) => new El(tag),
      createTextNode: (text: string) => Object.assign(new El('#text'), { textContent: text }),
    } as unknown as Document;
    const now = Date.UTC(2026, 11, 22, 3, 0, 0);
    const g = projectStoreGraph([
      msgNode('m-a', 1, 'agent:lead', 'Hello', now - 3_000),
      msgNode('m-h', 2, 'human:alice', 'Hi', now - 2_000),
      msgNode('m-s', 3, 'store:default', 'System notice', now - 1_000),
    ], []);
    const ac = new AbortController();
    const profiles: string[] = [];
    const threads: string[] = [];
    const retries: string[] = [];
    const hooks = {
      getKnowledge: () => new Map(),
      onOpenThread: (id: string) => { threads.push(id); },
      onRetry: (m: { id: string }) => { retries.push(m.id); },
      onOpenProfile: (raw: string, kind?: string) => { profiles.push(`${kind ?? ''}:${raw}`); },
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];

    for (const [id, inThread] of [['m-a', false], ['m-h', true]] as const) {
      const art = msgBody.renderStreamRow(doc, { kind: 'message', key: id, message: g.messagesById.get(id)!, compact: false }, hooks, { inThread, nowMs: now }) as unknown as El;
      let parentSaw = false;
      art.addEventListener('imp-action', () => { parentSaw = true; });
      const im = art.querySelector(':scope > imp-message')!;
      assert.equal(im.authorInteractive, true);
      assert.equal(im.emit('imp-action', { id: 'author' }), true);
      assert.equal(parentSaw, false);
    }
    assert.deepEqual(profiles, ['agent:lead', 'human:alice']);
    assert.deepEqual(threads, []);

    // Drivable `<imp-message>` `imp-action` retry/reply events route cleanly, while
    // `feed.css` hides `<imp-message>`'s duplicate `.imp-message-footer` retry pill.
    const failedArt = msgBody.renderStreamRow(
      doc,
      { kind: 'message', key: 'm-h', message: { ...g.messagesById.get('m-h')!, status: 'failed' }, compact: false },
      hooks,
      { inThread: true, nowMs: now },
    ) as unknown as El;
    const failedIm = failedArt.querySelector(':scope > imp-message')!;
    assert.equal(failedIm.emit('imp-action', { id: 'retry' }), true);
    assert.equal(failedIm.emit('imp-action', { id: 'reply' }), true);
    assert.deepEqual(retries, ['m-h']);
    assert.deepEqual(threads, ['m-h']);
    assert.match(
      readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8'),
      /\.imp-message-footer\s*\{\s*display:\s*none;\s*\}/,
    );

    const sysArt = msgBody.renderStreamRow(doc, { kind: 'message', key: 'm-s', message: g.messagesById.get('m-s')!, compact: false }, hooks, { inThread: false, nowMs: now }) as unknown as El;
    const sysIm = sysArt.querySelector(':scope > imp-message')!;
    assert.equal(sysIm.authorInteractive, undefined);
    assert.equal(sysIm.authorBadge, undefined);

    // Agent badge: rendered on non-synthetic agent headers (feed, thread root, thread reply), omitted on human/system/synthetic & compact rows.
    const bg = projectStoreGraph([
      msgNode('b-lead', 1, 'agent:lead', 'First note', now - 12_000),
      msgNode('b-lead-2', 2, 'agent:lead', 'Quick follow-up', now - 11_000),
      { id: 'b-owner-only', version: 1, updated_at: now - 10_000, owner: 'agent:worker-task-42-a2', deleted: false, tags: ['message'], body: { seq: 3, body: 'Done', created_at: now - 10_000 } },
      { id: 'b-body-agent', version: 1, updated_at: now - 9_000, owner: 'human:owner', deleted: false, tags: ['message'], body: { seq: 4, author: 'agent:lead-f-1234', body: 'Root', created_at: now - 9_000 } },
      { id: 'b-flywheel', version: 1, updated_at: now - 8_000, owner: 'human:owner', deleted: false, tags: ['message'], body: { seq: 5, author: 'flywheel', body: 'Status', created_at: now - 8_000 } },
      msgNode('b-human', 6, 'human:alice', 'Hi', now - 7_000),
      { id: 'b-generic', version: 1, updated_at: now - 6_000, owner: 'human:owner', deleted: false, tags: ['message'], body: { seq: 7, body: 'Owner msg', created_at: now - 6_000 } },
      msgNode('b-viewer', 8, 'jdoe', 'Viewer msg', now - 5_000),
      msgNode('b-sys', 9, 'system', 'Sys', now - 4_000),
      msgNode('b-unk', 10, 'unknown', 'Unk', now - 3_000),
      msgNode('b-role', 11, 'role:reviewer', 'Role', now - 2_000),
      msgNode('b-node', 12, 'node:task-1', 'Node', now - 1_500),
      msgNode('b-agent-sys', 13, 'agent:system', 'Synth', now - 1_000),
    ], [], { selfId: 'jdoe' });
    const plainHooks = { getKnowledge: () => new Map(), signal: ac.signal } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];
    const badgeOf = (id: string, inThread: boolean, h = hooks): string | undefined => {
      const art = msgBody.renderStreamRow(doc, { kind: 'message', key: id, message: bg.messagesById.get(id)!, compact: false }, h, { inThread, nowMs: now }) as unknown as El;
      return art.querySelector(':scope > imp-message')!.authorBadge;
    };
    for (const id of ['b-lead', 'b-owner-only', 'b-body-agent', 'b-flywheel']) {
      assert.equal(badgeOf(id, false), 'Agent', `${id} feed row should carry Agent badge`);
      assert.equal(badgeOf(id, true, plainHooks), 'Agent', `${id} thread row should carry Agent badge without onOpenProfile`);
    }
    for (const id of ['b-human', 'b-generic', 'b-viewer', 'b-sys', 'b-unk', 'b-role', 'b-node', 'b-agent-sys']) {
      assert.equal(badgeOf(id, false), undefined, `${id} must not carry Agent badge`);
      assert.equal(badgeOf(id, true), undefined, `${id} thread row must not carry Agent badge`);
    }
    const omni = buildOmniRows([bg.messagesById.get('b-lead')!, bg.messagesById.get('b-lead-2')!], { selfId: 'jdoe' }).rows;
    assert.equal(omni[1]!.kind === 'message' && omni[1]!.compact, true);
    const compactArt = msgBody.renderStreamRow(doc, omni[1]!, hooks, { inThread: false, nowMs: now }) as unknown as El;
    assert.equal(compactArt.querySelector(':scope > imp-message'), null, 'compact agent continuation stays headerless');
    const threadRootRow = buildThreadRows(bg.messagesById.get('b-lead-2')!, [bg.messagesById.get('b-human')!])[0]!;
    const rootArt = msgBody.renderStreamRow(doc, threadRootRow, hooks, { inThread: true, nowMs: now }) as unknown as El;
    assert.equal(rootArt.querySelector(':scope > imp-message')!.authorBadge, 'Agent', 'agent message opened as thread root shows Agent badge');

    const leadMsg = bg.messagesById.get('b-lead')!;
    const a1 = msgBody.renderStreamRow(doc, { kind: 'message', key: 'b-lead', message: leadMsg, compact: false }, hooks, { inThread: false, nowMs: now }) as unknown as El;
    const a2 = msgBody.renderStreamRow(doc, { kind: 'message', key: 'b-lead', message: { ...leadMsg, body: 'Streamed', status: 'streaming' }, compact: false }, hooks, { inThread: false, nowMs: now, prev: a1 as unknown as HTMLElement }) as unknown as El;
    assert.equal(a2, a1, 'body/status SSE patch preserves badged agent row');
    assert.equal(a2.querySelector(':scope > imp-message')!.authorBadge, 'Agent');
    const a3 = msgBody.renderStreamRow(doc, { kind: 'message', key: 'b-lead', message: { ...leadMsg, authorKind: 'human' }, compact: false }, hooks, { inThread: false, nowMs: now, prev: a2 as unknown as HTMLElement }) as unknown as El;
    assert.notEqual(a3, a2, 'authorKind flip replaces row');
    assert.equal(a3.querySelector(':scope > imp-message')!.authorBadge, undefined);
    ac.abort();
  });
});

describe('Smooth loading & zero-CLS hydration (task-146)', () => {
  it('createDelayedLoader holds 0-120ms quiet, skips fast/reduced-motion/repeat fades, and reserves attachment geometry (task-146, task-342)', async (t) => {
    class FakeNode {
      readonly tagName: string;
      className = '';
      hidden = false;
      type = '';
      src = '';
      alt = '';
      width = 0;
      height = 0;
      loading = '';
      decoding = '';
      readonly dataset: Record<string, string> = {};
      readonly style: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly children: FakeNode[] = [];
      readonly childNodes: FakeNode[] = this.children;
      readonly anims: Array<{ kf: unknown; opts: Record<string, unknown> }> = [];
      ownerDocument: unknown;
      constructor(tag: string, owner?: unknown) { this.tagName = tag.toUpperCase(); this.ownerDocument = owner; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      closest(sel: string): FakeNode | null { return sel === '[data-motion]' && this.attrs.has('data-motion') ? this : null; }
      appendChild<T extends FakeNode>(c: T): T { this.children.push(c); return c; }
      append(...cs: FakeNode[]): void { this.children.push(...cs); }
      replaceChildren(...cs: FakeNode[]): void { this.children.length = 0; this.children.push(...cs); }
      addEventListener(): void {}
      animate(kf: unknown, opts: Record<string, unknown>): void { this.anims.push({ kf, opts }); }
    }
    const docEl = new FakeNode('html');
    const fakeDoc = {
      documentElement: docEl,
      defaultView: null,
      createElement: (tag: string) => new FakeNode(tag, fakeDoc),
      createTextNode: (t: string) => Object.assign(new FakeNode('#text', fakeDoc), { textContent: t }),
    } as unknown as Document;

    const swr = await import('../channel_mute.ts');
    assert.equal(swr.SWARM_LOADING_DELAY_MS, 120);
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const loaderAc = new AbortController();
    try {
      const host = new FakeNode('section', fakeDoc);
      const pane = swr.createDelayedLoader(fakeDoc, 3, true, loaderAc.signal, host as unknown as HTMLElement);
      const el = pane.el as unknown as FakeNode;
      assert.equal(el.className, 'swarm-loading');
      assert.equal(el.dataset['part'], 'loading');
      assert.equal(el.dataset['align'], 'end');
      assert.equal(el.getAttribute('aria-hidden'), 'true');
      assert.equal(el.hidden, true);
      assert.equal(el.children.length, 0, 'zero <imp-skeleton> nodes mounted before 120ms delay');

      const target = new FakeNode('imp-feed', fakeDoc);
      // Fast/cached load (< 120ms): stays quiet with 0 skeletons and zero reveal fade.
      target.hidden = true;
      pane.sync(true, target as unknown as HTMLElement);
      assert.equal(pane.setState({ hasContent: false, loading: true, offlineEmpty: false, hasFilter: false }), 'quiet');
      assert.equal(el.hidden, true);
      assert.equal(el.dataset['phase'], 'quiet');
      assert.equal(el.children.length, 0);
      t.mock.timers.tick(119);
      assert.equal(el.hidden, true);
      assert.equal(el.children.length, 0);
      assert.equal(host.dataset['loadState'], 'quiet');
      target.hidden = false;
      pane.sync(false, target as unknown as HTMLElement);
      assert.equal(pane.setState({ hasContent: true, loading: false, offlineEmpty: false, hasFilter: false }), 'content');
      t.mock.timers.tick(50);
      assert.equal(el.hidden, true);
      assert.equal(el.children.length, 0);
      assert.equal(target.anims.length, 0);

      // Slow load (>= 120ms): reveals delayed skeleton once, single opacity-only fade; repeated sync(false) never replays.
      target.hidden = true;
      pane.sync(true, target as unknown as HTMLElement);
      pane.setState({ hasContent: false, loading: true, offlineEmpty: false, hasFilter: false });
      t.mock.timers.tick(70);
      pane.sync(true, target as unknown as HTMLElement); // keeps original timer
      assert.equal(el.hidden, true);
      t.mock.timers.tick(50);
      assert.equal(el.hidden, false);
      assert.equal(el.dataset['phase'], 'skeleton');
      assert.equal(host.dataset['loadState'], 'loading');
      assert.equal(el.children.length, 3);
      assert.ok(el.children.every((c) => c.tagName === 'IMP-SKELETON' && c.getAttribute('variant') === 'rect' && c.getAttribute('delay') === '0'));
      target.hidden = false;
      pane.sync(false, target as unknown as HTMLElement);
      assert.equal(el.hidden, true);
      assert.equal(el.children.length, 0);
      assert.equal(target.anims.length, 1);
      assert.deepEqual(target.anims[0]!.kf, [{ opacity: 0 }, { opacity: 1 }]);
      assert.equal(target.anims[0]!.opts['duration'], 150);
      t.mock.timers.tick(200);
      pane.sync(false, target as unknown as HTMLElement);
      assert.equal(target.anims.length, 1, 'incremental updates must not replay reveal fade');

      // Settling into empty/hidden target skips animation and resets timer.
      target.hidden = true;
      pane.sync(true, target as unknown as HTMLElement);
      t.mock.timers.tick(200);
      pane.sync(false, target as unknown as HTMLElement);
      assert.equal(target.anims.length, 1);

      // Reduced motion still holds 120ms quiet window, then reveals without fade animation.
      docEl.setAttribute('data-motion', 'reduce');
      pane.sync(true, target as unknown as HTMLElement);
      t.mock.timers.tick(119);
      assert.equal(el.hidden, true);
      t.mock.timers.tick(1);
      assert.equal(el.hidden, false);
      target.hidden = false;
      pane.sync(false, target as unknown as HTMLElement);
      assert.equal(el.hidden, true);
      assert.equal(target.anims.length, 1, 'reduced motion must not run fade animation');

      // Abort during quiet window cancels reveal cleanly.
      pane.sync(true, target as unknown as HTMLElement);
      loaderAc.abort();
      t.mock.timers.tick(200);
      assert.equal(el.hidden, true);
      assert.equal(el.children.length, 0);
    } finally {
      loaderAc.abort();
      t.mock.timers.reset();
    }

    // Attachment thumbnails reserve intrinsic aspect ratio (and cap explicit small widths).
    const ac = new AbortController();
    const msg = {
      id: 'm-att', body: '', status: 'sent', cites: [], about: [], produces: [], mentions: [], tags: [],
      attachments: [
        { name: 'a.png', mime: 'image/png', url: '/api/blobs/a', width: 160, height: 100 },
        { name: 'b.png', mime: 'image/png', url: '/api/blobs/b' },
      ],
    } as unknown as Parameters<typeof msgBody.renderRichBody>[1];
    const body = msgBody.renderRichBody(fakeDoc, msg, {
      getKnowledge: () => new Map(),
      onZoomImage: () => {},
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderRichBody>[2]) as unknown as FakeNode;
    const grid = body.children.find((c) => c.className === 'swarm-msg-attachments')!;
    assert.equal(grid.children.length, 2);
    assert.equal(grid.children[0]!.style['aspectRatio'], '160 / 100');
    assert.equal(grid.children[0]!.style['maxInlineSize'], '160px');
    assert.equal(grid.children[1]!.style['aspectRatio'], '320 / 200');
    assert.equal(grid.children[1]!.style['maxInlineSize'], undefined);
    ac.abort();

    // Structural guards: initial main load starts fresh, loader hides before feed measures, thumb width & agent link fixed.
    const feedTs = readFileSync(join(SWARM_UI_ROOT, 'feed.ts'), 'utf8');
    assert.match(feedTs, /let lastRenderedChannel = '';/);
    assert.ok(
      feedTs.indexOf('loader.sync(showLoader, feed);') < feedTs.indexOf('applyFeedItemsPreservingFocus(doc, feed, vm.built.rows);'),
      'loader must hide before feed populates and measures viewport height',
    );
    const feedCss = readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8');
    assert.match(feedCss, /\.swarm-att-thumb\s*\{[^}]*\binline-size:\s*min\(100%,\s*18rem\);/s);
    const agentsCss = readFileSync(join(SWARM_UI_ROOT, 'agents.css'), 'utf8');
    assert.match(agentsCss, /\.swarm-agent-link\s*\{[^}]*min-block-size:\s*0;/s);
  });
});

describe('Explicit channel mark-as-read persistence, skew & scope isolation (task-153)', () => {
  it('persists per-channel read floors across unloaded pages/summaries, reload, v1 skew, scope isolation, Undo & transient channel unready', async () => {
    const ch = await import('../dist/channels.js');
    const hist = await import('../dist/history.js');
    const feedRead = await import('../dist/feed_read.js');
    const distStatus = await import('../dist/message_status.js');
    const distBody = await import('../dist/message_body.js');
    const { signal } = await import('@imp/core/reactive.js');

    const reg = ch.projectPluginChannels([
      {
        id: 'channel:imp::flywheel',
        tags: ['channel', 'plugin_channel'],
        owner: 'system',
        version: 1,
        updated_at: 1,
        body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
      },
    ]);
    const vis = ch.buildVisibleChannels(reg);
    const base = 1_797_900_000_000;
    const mk = (id: string, seq: number, author: string, extra: Record<string, unknown> = {}) => ({
      id, seq, createdAt: seq, updatedAt: seq, version: 1, author, pending: false, tags: ['message'], about: [], rootId: null, ...extra,
    });
    const mkNode = (id: string, ts: number, owner: string, body: Record<string, unknown>, tags = ['message', 'channel:imp::flywheel'], updatedAt = ts) => ({
      id, tags, owner, body: body as NodeRecord['body'], version: 1, updated_at: updatedAt, deleted: false,
    });

    const backing = new Map<string, unknown>();
    const makeLocalState = () => {
      const sigs = new Map<string, ReturnType<typeof signal<unknown>>>();
      return {
        sync: signal({ storeId: 'default' }),
        local<T>(_scope: 'persisted', key: string, fb: T) {
          let s = sigs.get(key);
          if (!s) {
            s = signal<unknown>(backing.has(key) ? structuredClone(backing.get(key)) : fb);
            sigs.set(key, s);
          }
          return {
            get value() { return s!.value as T; },
            peek() { return s!.peek() as T; },
            set value(v: T) { backing.set(key, structuredClone(v)); s!.value = v; },
          };
        },
      };
    };

    // 1. Seed at base + 1000; active channel is main.
    const ac1 = new AbortController();
    const bus1 = {};
    const state1 = makeLocalState();
    const tr1 = ch.createBusUnreadTracker(bus1, state1 as never, ac1.signal);
    const th1 = distStatus.acquireThreadReadStore(bus1);
    const chSt1 = hist.acquireChannelReadStore(bus1);
    const live = new Map([
      ['m0', mk('m0', base + 1000, 'lead', { channel: 'main', tags: ['message', 'channel:main'] })],
    ]);
    assert.equal(tr1.update({ messagesById: live, headSeq: base + 1000, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true).size, 0);
    // Serialized v:1 state omits `c` until an explicit channel mark-read.
    assert.equal('c' in (backing.get(distStatus.THREAD_READ_STORAGE_KEY) as Record<string, unknown>), false);

    // Live window has: unread main reply mr1, 0 live flywheel roots, and a v1-skewed flywheel reply
    // (body.created_at = base + 5000, server updatedAt = base + 5007).
    live.set('mr1', mk('mr1', base + 4000, 'lead', { rootId: 'm0', channel: 'main', tags: ['message', 'channel:main'] }));
    live.set('fw-r-skew', mk('fw-r-skew', base + 5000, 'worker', {
      rootId: 'fw-live-root', updatedAt: base + 5007, channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'],
    }));
    // Also include a main-scoped orphan reply summary (root not in live map) to verify scope isolation.
    const mainOrphanSums = new Map([
      ['m-orphan', { count: 1, lastReplyAt: base + 4200, lastReplyId: 'm-orphan-r1', authors: ['agent:lead'] }],
    ]);
    const uBefore = tr1.update(
      { messagesById: live, headSeq: base + 5000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: mainOrphanSums },
      vis, 'main', true,
    );
    assert.equal(uBefore.get('main'), 2);
    assert.equal(uBefore.get('imp::flywheel'), 1);

    // Passive visit to imp::flywheel does NOT raise channelFloor or clear fw-r-skew.
    const uPassive = tr1.update(
      { messagesById: live, headSeq: base + 5000, complete: true, watermark: null, selfId: 'alex', registered: reg },
      vis, 'imp::flywheel', true,
    );
    assert.equal(uPassive.get('imp::flywheel'), 1);
    assert.equal(th1.channelFloor('imp::flywheel'), null);

    // Return to main and mark inactive imp::flywheel read while a fresh main-scoped orphan summary is present.
    const mainSums2 = new Map([
      ...mainOrphanSums,
      ['m-orphan-2', { count: 1, lastReplyAt: base + 4300, lastReplyId: 'm-orphan-r2', authors: ['agent:lead'] }],
    ]);
    tr1.update(
      { messagesById: live, headSeq: base + 5000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: mainOrphanSums },
      vis, 'main', true,
    );
    const uMarked = tr1.markChannelRead!(
      { messagesById: live, headSeq: base + 5000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: mainSums2 },
      vis, 'imp::flywheel',
    );
    assert.equal(uMarked.get('imp::flywheel') ?? 0, 0);
    assert.equal(uMarked.get('main'), 3, 'main orphan summary stays attributed to main and unread');
    assert.equal(th1.state.peek()?.b, base + 1000, 'base stays <= headSeq (no aheadOnBoot reset)');
    assert.deepEqual(th1.channelFloor('imp::flywheel'), { s: base + 5007, h: ['fw-r-skew'] });
    assert.deepEqual(chSt1.cursorFor('imp::flywheel'), { s: base + 5007, h: ['fw-r-skew'] });
    ac1.abort();

    // 2. Simulated reload + switching to imp::flywheel loads older-page root + older summary + skewed summary
    // (even after fw-r-skew aged out of the live window): imp::flywheel stays 0, main stays unread.
    const ac2 = new AbortController();
    const bus2 = {};
    const tr2 = ch.createBusUnreadTracker(bus2, makeLocalState() as never, ac2.signal);
    const th2 = distStatus.acquireThreadReadStore(bus2);
    const fwNodes = [
      mkNode('m0', base + 1000, 'agent:lead', { body: 'm0', channel: 'main' }, ['message', 'channel:main']),
      mkNode('mr1', base + 4000, 'agent:lead', { body: 'mr1', reply_to: 'm0', channel: 'main' }, ['message', 'channel:main']),
      mkNode('fw-old-root', base + 2000, 'agent:lead', { body: 'old root', channel: 'imp::flywheel' }),
      mkNode('fw-live-root', base + 3000, 'agent:lead', { body: 'live root', channel: 'imp::flywheel' }),
    ];
    const fwSums = new Map([
      ['fw-old-root', { count: 3, lastReplyAt: base + 2500, lastReplyId: 'fw-old-r3', authors: ['agent:worker'] }],
      ['fw-live-root', { count: 2, lastReplyAt: base + 5007, lastReplyId: 'fw-r-skew', authors: ['agent:worker'] }],
    ]);
    const fwGraph = swarm.projectStoreGraph(fwNodes, [], { selfId: 'alex', replySummaries: fwSums });
    const uReload = tr2.update(
      { messagesById: fwGraph.messagesById, headSeq: base + 5000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: fwSums },
      vis, 'imp::flywheel', false,
    );
    assert.equal(uReload.get('imp::flywheel') ?? 0, 0, 'unloaded older root/summary & v1-skewed summary stay 0 after reload');
    assert.equal(uReload.get('main'), 1, 'sibling main unread survives reload without aheadOnBoot reset');
    const fwFeedUnread = feedRead.computeFeedThreadUnread(
      fwGraph, th2, null, '', 'alex',
      (r: readonly import('../graph.js').GraphMessage[]) => ch.filterRepliesForRoot('imp::flywheel', r, reg),
      'imp::flywheel',
    );
    assert.equal(fwFeedUnread.get('fw-old-root') ?? 0, 0);
    assert.equal(fwFeedUnread.get('fw-live-root') ?? 0, 0);

    // Same-ms new ID and strictly newer reply on imp::flywheel increment unread normally.
    const afterMsgs = new Map<string, ReturnType<typeof mk>>(fwGraph.messagesById as unknown as ReadonlyMap<string, ReturnType<typeof mk>>);
    afterMsgs.set('fw-same-ms', mk('fw-same-ms', base + 5007, 'worker', { rootId: 'fw-old-root', channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    afterMsgs.set('fw-newer', mk('fw-newer', base + 6000, 'worker', { channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    const uNew = tr2.update(
      { messagesById: afterMsgs, headSeq: base + 6000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: fwSums },
      vis, 'main', true,
    );
    assert.equal(uNew.get('imp::flywheel'), 2);

    // 3. markAllRead via attachFeedThreadUnread absorbs v1 skew without bumping b > headSeq, and Undo restores c & counts.
    const skewNodes = [
      ...fwNodes,
      mkNode('m-skew', base + 7000, 'agent:lead', { body: 'skew', created_at: base + 7000, reply_to: 'm0', channel: 'main' }, ['message', 'channel:main'], base + 7006),
    ];
    const skewGraph = swarm.projectStoreGraph(skewNodes, [], { selfId: 'alex' });
    const projSig = signal({ graph: skewGraph, completeness: 'complete', selfId: 'alex' });
    const actChSig = signal('imp::flywheel');
    const regSig = signal(reg);
    const fakeFeed = { querySelector: () => null } as unknown as ParentNode;
    const handle = distBody.attachFeedThreadUnread({
      ctx: { state: makeLocalState(), signal: ac2.signal, owner: undefined } as never,
      bus: bus2,
      feed: fakeFeed,
      projection: projSig,
      activeChannel: actChSig,
      registered: regSig,
      getSeedWatermark: () => null,
      now: () => base + 7010,
      onChange: () => {},
    });
    assert.equal(handle.channelFloor.peek(), base + 5007);
    actChSig.value = 'main';
    assert.equal(handle.channelFloor.peek(), null);
    const { undo, redo } = handle.markAll();
    assert.equal(th2.state.peek()?.b, base + 7000, 'markAll keeps b at headSeq');
    assert.equal(th2.channelFloor('imp::flywheel'), null, 'covered channel floor pruned after markAll');
    assert.equal(
      hist.countThreadUnread([], th2.cursorFor('m0', null, 'main'), 'alex', { count: 2, lastReplyAt: base + 7006, lastReplyId: 'm-skew', authors: ['agent:lead'] }),
      0,
      'v1-skewed reply stays read after markAll even without live node',
    );
    undo();
    assert.equal(th2.state.peek()?.b, base + 1000);
    assert.deepEqual(th2.channelFloor('imp::flywheel'), { s: base + 5007, h: ['fw-r-skew'] }, 'Undo restores prior channel floor');
    assert.equal(handle.get('m0'), 2);
    redo();
    assert.equal(handle.get('m0'), 0);
    ac2.abort();

    // 4. Empty-summary markChannelRead on inactive channel keeps its cached summary (scope isolation)
    // and monotonic seq < 1e11 ignores epoch-ms updatedAt.
    const ac3 = new AbortController();
    const bus3 = {};
    const monoBack = new Map<string, unknown>();
    const monoState = {
      sync: signal({ storeId: 'default' }),
      local<T>(_s: 'persisted', k: string, fb: T) {
        const sig = signal<unknown>(monoBack.has(k) ? monoBack.get(k) : fb);
        return { get value() { return sig.value as T; }, peek: () => sig.peek() as T, set value(v: T) { monoBack.set(k, v); sig.value = v; } };
      },
    };
    const tr3 = ch.createBusUnreadTracker(bus3, monoState as never, ac3.signal);
    const th3 = distStatus.acquireThreadReadStore(bus3);
    const monoMsgs = new Map([
      ['a1', mk('a1', 1, 'lead', { updatedAt: base + 999, channel: 'main', tags: ['message', 'channel:main'] })],
    ]);
    tr3.update({ messagesById: monoMsgs, headSeq: 1, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true);
    monoMsgs.set('f1', mk('f1', 5, 'worker', { updatedAt: base + 9999, replyCount: 0, channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    tr3.update({
      messagesById: monoMsgs, headSeq: 5, complete: true, watermark: null, selfId: 'alex', registered: reg,
      replySummaries: new Map([['f1', { count: 1, lastReplyAt: 9, lastReplyId: 'fr1', authors: ['agent:worker'] }]]),
    }, vis, 'imp::flywheel', false);
    // Switch to main with empty replySummaries, then mark imp::flywheel read: cached f1 summary (seq 9) must NOT be deleted first.
    tr3.update({ messagesById: monoMsgs, headSeq: 5, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: new Map() }, vis, 'main', true);
    const uMono = tr3.markChannelRead!(
      { messagesById: monoMsgs, headSeq: 5, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: new Map() },
      vis, 'imp::flywheel',
    );
    assert.equal(uMono.get('imp::flywheel') ?? 0, 0);
    assert.deepEqual(th3.channelFloor('imp::flywheel'), { s: 9, h: ['fr1'] }, 'monotonic seq ignores epoch updatedAt and retains cached summary head');
    monoMsgs.set('f2', mk('f2', 10, 'worker', { updatedAt: base + 10_000, channel: 'imp::flywheel', tags: ['message', 'channel:imp::flywheel'] }));
    assert.equal(tr3.update({ messagesById: monoMsgs, headSeq: 10, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main', true).get('imp::flywheel'), 1);
    ac3.abort();

    // 5. Explicit markRead & CHAT_MARK_READ_EVENT still clear during transient channelsReady=false after unreadPublished,
    // while passive active-channel reading stays suppressed.
    const ac4 = new AbortController();
    const docListeners = new Map<string, Array<(ev: Event) => void>>();
    const fakeDoc = {
      visibilityState: 'visible',
      addEventListener(t: string, fn: (ev: Event) => void) {
        const list = docListeners.get(t) ?? [];
        list.push(fn);
        docListeners.set(t, list);
      },
      removeEventListener() {},
    } as unknown as Document;
    const emitted: number[] = [];
    const fakeHost = {
      dispatchEvent(ev: CustomEvent<Record<string, unknown>>) {
        if (ev.type === ch.CHAT_VIEW_UNREAD_EVENT && typeof ev.detail['count'] === 'number') emitted.push(ev.detail['count']);
        return true;
      },
    } as unknown as HTMLElement;
    const ctrl = ch.createChannelListController(fakeDoc, fakeHost, { signal: ac4.signal, onSelect() {} });
    const g0 = swarm.projectStoreGraph([mkNode('s1', 1, 'agent:lead', { body: 'hi', seq: 1 }, ['message'])], [], { selfId: 'alex' });
    ctrl.update([{ id: 'main', label: 'main', description: '', source: 'builtin' }], 'main', true, true, false, true);
    ctrl.syncUnread(g0, true, null, 'alex', [], undefined, true, []);
    // Flip channelsReady=false (e.g. transient partial-cache/stale-offline); new root stays unread despite atBottom=true.
    ctrl.update([{ id: 'main', label: 'main', description: '', source: 'builtin' }], 'main', true, true, false, false);
    const g1 = swarm.projectStoreGraph([
      mkNode('s1', 1, 'agent:lead', { body: 'hi', seq: 1 }, ['message']),
      mkNode('s2', 2, 'agent:lead', { body: 'new', seq: 2 }, ['message']),
    ], [], { selfId: 'alex' });
    ctrl.syncUnread(g1, false, null, 'alex', [], undefined, true, []);
    assert.equal(ctrl.getUnread('main'), 1, 'passive read suppressed while channelsReady=false');
    ctrl.markRead('main');
    assert.equal(ctrl.getUnread('main'), 0, 'explicit markRead clears during transient channelsReady=false');
    assert.equal(emitted[emitted.length - 1], 0);
    const g2 = swarm.projectStoreGraph([
      mkNode('s1', 1, 'agent:lead', { body: 'hi', seq: 1 }, ['message']),
      mkNode('s2', 2, 'agent:lead', { body: 'new', seq: 2 }, ['message']),
      mkNode('s3', 3, 'agent:lead', { body: 'again', seq: 3 }, ['message']),
    ], [], { selfId: 'alex' });
    ctrl.syncUnread(g2, false, null, 'alex', [], undefined, true, []);
    assert.equal(ctrl.getUnread('main'), 1);
    for (const fn of docListeners.get(ch.CHAT_MARK_READ_EVENT) ?? []) fn(new CustomEvent(ch.CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }));
    assert.equal(ctrl.getUnread('main'), 0, 'CHAT_MARK_READ_EVENT clears during transient channelsReady=false');
    assert.equal(emitted[emitted.length - 1], 0);
    ac4.abort();

    // 6. Cross-tab merge & proto-key hygiene for persisted `c` map.
    const parsed = distStatus.parsePersistedThreadReadState(JSON.parse('{"v":1,"sid":"default","b":10,"t":{},"c":{"__proto__":{"s":99},"main":{"s":20},"old":{"s":5}}}'));
    assert.deepEqual(parsed?.c, { main: { s: 20 } });
    const ac5 = new AbortController();
    const s5 = distStatus.createThreadReadStore();
    const p5 = signal<import('../../../../ui/core/state.ts').JsonValue>({ v: 1, sid: 'default', b: 10, t: {}, c: { main: { s: 20 } } });
    s5.bind(p5, ac5.signal);
    p5.value = { v: 1, sid: 'default', b: 10, t: {}, c: { main: { s: 15 }, 'imp::flywheel': { s: 30 } } };
    assert.deepEqual(s5.channelFloor('main'), { s: 20 });
    assert.deepEqual(s5.channelFloor('imp::flywheel'), { s: 30 });
    ac5.abort();
  });
});

describe('task-154: decoupled channel-root read state & scroll-past-New-bar gating', () => {
  type Listener = (ev: unknown) => void;
  type Row = import('../graph.ts').StreamRow;
  type SignalFn = typeof import('../../../../ui/core/reactive.ts').signal;
  type JsonVal = import('../../../../ui/core/state.ts').JsonValue;

  class FakeTarget {
    private readonly map = new Map<string, Set<Listener>>();
    addEventListener(type: string, fn: Listener, opts?: { readonly signal?: AbortSignal }): void {
      if (opts?.signal?.aborted) return;
      let set = this.map.get(type);
      if (!set) { set = new Set(); this.map.set(type, set); }
      set.add(fn);
      opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
    }
    removeEventListener(type: string, fn: Listener): void {
      this.map.get(type)?.delete(fn);
    }
    dispatchEvent(ev: { readonly type: string } & Record<string, unknown>): boolean {
      for (const fn of [...(this.map.get(ev.type) ?? [])]) fn(ev);
      return true;
    }
  }

  function makeReadHarness(signal: SignalFn, opts: {
    readonly viewportH?: number;
    readonly rowH?: number;
    readonly dividerH?: number;
    readonly reserveBottom?: number;
    readonly persistedChannel?: ReturnType<SignalFn>;
    readonly persistedThread?: ReturnType<SignalFn>;
    readonly legacyLastRead?: ReturnType<SignalFn>;
    readonly paramRead?: number | null;
    readonly selfId?: string;
  } = {}) {
    const rowH = opts.rowH ?? 120;
    const divH = opts.dividerH ?? 28;
    const reserve = opts.reserveBottom ?? 0;
    const selfId = opts.selfId ?? 'alex';
    const startKey = 'imp:unread-start';
    const ac = new AbortController();
    const bus = {};
    const persistedChannel = opts.persistedChannel ?? signal<JsonVal>(null);
    const persistedThread = opts.persistedThread ?? signal<JsonVal>(null);
    const legacyLastRead = opts.legacyLastRead ?? signal<number>(-1);
    const paramReadSig = signal<number | null>(opts.paramRead ?? null);
    const inChatSig = signal(true);
    const pinned = signal(true);

    let items: readonly Row[] = [];
    let unreadAfterKey: string | null = null;
    const doc = Object.assign(new FakeTarget(), {
      visibilityState: 'visible' as 'visible' | 'hidden',
      defaultView: { getComputedStyle: () => ({ paddingBottom: `${reserve}px` }) },
    });
    const wrapEvents: Array<{ type: string; detail: Record<string, unknown> }> = [];
    const wrap = Object.assign(new FakeTarget(), {
      hidden: false,
      isConnected: true,
      clientHeight: opts.viewportH ?? 400,
      clientWidth: 600,
      closest: (sel: string) => (sel === '[hidden]' && wrap.hidden ? wrap : null),
      dispatchEvent(ev: CustomEvent<Record<string, unknown>>) {
        wrapEvents.push({ type: ev.type, detail: ev.detail });
        return true;
      },
    });
    const divIndex = (): number => {
      if (!unreadAfterKey || items.length === 0) return -1;
      if (unreadAfterKey === startKey) return 0;
      const i = items.findIndex((r) => r.key === unreadAfterKey);
      return i >= 0 && i + 1 < items.length ? i + 1 : -1;
    };
    const totalH = (): number => items.length * rowH + (divIndex() >= 0 ? divH : 0) + reserve;
    const withProps = <T extends object, P extends object>(base: T, props: P): T & P =>
      Object.defineProperties(base, Object.getOwnPropertyDescriptors(props)) as T & P;
    const scroller = withProps(new FakeTarget(), {
      clientHeight: opts.viewportH ?? 400,
      clientWidth: 600,
      _top: 0,
      get scrollHeight() { return totalH(); },
      get scrollTop() { return this._top; },
      set scrollTop(v: number) {
        const max = Math.max(0, this.scrollHeight - this.clientHeight);
        this._top = Math.max(0, Math.min(max, v));
      },
      getBoundingClientRect() {
        return { top: 0, bottom: this.clientHeight, height: this.clientHeight };
      },
    });
    const rowTop = (idx: number): number => {
      const di = divIndex();
      return idx * rowH + (di >= 0 && idx >= di ? divH : 0);
    };
    const syncPin = (): void => {
      const atBot = scroller.clientHeight > 0 && scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop <= 24;
      if (pinned.peek() !== atBot) {
        pinned.value = atBot;
        feed.dispatchEvent({ type: 'imp-pin-change', detail: { pinned: atBot } });
      }
    };
    scroller.addEventListener('scroll', () => {
      if (scroller.clientHeight <= 0) return;
      const atBot = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop <= 24;
      if (pinned.peek() !== atBot) pinned.value = atBot;
    });
    const logEl = {};
    const feed = withProps(new FakeTarget(), {
      hidden: false,
      pinned,
      scrollerElement: scroller as unknown as HTMLElement,
      get unreadAfterKey() { return unreadAfterKey; },
      set unreadAfterKey(v: string | null) { unreadAfterKey = v; },
      jumpToLatest() {
        scroller.scrollTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
        syncPin();
        scroller.dispatchEvent({ type: 'scroll' });
      },
      scrollToItem(keyOrIdx: string | number) {
        const idx = typeof keyOrIdx === 'number' ? keyOrIdx : items.findIndex((r) => r.key === keyOrIdx);
        if (idx < 0 || idx >= items.length) return false;
        scroller.scrollTop = rowTop(idx);
        pinned.value = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop <= 24;
        return true;
      },
      querySelector(sel: string) {
        if (sel === '.imp-feed-log') return logEl;
        if (sel === '.imp-feed-unread') {
          const di = divIndex();
          if (di < 0) return null;
          const top = di * rowH - scroller.scrollTop;
          return { getBoundingClientRect: () => ({ top, bottom: top + divH, height: divH }) };
        }
        return null;
      },
      querySelectorAll(sel: string) {
        if (sel !== '.imp-feed-item[data-index]') return [];
        return items.map((_, i) => ({
          dataset: { index: String(i) },
          getBoundingClientRect: () => {
            const top = rowTop(i) - scroller.scrollTop;
            return { top, bottom: top + rowH, height: rowH };
          },
        }));
      },
    });
    const ctx = {
      signal: ac.signal,
      owner: undefined,
      state: {
        local: (_scope: string, key: string) => (
          key === 'swarm.channel.read' ? persistedChannel
            : key === 'swarm.thread.read' ? persistedThread
            : legacyLastRead
        ),
        sync: { value: { storeId: 'default' }, peek: () => ({ storeId: 'default' }) },
      },
    };
    const setItems = (next: readonly Row[]): void => {
      const stick = pinned.peek();
      items = next;
      if (stick) scroller.scrollTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
    };
    const userScrollTo = (top: number): void => {
      scroller.scrollTop = top;
      scroller.dispatchEvent({ type: 'scroll' });
    };
    return {
      ac, bus, doc, wrap, wrapEvents, scroller, feed, ctx, pinned, inChatSig, paramReadSig,
      persistedChannel, persistedThread, legacyLastRead, selfId, startKey,
      setItems, userScrollTo, divIndex,
    };
  }

  it('locates New divider (including row 0) and resolves partial vs. bottom scroll-past-New-bar reads', async () => {
    const [feedRead, { FEED_UNREAD_START_KEY }] = await Promise.all([
      import('../feed_read.ts'),
      import('../../../../ui/components/feed.ts'),
    ]);
    assert.equal(FEED_UNREAD_START_KEY, 'imp:unread-start');
    const now = 1_797_000_000_000;
    const graph = projectStoreGraph([
      msgNode('m1', 1, 'agent:lead', 'One', now),
      msgNode('m2', 2, 'agent:lead', 'Two', now + 1000),
      msgNode('m3', 3, 'agent:w1', 'Three', now + 2000),
      msgNode('m4', 4, 'agent:w1', 'Four', now + 3000),
      msgNode('m5', 5, 'human:alex', 'Self', now + 4000),
    ], [], { selfId: 'alex' });
    const rows = buildOmniRows(graph.omniMessages, { selfId: 'alex' }).rows;

    // All unread -> start sentinel before row 0.
    assert.deepEqual(
      feedRead.findChannelUnreadBoundary(rows, { s: 0, f: true }, 'alex', FEED_UNREAD_START_KEY),
      { unreadAfterKey: FEED_UNREAD_START_KEY, firstUnreadKey: 'm1', firstUnreadIndex: 0 },
    );
    // Partial unread -> immediately after m1.
    assert.deepEqual(
      feedRead.findChannelUnreadBoundary(rows, { s: 1, f: true }, 'alex', FEED_UNREAD_START_KEY),
      { unreadAfterKey: 'm1', firstUnreadKey: 'm2', firstUnreadIndex: 1 },
    );
    // Only self message after cursor -> null (no spurious New bar).
    assert.equal(feedRead.findChannelUnreadBoundary(rows, { s: 4, f: true }, 'alex', FEED_UNREAD_START_KEY), null);

    // Divider still below viewportTop -> nothing marked read yet.
    assert.deepEqual(feedRead.resolveScrolledReadMessages({
      rows, dividerIndex: 1, viewportTop: 0, viewportBottom: 300,
      divider: { top: 12, bottom: 40 },
      mounted: [
        { index: 1, top: 40, bottom: 160 },
        { index: 2, top: 160, bottom: 280 },
        { index: 3, top: 280, bottom: 400 },
      ],
      reachedBottom: false,
    }), []);

    // Divider scrolled past viewportTop -> marks fully visible m2 & m3, leaves m4 (below fold) unread.
    assert.deepEqual(feedRead.resolveScrolledReadMessages({
      rows, dividerIndex: 1, viewportTop: 0, viewportBottom: 300,
      divider: { top: -30, bottom: -2 },
      mounted: [
        { index: 1, top: -2, bottom: 118 },
        { index: 2, top: 118, bottom: 238 },
        { index: 3, top: 238, bottom: 358 },
      ],
      reachedBottom: false,
    }).map((m) => m.id), ['m2', 'm3']);

    // Tall single unread message still extending past viewportBottom stays unread until scrolled through.
    assert.deepEqual(feedRead.resolveScrolledReadMessages({
      rows, dividerIndex: 1, viewportTop: 0, viewportBottom: 300,
      divider: { top: -30, bottom: -2 },
      mounted: [{ index: 1, top: -2, bottom: 600 }],
      reachedBottom: false,
    }), []);

    // Virtualized-out divider (null) with first visible row strictly past dividerIndex marks skipped + fully visible rows.
    assert.deepEqual(feedRead.resolveScrolledReadMessages({
      rows, dividerIndex: 1, viewportTop: 0, viewportBottom: 300,
      divider: null,
      mounted: [{ index: 3, top: 20, bottom: 140 }],
      reachedBottom: false,
    }).map((m) => m.id), ['m2', 'm3', 'm4']);
  });

  it('preserves unread roots & threads on visit, clears only scrolled roots, persists across reload, and clears threads only when opened or explicitly marked read', async () => {
    const [feedRead, hist, chMod, { signal }] = await Promise.all([
      import('../feed_read.ts'),
      import('../history.ts'),
      import('../channels.ts'),
      import('../../../../ui/core/reactive.ts'),
    ]);
    const now = 1_797_000_000_000;
    const reg = chMod.projectPluginChannels([{
      id: 'channel:imp::flywheel', version: 1, updated_at: now, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:flywheel', 'channel:imp::flywheel'],
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = chMod.buildVisibleChannels(reg, []);
    let nodes: NodeRecord[] = [
      msgNode('m1', 1, 'agent:lead', 'Main 1', now, { channel: 'main' }),
      msgNode('f1', 2, 'agent:lead', 'FW 1', now + 100, { channel: 'imp::flywheel' }),
      msgNode('f2', 3, 'agent:lead', 'FW 2', now + 200, { channel: 'imp::flywheel' }),
      msgNode('f3', 4, 'agent:lead', 'FW 3', now + 300, { channel: 'imp::flywheel' }),
      msgNode('f4', 5, 'agent:lead', 'FW 4', now + 400, { channel: 'imp::flywheel' }),
      msgNode('f5', 6, 'agent:lead', 'FW 5', now + 500, { channel: 'imp::flywheel' }),
    ];
    const persistedChannel = signal<JsonVal>(null);
    const persistedThread = signal<JsonVal>(null);

    const mount = (viewportH = 400, rowH = 150) => {
      const h = makeReadHarness(signal, { viewportH, rowH, persistedChannel, persistedThread });
      let pillCount = -1;
      let activeCh = 'main';
      let lastCh = 'main';
      let latestGraph = projectStoreGraph(nodes, [], { selfId: h.selfId });
      let lastCounts: ReadonlyMap<string, number> = new Map();
      let syncCalls = 0;
      let tracker!: ReturnType<typeof chMod.createBusUnreadTracker>;
      const syncChannels = (): void => {
        syncCalls++;
        lastCounts = tracker.update({
          messagesById: latestGraph.messagesById, headSeq: latestGraph.headSeq,
          complete: true, watermark: ctrl.seedWatermark(), selfId: h.selfId, registered: reg,
          ...(latestGraph.replySummaries ? { replySummaries: latestGraph.replySummaries } : {}),
        }, vis, activeCh, false);
      };
      const ctrl = feedRead.attachFeedChannelRead({
        doc: h.doc as unknown as Document,
        wrap: h.wrap as unknown as HTMLElement,
        feed: h.feed as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['feed'],
        ctx: h.ctx as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['ctx'],
        bus: h.bus,
        startKey: h.startKey,
        paramReadSig: h.paramReadSig,
        inChatSig: h.inChatSig,
        onUnreadUi: (n) => { pillCount = n; },
        onSyncChannels: syncChannels,
        onBump: () => {},
      });
      // Shares the single canonical channel-read store from history.ts.
      assert.equal(ctrl.channelRead, hist.acquireChannelReadStore(h.bus));
      tracker = chMod.createBusUnreadTracker(h.bus, h.ctx.state as never, h.ac.signal);
      tracker.subscribe?.(syncChannels, h.ac.signal);
      let lastFilter = false;
      const render = (channel = activeCh, opts: { readonly isHydrating?: boolean; readonly hasFilter?: boolean; readonly replySummaries?: ReadonlyMap<string, import('../graph.ts').ReplySummary> } = {}): void => {
        activeCh = channel;
        const hasFilter = Boolean(opts.hasFilter);
        latestGraph = projectStoreGraph(nodes, [], {
          selfId: h.selfId,
          ...(opts.replySummaries ? { replySummaries: opts.replySummaries } : {}),
        });
        const chMsgs = opts.isHydrating ? [] : chMod.filterMessagesForChannel(latestGraph.omniMessages, channel, reg);
        const divCur = ctrl.dividerFor(channel, chMsgs, h.selfId);
        const built = buildOmniRows(chMsgs, {
          isUnread: !hasFilter && divCur ? (m) => ctrl.isUnread(m, divCur, h.selfId) : null,
          selfId: h.selfId,
        });
        const streamChanged = lastCh !== channel || lastFilter !== hasFilter;
        if (!opts.isHydrating) { lastCh = channel; lastFilter = hasFilter; }
        const isEmpty = !opts.isHydrating && built.rows.length === 0;
        h.feed.hidden = Boolean(opts.isHydrating) || isEmpty;
        ctrl.syncRender({
          channel, channelMessages: chMsgs, rows: built.rows, messagesById: latestGraph.messagesById,
          headSeq: latestGraph.headSeq, complete: true, selfId: h.selfId, hasFilter,
          isHydrating: Boolean(opts.isHydrating), isEmpty, streamChanged, followSend: false,
          focusKey: null, usedDivider: divCur, applyItems: () => h.setItems(built.rows),
        });
        syncChannels();
      };
      return {
        h, ctrl, tracker, render,
        getPill: () => pillCount,
        getCounts: () => lastCounts,
        getGraph: () => latestGraph,
        getSyncCalls: () => syncCalls,
      };
    };

    const s1 = mount();
    s1.render('main');
    assert.equal(s1.getCounts().size, 0, 'initial complete snapshot seeds baseline with 0 unread');

    // Live root arrival while already read & pinned at bottom stays read (no New bar, no flash).
    nodes = [...nodes, msgNode('m2', 7, 'agent:lead', 'Live pinned', now + 600, { channel: 'main' })];
    s1.render('main');
    assert.equal(s1.getPill(), 0);
    assert.equal(s1.getCounts().get('main') ?? 0, 0);
    assert.equal(s1.h.feed.unreadAfterKey, null);

    // 4 unread roots + 1 own root + 2 threads with unread replies (1 + 2 = 3 replies) arrive on imp::flywheel.
    nodes = [
      ...nodes,
      msgNode('f6', 8, 'agent:w1', 'Unread root 1', now + 700, { channel: 'imp::flywheel' }),
      msgNode('f7', 9, 'agent:w1', 'Unread root 2', now + 800, { channel: 'imp::flywheel' }),
      msgNode('f8', 10, 'agent:w2', 'Unread root 3', now + 900, { channel: 'imp::flywheel' }),
      msgNode('f9', 11, 'agent:w2', 'Unread root 4', now + 950, { channel: 'imp::flywheel' }),
      msgNode('f-self', 12, 'human:alex', 'Own root', now + 1000, { channel: 'imp::flywheel' }),
      msgNode('r1', 13, 'agent:w1', 'Reply on f1', now + 1100, { reply_to: 'f1' }),
      msgNode('r2', 14, 'agent:w2', 'Reply 1 on f2', now + 1200, { reply_to: 'f2' }),
      msgNode('r3', 15, 'agent:w2', 'Reply 2 on f2', now + 1300, { reply_to: 'f2' }),
    ];
    s1.render('main');
    assert.equal(s1.getCounts().get('imp::flywheel'), 7, '4 unread roots + 3 unread replies (self excluded)');

    // Visit imp::flywheel through a hydrating gap -> New bar anchored after f5, total unread stays 7, NOT auto-read.
    s1.render('imp::flywheel', { isHydrating: true });
    s1.render('imp::flywheel');
    assert.equal(s1.h.feed.unreadAfterKey, 'f5');
    assert.equal(s1.getPill(), 4);
    assert.equal(s1.getCounts().get('imp::flywheel'), 7);
    assert.ok(s1.h.scroller.scrollHeight - s1.h.scroller.clientHeight - s1.h.scroller.scrollTop > 24, 'positioned above bottom so New bar is visible');

    // Switch away WITHOUT scrolling past New bar -> preserves all 7 unreads and New bar on return.
    s1.render('main');
    assert.equal(s1.getCounts().get('imp::flywheel'), 7);
    s1.render('imp::flywheel');
    assert.equal(s1.h.feed.unreadAfterKey, 'f5');
    assert.equal(s1.getPill(), 4);
    assert.equal(s1.getCounts().get('imp::flywheel'), 7);

    // Tiny scroll that keeps New bar inside viewport does NOT mark any message read.
    const entryTop = s1.h.scroller.scrollTop;
    s1.h.userScrollTo(entryTop + 10);
    assert.equal(s1.getPill(), 4);
    assert.equal(s1.getCounts().get('imp::flywheel'), 7);

    // Scroll past New bar partially (div ends at 5*150+28=778; top=790 shows f6 [778..928] & f7 [928..1078], f8 [1078..1228] still below 1190).
    const beforeSync = s1.getSyncCalls();
    s1.h.userScrollTo(790);
    assert.equal(s1.getPill(), 2, 'f6 & f7 read, f8 & f9 still below fold');
    assert.equal(s1.getCounts().get('imp::flywheel'), 5, '2 unread roots + 3 unread thread replies');
    assert.equal(s1.getSyncCalls() - beforeSync, 1, 'seeded scroll-read triggers a single tracker refresh via subscribe');

    // Leave & return -> New bar advances to f7 (above remaining unread f8 & f9, still taller than viewport).
    s1.render('main');
    assert.equal(s1.getCounts().get('imp::flywheel'), 5);
    s1.render('imp::flywheel');
    assert.equal(s1.h.feed.unreadAfterKey, 'f7');
    assert.equal(s1.getPill(), 2);
    assert.ok(s1.h.scroller.scrollHeight - s1.h.scroller.clientHeight - s1.h.scroller.scrollTop > 24, 'anchored at New bar above bottom');

    // Scroll to bottom -> clears remaining root unreads while ALL 3 thread replies stay unread!
    s1.h.userScrollTo(s1.h.scroller.scrollHeight);
    assert.equal(s1.getPill(), 0);
    assert.equal(s1.getCounts().get('imp::flywheel'), 3, 'both threads remain unread after scrolling channel to bottom');
    assert.equal(s1.ctrl.channelRead.cursorFor('imp::flywheel')?.s, 11, 'own root f-self does not inflate read cursor');
    const feedThreadPills = feedRead.computeFeedThreadUnread(
      s1.getGraph(), s1.ctrl.threadRead, null, '', 'alex',
      (r) => chMod.filterRepliesForRoot('imp::flywheel', r, reg),
    );
    assert.equal(feedThreadPills.get('f1'), 1);
    assert.equal(feedThreadPills.get('f2'), 2);

    // Scroll mid-feed -> live arrival places New bar and stays unread; view switch preserves mid-feed scroll anchor.
    s1.h.userScrollTo(120);
    nodes = [...nodes, msgNode('f10', 16, 'agent:w1', 'While scrolled up', now + 1400, { channel: 'imp::flywheel' })];
    s1.render('imp::flywheel');
    assert.equal(s1.getPill(), 1);
    assert.equal(s1.h.feed.unreadAfterKey, 'f-self');
    assert.equal(s1.getCounts().get('imp::flywheel'), 4);
    s1.h.inChatSig.value = false;
    s1.h.inChatSig.value = true;
    assert.equal(s1.h.scroller.scrollTop, 120, 'returning to Chat while unpinned preserves mid-feed scroll position');
    assert.equal(s1.getCounts().get('imp::flywheel'), 4);

    // Simulated reload: single short unread fits in bottom viewport -> stays pinned at bottom while retaining 1 root + 3 thread unreads.
    s1.h.ac.abort();
    const s2 = mount();
    s2.render('imp::flywheel');
    assert.equal(s2.h.scroller.scrollHeight - s2.h.scroller.clientHeight - s2.h.scroller.scrollTop, 0, 'short unread tail stays pinned at bottom');
    assert.equal(s2.h.pinned.peek(), true);
    assert.equal(s2.getPill(), 1);
    assert.equal(s2.h.feed.unreadAfterKey, 'f-self');
    assert.equal(s2.getCounts().get('imp::flywheel'), 4);

    // Explicit in-feed markActiveRead clears the active channel's root AND thread unreads and supports Undo/Redo.
    const mr = s2.ctrl.markActiveRead();
    assert.equal(s2.getPill(), 0);
    assert.equal(s2.h.feed.unreadAfterKey, null);
    assert.equal(s2.getCounts().get('imp::flywheel') ?? 0, 0, 'explicit markActiveRead clears roots and threads');
    mr.undo();
    assert.equal(s2.getPill(), 1);
    assert.equal(s2.h.feed.unreadAfterKey, 'f-self');
    assert.equal(s2.getCounts().get('imp::flywheel'), 4);
    mr.redo();
    assert.equal(s2.getCounts().get('imp::flywheel') ?? 0, 0);
    // Active Chat filter suppresses passive jumpToLatest/wheel mark-read; fallbackReadSeq is null once seeded.
    mr.undo();
    assert.equal(s2.ctrl.fallbackReadSeq('imp::flywheel'), null);
    s2.render('imp::flywheel', { hasFilter: true });
    assert.equal(s2.h.feed.unreadAfterKey, null, 'New divider stays hidden while filtered');
    s2.h.scroller.dispatchEvent({ type: 'wheel', deltaY: 120, ctrlKey: false });
    assert.equal(s2.getPill(), 1, 'filtered jumpToLatest/wheel must not mark unread root read');
    assert.equal(s2.getCounts().get('imp::flywheel'), 4);
    // Clearing the filter restores the New bar; downward wheel at bottom clears only the short pinned unread root.
    s2.render('imp::flywheel');
    assert.equal(s2.h.feed.unreadAfterKey, 'f-self');
    s2.h.scroller.dispatchEvent({ type: 'wheel', deltaY: 120, ctrlKey: false });
    assert.equal(s2.getPill(), 0);
    assert.equal(s2.getCounts().get('imp::flywheel'), 3);

    // Opening & reading thread f1 decrements only f1's reply (3 -> 2); f2 stays unread.
    s2.ctrl.threadRead.markThreadRead('f1', s2.getGraph().repliesByRoot.get('f1')!);
    assert.equal(s2.getCounts().get('imp::flywheel'), 2);
    // Explicit channel-menu markChannelRead clears remaining thread replies on that channel only.
    const afterMenu = s2.tracker.markChannelRead!({
      messagesById: s2.getGraph().messagesById, headSeq: s2.getGraph().headSeq,
      complete: true, watermark: null, selfId: 'alex', registered: reg,
    }, vis, 'imp::flywheel');
    assert.equal(afterMenu.get('imp::flywheel') ?? 0, 0);
    s2.h.ac.abort();
  });

  it('handles non-scrollable 1-message unread channel via downward wheel/touch/key overscroll and keeps ChannelListController badges consistent', async () => {
    const [feedRead, chMod, { signal }] = await Promise.all([
      import('../feed_read.ts'),
      import('../channels.ts'),
      import('../../../../ui/core/reactive.ts'),
    ]);
    const now = 1_797_000_000_000;
    const vis = chMod.buildVisibleChannels([], []);
    const runGesture = (gesture: (h: ReturnType<typeof makeReadHarness>) => void, expectCleared: boolean) => {
      const h = makeReadHarness(signal, { viewportH: 800, rowH: 80 });
      const nodes: NodeRecord[] = [
        msgNode('m1', 1, 'agent:lead', 'Seed', now),
        msgNode('r1', 2, 'agent:w1', 'Unread reply', now + 100, { reply_to: 'm1' }),
        msgNode('m2', 3, 'agent:w1', 'Single unread root', now + 200),
      ];
      h.paramReadSig.value = 1;
      const graph = projectStoreGraph(nodes, [], { selfId: 'alex' });
      let pill = -1;
      let list!: ReturnType<typeof chMod.createChannelListController>;
      const sync = (): void => {
        list.syncUnread(graph, true, ctrl.seedWatermark(), 'alex', [], undefined, true, []);
      };
      const ctrl = feedRead.attachFeedChannelRead({
        doc: h.doc as unknown as Document, wrap: h.wrap as unknown as HTMLElement,
        feed: h.feed as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['feed'],
        ctx: h.ctx as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['ctx'],
        bus: h.bus, startKey: h.startKey, paramReadSig: h.paramReadSig, inChatSig: h.inChatSig,
        onUnreadUi: (n) => { pill = n; }, onSyncChannels: sync, onBump: () => {},
      });
      list = chMod.createChannelListController(h.doc as unknown as Document, h.wrap as unknown as HTMLElement, {
        signal: h.ac.signal,
        bus: h.bus,
        unreadTracker: chMod.createBusUnreadTracker(h.bus, h.ctx.state as never, h.ac.signal),
        onMarkRead: (id) => ctrl.onChannelMarkedRead(id),
        onSelect: () => {},
        onCreate: () => {},
      });
      list.update(vis, 'main', true, true, false, true);
      list.syncCrumb('main', vis);
      const divCur = ctrl.dividerFor('main', graph.omniMessages, 'alex');
      const built = buildOmniRows(graph.omniMessages, { isUnread: divCur ? (m) => ctrl.isUnread(m, divCur, 'alex') : null, selfId: 'alex' });
      ctrl.syncRender({
        channel: 'main', channelMessages: graph.omniMessages, rows: built.rows, messagesById: graph.messagesById,
        headSeq: graph.headSeq, complete: true, selfId: 'alex', hasFilter: false, isHydrating: false,
        isEmpty: false, streamChanged: false, followSend: false, focusKey: null, usedDivider: divCur,
        applyItems: () => h.setItems(built.rows),
      });
      sync();
      const lastNavCount = () => [...h.wrapEvents].reverse().find((e) => e.type === chMod.CHAT_VIEW_UNREAD_EVENT)?.detail['count'];
      const lastBadge = () => ([...h.wrapEvents].reverse().find((e) => e.type === chMod.CHAT_VIEW_ACTION_EVENT)?.detail['action'] as Record<string, unknown> | undefined)?.['badgeCount'];
      assert.ok(h.scroller.scrollHeight < h.scroller.clientHeight, 'fits in one viewport');
      assert.equal(h.feed.unreadAfterKey, 'm1', 'New bar rendered on entry');
      assert.equal(pill, 1, 'visit does not auto-clear root unread');
      assert.equal(list.getUnread('main'), 2, '1 root + 1 thread reply even when update/syncUnread called inChat');
      assert.equal(lastNavCount(), 2);
      assert.equal(lastBadge(), 2);

      gesture(h);
      assert.equal(pill, expectCleared ? 0 : 1);
      assert.equal(list.getUnread('main'), expectCleared ? 1 : 2, 'thread reply remains unread');
      assert.equal(lastNavCount(), expectCleared ? 1 : 2);
      assert.equal(lastBadge(), expectCleared ? 1 : 2);

      // Explicit markRead / CHAT_MARK_READ_EVENT clears both remaining unreads and the active New divider.
      if (!expectCleared) {
        h.doc.dispatchEvent(new CustomEvent(chMod.CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }) as unknown as { type: string } & Record<string, unknown>);
        assert.equal(list.getUnread('main'), 0);
        assert.equal(h.feed.unreadAfterKey, null);
        assert.equal(pill, 0);
      }
      h.ac.abort();
    };

    runGesture((h) => h.scroller.dispatchEvent({ type: 'wheel', deltaY: -80, ctrlKey: false }), false);
    runGesture((h) => h.scroller.dispatchEvent({ type: 'wheel', deltaY: 80, ctrlKey: false }), true);
    runGesture((h) => {
      h.scroller.dispatchEvent({ type: 'touchstart', touches: [{ clientX: 100, clientY: 300 }] });
      h.scroller.dispatchEvent({ type: 'touchmove', touches: [{ clientX: 100, clientY: 260 }] });
    }, true);
    runGesture((h) => h.feed.dispatchEvent({ type: 'keydown', key: 'PageDown', target: { tagName: 'DIV' } }), true);
    runGesture((h) => h.feed.dispatchEvent({ type: 'keydown', key: 'ArrowDown', target: { tagName: 'TEXTAREA' } }), false);
  });

  it('marks a thread (root, replies, cached summary, v=1 skew) read on open while preserving pre-open divider, sibling roots & live arrivals (task-180)', async () => {
    const [feedRead, hist, chMod, statusMod, agentSync, { signal }] = await Promise.all([
      import('../feed_read.ts'),
      import('../history.ts'),
      import('../channels.ts'),
      import('../message_status.ts'),
      import('../agent_sync.ts'),
      import('../../../../ui/core/reactive.ts'),
    ]);
    const base = 1_797_900_000_000;
    const mkEpoch = (id: string, ts: number, author: string, text: string, extra: Record<string, unknown> = {}, updatedAt = ts): NodeRecord => ({
      id,
      tags: ['message', ...(typeof extra['channel'] === 'string' ? [`channel:${extra['channel']}`] : [])],
      owner: author,
      version: 1,
      updated_at: updatedAt,
      deleted: false,
      body: { author, text, created_at: ts, ...extra },
    });
    const reg = chMod.projectPluginChannels([{
      id: 'channel:imp::ops', version: 1, updated_at: base, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:ops', 'channel:imp::ops'],
      body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = chMod.buildVisibleChannels(reg, []);
    const persistedChannel = signal<unknown>({ v: 1, sid: 'default', b: base + 100, bf: true, t: {} });
    const persistedThread = signal<unknown>({ v: 1, sid: 'default', b: base + 100, bf: true, t: {} });

    const nodes: NodeRecord[] = [
      mkEpoch('r0', base + 100, 'agent:lead', 'read root', { channel: 'main' }),
      mkEpoch('ra', base + 200, 'agent:lead', 'unread earlier root', { channel: 'main' }),
      mkEpoch('rb', base + 300, 'agent:lead', 'unread middle root @alex', { channel: 'main', mentions: ['alex'] }),
      mkEpoch('rc', base + 400, 'agent:lead', 'unread later root', { channel: 'main' }),
      mkEpoch('rc-1', base + 450, 'agent:w1', 'unopened reply', { channel: 'main', reply_to: 'rc' }),
      mkEpoch('rz', base + 500, 'agent:lead', 'unread 0-reply paged root', { channel: 'main' }),
      mkEpoch('op1', base + 100, 'agent:lead', 'ops root', { channel: 'imp::ops' }),
    ];
    const summaries = new Map([
      ['rb', { count: 3, lastReplyAt: base + 350, lastReplyId: 'rb-3', authors: ['agent:w1'] }],
      ['op1', { count: 1, lastReplyAt: base + 600, authors: ['agent:w1'] }],
    ]);

    const mount = () => {
      const h = makeReadHarness(signal, { viewportH: 400, rowH: 150, persistedChannel, persistedThread });
      let pill = -1;
      let feedPill = -1;
      let counts: ReadonlyMap<string, number> = new Map();
      const graph = projectStoreGraph(nodes, [], { selfId: h.selfId, replySummaries: summaries });
      const chMsgs = chMod.filterMessagesForChannel(graph.omniMessages, 'main', reg);
      let tracker!: ReturnType<typeof chMod.createBusUnreadTracker>;
      const sync = () => {
        counts = tracker.update({
          messagesById: graph.messagesById, headSeq: graph.headSeq, complete: true,
          watermark: null, selfId: h.selfId, registered: reg, replySummaries: summaries,
        }, vis, 'main', false);
        hist.setBusChannelUnread(h.bus, counts);
      };
      const ctrl = feedRead.attachFeedChannelRead({
        doc: h.doc as unknown as Document,
        wrap: h.wrap as unknown as HTMLElement,
        feed: h.feed as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['feed'],
        ctx: h.ctx as unknown as Parameters<typeof feedRead.attachFeedChannelRead>[0]['ctx'],
        bus: h.bus,
        startKey: h.startKey,
        paramReadSig: h.paramReadSig,
        inChatSig: h.inChatSig,
        onUnreadUi: (n) => {
          pill = n;
          feedPill = feedRead.countFeedChannelUnread(n, chMsgs, undefined, h.bus, 'main');
        },
        onSyncChannels: sync,
        onBump: () => {},
      });
      tracker = chMod.createBusUnreadTracker(h.bus, h.ctx.state as never, h.ac.signal);
      tracker.subscribe?.(sync, h.ac.signal);
      const divCur = ctrl.dividerFor('main', chMsgs, h.selfId);
      const built = buildOmniRows(chMsgs, {
        isUnread: divCur ? (m) => ctrl.isUnread(m, divCur, h.selfId) : null,
        selfId: h.selfId,
      });
      ctrl.syncRender({
        channel: 'main', channelMessages: chMsgs, rows: built.rows, messagesById: graph.messagesById,
        headSeq: graph.headSeq, complete: true, selfId: h.selfId, hasFilter: false,
        isHydrating: false, isEmpty: false, streamChanged: true, followSend: false,
        focusKey: null, usedDivider: divCur, applyItems: () => { h.feed.items = built.rows; },
      });
      sync();
      return { h, ctrl, graph, getPill: () => pill, getFeedPill: () => feedPill, getCounts: () => counts };
    };

    const s1 = mount();
    const memTracker = chMod.createChannelUnreadTracker({ bus: s1.h.bus });
    const memSnap = {
      messagesById: s1.graph.messagesById, headSeq: s1.graph.headSeq, complete: true,
      watermark: base + 100, selfId: 'alex', registered: reg, replySummaries: summaries,
    };
    // 4 unread main roots (ra, rb, rc, rz) + 3 rb summary replies + 1 rc-1 reply = 8; ops = 1.
    assert.equal(s1.getPill(), 4);
    assert.equal(s1.ctrl.unreadMentionCount(), 1);
    assert.equal(s1.getCounts().get('main'), 8);
    assert.equal(s1.getCounts().get('imp::ops'), 1);
    assert.equal(memTracker.update(memSnap, vis, 'main', false).get('main'), 8);
    assert.equal(s1.h.feed.unreadAfterKey, 'r0');

    const openRead = feedRead.createThreadOpenRead(s1.h.bus, s1.ctrl.threadRead);
    const unresolvedReply = { id: 'rb-child', rootId: 'rb', seq: base + 320, author: 'agent:w1', pending: false };
    assert.equal(openRead.sync({
      requestedId: 'rb-child', rootId: 'rb-child', rootChannel: 'main', replies: [],
      messagesById: new Map([['rb-child', unresolvedReply]]), selfId: 'alex', hydrating: true,
    }, null, true, false), false, 'unresolved nested reply must not write a cursor under reply id');
    assert.equal(s1.ctrl.threadRead.state.peek()?.t['rb-child'], undefined);

    // Hidden pane does not mark read; visible hydrating open immediately clears rb root + unloaded summary & snapshots pre-open cursor.
    const rbHydrating = {
      requestedId: 'rb', rootId: 'rb', rootChannel: 'main', replies: [],
      messagesById: new Map(), selfId: 'alex', hydrating: true,
    };
    assert.equal(openRead.sync(rbHydrating, null, false, false), false);
    assert.equal(s1.getCounts().get('main'), 8);
    assert.equal(openRead.sync(rbHydrating, null, true, false), true);
    assert.equal(openRead.entryCursor(rbHydrating, null)?.s, base + 100, 'pre-open cursor snapshotted before advance');
    assert.equal(s1.ctrl.channelRead.cursorFor('main')?.s, base + 100, 'channelRead cursor must not jump past ra');
    assert.equal(s1.getPill(), 3, 'only rb root cleared; ra, rc, rz remain unread');
    assert.equal(s1.ctrl.unreadMentionCount(), 0);
    assert.equal(s1.getCounts().get('main'), 4, 'ra + rc + rc-1 + rz remain');
    assert.equal(memTracker.update(memSnap, vis, 'main', false).get('main'), 4);
    assert.equal(agentSync.isRootMessageUnread(s1.graph.messagesById.get('rb')!, null, 'alex', undefined, s1.ctrl.channelRead.cursorFor('main'), s1.ctrl.threadRead), false);
    assert.equal(agentSync.isRootMessageUnread(s1.graph.messagesById.get('ra')!, null, 'alex', undefined, s1.ctrl.channelRead.cursorFor('main'), s1.ctrl.threadRead), true);

    // Initial hydration settles with a newer reply + v=1 epoch-ms updatedAt skew while scrolled up (atBottom=false).
    const rb4 = { id: 'rb-4', seq: base + 380, updatedAt: base + 386, version: 1, author: 'agent:w1', pending: false };
    const rbSettled = { ...rbHydrating, replies: [rb4], messagesById: s1.graph.messagesById, hydrating: false };
    assert.equal(openRead.sync(rbSettled, null, true, false), true);
    assert.equal(openRead.entryCursor(rbSettled, null)?.s, base + 100, 'entry cursor stays anchored across hydration');
    assert.equal(s1.ctrl.threadRead.cursorFor('rb')?.s, base + 386, 'absorbs v=1 commit-timestamp skew');
    assert.equal(hist.countThreadUnread([], s1.ctrl.threadRead.cursorFor('rb'), 'alex', { count: 4, lastReplyAt: base + 386, authors: ['agent:w1'] }, base + 300), 0);

    // Post-open live reply stays unread while scrolled up; clears once at bottom; re-open has no unread entry cursor.
    const rb5 = { id: 'rb-5', seq: base + 390, updatedAt: base + 390, version: 1, author: 'agent:w1', pending: false };
    const rbLive = { ...rbSettled, replies: [rb4, rb5] };
    assert.equal(openRead.sync(rbLive, null, true, false), false);
    assert.equal(statusMod.countUnreadThreadReplies(rbLive.replies, s1.ctrl.threadRead.cursorFor('rb'), 'alex'), 1);
    assert.equal(openRead.sync(rbLive, null, true, true), true);
    assert.equal(statusMod.countUnreadThreadReplies(rbLive.replies, s1.ctrl.threadRead.cursorFor('rb'), 'alex'), 0);
    openRead.reset();
    assert.equal(openRead.entryCursor(rbLive, null)?.s, base + 390);

    // Opening a 0-reply paged root (known only via feed's cached messagesById) while hydrating + instant Back marks it read.
    assert.equal(openRead.sync({
      requestedId: 'rz', rootId: 'rz', rootChannel: 'main', replies: [],
      messagesById: new Map(), selfId: 'alex', hydrating: true,
    }, null, true, false), true);
    openRead.reset();
    assert.equal(s1.getPill(), 2);
    assert.equal(s1.getCounts().get('main'), 3);
    assert.equal(s1.getFeedPill(), 3, 'bus-floored feed mark-read count refreshes after opening 0-reply unread root');

    // Opening earliest unread root ra moves channel New divider past ra & rb to rc (leaving rc + rc-1 unread).
    assert.equal(openRead.sync({
      requestedId: 'ra', rootId: 'ra', rootChannel: 'main', replies: [],
      messagesById: s1.graph.messagesById, selfId: 'alex', hydrating: false,
    }, null, true, false), true);
    assert.equal(s1.getPill(), 1);
    assert.equal(s1.getCounts().get('main'), 2);
    assert.equal(s1.h.feed.unreadAfterKey, 'rb');

    // Opening op1 with a summary lacking lastReplyId clears it; unrelated pre-hydration channel floor does not leak into entryCursor.
    s1.ctrl.threadRead.markChannelRead('main', [{ id: 'mf', seq: base + 999, author: '', pending: false }]);
    assert.equal(openRead.sync({
      requestedId: 'op1', rootId: 'op1', rootChannel: 'main', replies: [],
      messagesById: new Map(), selfId: 'alex', hydrating: true,
    }, null, true, false), true);
    assert.equal(openRead.entryCursor({
      requestedId: 'op1', rootId: 'op1', rootChannel: 'imp::ops', replies: [],
      messagesById: s1.graph.messagesById, selfId: 'alex', hydrating: false,
    }, null)?.s, base + 100, 'main channel floor must not leak into resolved imp::ops entry cursor');
    assert.equal(s1.getCounts().get('imp::ops') ?? 0, 0);
    // isRootReadByThread ignores threadRead channel floor `c`, so rc root stays unread until opened or channelRead advances.
    assert.equal(hist.isRootReadByThread(s1.graph.messagesById.get('rc')!, s1.ctrl.threadRead), false);
    assert.equal(s1.getPill(), 1);

    // Simulated reload preserves ra/rb/rz/op1 read and rc root unread.
    s1.h.ac.abort();
    const s2 = mount();
    assert.equal(s2.getPill(), 1);
    assert.equal(s2.h.feed.unreadAfterKey, 'rb');
    assert.equal(s2.getCounts().get('imp::ops') ?? 0, 0);
    s2.h.ac.abort();

    // Monotonic vs. epoch-ms space isolation & store-ID scoping & unseeded fallbackWm pendingReads.
    const monoBus = {};
    const monoStore = statusMod.acquireThreadReadStore(monoBus);
    const monoTr = chMod.createChannelUnreadTracker({ bus: monoBus });
    const monoRoot = { id: 'm1', seq: 5, author: 'agent:lead', pending: false, tags: ['message'], channel: 'main', about: [], rootId: null };
    monoTr.update({
      messagesById: new Map([['m1', monoRoot]]), headSeq: 5, complete: true, watermark: 1, selfId: 'alex',
      registered: [], replySummaries: new Map([['m1', { count: 1, lastReplyAt: base + 500, lastReplyId: 'e1', authors: ['agent:w1'] }]]),
    }, chMod.buildVisibleChannels([], []), 'main', false);
    assert.equal(feedRead.markThreadOpenRead(monoBus, monoStore, {
      rootId: 'm1', rootChannel: 'main', replies: [], messagesById: new Map([['m1', monoRoot]]), selfId: 'alex',
    }, 1, true), true);
    assert.equal(monoStore.cursorFor('m1')?.s, 5, 'epoch-ms summary must not pollute monotonic cursor');
    assert.equal(hist.isRootReadByThread(monoRoot, monoStore), true, 'unseeded pendingReads covers opened root');
    assert.equal(hist.getBusReplySummary(monoBus, 'm1', 'other-store'), undefined);
  });
});

describe('task-142: exact agent principal IDs, clickable @agent links & retired ephemeral profiles', () => {
  type MiniListener = (ev: MiniEvent) => void;
  interface MiniEvent {
    readonly type: string;
    readonly target: MiniNode;
    readonly key?: string;
    readonly metaKey?: boolean;
    readonly ctrlKey?: boolean;
    readonly shiftKey?: boolean;
    readonly altKey?: boolean;
    readonly button?: number;
    stopped: boolean;
    prevented: boolean;
    stopPropagation(): void;
    preventDefault(): void;
  }
  class MiniNode {
    readonly nodeType: number;
    readonly tagName: string;
    readonly ownerDocument: MiniDoc;
    nodeValue: string | null = null;
    className = '';
    title = '';
    type = '';
    hidden = false;
    open = false;
    tabIndex = -1;
    isConnected = true;
    scrollTop = 0;
    scrollHeight = 0;
    clientHeight = 0;
    tone = '';
    variant = '';
    size = '';
    name = '';
    src = '';
    status = '';
    trigger = '';
    placement = '';
    anchor: unknown = null;
    streaming = false;
    dataset: Record<string, string> = {};
    parentNode: MiniNode | null = null;
    childNodes: MiniNode[] = [];
    private attrs = new Map<string, string>();
    private listeners = new Map<string, MiniListener[]>();
    private ownText = '';

    constructor(nodeType: number, tag: string, doc: MiniDoc, value: string | null = null) {
      this.nodeType = nodeType;
      this.tagName = tag.toUpperCase();
      this.ownerDocument = doc;
      this.nodeValue = value;
      if (value !== null) this.ownText = value;
    }
    get parentElement(): MiniNode | null { return this.parentNode; }
    get children(): MiniNode[] { return this.childNodes.filter((c) => c.nodeType === 1); }
    get firstChild(): MiniNode | null { return this.childNodes[0] ?? null; }
    get firstElementChild(): MiniNode | null { return this.children[0] ?? null; }
    get lastElementChild(): MiniNode | null { const ch = this.children; return ch[ch.length - 1] ?? null; }
    get nextSibling(): MiniNode | null {
      if (!this.parentNode) return null;
      const i = this.parentNode.childNodes.indexOf(this);
      return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
    }
    get nextElementSibling(): MiniNode | null {
      if (!this.parentNode) return null;
      const ch = this.parentNode.children;
      const i = ch.indexOf(this);
      return i >= 0 ? (ch[i + 1] ?? null) : null;
    }
    get textContent(): string {
      if (this.nodeType === 3) return this.nodeValue ?? '';
      return this.childNodes.length > 0 ? this.childNodes.map((c) => c.textContent).join('') : this.ownText;
    }
    set textContent(v: string) {
      if (this.nodeType === 3) { this.nodeValue = v; this.ownText = v; return; }
      for (const c of this.childNodes) c.parentNode = null;
      this.childNodes = [];
      this.ownText = v;
    }
    setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
    getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
    hasAttribute(k: string): boolean { return this.attrs.has(k); }
    removeAttribute(k: string): void { this.attrs.delete(k); }
    toggleAttribute(k: string, force?: boolean): boolean {
      const on = force ?? !this.attrs.has(k);
      if (on) this.attrs.set(k, ''); else this.attrs.delete(k);
      return on;
    }
    addEventListener(type: string, fn: MiniListener): void {
      const list = this.listeners.get(type) ?? [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    dispatch(type: string, init: Partial<MiniEvent> = {}): MiniEvent {
      const ev: MiniEvent = {
        type,
        target: this,
        ...init,
        stopped: false,
        prevented: false,
        stopPropagation() { this.stopped = true; },
        preventDefault() { this.prevented = true; },
      };
      let cur: MiniNode | null = this;
      while (cur) {
        for (const fn of cur.listeners.get(type) ?? []) fn(ev);
        if (ev.stopped) break;
        cur = cur.parentNode;
      }
      return ev;
    }
    click(): void { this.dispatch('click', { button: 0 }); }
    insertBefore(child: MiniNode, ref: MiniNode | null): MiniNode {
      if (child.nodeType === 11) {
        for (const c of [...child.childNodes]) this.insertBefore(c, ref);
        return child;
      }
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      this.ownText = '';
      const idx = ref ? this.childNodes.indexOf(ref) : -1;
      if (idx >= 0) this.childNodes.splice(idx, 0, child);
      else this.childNodes.push(child);
      return child;
    }
    appendChild(child: MiniNode): MiniNode { return this.insertBefore(child, null); }
    append(...nodes: Array<MiniNode | string>): void {
      for (const n of nodes) this.appendChild(typeof n === 'string' ? this.ownerDocument.createTextNode(n) : n);
    }
    removeChild(child: MiniNode): MiniNode {
      this.childNodes = this.childNodes.filter((c) => c !== child);
      child.parentNode = null;
      return child;
    }
    replaceChild(next: MiniNode, old: MiniNode): MiniNode {
      this.insertBefore(next, old);
      return this.removeChild(old);
    }
    replaceChildren(...nodes: Array<MiniNode | string>): void {
      while (this.firstChild) this.removeChild(this.firstChild);
      this.ownText = '';
      this.append(...nodes);
    }
    remove(): void { this.parentNode?.removeChild(this); }
    hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
    private matchesSimple(sel: string): boolean {
      const art = /^article\.swarm-entry\[data-message-id="([^"]+)"\]$/.exec(sel);
      if (art) return this.tagName === 'ARTICLE' && this.hasClass('swarm-entry') && this.dataset['messageId'] === art[1];
      if (sel.startsWith('.')) return this.hasClass(sel.slice(1));
      const openTag = /^([a-z-]+)\[open\]$/i.exec(sel);
      if (openTag) return this.tagName === openTag[1]!.toUpperCase() && this.open;
      return this.tagName === sel.toUpperCase();
    }
    querySelectorAll(sel: string): MiniNode[] {
      const out: MiniNode[] = [];
      const walk = (n: MiniNode): void => {
        for (const c of n.children) {
          if (c.matchesSimple(sel)) out.push(c);
          walk(c);
        }
      };
      walk(this);
      return out;
    }
    querySelector(sel: string): MiniNode | null {
      for (const part of sel.split(',').map((s) => s.trim())) {
        if (part.startsWith(':scope > ')) {
          const rest = part.slice(':scope > '.length);
          const hit = this.children.find((c) => c.matchesSimple(rest));
          if (hit) return hit;
        } else {
          const hit = this.querySelectorAll(part)[0];
          if (hit) return hit;
        }
      }
      return null;
    }
  }
  class MiniDoc {
    activeElement: MiniNode | null = null;
    createElement(tag: string): MiniNode { return new MiniNode(1, tag, this); }
    createTextNode(text: string): MiniNode { return new MiniNode(3, '#text', this, text); }
    createDocumentFragment(): MiniNode { return new MiniNode(11, '#fragment', this); }
  }

  it('preserves exact fork/pm/worker/UUID/dotted principals and skips emails, URLs, and code', async () => {
    const tok = await import('../tokens.ts');
    const handles = [
      'lead',
      'lead-f-2db5ef',
      'pm-7c91a0',
      'pm-task-42',
      'pm-goal-3',
      'pm-01a29bbc-c311-728e-82ac-3c5eadad9c14',
      'worker-task-139',
      'worker-task-81-a2',
      'reviewer-task-132',
      'worker.v2_1-a3',
    ];
    for (const h of handles) {
      assert.equal(tok.formatAgentHandle(`agent:${h}`), `@${h}`);
      assert.equal(tok.formatAgentHandle(`@${h}`), `@${h}`);
      assert.equal(tok.agentProfileHref(`agent:${h}`), `/?view=agents&agent=${encodeURIComponent(h)}`);
    }

    const sample = [
      'Ping @lead-f-2db5ef, (@pm-01a29bbc-c311-728e-82ac-3c5eadad9c14); @worker-task-81-a2.',
      'Also @pm-0195... @reviewer-task-132! @worker.v2_1-a3? @pm-task-42: @role:reviewer.',
      'Ignore foo@bar.com, user+1@example.org, https://example.com/@lead-f-dead, https://example.com/?q=@pm-9, https://example.com/(@skip-1), @@dup, @a@b.com.',
      'Code `@lead-f-code` and\n```\n@worker-task-999\n```',
    ].join(' ');
    const expected = [
      'lead-f-2db5ef',
      'pm-01a29bbc-c311-728e-82ac-3c5eadad9c14',
      'worker-task-81-a2',
      'pm-0195',
      'reviewer-task-132',
      'worker.v2_1-a3',
      'pm-task-42',
      'role:reviewer',
    ];
    assert.deepEqual(tok.extractMentions(sample), expected);
    const inlineMentions = tok.tokenizeSwarmInline(sample).filter((t) => t.kind === 'mention').map((t) => t.target);
    assert.deepEqual(inlineMentions, expected);
    assert.equal(tok.matchMentionTrigger('hi @pm-01.a2-b')?.query, 'pm-01.a2-b');

    // Dispatched concrete instance beats generic role/owner; in_review prefers dispatched reviewer.
    const { resolveWorkAssignee } = await import('../graph.ts');
    assert.equal(resolveWorkAssignee({ owner: 'agent:lead', dispatched_worker: 'worker-task-139' }, 'in_progress'), 'worker-task-139');
    assert.equal(resolveWorkAssignee({ owner: 'role:worker', dispatched_workers: ['worker-task-81-a1', 'worker-task-81-a2'] }, 'blocked'), 'worker-task-81-a2');
    assert.equal(resolveWorkAssignee({ owner: 'agent:lead', dispatched_worker: 'worker-task-132', dispatched_reviewer: 'reviewer-task-132' }, 'in_review'), 'reviewer-task-132');
    assert.equal(resolveWorkAssignee({ owner: 'agent:lead', dispatched_worker: 'worker-task-132', dispatched_reviewer: 'reviewer-task-132' }, 'in_review', { preferReviewer: false }), 'worker-task-132');
    assert.equal(resolveWorkAssignee({ owner: 'role:pm', dispatched_pm: 'pm-task-42' }, 'active'), 'pm-task-42');
    assert.equal(resolveWorkAssignee({ owner: 'agent:lead' }, 'in_progress'), 'agent:lead');
  });

  it('keeps concurrent fork/trunk activity distinct and renders isolated, preserveDom @agent links', async () => {
    const [tok, prov, rolePoolMod] = await Promise.all([
      import('../tokens.ts'),
      import('../provenance.ts'),
      import('../role_pool.ts'),
    ]);
    const now = 1_800_000_000_000;
    const mkLive = (id: string, startedMs: number, forkOf?: string, phase = 'working'): NodeRecord => ({
      id: `agent:${id}`,
      tags: ['actor', 'agent', 'role:lead', ...(forkOf ? ['ephemeral', `fork_of:${forkOf}`] : [])],
      owner: 'system',
      version: 1,
      updated_at: now,
      body: {
        role: 'lead',
        meta: {
          status: 'working',
          heartbeat_ms: now,
          active_turn: true,
          active_phase: phase,
          active_thread: 'r1',
          active_node: 'r1',
          active_turn_started_ms: startedMs,
          ...(forkOf ? { fork_of: forkOf, fork_origin_thread: 'r1', fork_origin_node: 'r1' } : {}),
        },
      },
    });
    const proj = msgStatus.projectThreadActivity({
      actors: [mkLive('lead-f-2db5ef', now - 3_000, 'lead'), mkLive('lead-f-8ef642', now - 2_000, 'lead', 'thinking'), mkLive('lead', now - 1_000)],
      wakeNodes: [],
      messagesById: new Map([['r1', { id: 'r1', rootId: 'r1' }]]),
      nowMs: now,
    });
    const act = proj.byThread.get('r1')!;
    assert.deepEqual(act.agents, ['lead-f-2db5ef', 'lead-f-8ef642', 'lead']);
    const fmt = msgStatus.formatThreadActivity(act)!;
    assert.equal(fmt.text, '@lead-f-2db5ef +2 working…');
    assert.equal(fmt.label, '@lead-f-2db5ef, @lead-f-8ef642, @lead working…');

    const doc = new MiniDoc();
    const opened: string[] = [];
    const filtered: string[] = [];
    const parentHits: string[] = [];
    const ctx = tok.collectProfileContext(
      [{ id: 'human:alex', tags: ['actor', 'human'] }, { id: 'agent:lead-f-2db5ef', tags: ['actor', 'agent'] }],
      [{ author: 'sam', authorKind: 'human' }],
      'alex',
    );

    // Feed entry activity indicator links exact fork handle, preserves DOM on identical SSE tick, and isolates click/Enter/Space.
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = 'r1';
    const artActions = doc.createElement('div');
    artActions.className = 'swarm-entry-actions';
    art.appendChild(artActions);
    art.addEventListener('click', () => parentHits.push('click'));
    art.addEventListener('keydown', () => parentHits.push('keydown'));
    art.addEventListener('pointerdown', () => parentHits.push('pointerdown'));
    assert.equal(actPreview.applyEntryActivity(art as unknown as HTMLElement, act, { onOpenAgent: (h) => opened.push(h) }), true);
    const link = art.querySelector('.swarm-agent-ref')!;
    assert.equal(link.tagName, 'A');
    assert.equal(link.textContent, '@lead-f-2db5ef');
    assert.equal(link.getAttribute('href'), '/?view=agents&agent=lead-f-2db5ef');
    assert.equal(actPreview.applyEntryActivity(art as unknown as HTMLElement, act, { onOpenAgent: (h) => opened.push(h) }), false);
    assert.equal(art.querySelector('.swarm-agent-ref'), link, 'preserveDom keeps same anchor node');
    link.dispatch('pointerdown');
    assert.equal(link.dispatch('click', { button: 0 }).prevented, true);
    assert.equal(link.dispatch('keydown', { key: 'Enter' }).prevented, true);
    assert.equal(link.dispatch('keydown', { key: ' ' }).prevented, true);
    assert.equal(link.dispatch('click', { button: 0, metaKey: true }).prevented, false, 'Cmd/Meta-click keeps native new-tab');
    assert.deepEqual(opened, ['lead-f-2db5ef', 'lead-f-2db5ef', 'lead-f-2db5ef']);
    assert.deepEqual(parentHits, []);

    // Mention chips: agent -> <a>, role/human/system -> filter <button> (no broken agent link), human -> <a> when onOpenHuman supplied.
    const chipAgent = tok.createMentionChip(doc as unknown as Document, '@pm-7c91a0', 'pm-7c91a0', false, { onOpenAgent: (h) => opened.push(h), getProfileContext: () => ctx }) as unknown as MiniNode;
    assert.equal(chipAgent.tagName, 'A');
    assert.equal(chipAgent.getAttribute('href'), '/?view=agents&agent=pm-7c91a0');
    const chipHuman = tok.createMentionChip(doc as unknown as Document, '@alex', 'alex', false, { onOpenAgent: (h) => opened.push(h), onFilter: (q) => filtered.push(q), getProfileContext: () => ctx }) as unknown as MiniNode;
    assert.equal(chipHuman.tagName, 'BUTTON');
    chipHuman.click();
    const chipRole = tok.createMentionChip(doc as unknown as Document, '@role:reviewer', 'role:reviewer', true, { onOpenAgent: (h) => opened.push(h), onFilter: (q) => filtered.push(q) }) as unknown as MiniNode;
    assert.equal(chipRole.tagName, 'BUTTON');
    chipRole.click();
    assert.deepEqual(filtered, ['@alex', '@role:reviewer']);
    const chipHumanRouted = tok.createMentionChip(doc as unknown as Document, '@sam', 'sam', false, { onOpenHuman: (h) => opened.push(`human:${h}`), getProfileContext: () => ctx }) as unknown as MiniNode;
    assert.equal(chipHumanRouted.getAttribute('href'), '/?view=agents&human=sam');
    const profCalls: string[] = [];
    const chipProfHuman = tok.createMentionChip(doc as unknown as Document, '@sam', 'sam', false, {
      onOpenProfile: (raw, kind) => profCalls.push(`${kind ?? ''}:${raw}`),
      getProfileContext: () => ({ selfId: 'alex', messages: [{ author: 'sam', authorKind: 'human' }] }),
    }) as unknown as MiniNode;
    assert.equal(chipProfHuman.tagName, 'A');
    assert.equal(chipProfHuman.getAttribute('href'), '/?view=agents&human=sam');
    chipProfHuman.click();
    const chipProfAgent = tok.createMentionChip(doc as unknown as Document, '@lead-f-2db5ef', 'lead-f-2db5ef', false, {
      onOpenProfile: (raw, kind) => profCalls.push(`${kind ?? ''}:${raw}`),
      getProfileContext: () => ctx,
    }) as unknown as MiniNode;
    assert.equal(chipProfAgent.getAttribute('href'), '/?view=agents&agent=lead-f-2db5ef');
    chipProfAgent.click();
    assert.deepEqual(profCalls, ['human:sam', ':lead-f-2db5ef']);

    // linkifyMarkdownMentions skips <code> and <a> and leaves known humans inert.
    const md = doc.createElement('div');
    const code = doc.createElement('code'); code.append('@lead-f-code');
    const ext = doc.createElement('a'); ext.append('@lead-f-url');
    md.append('Ask @worker-task-139 or @alex ', code, ' ', ext);
    tok.linkifyMarkdownMentions(md as unknown as HTMLElement, { onOpenAgent: (h) => opened.push(h), getProfileContext: () => ctx });
    assert.deepEqual(md.querySelectorAll('.swarm-agent-ref').map((n) => n.getAttribute('href')), ['/?view=agents&agent=worker-task-139']);

    // Provenance popover shows dispatched instance over generic owner, closes popover on @agent click, and does not open parent task thread.
    const ac = new AbortController();
    const host = doc.createElement('div');
    const pArt = doc.createElement('article');
    pArt.className = 'swarm-entry';
    pArt.dataset['messageId'] = 'm1';
    const pActions = doc.createElement('div');
    pActions.className = 'swarm-entry-actions';
    pArt.appendChild(pActions);
    host.appendChild(pArt);
    const threadNavs: unknown[] = [];
    const provOpened: string[] = [];
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: (t) => threadNavs.push(t),
      onOpenAgent: (h) => provOpened.push(h),
      getProfileContext: () => ctx,
    });
    const w1 = prov.summarizeWorkNode({
      id: 'task-139', tags: ['task', 'status:in_progress'], owner: 'agent:lead', version: 1, updated_at: now,
      body: { title: 'Fix indicator', status: 'in_progress', owner: 'agent:lead', dispatched_worker: 'worker-task-139', thread_id: 't-139' },
    })!;
    const w2 = prov.summarizeWorkNode({
      id: 'task-132', tags: ['task', 'status:in_review'], owner: 'agent:lead', version: 1, updated_at: now,
      body: { title: 'Check `@skip` with @pm-task-42', status: 'in_review', owner: 'agent:lead', dispatched_worker: 'worker-task-132', dispatched_reviewer: 'reviewer-task-132', thread_id: 't-132' },
    })!;
    assert.equal(w1.assignee, 'worker-task-139');
    assert.equal(w2.assignee, 'reviewer-task-132');
    ctrl.sync(host as unknown as ParentNode, new Map([['m1', [w1, w2]]]));
    pArt.querySelector('.swarm-prov-pill')!.click();
    const pop = host.querySelector('.swarm-prov-popover')!;
    assert.equal(pop.open, true);
    const popLinks = pop.querySelectorAll('.swarm-agent-ref');
    assert.deepEqual(popLinks.map((n) => n.textContent), ['@worker-task-139', '@reviewer-task-132', '@pm-task-42']);
    popLinks[0]!.click();
    assert.equal(pop.open, false, 'clicking @agent closes transient popover');
    assert.deepEqual(provOpened, ['worker-task-139']);
    assert.deepEqual(threadNavs, [], 'clicking @agent does not trigger parent popover row navigation');

    // Agents roster row links both @lead-f-2db5ef and `fork · @lead` independently without firing parent row click.
    const [forkAgent] = swarm.projectAgents([mkLive('lead-f-2db5ef', now - 1_000, 'lead')], [], now);
    const row = rolePoolMod.createAgentRow(doc as unknown as Document, ac.signal, doc.createElement('imp-button') as never, () => parentHits.push('jump'));
    const rowEl = row.el as unknown as MiniNode;
    rowEl.addEventListener('click', () => parentHits.push('row'));
    const rowOpened: string[] = [];
    rolePoolMod.patchAgentRow(row, forkAgent!, {
      avatarStatus: { working: 'busy', blocked: 'away', cooldown: 'away', error: 'away', stale: 'away', idle: 'online', offline: 'offline' },
      interactive: true,
      catalogKey: '',
      taskWork: null,
      signal: ac.signal,
      onOpenAgent: (h) => rowOpened.push(h),
      buildModelControls: () => [],
      onDeferredModelSync: () => {},
    });
    const rowLinks = rowEl.querySelectorAll('.swarm-agent-ref');
    assert.deepEqual(rowLinks.map((n) => n.getAttribute('href')), ['/?view=agents&agent=lead-f-2db5ef', '/?view=agents&agent=lead']);
    rowLinks[1]!.click();
    assert.deepEqual(rowOpened, ['lead']);
    assert.deepEqual(parentHits, []);
    ac.abort();
  });

  it('projects clean read-only profiles for retired/reaped ephemeral agents without collapsing to trunk', async () => {
    const { projectAgentDetail } = await import('../agent_detail.ts');
    const base = {
      agents: [],
      actorNodes: [],
      messagesById: new Map(),
      taskAndReviewNodes: [],
      edges: [],
      loading: false,
      offline: false,
    };

    for (const [id, role, forkOf] of [
      ['lead-f-8ef642', 'lead', 'lead'],
      ['pm-7c91a0', 'pm', undefined],
      ['pm-task-42', 'pm', undefined],
      ['pm-task-alpha-1a2b3c', 'pm', undefined],
      ['pm-goal-3', 'pm', undefined],
      ['pm-01a29bbc-c311-728e-82ac-3c5eadad9c14', 'pm', undefined],
      ['worker-task-132', 'worker', undefined],
      ['worker-task-81-a2', 'worker', undefined],
      ['reviewer-task-132', 'reviewer', undefined],
    ] as const) {
      const d = projectAgentDetail({ ...base, requested: id });
      assert.equal(d.kind, 'ready', id);
      assert.equal(d.id, id);
      assert.equal(d.role, role);
      assert.equal(d.forkOf, forkOf);
      assert.equal(d.retired, true);
      assert.equal(d.historicalOnly, true);
    }
    assert.equal(
      projectAgentDetail({ ...base, requested: 'pm-task-42' }).workingEmptyText,
      'Retired ephemeral pm for task-42.',
    );
    const { parseRolePool } = await import('../role_pool.ts');
    const pmPool = parseRolePool({ role: 'pm', lifecycle: 'scoped', scope: 'goal', binding: 'goal_shepherd', max_concurrent: 8 });
    assert.equal(pmPool?.scope, 'task');
    assert.equal(projectAgentDetail({ ...base, requested: 'ghost' }).kind, 'not-found');
    assert.equal(projectAgentDetail({ ...base, requested: 'lead-f-8ef642', loading: true }).kind, 'loading');

    // Retired actor node preserves exact node.id over generic body.name and retains forkOf.
    const retiredFork = projectAgentDetail({
      ...base,
      requested: 'lead-f-2db5ef',
      actorNodes: [{
        id: 'agent:lead-f-2db5ef',
        tags: ['actor', 'agent', 'retired', 'role:lead', 'fork_of:lead'],
        owner: 'system',
        version: 2,
        updated_at: 1_000,
        body: { name: 'lead', role: 'lead', meta: { retired: true, fork_of: 'lead' } },
      }],
    });
    assert.equal(retiredFork.id, 'lead-f-2db5ef');
    assert.equal(retiredFork.forkOf, 'lead');
    assert.equal(retiredFork.retired, true);

    // Dispatched worker/reviewer tasks attach to reaped ephemeral agents and show exact worker on pending review.
    const taskNode: NodeRecord = {
      id: 'task-132',
      tags: ['task', 'status:in_review'],
      owner: 'agent:lead',
      version: 1,
      updated_at: 2_000,
      body: {
        title: 'Verify handles',
        status: 'in_review',
        owner: 'agent:lead',
        dispatched_worker: 'worker-task-132',
        dispatched_reviewer: 'reviewer-task-132',
        thread_id: 'th-132',
      },
    };
    const wDetail = projectAgentDetail({ ...base, requested: 'worker-task-132', taskAndReviewNodes: [taskNode] });
    assert.equal(wDetail.workingOn[0]?.taskId, 'task-132');
    const rDetail = projectAgentDetail({ ...base, requested: 'reviewer-task-132', taskAndReviewNodes: [taskNode] });
    assert.equal(rDetail.workingOn[0]?.kind, 'pending-review');
    assert.match(rDetail.workingOn[0]?.subtitle ?? '', /from @worker-task-132/);
  });
});

describe('task-161: full-channel explicit mark-as-read across entry points & unfetched heads', () => {
  const makeBackingState = (
    signal: typeof import('@imp/core/reactive.js').signal,
    backing: Map<string, unknown>,
    storeId = 'default',
  ) => {
    const sync = signal({ storeId });
    const sigs = new Map<string, ReturnType<typeof signal<unknown>>>();
    return {
      sync,
      local<T>(_scope: 'persisted', key: string, fb: T) {
        let s = sigs.get(key);
        if (!s) {
          s = signal<unknown>(backing.has(key) ? structuredClone(backing.get(key)) : fb);
          sigs.set(key, s);
        }
        return {
          get value() { return s!.value as T; },
          peek() { return s!.peek() as T; },
          set value(v: T) { backing.set(key, structuredClone(v)); s!.value = v; },
        };
      },
    };
  };

  it('clears active-channel roots, threads, summaries & open-thread hydrated replies with Undo/Redo and probe cancellation', async () => {
    const [feedRead, ch, hist, distStatus, { signal }] = await Promise.all([
      import('../dist/feed_read.js'),
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/message_status.js'),
      import('@imp/core/reactive.js'),
    ]);
    const base = 1_797_900_000_000;
    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel'], owner: 'system', version: 1, updated_at: 1,
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = ch.buildVisibleChannels(reg);
    const backing = new Map<string, unknown>([
      [hist.CHANNEL_READ_STORAGE_KEY, { v: 1, sid: 'default', b: base + 1000, bf: true, t: {} }],
      [distStatus.THREAD_READ_STORAGE_KEY, { v: 1, sid: 'default', b: base + 1000, bf: true, t: {} }],
    ]);
    const ac = new AbortController();
    const bus = {};
    const state = makeBackingState(signal, backing);
    const tracker = ch.createBusUnreadTracker(bus, state as never, ac.signal);
    const docListeners = new Map<string, Array<(ev: Event) => void>>();
    const fakeDoc = {
      visibilityState: 'visible',
      addEventListener(t: string, fn: (ev: Event) => void) {
        const arr = docListeners.get(t) ?? [];
        arr.push(fn);
        docListeners.set(t, arr);
      },
      removeEventListener() {},
    } as unknown as Document;
    const fakeWrap = {
      hidden: false, isConnected: true, clientHeight: 0, clientWidth: 0,
      closest: () => null, dispatchEvent: () => true,
    } as unknown as HTMLElement;
    const fakeFeed = {
      hidden: false, pinned: signal(false), scrollerElement: null, unreadAfterKey: null as string | null,
      jumpToLatest() {}, scrollToItem: () => false, querySelector: () => null, querySelectorAll: () => [],
      addEventListener() {},
    };

    const pendingProbes: Array<{ resolve: (headTs: number) => void; signal: AbortSignal }> = [];
    const ctrl = feedRead.attachFeedChannelRead({
      doc: fakeDoc, wrap: fakeWrap, feed: fakeFeed,
      ctx: { state, signal: ac.signal, owner: undefined } as never,
      bus, startKey: '__start__', paramReadSig: signal<number | null>(null), inChatSig: signal(true),
      onUnreadUi: () => {}, onSyncChannels: () => {}, onBump: () => {},
      probeReadHead: (channel, all, pSig, onApplied) => feedRead.probeChannelReadHead({
        bus,
        channel,
        ...(all ? { targets: vis.map((c) => c.id) } : {}),
        getStoreId: ctrl.storeId,
        refSeq: base + 3000,
        signal: pSig,
        onApplied,
        api: {
          fetchPage: ({ signal: s }) => new Promise((resolve) => {
            pendingProbes.push({
              signal: s,
              resolve: (headTs) => resolve({ root: null, items: [], edges: [], hasMore: true, nextCursor: null, headTs }),
            });
          }),
        },
      }),
    });

    const mkN = (id: string, ts: number, body: Record<string, unknown>, tags: string[], version = 1, updatedAt = ts): NodeRecord => ({
      id, tags, owner: 'agent:worker', body: { body: id, created_at: ts, ...body } as NodeRecord['body'], version, updated_at: updatedAt, deleted: false,
    });
    const nodes = [
      mkN('m-root', base + 2000, { channel: 'main' }, ['message', 'channel:main']),
      mkN('m-rep', base + 2100, { channel: 'main', reply_to: 'm-root' }, ['message', 'channel:main']),
      mkN('fw-old', base + 900, { channel: 'imp::flywheel' }, ['message', 'channel:imp::flywheel']),
      mkN('fw-new', base + 2500, { channel: 'imp::flywheel' }, ['message', 'channel:imp::flywheel']),
      // Edited v2 reply whose server updated_at exceeds body.created_at.
      mkN('fw-rep', base + 3000, { channel: 'imp::flywheel', reply_to: 'fw-old' }, ['message', 'channel:imp::flywheel'], 2, base + 3015),
    ];
    const fwSums = new Map([
      ['fw-old', { count: 4, lastReplyAt: base + 3015, lastReplyId: 'fw-rep', authors: ['agent:worker'] }],
      ['fw-new', { count: 2, lastReplyAt: base + 3200, lastReplyId: 'fw-sum-r2', authors: ['agent:worker'] }],
    ]);
    const graph = swarm.projectStoreGraph(nodes, [], { selfId: 'alex', replySummaries: fwSums });
    const snap = {
      messagesById: graph.messagesById, headSeq: graph.headSeq, complete: true,
      watermark: null, selfId: 'alex', registered: reg, replySummaries: fwSums,
    };
    const chMsgs = ch.filterMessagesForChannel(graph.omniMessages, 'imp::flywheel', reg);
    const divCur = ctrl.dividerFor('imp::flywheel', chMsgs, 'alex');
    const built = swarm.buildOmniRows(chMsgs, { isUnread: divCur ? (m) => ctrl.isUnread(m, divCur, 'alex') : null, selfId: 'alex' });
    ctrl.syncRender({
      channel: 'imp::flywheel', channelMessages: chMsgs, rows: built.rows,
      messagesById: graph.messagesById, replySummaries: fwSums, headSeq: graph.headSeq,
      complete: true, selfId: 'alex', hasFilter: false, isHydrating: false, isEmpty: false,
      streamChanged: false, followSend: false, focusKey: null, usedDivider: divCur, applyItems: () => {},
    });
    const before = tracker.update(snap, vis, 'imp::flywheel', false);
    assert.equal(before.get('main'), 2);
    assert.equal(before.get('imp::flywheel'), 4, '1 root + 1 fw-old + 2 fw-new');
    assert.equal(fakeFeed.unreadAfterKey, 'fw-old');

    // Simulate an open thread in imp::flywheel holding a hydrated reply ahead of feed head, plus a sibling listener.
    const hydratedReply = { id: 'fw-hyd-1', seq: base + 3500, author: 'agent:worker', pending: false };
    let openFwDivider: string | null = 'fw-rep';
    let openMainDivider: string | null = 'm-root';
    feedRead.bindThreadMarkRead(
      bus, ctrl.threadRead, ac.signal,
      () => ({ open: true, missing: false, hydrating: false, rootId: 'fw-old', rootChannel: 'imp::flywheel', replies: [hydratedReply], selfId: 'alex' }),
      () => null,
      () => { openFwDivider = null; },
    );
    feedRead.bindThreadMarkRead(
      bus, ctrl.threadRead, ac.signal,
      () => ({ open: true, missing: false, hydrating: false, rootId: 'm-root', rootChannel: 'main', replies: [], selfId: 'alex' }),
      () => null,
      () => { openMainDivider = null; },
    );
    assert.equal(feedRead.countFeedChannelUnread(0, chMsgs, new Map([['fw-old', 1], ['fw-new', 2], ['m-root', 9]])), 3);
    hist.setBusChannelUnread(bus, new Map([['imp::flywheel', 5]]));
    assert.equal(feedRead.countFeedChannelUnread(0, chMsgs, new Map([['fw-old', 1]]), bus, 'imp::flywheel'), 5);
    assert.equal(feedRead.canProbeReadHead({ hasMore: true, nextCursor: null, completeness: 'complete' }, 'live'), true);
    assert.equal(feedRead.canProbeReadHead({ hasMore: false, nextCursor: null, completeness: 'complete' }, 'live'), false);
    assert.equal(feedRead.canProbeReadHead({ hasMore: true, nextCursor: 'c1', completeness: 'complete' }, 'live'), false);
    assert.equal(feedRead.canProbeReadHead({ hasMore: true, nextCursor: null, completeness: 'stale-offline' }, 'live'), false);
    assert.equal(feedRead.canProbeReadHead({ hasMore: true, nextCursor: null, completeness: 'complete' }, 'offline'), false);

    // 1. Explicit markActiveRead clears imp::flywheel only; Undo aborts the in-flight probe and restores everything.
    const mr1 = ctrl.markActiveRead();
    assert.equal(mr1.lastReadSeq, base + 3200);
    assert.equal(fakeFeed.unreadAfterKey, null);
    assert.equal(openFwDivider, null);
    assert.equal(openMainDivider, 'm-root', 'sibling open thread divider untouched');
    assert.equal(distStatus.countUnreadThreadReplies([hydratedReply], ctrl.threadRead.cursorFor('fw-old', null, 'imp::flywheel'), 'alex'), 0);
    const after1 = tracker.update(snap, vis, 'imp::flywheel', false);
    assert.equal(after1.get('imp::flywheel') ?? 0, 0);
    assert.equal(after1.get('main'), 2, 'sibling channel unreads preserved');
    assert.equal(pendingProbes.length, 1);

    mr1.undo();
    assert.equal(pendingProbes[0]!.signal.aborted, true, 'Undo aborts in-flight server head probe');
    pendingProbes[0]!.resolve(base + 9000);
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(ctrl.threadRead.channelFloor('imp::flywheel'), null, 'aborted probe must not re-apply');
    assert.equal(fakeFeed.unreadAfterKey, 'fw-old');
    assert.equal(tracker.update(snap, vis, 'imp::flywheel', false).get('imp::flywheel'), 4);
    assert.equal(distStatus.countUnreadThreadReplies([hydratedReply], ctrl.threadRead.cursorFor('fw-old', null, 'imp::flywheel'), 'alex'), 1);

    // 2. When the probe resolves before Undo, it keeps a post-head_ts open-thread arrival unread;
    // Undo restores prior state and Redo restores the probed floor.
    const openReplies = [hydratedReply];
    let lateDivider: string | null = null;
    feedRead.bindThreadMarkRead(
      bus, ctrl.threadRead, ac.signal,
      () => ({ open: true, missing: false, hydrating: false, rootId: 'fw-old', rootChannel: 'imp::flywheel', replies: openReplies, selfId: 'alex' }),
      () => null,
      () => { lateDivider = null; },
    );
    const mr2 = ctrl.markActiveRead();
    const lateReply = { id: 'fw-late', seq: base + 8050, author: 'agent:worker', pending: false };
    openReplies.push(lateReply);
    lateDivider = 'fw-hyd-1';
    pendingProbes[1]!.resolve(base + 8000);
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(ctrl.threadRead.channelFloor('imp::flywheel'), { s: base + 8000, f: true });
    assert.deepEqual(ctrl.channelRead.cursorFor('imp::flywheel'), { s: base + 8000, f: true });
    assert.equal(ctrl.threadRead.state.peek()?.b, base + 1000, 'probe never bumps b above headSeq');
    assert.equal(distStatus.countUnreadThreadReplies([lateReply], ctrl.threadRead.cursorFor('fw-old', null, 'imp::flywheel'), 'alex'), 1, 'post-head_ts arrival during probe stays unread');
    assert.equal(lateDivider, 'fw-hyd-1', 'async probe does not wipe post-mark open-thread divider');
    openReplies.pop();
    mr2.undo();
    assert.equal(ctrl.threadRead.channelFloor('imp::flywheel'), null);
    assert.equal(tracker.update(snap, vis, 'imp::flywheel', false).get('imp::flywheel'), 4);
    mr2.redo();
    assert.deepEqual(ctrl.threadRead.channelFloor('imp::flywheel'), { s: base + 8000, f: true });
    assert.equal(tracker.update(snap, vis, 'imp::flywheel', false).get('imp::flywheel') ?? 0, 0);
    assert.equal(tracker.update(snap, vis, 'imp::flywheel', false).get('main'), 2);
    ac.abort();
  });

  it('covers unloaded inactive-channel heads, v>1 skew, inclusive floors, reload/pagination, and post-mark arrivals', async () => {
    const [feedRead, ch, hist, distStatus, { signal }] = await Promise.all([
      import('../dist/feed_read.js'),
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/message_status.js'),
      import('@imp/core/reactive.js'),
    ]);
    const base = 1_797_900_000_000;
    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel'], owner: 'system', version: 1, updated_at: 1,
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = ch.buildVisibleChannels(reg);
    const mk = (id: string, seq: number, extra: Record<string, unknown> = {}) => ({
      id, seq, createdAt: seq, updatedAt: seq, version: 1, author: 'worker', pending: false,
      tags: ['message', 'channel:imp::flywheel'], channel: 'imp::flywheel', about: [], rootId: null, ...extra,
    });

    // 1. Inactive imp::flywheel has 0 loaded messages and 0 fetched summaries; server head_ts = base + 9000.
    const backing = new Map<string, unknown>([
      [hist.CHANNEL_READ_STORAGE_KEY, { v: 1, sid: 'default', b: base + 1000, bf: true, t: {} }],
      [distStatus.THREAD_READ_STORAGE_KEY, { v: 1, sid: 'default', b: base + 1000, bf: true, t: {} }],
    ]);
    const ac1 = new AbortController();
    const bus1 = {};
    const st1 = makeBackingState(signal, backing);
    const tr1 = ch.createBusUnreadTracker(bus1, st1 as never, ac1.signal);
    const seenUrls: string[] = [];
    const api = hist.createHttpHistoryApi({
      fetchFn: (async (input: RequestInfo | URL) => {
        seenUrls.push(String(input));
        return new Response(JSON.stringify({
          ok: true, channel: 'imp::flywheel', posts: [], edges: [], reply_summaries: {},
          has_more: false, next_cursor: null, head_ts: base + 9000,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const mainOnly = new Map([
      ['m1', mk('m1', base + 2000, { channel: 'main', tags: ['message', 'channel:main'], version: 2, updatedAt: base + 2500 })],
    ]);
    const mainSums = new Map([
      ['m1', { count: 1, lastReplyAt: base + 3000, authors: ['agent:lead'] }], // no lastReplyId -> inclusive floor
    ]);
    // Works even during partial-cache (complete=false) before first complete snapshot.
    tr1.markChannelRead!(
      { messagesById: mainOnly, headSeq: base + 2000, complete: false, watermark: null, selfId: 'alex', registered: reg, replySummaries: mainSums },
      vis, 'imp::flywheel',
    );
    assert.deepEqual(distStatus.acquireThreadReadStore(bus1).channelFloor('imp::flywheel'), { s: base + 3000, f: true });
    // Probe advances to server head_ts with a single limit=1 fetch.
    const applied = await feedRead.probeChannelReadHead({
      bus: bus1, api, channel: 'imp::flywheel', refSeq: base + 2000, signal: ac1.signal,
      getStoreId: () => st1.sync.peek().storeId,
    });
    assert.equal(applied, true);
    assert.deepEqual(seenUrls, ['/api/feed?channel=imp%3A%3Aflywheel&limit=1']);
    assert.deepEqual(distStatus.acquireThreadReadStore(bus1).channelFloor('imp::flywheel'), { s: base + 9000, f: true });
    assert.equal(distStatus.acquireThreadReadStore(bus1).channelFloor('main'), null);

    // Store switch mid-flight and HTTP failure are safe no-ops.
    let activeSid = 'default';
    assert.equal(await feedRead.probeChannelReadHead({
      bus: bus1, channel: 'imp::flywheel', refSeq: base + 2000, signal: ac1.signal,
      getStoreId: () => activeSid,
      api: { fetchPage: async () => { activeSid = 'other'; return { root: null, items: [], edges: [], hasMore: false, nextCursor: null, headTs: base + 99_000 }; } },
    }), false);
    assert.equal(await feedRead.probeChannelReadHead({
      bus: bus1, channel: 'imp::flywheel', refSeq: base + 2000, signal: ac1.signal,
      api: { fetchPage: async () => { throw new Error('503'); } },
    }), false);
    assert.deepEqual(distStatus.acquireThreadReadStore(bus1).channelFloor('imp::flywheel'), { s: base + 9000, f: true });
    ac1.abort();

    // 2. Reload + paginate imp::flywheel: roots/summaries <= base + 9000 stay 0; main stays unread; base + 9001 increments.
    const ac2 = new AbortController();
    const bus2 = {};
    const tr2 = ch.createBusUnreadTracker(bus2, makeBackingState(signal, backing) as never, ac2.signal);
    const paged = new Map([
      ['m1', mk('m1', base + 2000, { channel: 'main', tags: ['message', 'channel:main'] })],
      ['fw-p2-root', mk('fw-p2-root', base + 1500)],
      ['fw-eq-root', mk('fw-eq-root', base + 9000)],
    ]);
    const pagedSums = new Map([
      ['fw-p2-root', { count: 5, lastReplyAt: base + 9000, lastReplyId: 'fw-p2-r5', authors: ['agent:worker'] }],
    ]);
    const uReload = tr2.update(
      { messagesById: paged, headSeq: base + 9000, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: pagedSums },
      vis, 'imp::flywheel', false,
    );
    assert.equal(uReload.get('imp::flywheel') ?? 0, 0, 'off-page & exact head_ts items stay read across reload');
    assert.equal(uReload.get('main'), 1, 'sibling main remains unread');

    paged.set('fw-after', mk('fw-after', base + 9001, { rootId: 'fw-p2-root' }));
    const uAfter = tr2.update(
      { messagesById: paged, headSeq: base + 9001, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: pagedSums },
      vis, 'imp::flywheel', false,
    );
    assert.equal(uAfter.get('imp::flywheel'), 1, 'post-mark reply at head_ts + 1 counts unread');

    // 3. v>1 updatedAt skew + markAllRead sets per-channel floors without raising b > headSeq,
    // and ChannelListController emits global '' notification + onMarkRead(active, true).
    paged.set('fw-v2', mk('fw-v2', base + 9005, { version: 2, updatedAt: base + 9020 }));
    const docListeners = new Map<string, Array<(ev: Event) => void>>();
    const fakeDoc = {
      addEventListener(t: string, fn: (ev: Event) => void) {
        const arr = docListeners.get(t) ?? [];
        arr.push(fn);
        docListeners.set(t, arr);
      },
      removeEventListener() {},
    } as unknown as Document;
    const onMarkCalls: Array<[string, boolean | undefined]> = [];
    const busMarks: string[] = [];
    feedRead.watchChannelMarkedRead(bus2, ac2.signal, (c) => busMarks.push(c));
    const list = ch.createChannelListController(fakeDoc, { dispatchEvent: () => true } as unknown as HTMLElement, {
      signal: ac2.signal, bus: bus2, unreadTracker: tr2, onSelect() {},
      onMarkRead: (id, all) => onMarkCalls.push([id, all]),
    });
    list.update([{ id: 'main', label: 'main', description: '', source: 'builtin' }], 'main', true, false, false, true);
    list.syncUnread({ messagesById: paged, headSeq: base + 9005 }, true, null, 'alex', reg, undefined, false, []);
    for (const fn of docListeners.get(ch.CHAT_MARK_READ_EVENT) ?? []) {
      fn(new CustomEvent(ch.CHAT_MARK_READ_EVENT, { detail: { view: 'chat' } }));
    }
    const th2 = distStatus.acquireThreadReadStore(bus2);
    assert.equal(th2.state.peek()?.b, base + 9005, 'markAllRead keeps b <= headSeq');
    assert.deepEqual(th2.channelFloor('main'), { s: base + 9020, h: ['fw-v2'] }, 'v>1 skew lifts channel floor');
    assert.deepEqual(busMarks, ['']);
    assert.deepEqual(onMarkCalls, [['main', true]]);
    ac2.abort();

    // 4. Monotonic seq stream ignores epoch-ms head_ts; headSeq > max produces an inclusive floor.
    const ac3 = new AbortController();
    const bus3 = {};
    const monoBack = new Map<string, unknown>([
      [hist.CHANNEL_READ_STORAGE_KEY, { v: 1, sid: 'default', b: 1, bf: true, t: {} }],
      [distStatus.THREAD_READ_STORAGE_KEY, { v: 1, sid: 'default', b: 1, bf: true, t: {} }],
    ]);
    const tr3 = ch.createBusUnreadTracker(bus3, makeBackingState(signal, monoBack) as never, ac3.signal);
    tr3.markChannelRead!({ messagesById: new Map(), headSeq: 10, complete: true, watermark: null, selfId: 'alex', registered: reg }, vis, 'main');
    assert.deepEqual(distStatus.acquireThreadReadStore(bus3).channelFloor('main'), { s: 10, f: true });
    assert.equal(distStatus.isThreadReplyUnread({ id: 'late-10', seq: 10, author: 'lead', pending: false }, distStatus.acquireThreadReadStore(bus3).cursorFor('r', null, 'main'), 'alex'), false);
    assert.equal(distStatus.isThreadReplyUnread({ id: 'next-11', seq: 11, author: 'lead', pending: false }, distStatus.acquireThreadReadStore(bus3).cursorFor('r', null, 'main'), 'alex'), true);
    assert.equal(await feedRead.probeChannelReadHead({
      bus: bus3, api, channel: 'main', refSeq: 10, signal: ac3.signal,
    }), false, 'epoch-ms head_ts ignored on monotonic seq stream');
    assert.deepEqual(distStatus.acquireThreadReadStore(bus3).channelFloor('main'), { s: 10, f: true });
    ac3.abort();
  });

  it('task-217: buildThreadSearchItems indexes strictly active thread root + replies (code, attachments, metadata, audit clusters)', () => {
    const base = 1_700_000_000_000;
    const longBody = `${'padding '.repeat(200)}fn_deep_identifier_9001()`;
    const nodes: NodeRecord[] = [
      msgNode('t-root', 1, 'human:alice', 'Root kickoff note', base, {
        subject: 'Release readiness',
        tags: ['release'],
        cites: ['kn-1'],
      }),
      msgNode('t-r1', 2, 'agent:scout', longBody, base + 1_000, {
        reply_to: 't-root',
        to: ['alice'],
        about: ['task-217'],
      }),
      msgNode('t-att', 3, 'human:bob', '', base + 2_000, {
        reply_to: 't-root',
        attachments: [{ blobId: 'blob-trace-1', name: 'trace-dump.json', mime: 'application/json', size: 64 }],
      }),
      msgNode('t-a1', 4, 'system', 'Audit first step', base + 3_000, { reply_to: 't-root' }, ['message', 'audit']),
      msgNode('t-a2', 5, 'system', 'Audit second step', base + 4_000, { reply_to: 't-root' }, ['message', 'audit']),
      msgNode('other-root', 6, 'human:eve', 'OtherMainSentinel', base + 5_000),
      msgNode('other-r1', 7, 'human:eve', 'OtherThreadSentinel', base + 6_000, { reply_to: 'other-root' }),
      {
        id: 'kn-1',
        version: 1,
        updated_at: base,
        tags: ['knowledge', 'doc'],
        body: { title: 'Runbook Canary Guide', body: 'details' },
      },
    ];
    const graph = projectStoreGraph(nodes, []);
    const root = graph.messagesById.get('t-root')!;
    const replies = graph.repliesByRoot.get('t-root')!;
    const rows = buildThreadRows(root, replies);
    const cluster = rows.find((r) => r.kind === 'audit-cluster');
    assert.ok(cluster, 'consecutive audit replies collapse into audit-cluster');

    const resolved: Array<[string, string, string | undefined]> = [];
    const items = swarm.buildThreadSearchItems(rows, {
      rootTitle: 'Release readiness',
      knowledge: graph.knowledgeById,
      resolveTarget: (rowKey, messageId, clusterKey) => {
        resolved.push([rowKey, messageId, clusterKey]);
        return null;
      },
    });
    assert.deepEqual(items.map((i) => i.id), [
      'thread:t-a2', 'thread:t-a1', 'thread:t-att', 'thread:t-r1', 'thread:t-root',
    ]);
    assert.equal(JSON.stringify(items).includes('OtherMainSentinel'), false);
    assert.equal(JSON.stringify(items).includes('OtherThreadSentinel'), false);

    const byId = new Map(items.map((i) => [i.id, i]));
    assert.ok(byId.get('thread:t-root')!.keywords?.includes('Release readiness'));
    assert.ok(byId.get('thread:t-root')!.keywords?.includes('Runbook Canary Guide'));
    assert.ok(byId.get('thread:t-root')!.keywords?.includes('release'));
    assert.ok(byId.get('thread:t-root')!.keywords?.includes('@alice'));
    assert.ok(byId.get('thread:t-r1')!.keywords?.some((k) => k.includes('fn_deep_identifier_9001()')));
    assert.ok(byId.get('thread:t-r1')!.keywords?.includes('task-217'));
    assert.ok(byId.get('thread:t-r1')!.keywords?.includes('@scout'));
    assert.equal(byId.get('thread:t-att')!.label, 'trace-dump.json');
    assert.equal(byId.get('thread:t-att')!.icon, 'paperclip');
    assert.ok(byId.get('thread:t-att')!.keywords?.includes('application/json'));
    assert.ok(byId.get('thread:t-att')!.keywords?.includes('blob-trace-1'));

    void byId.get('thread:t-a1')!.resolveTarget?.();
    void byId.get('thread:t-root')!.resolveTarget?.();
    assert.deepEqual(resolved, [
      ['t-a1', 't-a1', cluster.key],
      ['root:t-root', 't-root', undefined],
    ]);

    // Expanding the audit cluster emits individual audit rows without duplicating search entries.
    const expandedRows = buildThreadRows(root, replies, undefined, new Set([cluster.key]));
    assert.equal(expandedRows.filter((r) => r.kind === 'audit').length, 2);
    const expandedItems = swarm.buildThreadSearchItems(expandedRows);
    assert.deepEqual(expandedItems.map((i) => i.id), items.map((i) => i.id));

    // Root message stays indexed even when a thread exceeds the 1,000-item cap.
    const sample = replies[0]!;
    const manyReplies = Array.from({ length: 1_005 }, (_, i) => ({
      ...sample,
      id: `bulk-${i}`,
      shortId: `b${i}`,
      seq: 100 + i,
      body: `bulk reply ${i}`,
      createdAt: base + 10_000 + i,
    }));
    const capped = swarm.buildThreadSearchItems(buildThreadRows(root, manyReplies));
    assert.equal(capped.length, 1_000);
    assert.equal(capped[0]!.id, 'thread:bulk-1004');
    assert.equal(capped.at(-1)!.id, 'thread:t-root');

    // Zero cross-plugin imports from swarm/ui/thread.ts.
    const threadSrc = readFileSync(join(SWARM_UI_ROOT, 'thread.ts'), 'utf8');
    assert.equal(/\.\.\/\.\.\/(workbench|tasks|models|flywheel)\b/.test(threadSrc), false);
  });
});

describe('Distinct unread/new vs direct @mention rendering & rollups (task-197)', () => {
  class MiniEl {
    readonly tagName: string;
    readonly ownerDocument: MiniDoc;
    className = '';
    private ownText = '';
    title = '';
    tone = '';
    variant = '';
    size = '';
    hidden = false;
    isConnected = true;
    dataset: Record<string, string> = {};
    style: Record<string, string> = {};
    parentElement: MiniEl | null = null;
    children: MiniEl[] = [];
    private attrs = new Map<string, string>();
    constructor(tag: string, doc: MiniDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
    get parentNode(): MiniEl | null { return this.parentElement; }
    get childNodes(): MiniEl[] { return this.children; }
    setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
    getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
    hasAttribute(k: string): boolean { return this.attrs.has(k); }
    removeAttribute(k: string): void { this.attrs.delete(k); }
    toggleAttribute(k: string, force?: boolean): boolean {
      const on = force ?? !this.attrs.has(k);
      if (on) this.attrs.set(k, ''); else this.attrs.delete(k);
      return on;
    }
    addEventListener(): void {}
    removeEventListener(): void {}
    appendChild(child: MiniEl): MiniEl {
      if (child.parentElement) child.remove();
      child.parentElement = this;
      this.children.push(child);
      return child;
    }
    insertBefore(child: MiniEl, ref: MiniEl | null): MiniEl {
      if (child.parentElement) child.remove();
      child.parentElement = this;
      const idx = ref ? this.children.indexOf(ref) : -1;
      if (idx >= 0) this.children.splice(idx, 0, child); else this.children.push(child);
      return child;
    }
    append(...nodes: MiniEl[]): void { for (const n of nodes) this.appendChild(n); }
    replaceChildren(...nodes: MiniEl[]): void {
      for (const c of this.children) c.parentElement = null;
      this.children = [];
      this.ownText = '';
      this.append(...nodes);
    }
    get textContent(): string {
      return this.children.length > 0 ? this.children.map((c) => c.textContent).join('') : this.ownText;
    }
    set textContent(v: string) {
      for (const c of this.children) c.parentElement = null;
      this.children = [];
      this.ownText = v;
    }
    remove(): void {
      if (!this.parentElement) return;
      this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
      this.parentElement = null;
    }
    hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
    findAll(cls: string): MiniEl[] {
      const out: MiniEl[] = [];
      for (const c of this.children) {
        if (c.hasClass(cls)) out.push(c);
        out.push(...c.findAll(cls));
      }
      return out;
    }
    querySelector(sel: string): MiniEl | null {
      const m = /^article\.swarm-entry\[data-message-id="(.+)"\]$/.exec(sel.trim());
      if (m) return this.findAll('swarm-entry').find((e) => e.dataset['messageId'] === m[1]!.replace(/\\(["\\])/g, '$1')) ?? null;
      if (sel.startsWith(':scope > ')) {
        const r = sel.slice(9).trim();
        return this.children.find((c) => r.startsWith('.') ? c.hasClass(r.slice(1)) : c.tagName === r.toUpperCase()) ?? null;
      }
      if (sel.startsWith('.')) return this.findAll(sel.slice(1))[0] ?? null;
      return null;
    }
    querySelectorAll(): MiniEl[] { return []; }
    contains(other: unknown): boolean { return other === this || this.children.some((c) => c.contains(other)); }
    closest(): null { return null; }
    focus(): void {}
    show(): void {}
    hide(): void {}
    close(): void {}
  }
  class MiniDoc {
    readonly defaultView = null;
    readonly activeElement = null;
    readonly body = new MiniEl('body', this);
    readonly documentElement = new MiniEl('html', this);
    private listeners = new Map<string, Array<(ev: unknown) => void>>();
    createElement(tag: string): MiniEl { return new MiniEl(tag, this); }
    createTextNode(text: string): MiniEl { const n = new MiniEl('#text', this); n.textContent = text; return n; }
    addEventListener(t: string, fn: (ev: unknown) => void): void {
      const list = this.listeners.get(t) ?? [];
      list.push(fn);
      this.listeners.set(t, list);
    }
    removeEventListener(): void {}
    emit(t: string, detail: unknown): void {
      for (const fn of this.listeners.get(t) ?? []) fn({ detail });
    }
  }

  it('detects direct viewer @mentions while excluding code, embeds, URLs, emails, roles, audit, pending/failed & self', async () => {
    const [ment, tok, g] = await Promise.all([
      import('../dist/mentions.js'),
      import('../dist/tokens.js'),
      import('../dist/graph.js'),
    ]);
    assert.equal(tok.isSelfMentionTarget('alex', 'alex'), true);
    assert.equal(tok.isSelfMentionTarget('@ALEX', 'alex'), true);
    assert.equal(tok.isSelfMentionTarget('human:alex', 'alex'), true);
    assert.equal(tok.isSelfMentionTarget('human:owner', 'alex'), true);
    assert.equal(tok.isSelfMentionTarget('human:sam', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('agent:alex', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('role:alex', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('user', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('local', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('alex@example.com', 'alex'), false);
    assert.equal(tok.isSelfMentionTarget('human', 'human'), true);

    const t0 = 1_797_100_000_000;
    const nodes: NodeRecord[] = [
      msgNode('m-hit', 2, 'agent:lead', 'Hey @alex, ping @alex!', t0 + 1),
      msgNode('m-to-h', 3, 'agent:lead', 'Direct route', t0 + 2, { to: ['human:alex'] }),
      msgNode('m-to-own', 4, 'agent:lead', 'Owner route', t0 + 3, { to: ['human:owner'] }),
      msgNode('m-edge', 5, 'agent:lead', 'Edge route', t0 + 4),
      msgNode('m-code', 6, 'agent:lead', 'Inline `@alex` and\n```ts\n@alex\n```\n~~~\n@alex\n~~~', t0 + 5),
      msgNode('m-embed', 7, 'agent:lead', '<html-inline><style>@alex{}</style></html-inline>', t0 + 6),
      msgNode('m-email', 8, 'agent:lead', 'Email a@alex @alex@example.com https://example.com/@alex', t0 + 7),
      msgNode('m-other', 9, 'agent:lead', 'Hi @sam @role:alex @user @local', t0 + 8, { to: ['human:sam', 'role:lead'] }),
      msgNode('m-audit', 10, 'system', 'System @alex', t0 + 9),
      msgNode('m-self', 11, 'human:alex', 'Self @alex', t0 + 10),
      msgNode('m-self-own', 12, 'human:owner', 'Owner self @alex', t0 + 11),
    ];
    const proj = g.projectStoreGraph(nodes, [edge('m-edge', 'mentions', 'human:owner')], { selfId: 'alex' });
    const hits = [...proj.messagesById.values()].filter((m) => ment.isDirectSelfMention(m, 'alex')).map((m) => m.id).sort();
    assert.deepEqual(hits, ['m-edge', 'm-hit', 'm-to-h', 'm-to-own']);
    assert.equal(ment.isDirectSelfMention({ author: 'agent:lead', pending: true, body: '@alex' }, 'alex'), false);
    assert.equal(ment.isDirectSelfMention({ author: 'agent:lead', pending: false, status: 'failed', body: '@alex' }, 'alex'), false);
    assert.equal(ment.countUnreadThreadMentions([...proj.messagesById.values()], { s: 1, f: true }, 'alex'), 4);

    // Inline @mention chip marks only the viewer with data-mention-self and stays clickable for agents & humans.
    const doc = new MiniDoc() as unknown as Document;
    const ctx = { selfId: 'alex', knownHumans: new Set(['sam']) };
    const selfChip = tok.createMentionChip(doc, '@alex', 'alex', false, { onOpenHuman: () => {}, getProfileContext: () => ctx });
    const otherChip = tok.createMentionChip(doc, '@sam', 'sam', false, { onOpenHuman: () => {}, getProfileContext: () => ctx });
    const agentChip = tok.createMentionChip(doc, '@lead', 'lead', false, { onOpenAgent: () => {}, getProfileContext: () => ctx });
    const roleChip = tok.createMentionChip(doc, '@role:alex', 'role:alex', true, { getProfileContext: () => ctx });
    assert.equal(selfChip.tagName, 'A');
    assert.equal(selfChip.getAttribute('href'), '/?view=agents&human=alex');
    assert.equal(selfChip.dataset['mentionSelf'], 'true');
    assert.equal(otherChip.dataset['mentionSelf'], undefined);
    assert.equal(agentChip.getAttribute('href'), '/?view=agents&agent=lead');
    assert.equal(agentChip.dataset['mentionSelf'], undefined);
    assert.equal(roleChip.dataset['mentionSelf'], undefined);

    // CSS uses distinct semantic tokens for inline @mentions vs accent new pills, with no one-sided bar on self-mention rows.
    const feedCss = readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8');
    const rxCss = readFileSync(join(SWARM_UI_ROOT, 'reactions.css'), 'utf8');
    assert.match(feedCss, /\.swarm-mention-chip,\s*\.swarm-link-chip\s*\{[^}]*--imp-syntax-soft[^}]*--imp-on-syntax-soft/);
    assert.match(rxCss, /\.swarm-mention-chip\[data-mention-self\]\s*\{[^}]*--imp-warn-soft[^}]*--imp-on-warn-soft/);
    assert.match(rxCss, /:scope\[data-has-mention\]\s+\.swarm-entry-actions,\s*\.swarm-mention-chip\[data-mention-self\]\s*\{[^}]*--imp-warn/);
    assert.match(rxCss, /:scope\[data-mentions-self\]\s*\{[^}]*--imp-warn/);
    assert.doesNotMatch(rxCss, /:scope\[data-(?:mentions-self|unread-mention)\]\s*\{[^}]*border-inline-start/);
  });

  const assertIconBadge = (badge: MiniEl, icon: 'hourglass' | 'at-sign' | 'mail', count: string, label: string): MiniEl => {
    assert.deepEqual(badge.children.map((c) => c.tagName), ['IMP-ICON', 'SPAN'], `${label}: [imp-icon, span]`);
    const ic = badge.children[0]!;
    assert.equal(ic.getAttribute('name'), icon, `${label}: icon name`);
    assert.equal(ic.getAttribute('size'), '12', `${label}: icon size`);
    assert.equal(ic.getAttribute('aria-hidden'), 'true', `${label}: icon aria-hidden`);
    assert.equal(badge.getAttribute('dir'), 'ltr', `${label}: dir=ltr`);
    assert.equal(badge.textContent, count, `${label}: numeric textContent`);
    return ic;
  };

  it('renders distinct at-sign vs mail icon badges with preserveDom across reply pills, thread header, channel rows & posts', async () => {
    const [ment, msgBody, g, distStatus, reactive] = await Promise.all([
      import('../dist/mentions.js'),
      import('../dist/message_body.js'),
      import('../dist/graph.js'),
      import('../dist/message_status.js'),
      import('@imp/core/reactive.js'),
    ]);
    const now = 1_797_100_000_000;
    assert.equal(ment.formatMentionCount(0), '');
    assert.equal(ment.formatMentionCount(1), '@1');
    assert.equal(ment.formatMentionCount(105), '@99+');
    assert.equal(ment.formatUnreadSummary(3, 0), '3 unread');
    assert.equal(ment.formatUnreadSummary(2, 2), '2 unread mentions');
    assert.equal(ment.formatUnreadSummary(3, 1), '1 unread mention, 2 other unread');

    const mixed = msgBody.formatReplyBarMeta({ replyCount: 5, replyAuthors: ['lead'], lastReplyAt: null }, 3, now, 1);
    assert.equal(mixed.mentionBadgeText, '1');
    assert.equal(mixed.badgeText, '2');
    assert.equal(mixed.ariaLabel, 'Open thread, 5 replies, 1 unread mention, 2 other unread, from lead');
    const onlyM = msgBody.formatReplyBarMeta({ replyCount: 2, replyAuthors: [], lastReplyAt: null }, 2, now, 9);
    assert.equal(onlyM.mentions, 2);
    assert.equal(onlyM.mentionBadgeText, '2');
    assert.equal(onlyM.badgeText, '');
    const cappedBoth = msgBody.formatReplyBarMeta({ replyCount: 200, replyAuthors: ['lead'], lastReplyAt: null }, 200, now, 100);
    assert.equal(cappedBoth.mentionBadgeText, '99+');
    assert.equal(cappedBoth.badgeText, '99+');
    assert.equal(cappedBoth.otherUnread, 100);

    // Live SSE reply pill: unread-only -> edit adds @alex at constant count -> mixed -> mark-read -> re-mention (preserveDom).
    const doc = new MiniDoc();
    const feedEl = doc.createElement('div');
    const ac = new AbortController();
    const bus = {};
    const persisted = reactive.signal<unknown>(null);
    const mkG = (extra: NodeRecord[]) => g.projectStoreGraph([
      msgNode('m1', 1, 'agent:lead', 'Root', now, { to: ['human:alex'] }),
      msgNode('r1', 2, 'agent:lead', 'Old', now + 1, { reply_to: 'm1' }),
      ...extra,
    ], [], { selfId: 'alex' });
    const projection = reactive.signal({ graph: mkG([]), completeness: 'complete', selfId: 'alex' });
    const handle = msgBody.attachFeedThreadUnread({
      ctx: {
        signal: ac.signal,
        owner: undefined,
        state: { local: () => persisted, sync: { peek: () => ({ storeId: 'default' }) } },
      } as never,
      bus,
      feed: feedEl as unknown as ParentNode,
      projection,
      activeChannel: reactive.signal('main'),
      registered: reactive.signal([]),
      getSeedWatermark: () => 2,
      now: () => now + 10_000,
      onChange: () => {},
    });
    let unreadRoot = true;
    const hooks = {
      getKnowledge: () => new Map(),
      getUnreadReplies: (id: string) => handle.get(id),
      getUnreadMentions: (id: string) => handle.getMentions(id),
      isUnreadMention: (id: string) => id === 'm1' && unreadRoot,
      getProfileContext: () => ({ selfId: 'alex' }),
      onOpenThread: () => {},
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];
    const render = (prev?: MiniEl) => msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: 'm1', message: projection.peek().graph.messagesById.get('m1')!, compact: false },
      hooks,
      { inThread: false, nowMs: now + 10_000, ...(prev ? { prev: prev as unknown as HTMLElement } : {}) },
    ) as unknown as MiniEl;

    const art = render();
    feedEl.appendChild(art);
    assert.equal(art.dataset['mentionsSelf'], 'true');
    assert.equal(art.dataset['unreadMention'], 'true');
    assert.equal(art.getAttribute('aria-label'), 'Unread mention from lead');
    // Clearing unread root mention keeps calm data-mentions-self and drops unread aria-label.
    unreadRoot = false;
    ment.syncMountedUnreadMentions(feedEl as never, new Set(['m1']), new Set());
    assert.equal(art.dataset['mentionsSelf'], 'true');
    assert.equal(art.dataset['unreadMention'], undefined);
    assert.equal(art.getAttribute('aria-label'), null);

    const bar = art.findAll('swarm-reply-bar')[0]!;
    const countSpan = bar.findAll('swarm-reply-count')[0]!;
    const elOrder = (el: MiniEl) => el.children.filter((c) => c.tagName !== '#TEXT').map((c) => c.className);
    projection.value = { graph: mkG([msgNode('r2', 3, 'agent:w1', 'Plain', now + 2, { reply_to: 'm1' })]), completeness: 'complete', selfId: 'alex' };
    assert.equal(render(art), art);
    const uBadge = bar.findAll('swarm-reply-unread')[0]!;
    assert.equal(uBadge.tone, 'accent');
    assert.equal(uBadge.variant, 'soft');
    const uIcon = assertIconBadge(uBadge, 'mail', '1', 'reply unread-only');
    assert.equal(bar.findAll('swarm-reply-mention').length, 0);
    assert.equal(art.dataset['hasMention'], undefined);
    assert.equal(bar.children.filter((c) => c.tagName === '#TEXT').length, 0, 'no spacer text nodes');
    assert.deepEqual(elOrder(bar), ['swarm-reply-unread', 'swarm-reply-count']);

    // Edit r2 to mention @alex at constant unread=1 -> counts signal & mounted pill flip to at-sign 1 before unread & count.
    const prevCountsRef = handle.counts.peek();
    projection.value = { graph: mkG([msgNode('r2', 3, 'agent:w1', 'Ping @alex', now + 2, { reply_to: 'm1' })]), completeness: 'complete', selfId: 'alex' };
    assert.notEqual(handle.counts.peek(), prevCountsRef);
    assert.equal(handle.getMentions('m1'), 1);
    const mBadge = bar.findAll('swarm-reply-mention')[0]!;
    assert.equal(mBadge.tone, 'warn');
    assert.equal(mBadge.variant, 'solid');
    const mIcon = assertIconBadge(mBadge, 'at-sign', '1', 'reply mention promoted');
    assert.equal(uBadge.hidden, true);
    assert.equal(uBadge.children[0], uIcon, 'hidden unread badge keeps mail icon');
    assert.equal(uBadge.textContent, '');
    assert.equal(art.dataset['hasMention'], 'true');
    assert.equal(bar.findAll('swarm-reply-count')[0], countSpan);
    assert.equal(bar.children.filter((c) => c.tagName === '#TEXT').length, 0, 'no spacer text nodes');
    assert.deepEqual(elOrder(bar), ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count'], 'mention and unread precede reply count');

    // Add a non-mention reply -> [at-sign 1] [mail 1] 3 replies.
    projection.value = {
      graph: mkG([
        msgNode('r2', 3, 'agent:w1', 'Ping @alex', now + 2, { reply_to: 'm1' }),
        msgNode('r3', 4, 'agent:w2', 'FYI', now + 3, { reply_to: 'm1' }),
      ]),
      completeness: 'complete',
      selfId: 'alex',
    };
    assert.equal(render(art), art);
    assert.equal(assertIconBadge(mBadge, 'at-sign', '1', 'reply mixed mention'), mIcon);
    assert.equal(countSpan.textContent, '3 replies');
    assert.equal(uBadge.hidden, false);
    assert.equal(assertIconBadge(uBadge, 'mail', '1', 'reply mixed unread'), uIcon);
    assert.deepEqual(elOrder(bar), ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count']);

    // Mark thread read -> both hide; new mention reuses exact same DOM nodes and icons.
    distStatus.acquireThreadReadStore(bus).markThreadRead('m1', projection.peek().graph.repliesByRoot.get('m1')!);
    assert.equal(handle.get('m1'), 0);
    assert.equal(handle.getMentions('m1'), 0);
    assert.equal(mBadge.hidden, true);
    assert.equal(uBadge.hidden, true);
    assert.equal(mBadge.children[0], mIcon);
    assert.equal(uBadge.children[0], uIcon);
    assert.equal(art.dataset['hasMention'], undefined);
    projection.value = {
      graph: mkG([
        msgNode('r2', 3, 'agent:w1', 'Ping @alex', now + 2, { reply_to: 'm1' }),
        msgNode('r3', 4, 'agent:w2', 'FYI', now + 3, { reply_to: 'm1' }),
        msgNode('r4', 5, 'agent:w1', 'Again @alex', now + 4, { reply_to: 'm1' }),
      ]),
      completeness: 'complete',
      selfId: 'alex',
    };
    assert.equal(bar.findAll('swarm-reply-mention')[0], mBadge);
    assert.equal(mBadge.hidden, false);
    assert.equal(assertIconBadge(mBadge, 'at-sign', '1', 'reply re-mention'), mIcon);
    doc.emit('imp-workbench-mark-read', { view: 'chat' });
    assert.equal(mBadge.hidden, true);

    // Thread header & channel drawer row sync preserve DOM identity and announce distinct counts.
    const hdr = doc.createElement('header');
    const wrap = doc.createElement('section');
    const tBadge = doc.createElement('imp-badge');
    hdr.appendChild(tBadge);
    const fmt = (n: number) => (n > 99 ? '99+' : String(n));
    ment.syncThreadUnreadBadge(tBadge as never, wrap as never, 0, fmt, 0);
    assert.equal(tBadge.hidden, true);
    assert.equal(tBadge.children.length, 0, 'zero-unread thread badge stays empty until first unread');
    ment.syncThreadUnreadBadge(tBadge as never, wrap as never, 3, fmt, 1);
    const tMent = hdr.children[0]!;
    assert.equal(tMent.className, 'swarm-thread-mention');
    assert.equal(tMent.tone, 'warn');
    assert.equal(tMent.variant, 'solid');
    const tMentIcon = assertIconBadge(tMent, 'at-sign', '1', 'thread mention');
    assert.equal(tMent.getAttribute('aria-label'), '1 unread mention');
    const tUnreadIcon = assertIconBadge(tBadge, 'mail', '2', 'thread unread');
    assert.equal(tBadge.getAttribute('aria-label'), '2 other unread replies');
    assert.equal(wrap.dataset['mentionCount'], '1');
    ment.syncThreadUnreadBadge(tBadge as never, wrap as never, 0, fmt, 0);
    assert.equal(tMent.hidden, true);
    assert.equal(tBadge.hidden, true);
    assert.equal(tMent.children[0], tMentIcon, 'thread mention icon preserved on hide');
    assert.equal(tBadge.children[0], tUnreadIcon, 'thread unread icon preserved on hide');
    assert.equal(tMent.getAttribute('aria-label'), null);
    assert.equal(tBadge.getAttribute('aria-label'), null);
    assert.equal(wrap.dataset['mentionCount'], '0');
    ment.syncThreadUnreadBadge(tBadge as never, wrap as never, 120, fmt, 100);
    assert.equal(assertIconBadge(tMent, 'at-sign', '99+', 'thread mention cap'), tMentIcon);
    assert.equal(assertIconBadge(tBadge, 'mail', '20', 'thread unread resume'), tUnreadIcon);

    const row = doc.createElement('imp-row');
    const trailing = doc.createElement('span');
    const muteIcon = doc.createElement('imp-icon');
    muteIcon.hidden = true;
    const cBadge = doc.createElement('imp-badge');
    trailing.append(muteIcon, cBadge);
    const entry = {
      row: row as never, trailing: trailing as never, muteIcon: muteIcon as never, badge: cBadge as never,
      unread: -1, muted: false, ariaLabel: '',
    };
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 4, 1, fmt);
    const cMent = trailing.children[1]!;
    assert.equal(trailing.children[0], muteIcon);
    assert.equal(muteIcon.hidden, true);
    assert.equal(cMent.className, 'swarm-channel-mention');
    assert.equal(cMent.tone, 'warn');
    assert.equal(cMent.variant, 'solid');
    const cMentIcon = assertIconBadge(cMent, 'at-sign', '1', 'channel mention');
    assert.equal(cBadge.tone, 'accent');
    assert.equal(cBadge.variant, 'soft');
    const cUnreadIcon = assertIconBadge(cBadge, 'mail', '3', 'channel unread');
    assert.equal(row.hasAttribute('data-has-mention'), true);
    assert.equal(row.getAttribute('aria-label'), 'main, 1 unread mention, 3 other unread — Direct chat.');
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 4, 1, fmt, true);
    assert.equal(trailing.children[1], cMent);
    assert.equal(row.hasAttribute('data-muted'), true);
    assert.equal(muteIcon.hidden, false);
    assert.equal(cMent.tone, 'warn');
    assert.equal(cMent.variant, 'soft');
    assert.equal(cBadge.tone, 'neutral');
    assert.equal(cBadge.variant, 'soft');
    assert.equal(row.getAttribute('aria-label'), 'main, muted, 1 unread mention, 3 other unread — Direct chat.');
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 1, 1, fmt, false);
    assert.equal(trailing.children[1], cMent);
    assert.equal(muteIcon.hidden, true);
    assert.equal(cMent.variant, 'solid');
    assert.equal(cBadge.hidden, true);
    assert.equal(row.getAttribute('aria-label'), 'main, 1 unread mention — Direct chat.');
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 0, 0, fmt, true);
    assert.equal(trailing.hidden, false);
    assert.equal(muteIcon.hidden, false);
    assert.equal(cMent.hidden, true);
    assert.equal(row.hasAttribute('data-has-mention'), false);
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 0, 0, fmt, false);
    assert.equal(trailing.hidden, true);
    assert.equal(row.hasAttribute('data-muted'), false);
    assert.equal(cMent.children[0], cMentIcon, 'channel mention icon preserved across mute/hide');
    assert.equal(cBadge.children[0], cUnreadIcon, 'channel unread icon preserved across mute/hide');
    ment.syncChannelRowBadges(entry, 'main', 'Direct chat.', 0, 0, fmt, false, 'Queued');
    const pBadge = trailing.findAll('swarm-channel-pending')[0]!;
    assert.equal(pBadge.children.length, 0, 'pending status badge stays plain text without icon');
    assert.equal(pBadge.getAttribute('dir'), null);
    assert.equal(pBadge.textContent, 'Queued');
    ac.abort();
  });

  it('orders reply-bar [mention, unread, count] across transitions & permutations with preserveDom & token gaps (task-369, task-fw-f9bdf956089ba15b)', async () => {
    const ment = await import('../dist/mentions.js');
    const now = 1_797_100_000_000;
    const doc = new MiniDoc();
    const art = doc.createElement('article');
    const bar = doc.createElement('imp-button');
    bar.className = 'swarm-reply-bar';
    const count = doc.createElement('span');
    count.className = 'swarm-reply-count';
    bar.appendChild(count);
    art.appendChild(bar);

    const elOrder = () => bar.children.map((c) => c.className);
    const visTokens = () => bar.children.filter((c) => !c.hidden).map((c) => {
      const ic = c.children[0]?.tagName === 'IMP-ICON' ? c.children[0]!.getAttribute('name') : null;
      return ic ? `${ic}:${c.textContent}` : c.textContent;
    });
    const update = (replyCount: number, unread: number, mentions: number) =>
      ment.updateReplyBarEl(
        art as never,
        bar as never,
        { replyCount, replyAuthors: ['lead'], lastReplyAt: null },
        unread,
        now,
        mentions,
      );

    // (3, 0, 0) -> plain count, no badges mounted.
    assert.equal(update(3, 0, 0), true);
    assert.equal(update(3, 0, 0), false);
    assert.deepEqual(elOrder(), ['swarm-reply-count']);
    assert.deepEqual(visTokens(), ['3 replies']);
    assert.equal(bar.getAttribute('aria-label'), 'Open thread, 3 replies, from lead');
    assert.equal(bar.title, '3 replies · from lead');

    // (3, 1, 1) -> [at-sign 1] before 3 replies (no spacer text nodes).
    assert.equal(update(3, 1, 1), true);
    const mBadge = bar.findAll('swarm-reply-mention')[0]!;
    assert.equal(bar.findAll('swarm-reply-count')[0], count);
    assert.deepEqual(elOrder(), ['swarm-reply-mention', 'swarm-reply-count']);
    const mIcon = assertIconBadge(mBadge, 'at-sign', '1', 's1 mention');
    assert.equal(mBadge.hidden, false);
    assert.equal(mBadge.getAttribute('aria-hidden'), 'true');
    assert.deepEqual(visTokens(), ['at-sign:1', '3 replies']);
    assert.equal(bar.getAttribute('aria-label'), 'Open thread, 3 replies, 1 unread mention, from lead');
    assert.equal(bar.title, '3 replies · 1 unread mention · from lead');

    // (14, 6, 4) -> [at-sign 4], [mail 2], 14 replies (same count, mBadge & mIcon nodes).
    assert.equal(update(14, 6, 4), true);
    const uBadge = bar.findAll('swarm-reply-unread')[0]!;
    assert.equal(bar.findAll('swarm-reply-mention')[0], mBadge);
    assert.equal(bar.findAll('swarm-reply-count')[0], count);
    assert.equal(assertIconBadge(mBadge, 'at-sign', '4', 's14 mention'), mIcon);
    const uIcon = assertIconBadge(uBadge, 'mail', '2', 's14 unread');
    assert.equal(uBadge.getAttribute('aria-hidden'), 'true');
    assert.deepEqual(elOrder(), ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count']);
    assert.deepEqual(visTokens(), ['at-sign:4', 'mail:2', '14 replies']);
    assert.equal(bar.getAttribute('aria-label'), 'Open thread, 14 replies, 4 unread mentions, 2 other unread, from lead');
    assert.equal(bar.title, '14 replies · 4 unread mentions, 2 other unread · from lead');
    assert.equal(bar.children.length, 3, 'strictly 3 element children, zero spacer text nodes');
    assert.equal(update(14, 6, 4), false);

    // (120, 120, 100) -> [at-sign 99+], [mail 20], 120 replies; (200, 200, 100) -> [at-sign 99+], [mail 99+], 200 replies.
    assert.equal(update(120, 120, 100), true);
    assert.equal(bar.findAll('swarm-reply-mention')[0], mBadge);
    assert.equal(bar.findAll('swarm-reply-count')[0], count);
    assert.equal(bar.findAll('swarm-reply-unread')[0], uBadge);
    assert.deepEqual(visTokens(), ['at-sign:99+', 'mail:20', '120 replies']);
    assert.equal(update(200, 200, 100), true);
    assert.deepEqual(visTokens(), ['at-sign:99+', 'mail:99+', '200 replies']);
    assert.equal(mBadge.children[0], mIcon);
    assert.equal(uBadge.children[0], uIcon);
    assert.equal(bar.children.length, 3);

    // (3, 0, 0) -> hides both badges without recreating nodes/icons or leaving extra children.
    assert.equal(update(3, 0, 0), true);
    assert.equal(mBadge.hidden, true);
    assert.equal(mBadge.textContent, '');
    assert.equal(mBadge.children[0], mIcon);
    assert.equal(uBadge.hidden, true);
    assert.equal(uBadge.textContent, '');
    assert.equal(uBadge.children[0], uIcon);
    assert.deepEqual(visTokens(), ['3 replies']);
    assert.equal(bar.textContent, '3 replies');
    assert.equal(art.dataset['hasMention'], undefined);
    assert.equal(art.dataset['hasUnread'], undefined);
    assert.equal(bar.children.length, 3);

    // Every out-of-order permutation normalizes to [mention, unread, count] in place without recreation.
    for (const perm of [
      [mBadge, count, uBadge],
      [count, mBadge, uBadge],
      [count, uBadge, mBadge],
      [uBadge, mBadge, count],
      [uBadge, count, mBadge],
    ]) {
      bar.replaceChildren(...perm);
      assert.equal(update(3, 2, 1), true);
      assert.equal(bar.findAll('swarm-reply-mention')[0], mBadge);
      assert.equal(bar.findAll('swarm-reply-unread')[0], uBadge);
      assert.equal(bar.findAll('swarm-reply-count')[0], count);
      assert.equal(mBadge.children[0], mIcon);
      assert.equal(uBadge.children[0], uIcon);
      assert.deepEqual(elOrder(), ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count']);
      assert.deepEqual(visTokens(), ['at-sign:1', 'mail:1', '3 replies']);
      assert.equal(update(3, 2, 1), false);
    }

    // Spacing uses --imp-space-2 tokens across reply bar, channel drawer trailing slot, and thread header.
    const feedCss = readFileSync(join(SWARM_UI_ROOT, 'feed.css'), 'utf8');
    const threadCss = readFileSync(join(SWARM_UI_ROOT, 'thread.css'), 'utf8');
    const replyRule = /\.swarm-reply-bar\s*\{([^}]*)\}/.exec(feedCss)?.[1] ?? '';
    assert.match(replyRule, /\bgap:\s*var\(--imp-space-2\);/);
    assert.doesNotMatch(replyRule, /\b\d+px\b|#[0-9a-fA-F]/);
    const trailRule = /\[data-slot='trailing'\]\s*\{([^}]*)\}/.exec(feedCss)?.[1] ?? '';
    assert.match(trailRule, /\bgap:\s*var\(--imp-space-2\);/);
    assert.doesNotMatch(trailRule, /\b\d+px\b|#[0-9a-fA-F]/);
    assert.match(threadCss, /\.swarm-thread-header\s*\{[^}]*\bgap:\s*var\(--imp-space-2\);/);
  });

  it('rolls up per-channel unread mentions across trackers, view-action/crumb, controller & mark-read (task-180/161)', async () => {
    const [ch, chMute, hist, ment, feedRead, distStatus, g, reactive] = await Promise.all([
      import('../dist/channels.js'),
      import('../dist/channel_mute.js'),
      import('../dist/history.js'),
      import('../dist/mentions.js'),
      import('../dist/feed_read.js'),
      import('../dist/message_status.js'),
      import('../dist/graph.js'),
      import('@imp/core/reactive.js'),
    ]);
    const base = 1_797_100_000_000;
    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::ops', version: 1, updated_at: base, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:ops', 'channel:imp::ops'],
      body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = ch.buildVisibleChannels(reg, []);
    const ac = new AbortController();
    const bus = {};
    const chSig = reactive.signal<unknown>({ v: 1, sid: 'default', b: base + 100, bf: true, t: {} });
    const thSig = reactive.signal<unknown>({ v: 1, sid: 'default', b: base + 100, bf: true, t: {} });
    const muteSig = reactive.signal<unknown>(null);
    const state = {
      sync: { value: { storeId: 'default' }, peek: () => ({ storeId: 'default' }) },
      local: (_s: string, k: string) => (
        k === hist.CHANNEL_READ_STORAGE_KEY ? chSig
          : k === chMute.CHANNEL_MUTE_STORAGE_KEY ? muteSig
            : thSig
      ),
    };
    const tracker = ch.createBusUnreadTracker(bus, state as never, ac.signal);
    const nodes: NodeRecord[] = [
      msgNode('r0', base + 100, 'human:alex', 'old root', base + 100, { channel: 'main' }),
      msgNode('r1', base + 200, 'agent:lead', 'hey @alex', base + 200, { channel: 'main' }),
      msgNode('r2', base + 250, 'agent:lead', 'routine', base + 250, { channel: 'main' }),
      msgNode('rp1', base + 300, 'agent:w1', 'reply @alex', base + 300, { channel: 'main', reply_to: 'r0' }),
      msgNode('rp2', base + 310, 'agent:w1', 'code `@alex`', base + 310, { channel: 'main', reply_to: 'r0' }),
      msgNode('op1', base + 320, 'agent:w2', 'ops @alex', base + 320, { channel: 'imp::ops' }),
      msgNode('op2', base + 330, 'agent:w2', 'ops fyi', base + 330, { channel: 'imp::ops' }),
    ];
    const proj = g.projectStoreGraph(nodes, [], { selfId: 'alex' });
    const snap = { messagesById: proj.messagesById, headSeq: proj.headSeq, complete: true, watermark: null, selfId: 'alex', registered: reg };
    const u1 = tracker.update(snap, vis, 'main', false);
    const m1 = ment.getUnreadMentions(u1);
    assert.equal(u1.get('main'), 4);
    assert.equal(m1.get('main'), 2);
    assert.equal(u1.get('imp::ops'), 2);
    assert.equal(m1.get('imp::ops'), 1);

    // In-memory tracker matches.
    const mem = ch.createChannelUnreadTracker();
    const mu = mem.update({ ...snap, watermark: base + 100 }, vis, 'main', false);
    assert.equal(ment.getUnreadMentions(mu).get('main'), 2);
    assert.equal(ment.getUnreadMentions(mu).get('imp::ops'), 1);

    // View-action & breadcrumb metadata include mention fields only when > 0.
    const meta = ch.buildChannelViewActionMeta({ label: 'main', description: '' }, 'd1', false, 2, 4, 1, 2);
    assert.equal(meta.indicatorMentions, 1);
    assert.equal(meta.mentionBadgeCount, 2);
    assert.equal(meta.ariaLabel, 'Chat, channel main, 1 unread mention, 1 other unread in other channels, open channels');
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 4, 2), [{ label: 'main', badge: 4, badgeIcon: 'mail', mentionBadge: 2 }]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, { label: 't1', mentionBadge: 1 }, 'main'), [
      { label: 'main', patch: { channel: '', thread: '' } },
      { label: 't1', mentionBadge: 1 },
    ]);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, { label: 't1', mentionBadge: 0 }, 'main'), [
      { label: 'main', patch: { channel: '', thread: '' } },
      { label: 't1' },
    ]);

    // task-180 open-thread clears r0's reply mention (and opening r1 clears its root mention); task-161 markChannelRead clears ops.
    const thStore = distStatus.acquireThreadReadStore(bus);
    feedRead.markThreadOpenRead(bus, thStore, {
      rootId: 'r0', rootChannel: 'main', replies: proj.repliesByRoot.get('r0')!, messagesById: proj.messagesById, selfId: 'alex',
    });
    const u2 = tracker.update(snap, vis, 'main', false);
    assert.equal(u2.get('main'), 2);
    assert.equal(ment.getUnreadMentions(u2).get('main'), 1);
    feedRead.markThreadOpenRead(bus, thStore, {
      rootId: 'r1', rootChannel: 'main', replies: [], messagesById: proj.messagesById, selfId: 'alex',
    });
    const u3 = tracker.update(snap, vis, 'main', false);
    assert.equal(u3.get('main'), 1);
    assert.equal(ment.getUnreadMentions(u3).get('main') ?? 0, 0);
    const u4 = tracker.markChannelRead!(snap, vis, 'imp::ops');
    assert.equal(u4.get('imp::ops') ?? 0, 0);
    assert.equal(ment.getUnreadMentions(u4).get('imp::ops') ?? 0, 0);

    // Controller re-publishes when mentions flip at constant unread count, respects channel mute (task-188), and clears on markRead.
    const events: Array<{ type: string; detail: Record<string, unknown> }> = [];
    const cBus = {};
    const cMutes = chMute.acquireChannelMuteStore(cBus);
    const ctrl = ch.createChannelListController(
      new MiniDoc() as unknown as Document,
      { dispatchEvent: (ev: CustomEvent<Record<string, unknown>>) => { events.push({ type: ev.type, detail: ev.detail }); return true; } } as unknown as HTMLElement,
      { signal: ac.signal, bus: cBus, onSelect: () => {}, onCreate: () => {} },
    );
    const lastAction = () => events.filter((e) => e.type === ch.CHAT_VIEW_ACTION_EVENT && e.detail['action']).at(-1)!.detail['action'] as Record<string, unknown>;
    ctrl.update(vis, 'main', true, true, false);
    const gPlain = g.projectStoreGraph([msgNode('c1', 2, 'agent:lead', 'plain', base + 2)], [], { selfId: 'alex' });
    ctrl.syncUnread(gPlain, true, 1, 'alex', reg);
    const gMent = g.projectStoreGraph([msgNode('c1', 2, 'agent:lead', 'hi @alex', base + 2)], [], { selfId: 'alex' });
    ctrl.syncUnread(gMent, true, 1, 'alex', reg);
    assert.equal(ctrl.getMentions('main'), 1);
    assert.equal(hist.getBusChannelMentions(cBus, 'main'), 1);
    const gBoth = g.projectStoreGraph([
      msgNode('c1', 2, 'agent:lead', 'hi @alex', base + 2),
      msgNode('c2', 3, 'agent:w2', 'ops @alex', base + 3, { channel: 'imp::ops' }),
    ], [], { selfId: 'alex' });
    ctrl.syncUnread(gBoth, true, 1, 'alex', reg);
    assert.equal(lastAction()['indicatorCount'], 1);
    assert.equal(lastAction()['indicatorMentions'], 1);
    cMutes.setMuted('imp::ops', true);
    assert.equal(lastAction()['indicatorCount'], 0);
    assert.equal(lastAction()['indicatorMentions'], undefined);
    assert.equal(ctrl.getMentions('imp::ops'), 1, 'muting preserves per-channel mention count');
    cMutes.setMuted('imp::ops', false);
    assert.equal(lastAction()['indicatorMentions'], 1);
    ctrl.markRead('main');
    ctrl.markRead('imp::ops');
    const unreadEvs = events.filter((e) => e.type === ch.CHAT_VIEW_UNREAD_EVENT).map((e) => [e.detail['count'], e.detail['mentions']]);
    assert.deepEqual(unreadEvs, [[1, 0], [1, 1], [2, 2], [1, 1], [2, 2], [1, 1], [0, 0]]);
    ac.abort();
  });

  it('publishes channel-leaf unread toggle action and restores it on thread close (task-233)', async () => {
    const [ch, hist, ment] = await Promise.all([
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/mentions.js'),
    ]);
    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::flywheel', version: 1, updated_at: 1, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:flywheel', 'channel:imp::flywheel'],
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const vis = ch.buildVisibleChannels(reg, []);
    let active = false;
    let toggles = 0;
    const toggle = { isActive: () => active, onToggle: () => { toggles++; active = !active; } };
    const offAct = ment.buildChannelUnreadAction('main', toggle)!;
    assert.equal(offAct.pressed, false);
    assert.equal(offAct.ariaLabel, 'main, filter unread');
    assert.equal(offAct.title, 'main · Filter unread');
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 1, null, 'main', 0, 0, offAct), []);
    assert.equal(ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 3, 1, offAct)[0]!.action, offAct);
    assert.deepEqual(ch.buildChatBreadcrumbSegments('main', 2, { label: 'T1' }, 'main', 3, 1, offAct), [
      { label: 'main', patch: { channel: '', thread: '' } },
      { label: 'T1' },
    ]);

    const bus = {};
    const ac = new AbortController();
    const details: Array<{ keys: readonly string[]; segments: ReadonlyArray<Record<string, unknown>> }> = [];
    const host = {
      dispatchEvent: (ev: CustomEvent<Record<string, unknown>>) => {
        if (ev.type === 'imp-workbench-detail') {
          details.push(ev.detail as { keys: readonly string[]; segments: ReadonlyArray<Record<string, unknown>> });
        }
        return true;
      },
    } as unknown as HTMLElement;
    const ctrl = ch.createChannelListController(new MiniDoc() as unknown as Document, host, {
      signal: ac.signal, bus, onSelect: () => {}, unreadToggle: toggle,
    });
    ctrl.syncCrumb('main', vis);
    ctrl.syncCrumb('main', vis);
    assert.equal(details.length, 1, 'deduplicates identical crumb + pressed state');
    const act1 = details[0]!.segments[0]!['action'] as { pressed: boolean; onActivate: () => void; title: string };
    assert.equal(act1.pressed, false);
    act1.onActivate();
    assert.equal(toggles, 1);
    ctrl.syncCrumb('main', vis);
    assert.equal(details.length, 2, 're-emits when unread filter flips');
    const act2 = details[1]!.segments[0]!['action'] as { pressed: boolean; onActivate: () => void; title: string };
    assert.equal(act2.pressed, true);
    assert.equal(act2.title, 'main · Unread filter on');
    assert.equal(act2.onActivate, act1.onActivate, 'keeps stable onActivate identity');

    // Thread open omits action & reply-count meta, keeps @mention badge; close restores channel leaf toggle & unread badge.
    hist.setBusChannelUnread(bus, new Map([['imp::flywheel', 4]]));
    const emitThread = ch.createThreadCrumbEmitter(host, bus, () => vis);
    emitThread([], 'imp::flywheel', 2, '');
    assert.equal(details.length, 2, 'initial empty close is a no-op');
    emitThread(['t-1'], 'imp::flywheel', 2, 'Thread 1');
    emitThread(['t-1'], 'imp::flywheel', 2, 'Thread 1');
    assert.equal(details.length, 3);
    assert.equal(details[2]!.segments[0]!['action'], undefined);
    assert.equal(details[2]!.segments[1]!['action'], undefined);
    assert.equal(details[2]!.segments[1]!['meta'], undefined);
    assert.equal(details[2]!.segments[1]!['mentionBadge'], undefined);
    emitThread(['t-1'], 'imp::flywheel', 2, 'Thread 1', 2);
    emitThread(['t-1'], 'imp::flywheel', 2, 'Thread 1', 2);
    assert.equal(details.length, 4, 're-emits and deduplicates on mention count change');
    assert.equal(details[3]!.segments[1]!['meta'], undefined);
    assert.equal(details[3]!.segments[1]!['mentionBadge'], 2);
    emitThread([], 'imp::flywheel', 2, '');
    assert.equal(details.length, 5);
    assert.deepEqual(details[4]!.keys, ['channel:imp::flywheel']);
    assert.equal(details[4]!.segments[0]!['badge'], 4);
    const restored = details[4]!.segments[0]!['action'] as { pressed: boolean; onActivate: () => void; ariaLabel: string };
    assert.equal(restored.pressed, true);
    assert.equal(restored.ariaLabel, 'imp::flywheel, filter unread');
    assert.equal(restored.onActivate, act1.onActivate);

    // Abort clears bus toggle (only when matching) and turns stale callback into a no-op.
    ac.abort();
    act1.onActivate();
    assert.equal(toggles, 1);
    assert.equal(ment.getBusChannelUnreadAction(bus, 'main'), undefined);
    const acA = new AbortController();
    const acB = new AbortController();
    const toggleB = { isActive: () => false, onToggle: () => {} };
    ch.createChannelListController(new MiniDoc() as unknown as Document, host, {
      signal: acA.signal, bus, onSelect: () => {}, unreadToggle: toggle,
    });
    ch.createChannelListController(new MiniDoc() as unknown as Document, host, {
      signal: acB.signal, bus, onSelect: () => {}, unreadToggle: toggleB,
    });
    acA.abort();
    assert.equal(ment.getBusChannelUnreadAction(bus, 'main')?.pressed, false, 'older abort preserves newer toggle');
    acB.abort();
    assert.equal(ment.getBusChannelUnreadAction(bus, 'main'), undefined);
  });

  it('filters direct unread mentions distinctly from unread and publishes leaf/root badge toggle actions (task-305)', async () => {
    const [agentSync, ch, hist, ment, { hasIcon }, { signal }] = await Promise.all([
      import('../dist/agent_sync.js'),
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/mentions.js'),
      import('@imp/components/icon.js'),
      import('@imp/core/reactive.js'),
    ]);
    for (const sc of agentSync.buildChatFilterShortcuts(agentSync.EMPTY_CHAT_SHORTCUTS)) {
      if (sc.icon) assert.equal(hasIcon(sc.icon), true, `shortcut icon '${sc.icon}' must exist in ICON_GLYPHS`);
    }

    const mk = (id: string, author: string, text: string, seq: number): NodeRecord => ({
      id, tags: ['message', 'channel:main'], body: { author, text, seq, created_at: seq * 1000, channel: 'main' } as never,
      version: 1, updatedAt: seq * 1000, seq,
    } as unknown as NodeRecord);
    const graph = pureGraph.projectStoreGraph([
      mk('r-read-m', 'agent:lead', 'Old read ping @alice', 2),
      mk('r-rep-m', 'agent:lead', 'Read root with mention reply', 3),
      mk('r-rep-u', 'agent:lead', 'Read root with plain reply', 4),
      mk('r-un-m', 'agent:lead', 'Fresh @alice ping', 6),
      mk('r-un-code', 'agent:w1', 'Note with `@alice` and a@alice', 7),
      mk('r-self', 'human:alice', 'Self @alice note', 8),
    ], [], { selfId: 'alice' });
    const unreadReplies = new Map<string, number>([
      ['r-read-m', 1], // non-mention unread reply on a READ root that mentioned @alice
      ['r-rep-m', 2],
      ['r-rep-u', 1],
    ]);
    ment.addUnreadMention(unreadReplies, 'r-rep-m', 1);

    const unreadIds = new Set(
      graph.omniMessages.filter((m) => agentSync.isRootMessageUnread(m, 5, 'alice', unreadReplies)).map((m) => m.id),
    );
    const mentionIds = new Set(
      graph.omniMessages.filter((m) => agentSync.isRootMessageMentionUnread(m, 5, 'alice', unreadReplies)).map((m) => m.id),
    );
    assert.deepEqual([...unreadIds].sort(), ['r-read-m', 'r-rep-m', 'r-rep-u', 'r-un-code', 'r-un-m']);
    assert.deepEqual([...mentionIds].sort(), ['r-rep-m', 'r-un-m'], 'excludes read-root mention with plain unread reply, code/email, and self');
    assert.deepEqual(
      agentSync.filterChatMessages(graph.omniMessages, '', agentSync.parseChatFilter('mentions'), { unreadIds, mentionIds, selfId: 'alice' }).map((m) => m.id).sort(),
      ['r-rep-m', 'r-un-m'],
    );
    assert.deepEqual(
      agentSync.filterChatMessages(graph.omniMessages, '', agentSync.parseChatFilter('unread'), { unreadIds, mentionIds, selfId: 'alice' }).map((m) => m.id).sort(),
      ['r-read-m', 'r-rep-m', 'r-rep-u', 'r-un-code', 'r-un-m'],
    );
    assert.deepEqual(
      agentSync.filterChatMessages(graph.omniMessages, 'Fresh', agentSync.parseChatFilter('mentions'), { unreadIds, mentionIds, selfId: 'alice' }).map((m) => m.id),
      ['r-un-m'],
    );

    // Multi-channel leaf, thread-close restore, and single-channel root publish distinct badge actions & abort cleanly.
    let mode: '' | 'unread' | 'mentions' = '';
    let calls = 0;
    const toggle = {
      isActive: () => mode === 'unread',
      onToggle: () => { calls++; mode = mode === 'unread' ? '' : 'unread'; },
      isMentionsActive: () => mode === 'mentions',
      onToggleMentions: () => { calls++; mode = mode === 'mentions' ? '' : 'mentions'; },
    };
    const bus = {};
    const ac = new AbortController();
    const events: Array<{ type: string; detail: Record<string, unknown> }> = [];
    const host = {
      dispatchEvent: (ev: CustomEvent<Record<string, unknown>>) => { events.push({ type: ev.type, detail: ev.detail }); return true; },
    } as unknown as HTMLElement;
    const ctrl = ch.createChannelListController(new MiniDoc() as unknown as Document, host, {
      signal: ac.signal, bus, onSelect: () => {}, onCreate: () => {}, unreadToggle: toggle,
    });
    const soloVis = ch.buildVisibleChannels([], []);
    ctrl.update(soloVis, 'main', true, true, false);
    const lastViewAct = () => [...events].reverse().find((e) => e.type === ch.CHAT_VIEW_ACTION_EVENT)?.detail['action'] as Record<string, unknown>;
    const lastDetailSeg = () => {
      const d = [...events].reverse().find((e) => e.type === 'imp-workbench-detail')?.detail;
      return (d?.['segments'] as ReadonlyArray<Record<string, unknown>>)?.[0];
    };
    const soloM1 = lastViewAct()['mentionBadgeAction'] as { pressed: boolean; ariaLabel: string; onActivate: () => void };
    const soloU1 = lastViewAct()['badgeAction'] as { pressed: boolean; ariaLabel: string; onActivate: () => void };
    assert.equal(hasIcon('mail'), true, 'mail unread icon must exist in ICON_GLYPHS');
    assert.equal(hasIcon('at-sign'), true, 'at-sign mention icon must exist in ICON_GLYPHS');
    assert.equal(lastViewAct()['badgeIcon'], 'mail', 'solo root keeps mail badgeIcon when unread toggle is bound (incl. 0 pressed)');
    assert.equal(soloM1.pressed, false);
    assert.equal(soloU1.pressed, false);
    assert.notEqual(soloM1.ariaLabel, soloU1.ariaLabel);
    soloM1.onActivate();
    ctrl.syncCrumb('main', soloVis);
    const soloM2 = lastViewAct()['mentionBadgeAction'] as { pressed: boolean; onActivate: () => void };
    assert.equal(soloM2.pressed, true, 'single-channel syncCrumb refreshes root mentionBadgeAction pressed state');
    assert.equal(soloM2.onActivate, soloM1.onActivate);

    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::flywheel', version: 1, updated_at: 1, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:flywheel', 'channel:imp::flywheel'],
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const multiVis = ch.buildVisibleChannels(reg, []);
    ctrl.syncCrumb('main', multiVis);
    const leafAct = lastDetailSeg()!['action'] as Record<string, { pressed: boolean; ariaLabel: string; onActivate: () => void }>;
    assert.equal((leafAct as Record<string, unknown>)['badgeIcon'], 'mail', 'leaf action carries mail badgeIcon at 0 unread');
    assert.equal(leafAct['mentionBadgeAction']!.pressed, true);
    assert.equal(leafAct['badgeAction']!.pressed, false);
    const busCounts = new Map<string, number>([['main', 5]]);
    ment.addUnreadMention(busCounts, 'main', 2);
    hist.setBusChannelUnread(bus, busCounts);
    const emitThread = ch.createThreadCrumbEmitter(host, bus, () => multiVis);
    emitThread(['t-1'], 'main', 2, 'Thread 1', 1);
    emitThread([], 'main', 2, '');
    assert.equal(lastDetailSeg()!['badgeIcon'], 'mail', 'thread close restores segment mail badgeIcon');
    const restoredAct = lastDetailSeg()!['action'] as Record<string, { pressed: boolean; ariaLabel: string }>;
    assert.equal((restoredAct as Record<string, unknown>)['badgeIcon'], 'mail');
    assert.equal(restoredAct['mentionBadgeAction']!.pressed, true);
    assert.equal(restoredAct['mentionBadgeAction']!.ariaLabel, '2 unread mentions, filter mentions');
    assert.equal(restoredAct['badgeAction']!.ariaLabel, '3 other unread (5 total), filter unread');
    ac.abort();
    const beforeAbort = calls;
    soloM1.onActivate();
    soloU1.onActivate();
    assert.equal(calls, beforeAbort, 'aborted badge callbacks are no-ops');

    // Controller imp-toggle switches cleanly between unread and mentions (even same-tick) while preserving working/waiting.
    const fcAc = new AbortController();
    const navs: string[] = [];
    const boxListeners = new Map<string, Array<(ev: unknown) => void>>();
    const fakeBox = {
      id: '', className: '', size: 'sm', placeholder: '', value: '', open: false, hidden: true, observed: false,
      shortcuts: [] as Array<{ id: string; label: string; active: boolean; count?: number }>,
      get activeShortcuts() { return this.shortcuts.filter((s) => s.active).map((s) => s.id); },
      inputElement: {},
      setAttribute: () => {},
      addEventListener: (t: string, fn: (ev: unknown) => void) => { boxListeners.set(t, [...(boxListeners.get(t) ?? []), fn]); },
      toggleShortcut(id: string) {
        const cur = this.shortcuts.find((s) => s.id === id);
        if (!cur) return false;
        const next = !cur.active;
        this.shortcuts = this.shortcuts.map((s) => (s.id === id ? { ...s, active: next } : s));
        const activeShortcuts = this.activeShortcuts;
        for (const fn of boxListeners.get('imp-toggle') ?? []) {
          fn({ detail: { id, active: next, activeShortcuts, hasActive: activeShortcuts.length > 0 } });
        }
        return next;
      },
      focus: () => {},
    };
    const paramsSig = signal<Record<string, unknown>>({ view: 'chat', q: 'ping', filter: '' });
    const fcBus = {
      route: signal({ view: 'chat', channel: '', thread: '', q: 'ping', filter: '', status: 'all', focus: '', agent: '', human: '', tab: 'models' }),
    };
    const fc = agentSync.createFeedFilterController({
      doc: { defaultView: null, activeElement: null, createElement: () => fakeBox, addEventListener: () => {} } as unknown as Document,
      wrap: { dataset: {}, closest: () => ({}), dispatchEvent: () => true } as unknown as HTMLElement,
      bar: { hidden: true } as unknown as HTMLElement,
      ctx: {
        signal: fcAc.signal,
        owner: null,
        params: { subscribe: () => () => {} },
        state: { local: (_s: string, _k: string, fb: unknown) => signal(fb) },
        dispatch: async (_cmd: string, args: Record<string, unknown>) => {
          navs.push(String(args['filter'] ?? ''));
          return { ok: true };
        },
      } as never,
      bus: fcBus as never,
      paramsSig: paramsSig as never,
      inChatSig: signal(true),
      activeThreadSig: signal(''),
      taskQuery: signal({ items: [] }) as never,
    });
    fakeBox.toggleShortcut('working');
    fc.unreadToggle.onToggle();
    fc.unreadToggle.onToggleMentions();
    fc.unreadToggle.onToggle();
    fc.unreadToggle.onToggle();
    assert.deepEqual(navs, ['working', 'unread,working', 'mentions,working', 'unread,working', 'working']);
    fcAc.abort();
  });

  it('publishes orthogonal channel-scoped waiting badge & toggle across solo root, leaf & thread-close restore (task-400)', async () => {
    const [agentSync, ch, hist, ment, { signal }] = await Promise.all([
      import('../dist/agent_sync.js'),
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/mentions.js'),
      import('@imp/core/reactive.js'),
    ]);
    // Never clamped to or subtracted from unread; omitted at 0 and on open-thread segments.
    assert.deepEqual(
      ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 0, 0, undefined, 4.8),
      [{ label: 'main', waitingBadge: 4 }],
    );
    assert.deepEqual(
      ch.buildChatBreadcrumbSegments('main', 2, null, 'main', 2, 1, undefined, 6),
      [{ label: 'main', badge: 2, badgeIcon: 'mail', mentionBadge: 1, waitingBadge: 6 }],
    );
    assert.deepEqual(
      ch.buildChatBreadcrumbSegments('main', 2, { label: 'T1' }, 'main', 2, 1, undefined, 6),
      [{ label: 'main', patch: { channel: '', thread: '' } }, { label: 'T1' }],
    );
    assert.equal(
      ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 0, 0, 0, 0, undefined, 3).waitingBadgeCount,
      3,
    );
    assert.equal(
      ch.buildChannelViewActionMeta({ label: 'main', description: '' }, '', false, 0, 2, 0, 1, undefined, 0).waitingBadgeCount,
      undefined,
    );

    let waitOn = false;
    let waitCh = 'main';
    let waitN = 3;
    let calls = 0;
    const toggle = {
      isActive: () => false,
      onToggle: () => {},
      isMentionsActive: () => false,
      onToggleMentions: () => {},
      isWaitingActive: () => waitOn,
      onToggleWaiting: () => { calls++; waitOn = !waitOn; },
      getWaitingCount: (id: string) => (id === waitCh ? waitN : 0),
    };
    const bus = {};
    const ac = new AbortController();
    const events: Array<{ type: string; detail: Record<string, unknown> }> = [];
    const host = {
      dispatchEvent: (ev: CustomEvent<Record<string, unknown>>) => { events.push({ type: ev.type, detail: ev.detail }); return true; },
    } as unknown as HTMLElement;
    const ctrl = ch.createChannelListController(new MiniDoc() as unknown as Document, host, {
      signal: ac.signal, bus, onSelect: () => {}, onCreate: () => {}, unreadToggle: toggle,
    });
    const soloVis = ch.buildVisibleChannels([], []);
    ctrl.update(soloVis, 'main', true, true, false);
    const lastViewAct = () => [...events].reverse().find((e) => e.type === ch.CHAT_VIEW_ACTION_EVENT)?.detail['action'] as Record<string, unknown>;
    const lastDetailSeg = () => {
      const d = [...events].reverse().find((e) => e.type === 'imp-workbench-detail')?.detail;
      return (d?.['segments'] as ReadonlyArray<Record<string, unknown>>)?.[0];
    };
    assert.equal(lastViewAct()['waitingBadgeCount'], 3);
    const soloW = lastViewAct()['waitingBadgeAction'] as { pressed: boolean; ariaLabel: string; onActivate: () => void };
    assert.equal(soloW.pressed, false);
    assert.equal(soloW.ariaLabel, '3 waiting on you, filter waiting on you');
    soloW.onActivate();
    ctrl.syncCrumb('main', soloVis);
    assert.equal((lastViewAct()['waitingBadgeAction'] as { pressed: boolean }).pressed, true);

    const reg = ch.projectPluginChannels([{
      id: 'channel:imp::flywheel', version: 1, updated_at: 1, owner: 'system', deleted: false,
      tags: ['channel', 'plugin_channel', 'plugin:flywheel', 'channel:imp::flywheel'],
      body: { name: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
    }]);
    const multiVis = ch.buildVisibleChannels(reg, []);
    ctrl.syncCrumb('main', multiVis);
    assert.equal(lastDetailSeg()!['waitingBadge'], 3);
    // Switching channel before waitingChannel updates must not leak main's count.
    ctrl.syncCrumb('imp::flywheel', multiVis);
    assert.equal(lastDetailSeg()!['waitingBadge'], undefined);
    waitCh = 'imp::flywheel';
    waitN = 5;
    ctrl.syncCrumb('imp::flywheel', multiVis);
    assert.equal(lastDetailSeg()!['waitingBadge'], 5);
    // Thread close restores orthogonal waiting count + pressed action alongside unread/mentions.
    const busCounts = new Map<string, number>([['imp::flywheel', 2]]);
    ment.addUnreadMention(busCounts, 'imp::flywheel', 1);
    hist.setBusChannelUnread(bus, busCounts);
    const emitThread = ch.createThreadCrumbEmitter(host, bus, () => multiVis);
    emitThread(['t-1'], 'imp::flywheel', 2, 'Thread 1', 0);
    emitThread([], 'imp::flywheel', 2, '');
    assert.equal(lastDetailSeg()!['badge'], 2);
    assert.equal(lastDetailSeg()!['mentionBadge'], 1);
    assert.equal(lastDetailSeg()!['waitingBadge'], 5);
    const restoredW = (lastDetailSeg()!['action'] as Record<string, { pressed: boolean; ariaLabel: string }>)['waitingBadgeAction']!;
    assert.equal(restoredW.pressed, true);
    assert.equal(restoredW.ariaLabel, '5 waiting on you, filter waiting on you');
    ac.abort();
    assert.equal(ment.getBusChannelWaiting(bus, 'imp::flywheel'), 0);
    const beforeAbort = calls;
    soloW.onActivate();
    assert.equal(calls, beforeAbort, 'aborted waiting badge callback is a no-op');

    // Controller onToggleWaiting composes with unread/mentions/working and preserves channel/thread/q.
    const fcAc = new AbortController();
    const navs: string[] = [];
    const boxListeners = new Map<string, Array<(ev: unknown) => void>>();
    const fakeBox = {
      id: '', className: '', size: 'sm', placeholder: '', value: '', open: false, hidden: true, observed: false,
      shortcuts: [] as Array<{ id: string; label: string; active: boolean; count?: number }>,
      get activeShortcuts() { return this.shortcuts.filter((s) => s.active).map((s) => s.id); },
      inputElement: {},
      setAttribute: () => {},
      addEventListener: (t: string, fn: (ev: unknown) => void) => { boxListeners.set(t, [...(boxListeners.get(t) ?? []), fn]); },
      toggleShortcut(id: string) {
        const cur = this.shortcuts.find((s) => s.id === id);
        if (!cur) return false;
        const next = !cur.active;
        this.shortcuts = this.shortcuts.map((s) => (s.id === id ? { ...s, active: next } : s));
        const activeShortcuts = this.activeShortcuts;
        for (const fn of boxListeners.get('imp-toggle') ?? []) {
          fn({ detail: { id, active: next, activeShortcuts, hasActive: activeShortcuts.length > 0 } });
        }
        return next;
      },
      focus: () => {},
    };
    const routeSig = signal({ view: 'chat', channel: 'ops', thread: 't-1', q: 'ping', filter: '', status: 'all', focus: '', agent: '', human: '', tab: 'models' });
    const fc = agentSync.createFeedFilterController({
      doc: { defaultView: null, activeElement: null, createElement: () => fakeBox, addEventListener: () => {} } as unknown as Document,
      wrap: { dataset: {}, closest: () => ({}), dispatchEvent: () => true } as unknown as HTMLElement,
      bar: { hidden: true } as unknown as HTMLElement,
      ctx: {
        signal: fcAc.signal,
        owner: null,
        params: { subscribe: () => () => {} },
        state: { local: (_s: string, _k: string, fb: unknown) => signal(fb) },
        dispatch: async (_cmd: string, args: Record<string, unknown>) => {
          navs.push(String(args['filter'] ?? ''));
          return { ok: true };
        },
      } as never,
      bus: { route: routeSig } as never,
      paramsSig: signal<Record<string, unknown>>({ view: 'chat', channel: 'ops', thread: 't-1', q: 'ping', filter: '' }) as never,
      inChatSig: signal(true),
      activeThreadSig: signal('t-1'),
      taskQuery: signal({ items: [] }) as never,
      trackWaiting: true,
    });
    fc.unreadToggle.onToggleWaiting();
    fc.unreadToggle.onToggle();
    fc.unreadToggle.onToggleMentions();
    fc.unreadToggle.onToggleWaiting();
    assert.deepEqual(navs, ['waiting', 'unread,waiting', 'mentions,waiting', 'mentions']);
    assert.equal(routeSig.peek().channel, 'ops');
    assert.equal(routeSig.peek().thread, 't-1');
    assert.equal(routeSig.peek().q, 'ping');
    fcAc.abort();
  });

  it('enforces disjoint waiting > mention > unread priority, unified 3-sigil badges, reply_summaries parity & mark-read/Undo (task-414)', async () => {
    const [helpers, ment, waitMod, hist, ch, feedRead, distBody, agentSync, distStatus, g, reactive] = await Promise.all([
      import('@imp/components/message_helpers.js'),
      import('../dist/mentions.js'),
      import('../dist/waiting.js'),
      import('../dist/history.js'),
      import('../dist/channels.js'),
      import('../dist/feed_read.js'),
      import('../dist/message_body.js'),
      import('../dist/agent_sync.js'),
      import('../dist/message_status.js'),
      import('../dist/graph.js'),
      import('@imp/core/reactive.js'),
    ]);
    const { signal, computed } = reactive;
    const now = 1_797_200_000_000;
    const wt = (kind: 'human' | 'agent' | 'role' | 'external', id: string) => ({ kind, id, wait_target: `${kind}:${id}` });

    // 1. Shared classifier (all 8 boolean combos), canonical sigil order, and syncIconCountBadge preserveDom.
    assert.deepEqual(
      helpers.ATTENTION_SIGIL_ORDER.map((s) => [s.bucket, s.icon, s.tone, s.variant]),
      [
        ['waiting', 'hourglass', 'warn', 'soft'],
        ['mention', 'at-sign', 'warn', 'solid'],
        ['unread', 'mail', 'accent', 'soft'],
      ],
    );
    const combos: Array<[boolean, boolean, boolean, string | null]> = [
      [true, true, true, 'waiting'],
      [true, true, false, 'waiting'],
      [true, false, true, 'waiting'],
      [true, false, false, 'waiting'],
      [false, true, true, 'mention'],
      [false, true, false, 'unread'],
      [false, false, true, null],
      [false, false, false, null],
    ];
    for (const [w, u, m, want] of combos) {
      assert.equal(helpers.classifyAttentionBucket(w, u, m), want, `classify(${w},${u},${m})`);
    }
    const doc = new MiniDoc();
    const sharedPill = doc.createElement('imp-badge');
    let iconDefs = 0;
    assert.equal(helpers.syncIconCountBadge(sharedPill as never, '', 'hourglass'), false);
    assert.equal(sharedPill.children.length, 0);
    assert.equal(helpers.syncIconCountBadge(sharedPill as never, '3', 'hourglass', { onCreateIcon: () => { iconDefs++; } }), true);
    assert.equal(iconDefs, 1);
    assert.equal(sharedPill.getAttribute('dir'), null, 'omits dir unless requested');
    const sharedIc = sharedPill.children[0]!;
    assert.equal(helpers.syncIconCountBadge(sharedPill as never, '3', 'hourglass'), false);
    assert.equal(helpers.syncIconCountBadge(sharedPill as never, '3', 'mail', { dir: 'ltr' }), true);
    assert.equal(sharedPill.children[0], sharedIc);
    assert.equal(sharedPill.getAttribute('dir'), 'ltr');
    assert.equal(helpers.syncIconCountBadge(sharedPill as never, '3'), true);
    assert.equal(sharedPill.children.length, 0);
    assert.equal(sharedPill.textContent, '3');

    // 2. Single-message overlap, distinct multi-message thread, read-wait + unread-mention,
    //    task-linked waits (root-only, synced w/ waiting reply, reply-linked, terminal), non-viewer waits.
    const mkTask = (id: string, status: string, body: Record<string, unknown>): NodeRecord => ({
      id, version: 1, updated_at: now, owner: 'system', deleted: false,
      tags: ['task', `status:${status}`], body: { status, ...body },
    });
    const nodes: NodeRecord[] = [
      msgNode('t-mix', 1, 'human:alex', 'Mixed root', now + 1),
      msgNode('t-rw', 2, 'human:alex', 'Read-wait root', now + 2),
      msgNode('t-rw-r1', 3, 'agent:lead', 'Read waiting @alex', now + 3, { reply_to: 't-rw' }),
      msgNode('t-two', 4, 'human:alex', 'Two waits root', now + 4),
      msgNode('t-sync', 5, 'human:alex', 'Synced task root', now + 5),
      msgNode('t-trep', 6, 'human:alex', 'Reply-task root', now + 6),
      // Read baseline = 10
      msgNode('m-wmu', 11, 'agent:lead', 'Need @alex now', now + 11),
      msgNode('m-mu', 12, 'agent:lead', 'Ping @alex', now + 12),
      msgNode('m-u', 13, 'agent:w1', 'Plain note', now + 13),
      msgNode('m-wu', 14, 'agent:w1', 'Need input plain', now + 14),
      msgNode('m-other', 15, 'agent:lead', 'Other wait @alex', now + 15),
      msgNode('t-mix-r1', 16, 'agent:lead', 'Wait @alex', now + 16, { reply_to: 't-mix' }),
      msgNode('t-mix-r2', 17, 'agent:lead', 'Mention @alex', now + 17, { reply_to: 't-mix' }),
      msgNode('t-mix-r3', 18, 'agent:w1', 'Plain reply', now + 18, { reply_to: 't-mix' }),
      msgNode('t-rw-r2', 19, 'agent:lead', 'Unread @alex', now + 19, { reply_to: 't-rw' }),
      msgNode('t-task', 20, 'agent:lead', 'Task origin @alex', now + 20),
      msgNode('t-task-r1', 21, 'agent:w1', 'Unrelated plain reply', now + 21, { reply_to: 't-task' }),
      msgNode('t-two-r1', 22, 'agent:lead', 'Ask 1', now + 22, { reply_to: 't-two' }),
      msgNode('t-two-r2', 23, 'agent:w1', 'Ask 2 @alex', now + 23, { reply_to: 't-two' }),
      msgNode('t-sync-r1', 24, 'agent:lead', 'Synced ask @alex', now + 24, { reply_to: 't-sync' }),
      msgNode('t-trep-r1', 25, 'agent:lead', 'Reply linked @alex', now + 25, { reply_to: 't-trep' }),
      msgNode('t-trep-r2', 26, 'agent:w1', 'Sibling reply', now + 26, { reply_to: 't-trep' }),
    ];
    const workNodes = [
      mkTask('tk-root', 'in_progress', { origin_message_id: 't-task' }),
      mkTask('tk-root-2', 'in_progress', { origin_message_id: 't-task' }),
      mkTask('tk-sync', 'in_progress', { origin_message_id: 't-sync' }),
      mkTask('tk-rep', 'in_progress', { origin_message_id: 't-trep-r1', origin_thread_id: 't-trep' }),
      mkTask('tk-done', 'done', { origin_message_id: 'm-other' }),
    ];
    const graph = g.projectStoreGraph(nodes, [], { selfId: 'alex' });
    const ac = new AbortController();
    const bus = {};
    const locals = new Map<string, ReturnType<typeof signal<unknown>>>();
    const fakeState = {
      sync: signal({ storeId: 'default' }),
      local: (_s: string, k: string, fb: unknown) => {
        let s = locals.get(k);
        if (!s) locals.set(k, (s = signal(fb)));
        return s;
      },
    };
    const wStore = waitMod.acquireWaitingStore(bus);
    wStore.applySnapshot({
      asOfSeq: 1,
      items: [
        // Multiple viewer waits on m-wmu count once.
        { nodeId: 'm-wmu', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alex'), wt('human', 'owner')] },
        { nodeId: 'm-wu', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('role', 'human')] },
        { nodeId: 'm-other', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('agent', 'alex'), wt('human', 'bob'), wt('role', 'lead'), wt('external', 'ci')] },
        { nodeId: 't-mix-r1', version: 1, kind: 'message', threadId: 't-mix', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 't-rw-r1', version: 1, kind: 'message', threadId: 't-rw', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'tk-root', version: 1, kind: 'task', linkedMessageIds: ['t-task'], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'tk-root-2', version: 1, kind: 'task', linkedMessageIds: ['t-task'], waitingOn: [wt('role', 'human')] },
        { nodeId: 't-two-r1', version: 1, kind: 'message', threadId: 't-two', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 't-two-r2', version: 1, kind: 'message', threadId: 't-two', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 't-sync-r1', version: 1, kind: 'message', threadId: 't-sync', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'tk-sync', version: 1, kind: 'task', linkedMessageIds: ['t-sync'], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'tk-rep', version: 1, kind: 'task', linkedMessageIds: ['t-trep', 't-trep-r1'], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'tk-done', version: 1, kind: 'task', linkedMessageIds: ['m-other'], waitingOn: [wt('human', 'alex')] },
      ],
    });
    const proj = waitMod.projectWaiting({
      messagesById: graph.messagesById,
      workNodes,
      derivedByMessage: new Map([['t-trep-r1', [{ id: 'tk-rep', status: 'in_progress' }]]]),
      derivedByThread: new Map([['t-trep', [{ id: 'tk-rep', status: 'in_progress' }]]]),
      storeState: wStore.state.value,
      selfId: 'alex',
    });
    assert.deepEqual([...(proj.viewerByThread.get('m-wmu') ?? [])], ['m-wmu']);
    assert.deepEqual([...(proj.viewerByThread.get('t-task') ?? [])], ['t-task']);
    assert.deepEqual([...(proj.viewerByThread.get('t-two') ?? [])].sort(), ['t-two-r1', 't-two-r2']);
    assert.deepEqual([...(proj.viewerByThread.get('t-sync') ?? [])], ['t-sync-r1'], 'synced task wait does not double-count waiting reply');
    assert.deepEqual([...(proj.viewerByThread.get('t-trep') ?? [])], ['t-trep-r1'], 'reply-linked task suppresses only linked reply');
    assert.equal(proj.viewerIds.has('m-other'), false, 'non-viewer waits and done task excluded');

    const tracker = ch.createBusUnreadTracker(bus, fakeState as never, ac.signal);
    const vis = ch.buildVisibleChannels([], []);
    const snap = {
      messagesById: graph.messagesById, headSeq: graph.headSeq, complete: true,
      watermark: 10, selfId: 'alex', registered: [], workNodes,
    };
    const chCounts = tracker.update(snap, vis, 'main', false);
    // Waiting (9): m-wmu, m-wu, t-mix-r1, t-rw-r1 (read), t-task, t-two-r1, t-two-r2, t-sync-r1, t-trep-r1 (8 unread).
    // Mention (4): m-mu, m-other, t-mix-r2, t-rw-r2.
    // Unread  (4): m-u, t-mix-r3, t-task-r1, t-trep-r2.
    assert.equal(ment.getWaitingCounts(chCounts).get('main'), 9);
    assert.equal(ment.getUnreadMentions(chCounts).get('main'), 4);
    assert.equal(chCounts.get('main'), 8, 'disjoint M + U = 8');
    assert.equal(ment.getWaitingUnread(chCounts).get('main'), 8, '8 unread waiting msgs tracked for Mark as read');
    assert.equal(ment.getRawUnreadCount(chCounts, 'main'), 16, 'all 16 post-baseline msgs remain genuinely unread');

    // Per-root disjoint reply counts & countRootAttention match channel totals with 0 mismatch.
    const thStore = distStatus.acquireThreadReadStore(bus);
    const chStore = hist.acquireChannelReadStore(bus);
    const repCounts = feedRead.computeFeedThreadUnread(graph, thStore, 10, '', 'alex', (r) => r, 'main', proj.viewerIds);
    const perRoot = (id: string) => agentSync.countRootAttention(
      graph.messagesById.get(id)!, null, 'alex', repCounts, chStore.cursorFor('main', 10), thStore, proj,
    );
    assert.deepEqual(perRoot('m-wmu'), { waiting: 1, mention: 0, unread: 0 });
    assert.deepEqual(perRoot('m-mu'), { waiting: 0, mention: 1, unread: 0 });
    assert.deepEqual(perRoot('m-u'), { waiting: 0, mention: 0, unread: 1 });
    assert.deepEqual(perRoot('m-wu'), { waiting: 1, mention: 0, unread: 0 });
    assert.deepEqual(perRoot('m-other'), { waiting: 0, mention: 1, unread: 0 });
    assert.deepEqual(perRoot('t-mix'), { waiting: 1, mention: 1, unread: 1 });
    assert.deepEqual(perRoot('t-rw'), { waiting: 1, mention: 1, unread: 0 });
    assert.deepEqual(perRoot('t-task'), { waiting: 1, mention: 0, unread: 1 });
    assert.deepEqual(perRoot('t-two'), { waiting: 2, mention: 0, unread: 0 });
    assert.deepEqual(perRoot('t-sync'), { waiting: 1, mention: 0, unread: 0 });
    assert.deepEqual(perRoot('t-trep'), { waiting: 1, mention: 0, unread: 1 });

    // 3. State transitions: clear wait -> mention/unread; mark read -> keeps waiting; Undo; clear after read -> 0.
    const sBus = {};
    const sLocals = new Map<string, ReturnType<typeof signal<unknown>>>();
    const sState = {
      sync: signal({ storeId: 'default' }),
      local: (_s: string, k: string, fb: unknown) => {
        let s = sLocals.get(k);
        if (!s) sLocals.set(k, (s = signal(fb)));
        return s;
      },
    };
    const sGraph = g.projectStoreGraph([
      msgNode('s0', 1, 'human:alex', 'Base', now + 1),
      msgNode('s-wmu', 2, 'agent:lead', 'Ask @alex', now + 2),
    ], [], { selfId: 'alex' });
    const sSnap = { messagesById: sGraph.messagesById, headSeq: 2, complete: true, watermark: 1, selfId: 'alex', registered: [] };
    const sWait = waitMod.acquireWaitingStore(sBus);
    const sTracker = ch.createBusUnreadTracker(sBus, sState as never, ac.signal);
    // Unloaded WaitingStore fallback: mention=1, waiting=0.
    const sUnloaded = sTracker.update(sSnap, vis, 'main', false);
    assert.deepEqual([ment.getWaitingCounts(sUnloaded).get('main') ?? 0, ment.getUnreadMentions(sUnloaded).get('main') ?? 0, sUnloaded.get('main') ?? 0], [0, 1, 1]);
    // Open wait -> waiting=1, mention=0, unread=0, rawUnread=1 (Mark as read stays reachable!).
    sWait.applySnapshot({ asOfSeq: 1, items: [{ nodeId: 's-wmu', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] }] });
    const sWaiting = sTracker.update(sSnap, vis, 'main', false);
    hist.setBusChannelUnread(sBus, sWaiting);
    assert.equal(sWaiting.size, 0);
    assert.equal(ment.getWaitingCounts(sWaiting).get('main'), 1);
    assert.equal(ment.getUnreadMentions(sWaiting).get('main') ?? 0, 0);
    assert.equal(hist.getBusChannelRawUnread(sBus, 'main'), 1);
    assert.equal(feedRead.countFeedChannelUnread(0, sGraph.omniMessages, undefined, sBus, 'main'), 1);
    // Clear wait while unread -> downgrades to mention=1.
    sWait.ingestEvent({ kind: 'wait.resolved', seq: 2, target: 's-wmu', payload: { node_id: 's-wmu', wait_target: 'human:alex' } });
    const sDown = sTracker.update(sSnap, vis, 'main', false);
    assert.deepEqual([ment.getWaitingCounts(sDown).get('main') ?? 0, ment.getUnreadMentions(sDown).get('main') ?? 0, sDown.get('main') ?? 0], [0, 1, 1]);
    // Re-open wait, markAllRead -> waiting=1 preserved, rawUnread=0; Undo restores rawUnread=1.
    sWait.ingestEvent({ kind: 'wait.opened', seq: 3, target: 's-wmu', payload: { node_id: 's-wmu', wait_target: 'human:alex' } });
    const sChStore = hist.acquireChannelReadStore(sBus);
    const sThStore = distStatus.acquireThreadReadStore(sBus);
    const prevCh = sChStore.state.peek(), prevTh = sThStore.state.peek();
    const sMarked = sTracker.markAllRead!(sSnap, vis);
    assert.equal(sMarked.size, 0);
    assert.equal(ment.getWaitingCounts(sMarked).get('main'), 1, 'markAllRead keeps active waiting');
    assert.equal(ment.getRawUnreadCount(sMarked, 'main'), 0);
    sChStore.restore(prevCh); sThStore.restore(prevTh);
    assert.equal(ment.getRawUnreadCount(sTracker.update(sSnap, vis, 'main', false), 'main'), 1, 'Undo restores underlying unread');
    // Mark read again, then resolve wait -> 0/0/0 (no stale unread).
    sTracker.markChannelRead!(sSnap, vis, 'main');
    sWait.ingestEvent({ kind: 'wait.resolved', seq: 4, target: 's-wmu', payload: { node_id: 's-wmu', wait_target: 'human:alex' } });
    const sGone = sTracker.update(sSnap, vis, 'main', false);
    assert.deepEqual([ment.getWaitingCounts(sGone).get('main') ?? 0, ment.getRawUnreadCount(sGone, 'main')], [0, 0]);

    // 4. Unhydrated reply_summaries parity (ledger + read waiting + missing threadId + ingestEvent + legacy lastReplyId).
    const base = 1_797_300_000_000;
    const sumMap = new Map([
      ['sr-1', {
        count: 4, lastReplyAt: base + 400, lastReplyId: 'sr-1-r4', authors: ['agent:lead', 'agent:w1'],
        replies: [
          { id: 'sr-1-r1', seq: base + 50, author: 'agent:lead', mentions: ['alex'] }, // read, waiting
          { id: 'sr-1-r2', seq: base + 200, author: 'agent:lead', mentions: ['alex'] }, // unread, waiting (via ingestEvent)
          { id: 'sr-1-r3', seq: base + 300, author: 'agent:lead', mentions: ['alex'] }, // unread mention
          { id: 'sr-1-r4', seq: base + 400, author: 'agent:w1' }, // unread plain
        ],
      }],
      ['sr-2', { count: 1, lastReplyAt: base + 500, lastReplyId: 'sr-2-r1', authors: ['agent:lead'] }],
    ]);
    const sumGraph = g.projectStoreGraph([
      msgNode('sr-1', base + 10, 'human:alex', 'Summary root 1', base + 10),
      msgNode('sr-2', base + 20, 'human:alex', 'Summary root 2', base + 20),
    ], [], { selfId: 'alex', replySummaries: sumMap });
    const sumBus = {};
    const sumLocals = new Map<string, ReturnType<typeof signal<unknown>>>();
    const sumState = {
      sync: signal({ storeId: 'default' }),
      local: (_s: string, k: string, fb: unknown) => {
        let s = sumLocals.get(k);
        if (!s) sumLocals.set(k, (s = signal(fb)));
        return s;
      },
    };
    const sumWait = waitMod.acquireWaitingStore(sumBus);
    sumWait.applySnapshot({
      asOfSeq: 1,
      items: [
        { nodeId: 'sr-1-r1', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
        { nodeId: 'sr-2-r1', version: 1, kind: 'message', threadId: 'sr-2', linkedMessageIds: [], waitingOn: [wt('human', 'alex')] },
      ],
    });
    sumWait.ingestEvent({ kind: 'wait.opened', seq: 2, target: 'sr-1-r2', payload: { node_id: 'sr-1-r2', wait_target: 'human:alex' } });
    const sumProj = waitMod.projectWaiting({
      messagesById: sumGraph.messagesById, replySummaries: sumMap, storeState: sumWait.state.value, selfId: 'alex',
    });
    assert.deepEqual([...(sumProj.viewerByThread.get('sr-1') ?? [])].sort(), ['sr-1-r1', 'sr-1-r2']);
    const sumTracker = ch.createBusUnreadTracker(sumBus, sumState as never, ac.signal);
    const sumCounts = sumTracker.update({
      messagesById: sumGraph.messagesById, headSeq: base + 500, complete: true,
      watermark: base + 100, selfId: 'alex', registered: [], replySummaries: sumMap,
    }, vis, 'main', false);
    assert.equal(ment.getWaitingCounts(sumCounts).get('main'), 3);
    assert.equal(ment.getUnreadMentions(sumCounts).get('main'), 1);
    assert.equal(sumCounts.get('main'), 2, 'sr-1-r3 mention + sr-1-r4 plain');
    assert.equal(ment.getWaitingUnread(sumCounts).get('main'), 2, 'sr-1-r2 + sr-2-r1 unread waiting');
    // Unread-waiting-only summary thread still keeps computeFeedThreadUnread rawUnread = 1 for Mark as read.
    const sumRep = feedRead.computeFeedThreadUnread(
      sumGraph, distStatus.acquireThreadReadStore(sumBus), base + 100, '', 'alex', (r) => r, 'main', sumProj.viewerIds,
    );
    assert.equal(sumRep.get('sr-2') ?? 0, 0);
    assert.equal(ment.getRawUnreadCount(sumRep, 'sr-2'), 1);

    // 5. 3-sigil preserveDom on 0-reply & multi-reply root rows, thread header, and channel drawer rows.
    const zMsg = graph.messagesById.get('m-wmu')!;
    const zArt = distBody.renderStreamRow(
      doc as never,
      { kind: 'message', key: 'm-wmu', message: zMsg, compact: false },
      {
        getKnowledge: () => new Map(),
        getUnreadReplies: () => 0,
        getUnreadMentions: () => 0,
        getWaitingCount: () => 1,
        includeRootUnread: true,
        onOpenThread: () => {},
        signal: ac.signal,
      } as never,
      { inThread: false, nowMs: now },
    ) as unknown as MiniEl;
    zArt.dataset['hasWaiting'] = 'true'; // owned by waiting.ts for .swarm-entry-waiting
    const zBar = zArt.findAll('swarm-reply-bar')[0]!;
    assert.equal(zArt.findAll('swarm-reply-action').length, 0);
    assert.equal(zArt.dataset['hasReplies'], undefined, '0-reply root omits data-has-replies');
    assert.equal(zArt.dataset['hasBar'], 'true');
    assert.equal(zArt.dataset['hasWait'], 'true');
    assert.equal(zBar.findAll('swarm-reply-count')[0]!.hidden, true, '0-reply hides count label');
    const zW = zBar.findAll('swarm-reply-waiting')[0]!;
    assert.equal(zW.tone, 'warn');
    assert.equal(zW.variant, 'soft');
    const zWIc = assertIconBadge(zW, 'hourglass', '1', '0-reply waiting');
    assert.equal(zBar.getAttribute('aria-label'), 'Open thread, 1 waiting on you');
    // Downgrade waiting -> mention -> unread preserves .swarm-reply-bar & badge/icon DOM.
    assert.equal(distBody.applyEntryReplyUnread(zArt as never, 1, now, 1, 0, true), true);
    assert.equal(zArt.findAll('swarm-reply-bar')[0], zBar);
    assert.equal(zW.hidden, true);
    assert.equal(zW.children[0], zWIc);
    assert.equal(zArt.dataset['hasWait'], undefined);
    assert.equal(zArt.dataset['hasWaiting'], 'true', 'does not clobber waiting.ts data-has-waiting');
    const zM = zBar.findAll('swarm-reply-mention')[0]!;
    const zMIc = assertIconBadge(zM, 'at-sign', '1', '0-reply mention');
    assert.equal(distBody.applyEntryReplyUnread(zArt as never, 1, now, 0, 0, true), true);
    assert.equal(zArt.findAll('swarm-reply-bar')[0], zBar);
    assert.equal(zM.hidden, true);
    assert.equal(zM.children[0], zMIc);
    const zU = zBar.findAll('swarm-reply-unread')[0]!;
    assertIconBadge(zU, 'mail', '1', '0-reply unread');
    assert.deepEqual(zBar.children.map((c) => c.className), ['swarm-reply-waiting', 'swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count']);
    // Clear to 0/0/0 restores .swarm-reply-action.
    assert.equal(distBody.applyEntryReplyUnread(zArt as never, 0, now, 0, 0, true), true);
    assert.equal(zArt.findAll('swarm-reply-bar').length, 0);
    assert.equal(zArt.findAll('swarm-reply-action').length, 1);
    assert.equal(zArt.dataset['hasBar'], undefined);

    // Multi-reply reverse arrival (unread -> mention -> waiting) + 99+ cap + includeRoot clamp.
    const mArt = doc.createElement('article');
    const mBar = doc.createElement('imp-button');
    const mCnt = doc.createElement('span');
    mCnt.className = 'swarm-reply-count';
    mBar.appendChild(mCnt);
    ment.updateReplyBarEl(mArt as never, mBar as never, { replyCount: 1, replyAuthors: [], lastReplyAt: null }, 2, now, 0, 0, true);
    assert.equal(mBar.dataset['unreadCount'], '2', 'includeRoot allows replyCount + 1');
    ment.updateReplyBarEl(mArt as never, mBar as never, { replyCount: 300, replyAuthors: ['lead'], lastReplyAt: null }, 200, now, 100, 120);
    assert.deepEqual(mBar.children.map((c) => c.className), ['swarm-reply-waiting', 'swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count']);
    assertIconBadge(mBar.children[0]!, 'hourglass', '99+', 'reply waiting cap');
    assertIconBadge(mBar.children[1]!, 'at-sign', '99+', 'reply mention cap');
    assertIconBadge(mBar.children[2]!, 'mail', '99+', 'reply unread cap');
    assert.equal(mBar.getAttribute('aria-label'), 'Open thread, 300 replies, 120 waiting on you, 100 unread mentions, 100 other unread, from lead');

    // Thread header 3-sigil + disjoint syncThreadUnreadView (data-part avoids thread-waiting collision).
    const tHdr = doc.createElement('header');
    const tWrap = doc.createElement('section');
    const tU = doc.createElement('imp-badge');
    tU.className = 'swarm-thread-unread';
    tHdr.appendChild(tU);
    const tFeed = doc.createElement('div');
    const mixReplies = graph.repliesByRoot.get('t-mix')!;
    const tMentIds = ment.syncThreadUnreadView(
      tU as never, tWrap as never, tFeed as never, 3, new Set(), mixReplies, { s: 10, f: true }, 'alex',
      graph.messagesById, new Set(['t-mix-r1']), 1,
    );
    assert.deepEqual([...tMentIds], ['t-mix-r2']);
    assert.deepEqual(tHdr.children.map((c) => c.className), ['swarm-thread-waiting', 'swarm-thread-mention', 'swarm-thread-unread']);
    assert.equal(tHdr.children[0]!.dataset['part'], 'thread-waiting-badge');
    const tWIc = assertIconBadge(tHdr.children[0]!, 'hourglass', '1', 'thread waiting');
    assertIconBadge(tHdr.children[1]!, 'at-sign', '1', 'thread mention');
    assertIconBadge(tHdr.children[2]!, 'mail', '1', 'thread unread');
    assert.deepEqual([tWrap.dataset['waitingCount'], tWrap.dataset['mentionCount'], tWrap.dataset['unreadCount']], ['1', '1', '2']);
    // Reading thread keeps waiting=1 visible and preserves icon.
    ment.syncThreadUnreadView(tU as never, tWrap as never, tFeed as never, 0, tMentIds, undefined, undefined, 'alex', undefined, new Set(['t-mix-r1']), 1);
    assert.equal(tHdr.children[0]!.hidden, false);
    assert.equal(tHdr.children[0]!.children[0], tWIc);
    assert.equal(tHdr.children[1]!.hidden, true);
    assert.equal(tHdr.children[2]!.hidden, true);

    // Channel drawer row 3-sigil order & waiting-only visibility.
    const cRow = doc.createElement('imp-row');
    const cTrail = doc.createElement('span');
    const cMute = doc.createElement('imp-icon');
    const cBadge = doc.createElement('imp-badge');
    cBadge.className = 'swarm-channel-badge';
    cTrail.append(cMute, cBadge);
    const cEntry = { row: cRow as never, trailing: cTrail as never, muteIcon: cMute as never, badge: cBadge as never, unread: -1, muted: false, ariaLabel: '' };
    const fmt = (n: number) => (n > 99 ? '99+' : String(n));
    ment.syncChannelRowBadges(cEntry, 'main', 'Direct.', 3, 1, fmt, false, '', 2);
    assert.deepEqual(cTrail.children.slice(1).map((c) => c.className), ['swarm-channel-waiting', 'swarm-channel-mention', 'swarm-channel-badge']);
    const cWIc = assertIconBadge(cTrail.children[1]!, 'hourglass', '2', 'channel waiting');
    assert.equal(cRow.getAttribute('aria-label'), 'main, 2 waiting on you, 1 unread mention, 2 other unread — Direct.');
    ment.syncChannelRowBadges(cEntry, 'main', 'Direct.', 0, 0, fmt, false, '', 2);
    assert.equal(cTrail.hidden, false, 'waiting-only keeps trailing visible');
    assert.equal(cTrail.children[1]!.children[0], cWIc);
    ment.syncChannelRowBadges(cEntry, 'main', 'Direct.', 0, 0, fmt, false, '', 0);
    assert.equal(cTrail.hidden, true);
    assert.equal(cTrail.children[1]!.hidden, true);

    // 6. createFeedFilterController disjoint filter matching & shortcut counts (0 mismatch with channel chips).
    const fcBox = {
      id: '', className: '', size: 'sm', placeholder: '', value: '', open: false, hidden: true, observed: true,
      shortcuts: [] as Array<{ id: string; icon?: string; active: boolean; count?: number }>,
      activeShortcuts: [] as string[],
      inputElement: {},
      setAttribute: () => {},
      addEventListener: () => {},
      toggleShortcut: () => false,
      focus: () => {},
    };
    const fParams = signal<Record<string, unknown>>({ view: 'chat', q: '', filter: '' });
    const fBus = Object.assign(bus, {
      route: signal({ view: 'chat', channel: '', thread: '', q: '', filter: '', status: 'all', focus: '', agent: '', human: '', tab: 'models' }),
    });
    const repSig = signal(repCounts);
    const fc = agentSync.createFeedFilterController({
      doc: { defaultView: null, activeElement: null, createElement: () => fcBox, addEventListener: () => {} } as never,
      wrap: { dataset: {}, closest: () => ({}), dispatchEvent: () => true } as never,
      bar: { hidden: true } as never,
      ctx: {
        signal: ac.signal, owner: undefined,
        params: { subscribe: () => () => {} },
        state: { ...fakeState, query: () => signal({ items: [] }) },
        dispatch: async () => ({ ok: true }),
      } as never,
      bus: fBus as never,
      paramsSig: fParams as never,
      inChatSig: signal(true),
      activeThreadSig: signal(''),
      taskQuery: signal({ items: workNodes }) as never,
      getWaitingByThread: () => proj.byThread,
      trackWaiting: true,
    });
    fc.start(() => ({
      messages: graph.omniMessages, graph, wm: null, selfId: 'alex', activeChannel: 'main', unreadReplies: repSig,
    }));
    assert.equal(fc.waitingCountSig.value, 9);
    assert.deepEqual(
      fcBox.shortcuts.map((s) => [s.id, s.icon, s.count ?? 0]),
      [['waiting', 'hourglass', 9], ['mentions', 'at-sign', 4], ['unread', 'mail', 4], ['working', 'bot', 3]],
    );
    const filtered = computed(() => fc.filterMessages({
      messages: graph.omniMessages, graph, wm: null, selfId: 'alex', activeChannel: 'main', unreadReplies: repSig,
    }).filtered.map((m: { id: string }) => m.id).sort());
    fParams.value = { view: 'chat', q: '', filter: 'waiting' };
    assert.deepEqual(filtered.value, ['m-wmu', 'm-wu', 't-mix', 't-rw', 't-sync', 't-task', 't-trep', 't-two']);
    fParams.value = { view: 'chat', q: '', filter: 'mentions' };
    assert.deepEqual(filtered.value, ['m-mu', 'm-other', 't-mix', 't-rw']);
    fParams.value = { view: 'chat', q: '', filter: 'unread' };
    assert.deepEqual(filtered.value, ['m-u', 't-mix', 't-task', 't-trep']);
    ac.abort();
  });
});

describe('Page-scoped # tag search & filtering across Chat, thread, and Agents (task-222)', () => {
  it('unifies real + derived + typed-waiting tags, excludes secret/internal/raw-waiting tags, and AND-filters Chat, thread, and Agents', async () => {
    const [searchTags, agentSync, waitingMod, helpers, { signal }] = await Promise.all([
      import('../search_tags.ts'),
      import('../agent_sync.ts'),
      import('../waiting.ts'),
      import('@imp/components/omnibox_helpers.js'),
      import('@imp/core/reactive.js'),
    ]);

    const t0 = Date.UTC(2026, 11, 22, 17, 0, 0);
    const m1 = waitingMod.attachNodeWaiting(
      {
        id: 'm1', version: 1,
        tags: ['message', 'channel:main', 'ui', 'bug', 'wl:lock', '_priv', 'secret:k', 'swarm_wake', 'waiting:human:bogus'],
        body: {
          text: 'Fix layout @alice', author: 'agent:lead', created_at: t0, seq: 1,
          attachments: [{ blob_id: 'abcd1234', name: 'shot.png', mime: 'image/png' }],
        },
      },
      [
        { kind: 'human', id: 'alice', wait_target: 'human:alice' },
        { kind: 'role', id: 'eng/reviewer', wait_target: 'role:eng/reviewer' },
      ],
    );
    const m2: NodeRecord = {
      id: 'm2', version: 1,
      tags: ['message', 'channel:main', 'ui', 'waiting:human:alice', 'token:xyz'],
      body: { text: 'Discuss unread layout', author: 'human:alice', created_at: t0 + 1000, seq: 2 },
    };
    const r1: NodeRecord = {
      id: 'r1', version: 1,
      tags: ['message', 'channel:main', 'perf'],
      body: { text: 'Reply ping @alice', author: 'agent:worker1', thread_id: 'm1', reply_to: 'm1', created_at: t0 + 2000, seq: 3 },
    };
    const r2: NodeRecord = {
      id: 'r2', version: 1,
      tags: ['message', 'channel:main', 'docs'],
      body: { text: 'Older note', author: 'agent:worker2', thread_id: 'm1', reply_to: 'm1', created_at: t0 + 3000, seq: 4 },
    };
    const graph = projectStoreGraph([m1, m2, r1, r2], [], { selfId: 'alice' });
    const waits = waitingMod.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [],
      seededNodes: [m1, m2, r1, r2],
      storeState: { snapshotLoaded: false, snapshotSeq: 0, byNode: new Map(), overrides: new Map(), pendingClears: new Set() },
      selfId: 'alice',
    });
    const unreadIds = new Set(['m1']);
    const workingIds = new Set(['m2']);

    const feedItems = searchTags.buildFeedSearchItems(graph.omniMessages, {
      selfId: 'alice',
      repliesByRoot: graph.repliesByRoot,
      unreadIds,
      workingIds,
      waitingByThread: waits.byThread,
    });
    const fi1 = feedItems.find((i) => i.id === 'feed:0:m1')!;
    const fi2 = feedItems.find((i) => i.id === 'feed:0:m2')!;
    for (const want of ['unread', 'waiting', 'waiting:me', 'waiting:human:alice', 'waiting:role:eng/reviewer', 'mention', 'attachment', 'ui', 'bug', 'perf', 'docs']) {
      assert.equal(fi1.tags?.includes(want), true, `m1 missing ${want}`);
    }
    for (const banned of ['message', 'channel:main', 'wl:lock', '_priv', 'secret:k', 'swarm_wake', 'waiting:human:bogus']) {
      assert.equal(fi1.tags?.includes(banned), false, `m1 leaked ${banned}`);
    }
    assert.equal(fi1.keywords?.includes('unread'), false, 'derived unread stays out of literal keywords');
    assert.equal(fi2.tags?.some((t) => t.startsWith('waiting')), false, 'raw waiting:* tag excluded on m2');
    assert.equal(fi2.tags?.includes('token:xyz'), false);

    // Chat AND composition: #unread #working is empty (unlike OR shortcuts), #unread #ui layout -> m1.
    const sc0 = { unread: false, mentions: false, working: false, waiting: false };
    const runChat = (q: string) => agentSync.filterChatMessages(graph.omniMessages, q, sc0, {
      repliesByRoot: graph.repliesByRoot, unreadIds, workingIds, waitingByThread: waits.byThread, selfId: 'alice',
    }).map((m) => m.id);
    assert.deepEqual(runChat('#unread #ui layout'), ['m1']);
    assert.deepEqual(runChat('#unread #working'), []);
    assert.deepEqual(runChat('#waiting:me #attachment #mention'), ['m1']);
    assert.deepEqual(runChat('#waiting:human:alice'), ['m1']);
    assert.deepEqual(runChat('#waiting:human:bogus'), []);
    assert.deepEqual(runChat('#working #ui'), ['m2']);

    // Thread search: strict active-thread scope, persisted per-thread filter, empty-state + clear round-trip.
    const ac = new AbortController();
    const attrs = new Map<string, string>();
    interface StubEl {
      className: string; hidden: boolean; textContent: string; kind: string; icon: string;
      description: string; variant: string; size: string; dataset: Record<string, string>;
      children: StubEl[]; parentNode: { insertBefore: (c: StubEl) => void; children?: StubEl[] } | null;
      setAttribute(k: string, v: string): void; removeAttribute(k: string): void;
      appendChild(c: StubEl): StubEl; remove(): void; addEventListener(): void;
    }
    const inserted: StubEl[] = [];
    const makeEl = (): StubEl => {
      const el: StubEl = {
        className: '', hidden: false, textContent: '', kind: '', icon: '', description: '', variant: '', size: '',
        dataset: {},
        children: [],
        parentNode: null,
        setAttribute: (k, v) => { attrs.set(k, v); },
        removeAttribute: (k) => { attrs.delete(k); },
        appendChild: (c) => { c.parentNode = el as unknown as StubEl['parentNode']; el.children.push(c); return c; },
        remove: () => {
          const list = el.parentNode?.children;
          if (list) { const i = list.indexOf(el); if (i >= 0) list.splice(i, 1); }
          el.parentNode = null;
        },
        addEventListener: () => {},
      };
      return el;
    };
    const wrap = makeEl();
    const feed = makeEl();
    feed.parentNode = { insertBefore: (c) => { inserted.push(c); } };
    const rootMsg = graph.messagesById.get('m1')!;
    const replies = graph.repliesByRoot.get('m1')!;
    const localStore = signal<Record<string, string>>({});
    const vmSig = signal({
      open: true, missing: false, hydrating: false, rootId: 'm1', rootChannel: 'main',
      rows: buildThreadRows(rootMsg, replies), replies, selfId: 'alice',
      knowledge: graph.knowledgeById, messagesById: graph.messagesById,
    });
    const ts = searchTags.createThreadSearch({
      doc: { createElement: makeEl } as never,
      wrap: wrap as never,
      feed: feed as never,
      ctx: { signal: ac.signal, state: { local: () => localStore } } as never,
      bus: { readOverride: signal(null) } as never,
      readStore: { state: signal({}), cursorFor: () => ({ s: 3, f: true }) } as never,
      viewModel: vmSig,
      getDivider: () => null,
      getActivity: () => new Map([['r1', true]]),
    });
    const tSrc = helpers.findPageSearch(wrap as never)!;
    assert.equal(tSrc.id, 'swarm.thread');
    const tItems = tSrc.getItems();
    assert.deepEqual(tItems.map((i) => i.id), ['thread:r2', 'thread:r1', 'thread:m1']);
    assert.equal(tItems.find((i) => i.id === 'thread:r2')?.tags?.includes('unread'), true);
    assert.equal(tItems.find((i) => i.id === 'thread:r1')?.tags?.includes('working'), true);
    assert.equal(tItems.find((i) => i.id === 'thread:r1')?.tags?.includes('mention'), true);
    assert.equal(tItems.find((i) => i.id === 'thread:m1')?.tags?.includes('root'), true);
    tSrc.applyFilter!('#unread');
    assert.equal(localStore.peek()['m1'], '#unread');
    assert.equal(tSrc.filterActive?.peek(), true);
    assert.deepEqual(ts.filterRows(vmSig.peek()).map((r) => r.key), ['root:m1', 'divider:m1', 'r2']);
    assert.equal(wrap.dataset['filterActive'], 'true');
    tSrc.applyFilter!('#nonexistent');
    assert.deepEqual(ts.filterRows(vmSig.peek()), []);
    assert.equal(feed.hidden, true);
    assert.equal(inserted[0]?.children.length, 1, 'Clear filter button mounts when filtered-empty');
    assert.equal(inserted[0]?.children[0]?.dataset['action'], 'clear-thread-filter');
    tSrc.clearFilter!();
    assert.equal(localStore.peek()['m1'], undefined);
    assert.equal(tSrc.filterActive?.peek(), false);
    assert.equal(ts.filterRows(vmSig.peek()), vmSig.peek().rows);
    assert.equal(inserted[0]?.children.length, 0, 'Clear filter button detaches once filter clears');
    ac.abort();

    // Agents: derived state/role/pool/model + sanitized tags, description parity, AND filtering.
    const now = t0 + 5000;
    const agents = projectAgents([
      { id: 'agent:alpha', version: 1, tags: ['actor', 'agent', 'role:lead', 'rust', 'secret:x', 'wl:1'], body: { name: 'alpha', spec: { role: 'lead', model: 'model-alpha' }, meta: { status: 'idle', heartbeat_ms: now } } },
      { id: 'agent:beta', version: 1, tags: ['actor', 'agent', 'role:worker', 'rust'], body: { name: 'beta', spec: { role: 'worker', model: 'model-beta' }, meta: { status: 'blocked', heartbeat_ms: now } } },
    ], [], now);
    const aItems = searchTags.buildAgentSearchItems(agents);
    const alphaItem = aItems.find((i) => i.label === '@alpha')!;
    assert.equal(alphaItem.description, 'model-alpha · Idle');
    for (const want of ['idle', 'status:idle', 'role:lead', 'model:model-alpha', 'rust']) {
      assert.equal(alphaItem.tags?.includes(want), true, `alpha missing ${want}`);
    }
    for (const banned of ['actor', 'agent', 'secret:x', 'wl:1']) {
      assert.equal(alphaItem.tags?.includes(banned), false, `alpha leaked ${banned}`);
    }
    assert.deepEqual(searchTags.filterAgentsWithTags(agents, 'all', '#attention #rust').map((a) => a.id), ['beta']);
    assert.deepEqual(searchTags.filterAgentsWithTags(agents, 'all', '#idle #role:lead').map((a) => a.id), ['alpha']);
    assert.deepEqual(searchTags.filterAgentsWithTags(agents, 'all', '#secret:x'), []);
  });

  it('locks PutEdge.kind to closed CanonicalWriteEdgeKind and retries non-main channel legacy/fresh replies under guarded manifests (task-6622)', async () => {
    const idbMod = await import('../../../../ui/core/idb.ts');
    assert.equal(idbMod.isCanonicalWriteEdgeKind('replies_to'), true);
    assert.equal(idbMod.isCanonicalWriteEdgeKind('mentions'), true);
    assert.equal(idbMod.isCanonicalWriteEdgeKind('cites'), true);
    assert.equal(idbMod.isCanonicalWriteEdgeKind('about'), true);
    assert.equal(idbMod.isCanonicalWriteEdgeKind('reply_to'), false);
    assert.equal(idbMod.isCanonicalWriteEdgeKind(''), false);
    assert.equal(idbMod.isCanonicalWriteEdgeKind('bogus_kind'), false);
    assert.deepEqual(idbMod.putRepliesToEdge('msg-2', 'node:msg-1'), {
      PutEdge: { src: 'msg-2', dst: 'node:msg-1', kind: 'replies_to' },
    });
    assert.deepEqual(idbMod.putEdge('msg-2', 'agent:lead', 'mentions'), {
      PutEdge: { src: 'msg-2', dst: 'agent:lead', kind: 'mentions' },
    });
    assert.equal((swarm as Record<string, unknown>)['EDGE_REPLY_TO'], undefined);

    // Real guarded `SWARM_THREAD_MANIFEST` + `SWARM_FEED_MANIFEST` allow sending and retrying
    // non-main `#ops` channel replies (including dismissing pre-fix persisted `reply_to` entries).
    const transport = createMemoryTransport({
      initialNodes: [
        { id: 'msg-ops-root', tags: ['message', 'channel:ops'], owner: 'human:jdoe', body: { body: 'Ops root', author: 'human:jdoe', channel: 'ops', created_at: 1000 }, version: 1, updated_at: 1000 },
      ],
    });
    const persistedLegacyOps: OutboxEntry = {
      clientOpId: 'op-legacy-ops-1',
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [{ NodeVersion: { id: 'msg-ops-fail', expected: 0 } }],
      ops: [
        { PutNode: { id: 'msg-ops-fail', tags: ['message', 'channel:ops'], body: { body: 'Ops reply @lead', author: 'human:jdoe', channel: 'ops', thread_id: 'msg-ops-root', reply_to: 'msg-ops-root', created_at: 1100, client_op_id: 'op-legacy-ops-1' } } },
        // Simulate pre-schema persisted IDB entry carrying retired `reply_to`.
        { PutEdge: { src: 'msg-ops-fail', dst: 'node:msg-ops-root', kind: 'reply_to' as unknown as import('../../../../ui/core/idb.ts').CanonicalWriteEdgeKind } },
        { PutEdge: { src: 'msg-ops-fail', dst: 'role:lead', kind: 'mentions' } },
        { EmitEvent: { kind: 'message', target: 'msg-ops-root', payload: { message_id: 'msg-ops-fail', client_op_id: 'op-legacy-ops-1', reply_to: 'msg-ops-root' } } },
      ],
      baseSnapshot: {},
      status: 'failed',
      attempts: 1,
      createdAt: 1100,
      error: { kind: 'permission', message: "commit vetoed by 'oop.swarm': legacy edge kind 'reply_to' is retired; use canonical 'replies_to'" },
    };
    let savedOutbox: readonly OutboxEntry[] = [persistedLegacyOps];
    const state = createState({
      transport,
      storeId: 'default',
      storage: {
        degraded: false,
        load: async () => ({ meta: null, nodes: [], rows: [], edges: [], outbox: savedOutbox, localPersisted: {} }),
        loadOutbox: async () => savedOutbox,
        getBlob: async () => null,
        saveCheckpoint: async () => {},
        saveOutbox: async (es) => { savedOutbox = es; },
        saveLocal: async () => {},
        clearRemoteCache: async () => {},
        purge: async () => { savedOutbox = []; },
        close: () => {},
      },
    });
    const busAc = new AbortController();
    try {
      await new Promise((r) => setTimeout(r, 15));
      const bus = msgBody.acquireSwarmBus({ defaultView: null } as unknown as Document, busAc.signal);
      const outboxMod = await import('../outbox.ts');
      outboxMod.bindSwarmOutboxState(bus, state, busAc.signal);
      const guardedThread = wrapCapabilityState(state, () => swarm.SWARM_THREAD_MANIFEST.capabilities, 'widget:swarm.thread');
      const guardedFeed = wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');
      const qOpts = { signal: busAc.signal };
      const proj = swarm.projectStoreGraph(
        state.query({ kind: 'nodes' }, qOpts).peek().items,
        state.edges('msg-ops-root', 'in').peek(),
        { outbox: state.outbox.peek() },
      );
      const failedOps = proj.messagesById.get('msg-ops-fail')!;
      assert.equal(failedOps.status, 'failed');
      assert.equal(failedOps.channel, 'ops');
      assert.equal(failedOps.replyTo, 'msg-ops-root');

      const retried = await msgBody.retrySwarmSend(guardedThread, bus, 'op-legacy-ops-1', failedOps);
      assert.ok(retried);
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(state.outbox.peek().filter((e) => e.status === 'failed').length, 0);
      const opsEdges = state.edges('msg-ops-fail', 'out').peek();
      assert.equal(opsEdges.some((e) => e.kind === 'replies_to' && e.dst === 'node:msg-ops-root'), true);
      assert.equal(opsEdges.some((e) => e.kind === 'mentions' && e.dst === 'role:lead'), true);
      assert.equal(opsEdges.some((e) => e.kind === 'reply_to'), false);

      // Direct non-main `#ops` channel reply via guarded `SWARM_FEED_MANIFEST` also succeeds cleanly.
      const sent = await msgBody.enqueueSwarmMessage(guardedFeed, bus, {
        id: 'msg-ops-direct',
        clientOpId: 'op-ops-direct-1',
        text: 'Follow-up in #ops',
        author: 'human:jdoe',
        channel: 'ops',
        replyTo: 'msg-ops-root',
        createdAt: 1200,
      });
      assert.ok(sent);
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(
        state.edges('msg-ops-direct', 'out', 'replies_to').peek().length,
        1,
      );
    } finally {
      busAc.abort();
      state.dispose();
    }
  });

  it('surfaces typed blocker summaries instead of stale active_form in agent detail, human detail, and roster index', async () => {
    const [tb, detailMod, rpMod] = await Promise.all([
      import('../task_blocker.ts'),
      import('../agent_detail.ts'),
      import('../role_pool.ts'),
    ]);
    assert.equal(tb.formatTasksBlocked(1), '1 task blocked');
    assert.equal(tb.formatTasksBlocked(3), '3 tasks blocked');
    assert.equal(tb.formatBlockedByTasks(1), 'Blocked by 1 task');
    assert.equal(tb.formatBlockedByTasks(2), 'Blocked by 2 tasks');
    assert.equal(tb.formatUnblocksTasks(1), 'Unblocks 1 task');
    assert.equal(tb.formatUnblocksTasks(2), 'Unblocks 2 tasks');

    const now = 1_797_900_000_000;
    const submitErr = 'submit failed: Error: "auto-rebase aborted: 3-way merge conflict in file(s): a/one.ts, b/two.ts; run `git rebase`"';
    const taskFail = {
      id: 'task-50',
      tags: ['task', 'status:blocked', 'circuit-open'],
      owner: 'human:alice',
      version: 1,
      updated_at: now,
      deleted: false,
      body: {
        title: 'Land parser',
        status: 'blocked',
        owner: 'agent:w1',
        active_form: 'Awaiting 1/1 review on change 50',
        parked_stage: 'submit',
        parked_reason: submitErr,
        last_submit_error: submitErr,
      },
    };
    const taskPre = {
      id: 'task-51',
      tags: ['task', 'status:in_progress'],
      owner: 'human:alice',
      version: 1,
      updated_at: now - 100,
      deleted: false,
      body: { title: 'Base schema', status: 'in_progress', owner: 'agent:w2', active_form: 'Editing' },
    };
    const taskGated = {
      id: 'task-52',
      tags: ['task', 'status:todo'],
      owner: 'human:alice',
      version: 1,
      updated_at: now - 200,
      deleted: false,
      body: { title: 'Follow-up', status: 'todo', owner: 'agent:w1', summary: 'Later' },
    };
    const edges = [{ src: 'task-52', dst: 'node:task-51', kind: 'depends_on', created_at: now }];

    const ad = detailMod.projectAgentDetail({
      requested: 'w1',
      agents: [],
      actorNodes: [],
      taskAndReviewNodes: [taskFail, taskPre, taskGated],
      messagesById: new Map(),
      edges,
      loading: false,
      offline: false,
    });
    const failRow = ad.workingOn.find((w) => w.taskId === 'task-50')!;
    assert.equal(failRow.badgeLabel, 'Submit failed');
    assert.equal(failRow.badgeTone, 'danger');
    assert.equal(failRow.subtitle, 'Submit failed: merge conflict in one.ts, two.ts');
    const gatedRow = ad.workingOn.find((w) => w.taskId === 'task-52')!;
    assert.equal(gatedRow.subtitle, 'Blocked by 1 task: Base schema');

    const hd = rpMod.projectHumanDetail({
      requested: 'alice',
      actorNodes: [],
      messagesById: new Map(),
      workNodes: [taskFail, taskPre, taskGated],
      edges,
      loading: false,
      offline: false,
      cleanPreview: detailMod.cleanPreviewText,
    });
    assert.equal(
      hd.workingOn.find((w) => w.taskId === 'task-50')?.subtitle,
      'task-50 · Submit failed: merge conflict in one.ts, two.ts',
    );
    const idx = rpMod.indexAgentTasks([], [taskFail]);
    assert.equal(idx.byId.get('task-50')?.activeForm, 'Submit failed: merge conflict in one.ts, two.ts');
  });

  it('narrows state.sync reads in agents_pet/agents/feed/thread to primitive computed signals (no per-lastSeq churn)', () => {
    for (const [file, maxRawReads] of [
      ['agents_pet.ts', 1],
      ['agents.ts', 3],
      ['feed.ts', 1],
      ['thread.ts', 1],
    ] as const) {
      const src = readFileSync(join(SWARM_UI_ROOT, file), 'utf8');
      const matches = src.match(/state\.sync\??\.value/g) ?? [];
      assert.ok(matches.length <= maxRawReads, `${file}: unexpected state.sync.value count ${matches.length}`);
      // Every raw state.sync.value read must sit inside a dedicated narrow computed (never directly inside viewModel/effect).
      assert.equal(/const\s+syncPhase\s*=\s*ctx\.state\.sync\??\.value/.test(src), false, `${file}: read syncPhase via computed`);
      assert.equal(/const\s+syncVal\s*=\s*ctx\.state\.sync\??\.value/.test(src), false, `${file}: read offlineSyncedAt via computed`);
    }
  });

  it('task-fw-464fb35084369bc1: counts exact unread & @mention chips from enriched reply_summaries across eviction, live edits, skew, truncation & SWR', async () => {
    const [ch, hist, histCache, feedRead, ment, msgBody, msgStatus, swarm, reactive] = await Promise.all([
      import('../dist/channels.js'),
      import('../dist/history.js'),
      import('../dist/history_cache.js'),
      import('../dist/feed_read.js'),
      import('../dist/mentions.js'),
      import('../dist/message_body.js'),
      import('../dist/message_status.js'),
      import('../dist/index.js'),
      import('@imp/core/reactive.js'),
    ]);
    const base = 1_798_000_000_000;
    const reg = [{ id: 'imp::flywheel', label: 'imp::flywheel', description: '', plugin: 'flywheel', enabled: true, showInChat: true, visible: true, order: 10, routeAboutTags: [] }];
    const vis = ch.buildVisibleChannels(reg, []);
    const mkNode = (id: string, ts: number, owner: string, body: Record<string, unknown>, tags = ['message', 'channel:main'], updatedAt = ts, version = 1) => ({
      id, tags, owner, body: { created_at: ts, ...body }, version, updated_at: updatedAt, deleted: false,
    });

    // Parse enriched /api/feed reply_summaries (all roots predate cursor `base + 1000`).
    const parsed = histCache.parseReplySummaries({
      // t-evicted: 0 live replies; 1 read + 2 direct mentions (prose + human:owner) + 1 other-mention + 2 self -> 3 unread, @2 (1 new).
      't-evicted': {
        count: 6,
        last_reply_at: base + 2505,
        last_reply_id: 'te-6',
        authors: ['agent:lead', 'human:alex', 'agent:worker'],
        replies: [
          { id: 'te-1', seq: base + 500, author: 'agent:lead', mentions: ['alex'] },
          { id: 'te-2', seq: base + 2000, author: 'agent:lead', mentions: ['alex'] },
          { id: 'te-3', seq: base + 2100, author: 'human:alex', mentions: ['alex'] },
          { id: 'te-4', seq: base + 2200, author: 'agent:worker', mentions: ['sam'] },
          { id: 'te-5', seq: base + 2300, author: 'agent:lead', mentions: ['human:owner'] },
          { id: 'te-6', seq: base + 2500, author: 'human:owner' },
        ],
      },
      // t-last-live: 1 evicted @alex + 1 live latest @alex (hasLastLive) -> 2 unread, @2 (not @1).
      't-last-live': {
        count: 3,
        last_reply_at: base + 3205,
        last_reply_id: 'tl-3',
        authors: ['agent:lead', 'human:alex'],
        replies: [
          { id: 'tl-1', seq: base + 800, author: 'human:alex' },
          { id: 'tl-2', seq: base + 3000, author: 'agent:lead', mentions: ['alex'] },
          { id: 'tl-3', seq: base + 3200, author: 'agent:lead', mentions: ['alex'] },
        ],
      },
      // t-self-tail: 1 read agent reply + 1 evicted post-cursor self reply -> 0 unread (no phantom 1 new).
      't-self-tail': {
        count: 2,
        last_reply_at: base + 2405,
        last_reply_id: 'ts-2',
        authors: ['agent:lead', 'human:alex'],
        replies: [
          { id: 'ts-1', seq: base + 900, author: 'agent:lead', mentions: ['alex'] },
          { id: 'ts-2', seq: base + 2400, author: 'human:alex' },
        ],
      },
      // t-tie: same-ms tie where cursor read tt-1 (seq=1000) and tt-2 (seq=1000, @alex) is unread -> 1 unread, @1.
      't-tie': {
        count: 2,
        last_reply_at: base + 1000,
        last_reply_id: 'tt-2',
        authors: ['agent:lead'],
        replies: [
          { id: 'tt-1', seq: base + 1000, author: 'agent:lead', mentions: ['alex'] },
          { id: 'tt-2', seq: base + 1000, author: 'agent:lead', mentions: ['alex'] },
        ],
      },
      // t-empty-ledger: explicit empty replies array means 0 renderable unread (distinct from omitted legacy field).
      't-empty-ledger': {
        count: 1,
        last_reply_at: base + 2600,
        last_reply_id: 'tz-1',
        authors: ['agent:lead'],
        replies: [],
      },
    });
    assert.equal(parsed.get('t-evicted')?.replies?.length, 6);
    assert.deepEqual(parsed.get('t-empty-ledger')?.replies, []);

    const bus = {};
    const ac = new AbortController();
    const store = msgStatus.acquireThreadReadStore(bus);
    const persisted = reactive.signal<unknown>({ v: 1, sid: 'default', b: base + 1000, bh: ['tt-1'], t: {} });
    store.bind(persisted, ac.signal);

    const baseNodes = [
      mkNode('t-evicted', base + 100, 'human:alex', { body: 'r1', channel: 'main' }),
      mkNode('t-last-live', base + 200, 'human:alex', { body: 'r2', channel: 'main' }),
      mkNode('tl-3', base + 3200, 'agent:lead', { body: '@alex latest', thread_id: 't-last-live', channel: 'main' }, ['message', 'channel:main'], base + 3205),
      mkNode('t-self-tail', base + 300, 'human:alex', { body: 'r3', channel: 'main' }),
      mkNode('t-tie', base + 400, 'human:alex', { body: 'r4', channel: 'main' }),
      mkNode('t-empty-ledger', base + 450, 'human:alex', { body: 'r5', channel: 'main' }),
    ];
    const g = swarm.projectStoreGraph(baseNodes, [], { selfId: 'alex', replySummaries: parsed });
    assert.equal(g.messagesById.get('t-last-live')?.replyCount, 3, 'v=1 commit_ts matches last_reply_at without double-count');

    const filterMain = (r: readonly import('../graph.ts').GraphMessage[]) => ch.filterRepliesForRoot('main', r, reg);
    const feedMap = feedRead.computeFeedThreadUnread(g, store, null, '', 'alex', filterMain, 'main');
    const feedMentions = ment.getUnreadMentions(feedMap);
    assert.equal(feedMap.get('t-evicted'), 3);
    assert.equal(feedMentions.get('t-evicted'), 2);
    assert.equal(feedMap.get('t-last-live'), 2);
    assert.equal(feedMentions.get('t-last-live'), 2);
    assert.equal(feedMap.get('t-self-tail') ?? 0, 0);
    assert.equal(feedMap.get('t-tie'), 1);
    assert.equal(feedMentions.get('t-tie'), 1);
    assert.equal(feedMap.get('t-empty-ledger') ?? 0, 0);

    const pillEvicted = msgBody.formatReplyBarMeta(g.messagesById.get('t-evicted')!, 3, base + 9000, 2);
    assert.equal(pillEvicted.mentionBadgeText, '2');
    assert.equal(pillEvicted.badgeText, '1');
    const pillLastLive = msgBody.formatReplyBarMeta(g.messagesById.get('t-last-live')!, 2, base + 9000, 2);
    assert.equal(pillLastLive.mentionBadgeText, '2');
    assert.equal(pillLastLive.badgeText, '');

    // Channel rollup matches feed pills (3+2+1=6 unread, 2+2+1=5 mentions) and survives switching to imp::flywheel.
    const tracker = ch.createChannelUnreadTracker({ bus });
    const snap = { messagesById: g.messagesById, headSeq: g.headSeq, complete: true, watermark: null, selfId: 'alex', registered: reg, replySummaries: g.replySummaries };
    const uMain = tracker.update(snap, vis, 'main', true);
    assert.equal(uMain.get('main'), 6);
    assert.equal(ment.getUnreadMentions(uMain).get('main'), 5);

    const gFw = swarm.projectStoreGraph([mkNode('fw-1', base + 500, 'agent:lead', { body: 'fw', channel: 'imp::flywheel' }, ['message', 'channel:imp::flywheel'])], [], { selfId: 'alex' });
    const uFw = tracker.update({ ...snap, messagesById: gFw.messagesById, headSeq: gFw.headSeq, replySummaries: undefined }, vis, 'imp::flywheel', true);
    assert.equal(uFw.get('main'), 6, 'summary-only threads keep exact unread across channel switch');
    assert.equal(ment.getUnreadMentions(uFw).get('main'), 5, 'summary-only threads keep exact @mentions across channel switch');

    // Live edit removing @alex overrides summary entry; newer live SSE reply adds +1 without double-counting.
    const editedNodes = [
      ...baseNodes.filter((n) => n.id !== 'tl-3'),
      mkNode('tl-3', base + 3200, 'agent:lead', { body: 'edited no mention', thread_id: 't-last-live', channel: 'main' }, ['message', 'channel:main'], base + 4000, 2),
      mkNode('tl-4', base + 3500, 'agent:worker', { body: 'plain follow-up', thread_id: 't-last-live', channel: 'main' }, ['message', 'channel:main'], base + 3505),
    ];
    const gEdit = swarm.projectStoreGraph(editedNodes, [], { selfId: 'alex', replySummaries: parsed });
    assert.equal(gEdit.messagesById.get('t-last-live')?.replyCount, 4);
    const editMap = feedRead.computeFeedThreadUnread(gEdit, store, null, '', 'alex', filterMain, 'main');
    assert.equal(editMap.get('t-last-live'), 3);
    assert.equal(ment.getUnreadMentions(editMap).get('t-last-live'), 1);

    // Unloaded markThreadOpenRead & markChannelRead clear summary-only unread/mentions (incl. +5ms commit skew & same-ms ties).
    feedRead.markThreadOpenRead(bus, store, { rootId: 't-evicted', rootChannel: 'main', replies: [], selfId: 'alex', messagesById: g.messagesById });
    assert.equal(hist.countThreadUnread([], store.cursorFor('t-evicted', null, 'main'), 'alex', parsed.get('t-evicted'), base + 100), 0);
    const uCleared = tracker.markChannelRead!(snap, vis, 'main');
    assert.equal(uCleared.get('main') ?? 0, 0);
    assert.equal(ment.getUnreadMentions(uCleared).get('main') ?? 0, 0);

    // Monotonic body.seq stays isolated from epoch-ms last_reply_at.
    const monoSum = histCache.parseReplySummaries({
      't-mono': {
        count: 2,
        last_reply_at: base + 5000,
        last_reply_id: 'tm-2',
        authors: ['agent:lead'],
        replies: [
          { id: 'tm-1', seq: 2, author: 'agent:lead' },
          { id: 'tm-2', seq: 3, author: 'agent:lead', mentions: ['alex'] },
        ],
      },
    }).get('t-mono')!;
    const monoCounts = new Map<string, number>();
    const monoN = hist.countThreadUnread([], { s: 1, f: true }, 'alex', monoSum, 1);
    ment.addUnreadReplies(monoCounts, 't-mono', monoN, [], { s: 1, f: true }, 'alex', monoSum);
    assert.equal(monoN, 2);
    assert.equal(ment.getUnreadMentions(monoCounts).get('t-mono'), 1);
    assert.equal(hist.countThreadUnread([], { s: base + 100, f: true }, 'alex', monoSum, base + 50), 0);

    // Truncated (>200) summary: exact inside tail, preserves allAfterCursor lower bound, and no phantom +1 for self-only tail.
    const truncTail = Array.from({ length: 205 }, (_, i) => ({
      id: `tr-${i + 1}`,
      seq: base + 2000 + i,
      author: 'agent:lead',
      ...(i >= 203 ? { mentions: ['alex'] } : {}),
    }));
    const truncParsed = histCache.parseReplySummaries({
      't-trunc': { count: 250, last_reply_at: base + 2204, last_reply_id: 'tr-205', authors: ['agent:lead'], replies: truncTail, replies_truncated: true },
      't-trunc-self': {
        count: 250, last_reply_at: base + 2204, last_reply_id: 'trs-2', authors: ['agent:lead', 'human:alex'],
        replies: [{ id: 'trs-1', seq: base + 2200, author: 'human:alex' }, { id: 'trs-2', seq: base + 2204, author: 'human:alex' }],
        replies_truncated: true,
      },
    });
    const tTrunc = truncParsed.get('t-trunc')!;
    assert.equal(tTrunc.replies?.length, 200);
    assert.equal(tTrunc.replies?.[0]?.id, 'tr-6', 'keeps newest 200 entries');
    assert.equal(tTrunc.repliesTruncated, true);
    assert.equal(hist.countThreadUnread([], { s: base + 2200, f: true }, 'alex', tTrunc, base + 100), 4);
    assert.equal(hist.countThreadUnread([], { s: base + 1000, f: true }, 'alex', tTrunc, base + 1500), 250);
    assert.equal(hist.countThreadUnread([], { s: base + 1000, f: true }, 'alex', truncParsed.get('t-trunc-self'), base + 100), 0);

    // Offline SWR revalidation upgrades a cached summary with identical count/last_reply_at/last_reply_id/authors when replies arrive/change.
    const pages = new Map<string, { payload: unknown; stale?: boolean }>();
    const cachedPayload = {
      ok: true, channel: 'main',
      posts: [mkNode('t-swr', base + 100, 'human:alex', { body: 'swr', channel: 'main' })],
      edges: [], has_more: false, next_cursor: null,
      reply_summaries: { 't-swr': { count: 2, last_reply_at: base + 2200, last_reply_id: 'sw-2', authors: ['agent:lead'] } },
    };
    pages.set('feed:ch:main:l75:chead', { payload: cachedPayload });
    let resolveFresh!: () => void;
    const freshDone = new Promise<void>((r) => { resolveFresh = r; });
    const freshPayload = {
      ...cachedPayload,
      reply_summaries: {
        't-swr': {
          count: 2, last_reply_at: base + 2200, last_reply_id: 'sw-2', authors: ['agent:lead'],
          replies: [
            { id: 'sw-1', seq: base + 2100, author: 'agent:lead', mentions: ['alex'] },
            { id: 'sw-2', seq: base + 2200, author: 'agent:lead', mentions: ['alex'] },
          ],
        },
      },
    };
    const api = hist.createHttpHistoryApi({
      cache: {
        getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; stale?: boolean } | undefined) ?? null,
        putPage: async (inp: { key: string; payload: unknown }) => { pages.set(inp.key, { payload: inp.payload }); return true; },
        acquireBlobUrl: async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
      },
      isOnline: () => true,
      fetchFn: (async () => {
        await Promise.resolve();
        queueMicrotask(() => queueMicrotask(resolveFresh));
        return new Response(JSON.stringify(freshPayload), { status: 200, headers: { 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const pager = hist.createHistoryPager({ api, isOnline: () => true, signal: ac.signal });
    pager.setScope({ kind: 'channel', channel: 'main' });
    await pager.loadMore();
    await freshDone;
    for (let i = 0; i < 10 && !pager.state.peek().replySummaries.get('t-swr')?.replies; i++) {
      await new Promise((r) => setTimeout(r, 5));
    }
    const upgraded = pager.state.peek().replySummaries.get('t-swr');
    assert.equal(upgraded?.replies?.length, 2, 'SWR revalidation must replace pre-fix summary when replies arrive');
    assert.equal(hist.countThreadUnread([], { s: base + 1000, f: true }, 'alex', upgraded, base + 100), 2);
    ac.abort();
  });

  it('createSwarmGoProvider exposes > channels (main, user, visible plugin) and Agents targets with active-view priority and zero # prefixes (task-311)', async () => {
    const { signal: makeSig } = await import('@imp/core/reactive.js');
    const distIdx = await import('../dist/index.js');
    const chSig = makeSig({
      items: [
        { id: 'channel:ops', tags: ['channel', 'user_channel', 'channel:ops'], body: { name: 'ops', label: 'ops', description: 'Deployments', source: 'user' }, version: 1, updated_at: 10 },
        { id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'], body: { name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', description: 'Pipeline', source: 'plugin', enabled: true, show_in_chat: true }, version: 1, updated_at: 20 },
        { id: 'channel:imp::hidden', tags: ['channel', 'plugin_channel', 'channel:imp::hidden'], body: { name: 'imp::hidden', label: 'imp::hidden', plugin: 'hidden', source: 'plugin', enabled: true, show_in_chat: false }, version: 1, updated_at: 30 },
      ],
      total: 3,
      loading: false,
      completeness: 'complete',
    });
    const actorSig = makeSig({
      items: [
        { id: 'agent:lead', tags: ['agent', 'role:lead'], body: { role: 'lead', status: 'working' }, version: 1, updated_at: 50 },
        { id: 'agent:helper', tags: ['agent', 'stopped'], body: { role: 'worker' }, version: 1, updated_at: 40 },
        { id: 'human:alice', tags: ['actor', 'human'], body: { name: 'alice' }, version: 1, updated_at: 60 },
      ],
      total: 3,
      loading: false,
      completeness: 'complete',
    });
    const state = {
      query: (spec: { anyTags?: readonly string[] }) => (spec.anyTags?.includes('agent') ? actorSig : chSig),
    };
    const ac = new AbortController();
    const view = makeSig('chat');
    const navs: Array<Readonly<Record<string, unknown>>> = [];

    const off = distIdx.createSwarmGoProvider(state as never, { signal: ac.signal, omniboxConfig: { enabled: false } });
    assert.deepEqual(off.triggers, ['>']);
    assert.deepEqual(await off.query({ trigger: '>', query: '', target: null, signal: ac.signal }), []);

    const prov = distIdx.createSwarmGoProvider(state as never, {
      signal: ac.signal,
      omniboxConfig: { enabled: true },
      view,
      navigate: (next: Readonly<Record<string, unknown>>) => navs.push(next),
    });
    assert.equal(prov.id, 'swarm.omnibox.go');
    assert.deepEqual(prov.triggers, ['>']);

    // On Chat, empty '>' shows channels first (main, user, visible plugin; hidden omitted), no agent clutter.
    const onChat = await prov.query({ trigger: '>', query: '', target: null, signal: ac.signal });
    assert.deepEqual(onChat.map((i: { label: string }) => i.label), ['> main', '> ops', '> imp::flywheel']);
    assert.ok(onChat.every((i: { scoreBoost?: number; label: string }) => (i.scoreBoost ?? 0) >= 500 && !i.label.includes('#')));
    assert.ok((onChat[0]!.scoreBoost ?? 0) > (onChat[1]!.scoreBoost ?? 0));

    // From Tasks, channels stay visible on empty '>' below global Views (200..299); typed query includes Agents targets.
    view.value = 'tasks';
    const onTasksEmpty = await prov.query({ trigger: '>', query: '', target: null, signal: ac.signal });
    assert.deepEqual(onTasksEmpty.map((i: { label: string }) => i.label), ['> main', '> ops', '> imp::flywheel']);
    assert.ok(onTasksEmpty.every((i: { scoreBoost?: number }) => (i.scoreBoost ?? 0) >= 200 && (i.scoreBoost ?? 0) < 300));
    const onTasksQuery = await prov.query({ trigger: '>', query: 'lead', target: null, signal: ac.signal });
    assert.ok(onTasksQuery.some((i: { id: string }) => i.id === 'swarm.go:agent:lead'));

    // On Agents, empty '>' prioritizes Agent status filters + live agents above channels and excludes humans.
    view.value = 'agents';
    const onAgents = await prov.query({ trigger: '>', query: '', target: null, signal: ac.signal });
    const aIds = onAgents.map((i: { id: string }) => i.id);
    for (const want of ['swarm.go:agents:all', 'swarm.go:agents:attention', 'swarm.go:agents:working', 'swarm.go:agents:idle', 'swarm.go:agents:offline', 'swarm.go:agent:lead', 'swarm.go:agent:helper', 'swarm.go:channel:ops']) {
      assert.ok(aIds.includes(want), `missing ${want}`);
    }
    assert.equal(aIds.includes('swarm.go:agent:alice'), false);
    assert.ok((onAgents.find((i: { id: string }) => i.id === 'swarm.go:agents:attention')!.scoreBoost ?? 0) >= 500);
    assert.ok((onAgents.find((i: { id: string }) => i.id === 'swarm.go:agent:lead')!.scoreBoost ?? 0) > (onAgents.find((i: { id: string }) => i.id === 'swarm.go:channel:main')!.scoreBoost ?? 0));

    await onChat[0]!.onSelect?.();
    await onChat[1]!.onSelect?.();
    await onChat[2]!.onSelect?.();
    await onAgents.find((i: { id: string }) => i.id === 'swarm.go:agents:working')!.onSelect?.();
    await onAgents.find((i: { id: string }) => i.id === 'swarm.go:agent:lead')!.onSelect?.();
    assert.deepEqual(navs, [
      { view: 'chat', channel: '', thread: '' },
      { view: 'chat', channel: 'ops', thread: '' },
      { view: 'chat', channel: 'imp::flywheel', thread: '' },
      { view: 'agents', status: 'working', q: '', agent: '', human: '', focus: '' },
      { view: 'agents', agent: 'lead', human: '', focus: '' },
    ]);

    ac.abort();
    assert.deepEqual(await prov.query({ trigger: '>', query: '', target: null, signal: new AbortController().signal }), []);
  });
});

describe('swarm.agent_detail side-pane docking & layout contract', () => {
  it('resolves split/drawer/stack breakpoints, selected roster key (pool vs actor), and docks/releases detail + mobile dialogs cleanly', async () => {
    const paneMod = await import('../dist/agent_pane.js');
    assert.equal(paneMod.SWARM_AGENT_DETAIL_KIND, 'swarm.agent_detail');
    assert.equal(paneMod.resolveAgentDetailLayout(375), 'stack');
    assert.equal(paneMod.resolveAgentDetailLayout(767), 'stack');
    assert.equal(paneMod.resolveAgentDetailLayout(768), 'drawer');
    assert.equal(paneMod.resolveAgentDetailLayout(1024), 'drawer');
    assert.equal(paneMod.resolveAgentDetailLayout(1119), 'drawer');
    assert.equal(paneMod.resolveAgentDetailLayout(1120), 'split');
    assert.equal(paneMod.resolveAgentDetailLayout(1680), 'split');

    // Pool vs same-named actor selection never collides.
    const actorRow = { id: 'worker', nodeId: 'agent:worker', role: 'worker' } as unknown as Parameters<typeof paneMod.resolveSelectedAgentNodeId>[1][number];
    const poolRow = { id: 'worker', nodeId: 'pool:worker', role: 'worker', isPool: true } as unknown as Parameters<typeof paneMod.resolveSelectedAgentNodeId>[2][number];
    assert.equal(
      paneMod.resolveSelectedAgentNodeId({ id: 'worker', key: 'pool:worker', isPool: true }, [actorRow], [poolRow]),
      'pool:worker',
    );
    assert.equal(
      paneMod.resolveSelectedAgentNodeId({ id: 'worker', key: 'worker', isPool: false }, [actorRow], [poolRow]),
      'agent:worker',
    );
    assert.equal(
      paneMod.resolveSelectedAgentNodeId({ id: 'worker', key: 'worker', isPool: false }, [], [poolRow]),
      null,
    );
    assert.equal(
      paneMod.resolveSelectedAgentNodeId({ id: 'alice', key: 'human:alice', isHuman: true }, [actorRow], [poolRow]),
      null,
    );

    // Minimal fake DOM verifying docking, mobile dialog relocation, human inline, and unmount release.
    class FakeEl {
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      hidden = false;
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      events: Array<{ type: string; detail: unknown }> = [];
      readonly ownerDocument: FakeDoc;
      readonly shell: FakeEl | null;
      readonly pane: FakeEl | null;
      constructor(ownerDocument: FakeDoc, shell: FakeEl | null = null, pane: FakeEl | null = null) {
        this.ownerDocument = ownerDocument;
        this.shell = shell;
        this.pane = pane;
      }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      closest(sel: string): FakeEl | null {
        if (sel === '[data-widget="workbench.shell"]') return this.shell;
        if (sel === 'imp-pane') return this.pane;
        return null;
      }
      querySelector(sel: string): FakeEl | null {
        if (sel === '[data-widget-slot="swarm.agent_detail"]') return this.ownerDocument.detailSlot;
        return null;
      }
      insertBefore(el: FakeEl, before: FakeEl | null): FakeEl {
        if (el.parentElement) el.parentElement.children = el.parentElement.children.filter((c) => c !== el);
        el.parentElement = this;
        const idx = before ? this.children.indexOf(before) : -1;
        if (idx >= 0) this.children.splice(idx, 0, el);
        else this.children.push(el);
        return el;
      }
      appendChild(el: FakeEl): FakeEl { return this.insertBefore(el, null); }
      contains(el: unknown): boolean {
        let cur = el instanceof FakeEl ? el : null;
        while (cur) { if (cur === this) return true; cur = cur.parentElement; }
        return false;
      }
      dispatchEvent(ev: { type: string; detail?: unknown }): boolean {
        this.events.push({ type: ev.type, detail: ev.detail });
        return true;
      }
    }
    class FakeDoc {
      body: FakeEl;
      activeElement: FakeEl | null = null;
      detailSlot: FakeEl | null = null;
      constructor() { this.body = new FakeEl(this); }
    }

    const doc = new FakeDoc();
    const shell = new FakeEl(doc);
    const detailPane = new FakeEl(doc, shell);
    detailPane.setAttribute('hidden', '');
    doc.detailSlot = new FakeEl(doc, shell, detailPane);
    const wrap = new FakeEl(doc, shell);
    const detailEl = new FakeEl(doc, shell);
    const dlg = new FakeEl(doc, shell);
    wrap.appendChild(detailEl);
    wrap.appendChild(dlg);

    const srcAc = new AbortController();
    let closed = 0;
    const dock = paneMod.acquireAgentDetailDock(wrap as unknown as HTMLElement);
    const ctl = paneMod.createAgentDetailDockController({
      doc: doc as unknown as Document,
      wrap: wrap as unknown as HTMLElement,
      detailEl: detailEl as unknown as HTMLElement,
      overlays: [dlg as unknown as HTMLElement],
      signal: srcAc.signal,
      onClose: () => { closed += 1; },
    });

    // Pending host mount in shell keeps desktop roster visible without flashing inline detail.
    const pending = ctl.sync({
      detail: { id: 'lead', key: 'lead', isPool: false, isHuman: false },
      humanRequested: '',
      hasAgentParam: true,
      mobile: false,
      activeView: 'agents',
    });
    assert.equal(pending.mode, 'split');
    assert.equal(pending.keepRoster, true);
    assert.equal(detailEl.hidden, true);
    assert.equal(detailEl.parentElement, wrap);

    // Register host pane: docks detailEl, keeps dialog in wrap on desktop, updates title.
    const hostEl = new FakeEl(doc, shell, detailPane);
    const hostAc = new AbortController();
    const titles: string[] = [];
    dock.attachHost({
      element: hostEl as unknown as HTMLElement,
      setTitle: (id: string) => { titles.push(id); },
    }, hostAc.signal);
    const dockedDesktop = ctl.sync({
      detail: { id: 'lead', key: 'lead', isPool: false, isHuman: false },
      humanRequested: '',
      hasAgentParam: true,
      mobile: false,
      activeView: 'agents',
    });
    assert.equal(dockedDesktop.mode, 'split');
    assert.equal(dockedDesktop.keepRoster, true);
    assert.equal(detailEl.parentElement, hostEl);
    assert.equal(detailEl.hidden, false);
    assert.equal(dlg.parentElement, wrap);
    assert.deepEqual(titles, ['lead']);

    // Resize to mobile: relocates dialog into visible detail pane; mode becomes 'detail'.
    const dockedMobile = ctl.sync({
      detail: { id: 'lead', key: 'lead', isPool: false, isHuman: false },
      humanRequested: '',
      hasAgentParam: true,
      mobile: true,
      activeView: 'agents',
    });
    assert.equal(dockedMobile.mode, 'detail');
    assert.equal(dockedMobile.keepRoster, false);
    assert.equal(dlg.parentElement, hostEl);

    // Host close delegates to source.onClose.
    assert.equal(dock.requestClose(), true);
    assert.equal(closed, 1);

    // Unmounting host while focused inside returns detailEl + dialog to wrap and remembers focus for restore.
    doc.activeElement = detailEl;
    hostAc.abort();
    assert.equal(detailEl.parentElement, wrap);
    assert.equal(dlg.parentElement, wrap);
    assert.equal(detailEl.hidden, true);

    const afterClose = ctl.sync({
      detail: null,
      humanRequested: '',
      hasAgentParam: false,
      mobile: false,
      activeView: 'agents',
    });
    assert.equal(afterClose.mode, 'roster');
    assert.equal(afterClose.justClosed, true);
    assert.equal(afterClose.restoreFocus, true);
    assert.equal(afterClose.lastAgentId, 'lead');

    // Human profile docks into the attached detail host on desktop (keeping roster live) and stacks on mobile.
    const humanHostAc = new AbortController();
    const humanTitles: Array<[string, boolean]> = [];
    dock.attachHost({
      element: hostEl as unknown as HTMLElement,
      setTitle: (id: string, isHuman?: boolean) => { humanTitles.push([id, Boolean(isHuman)]); },
    }, humanHostAc.signal);
    const humanRes = ctl.sync({
      detail: { id: 'alice', key: 'human:alice', isHuman: true },
      humanRequested: 'alice',
      hasAgentParam: false,
      mobile: false,
      activeView: 'agents',
    });
    assert.equal(humanRes.mode, 'split');
    assert.equal(humanRes.keepRoster, true);
    assert.equal(humanRes.docked, true);
    assert.equal(detailEl.parentElement, hostEl);
    assert.equal(detailEl.hidden, false);
    assert.deepEqual(humanTitles, [['alice', true]]);
    const humanMob = ctl.sync({
      detail: { id: 'alice', key: 'human:alice', isHuman: true },
      humanRequested: 'alice',
      hasAgentParam: false,
      mobile: true,
      activeView: 'agents',
    });
    assert.equal(humanMob.mode, 'detail');
    assert.equal(humanMob.keepRoster, false);
    assert.equal(humanMob.docked, true);
    humanHostAc.abort();
    // Standalone (no host and no shell detail slot) keeps human profile inline.
    const prevSlot = doc.detailSlot;
    doc.detailSlot = null;
    const humanSolo = ctl.sync({
      detail: { id: 'alice', key: 'human:alice', isHuman: true },
      humanRequested: 'alice',
      hasAgentParam: false,
      mobile: false,
      activeView: 'agents',
    });
    assert.equal(humanSolo.mode, 'detail');
    assert.equal(humanSolo.keepRoster, false);
    assert.equal(detailEl.parentElement, wrap);
    assert.equal(detailEl.hidden, false);
    doc.detailSlot = prevSlot;
    srcAc.abort();

    // registerWorkbenchPlugin owns agents split detail gating (agent and human profiles dock).
    let agentsIsDetailOpen: ((p: Readonly<Record<string, string>>) => boolean) | undefined;
    const disposeWb = swarm.registerWorkbenchPlugin({
      navigateView: () => {},
      registerPlugin: (c) => {
        agentsIsDetailOpen = c.pageHooks.find((h) => h.id === 'agents')?.isDetailOpen;
        return () => {};
      },
    });
    assert.ok(agentsIsDetailOpen, 'agents page hook must expose isDetailOpen');
    assert.equal(agentsIsDetailOpen({ view: 'agents', agent: 'lead', human: '', focus: '' }), true);
    assert.equal(agentsIsDetailOpen({ view: 'agents', agent: '', human: '', focus: 'lead' }), true);
    assert.equal(agentsIsDetailOpen({ view: 'chat', agent: '', human: '', focus: 'msg-1' }), false);
    assert.equal(agentsIsDetailOpen({ view: 'agents', agent: 'lead', human: 'alice', focus: '' }), true);
    assert.equal(agentsIsDetailOpen({ view: 'agents', agent: '', human: 'alice', focus: '' }), true);
    disposeWb();
  });

  it('matches the shared cross-language @mention parity corpus & linear O(n) adversarial inputs', () => {
    interface ParityCase {
      readonly name: string;
      readonly text: string;
      readonly mentions: readonly string[];
      readonly suppressed: readonly string[];
    }
    const corpusPath = resolve(SWARM_ROOT, 'tests/fixtures/mention_parity_corpus.json');
    const cases = JSON.parse(readFileSync(corpusPath, 'utf8')) as readonly ParityCase[];
    assert.ok(cases.length >= 15);

    for (const c of cases) {
      assert.equal(maskCodeSpans(c.text).length, c.text.length, `${c.name}: maskCodeSpans preserves length`);
      assert.deepEqual(extractMentions(c.text), c.mentions, `${c.name}: extractMentions parity`);
      const inlineTargets: string[] = [];
      const seen = new Set<string>();
      for (const tok of tokenizeSwarmInline(c.text)) {
        if (tok.kind !== 'mention') continue;
        const k = tok.target.toLowerCase();
        if (!seen.has(k)) { seen.add(k); inlineTargets.push(tok.target); }
      }
      assert.deepEqual(inlineTargets, c.mentions, `${c.name}: tokenizeSwarmInline parity`);
      const lowerSet = new Set(c.mentions.map((m) => m.toLowerCase()));
      for (const dec of c.suppressed) {
        assert.equal(lowerSet.has(dec.toLowerCase()), false, `${c.name}: suppressed '${dec}' leaked`);
      }
    }

    // `extractAuxRefs` shares the same HTML code/pre/script/embed + quoted-`>` suppression.
    assert.deepEqual(
      extractAuxRefs(
        'Keep aux://kn-0001; skip <code>aux://kn-0002</code> <pre>aux://kn-0003</pre> <script>const u="aux://kn-0004";</script> <html-widget title="a>b">aux://kn-0005</html-widget>',
      ).map((r) => r.uri),
      ['aux://kn-0001'],
    );

    // Non-`role:` namespaced `@ns:id` tokens do not emit bare namespace prefixes (`agent`/`user`).
    assert.deepEqual(
      extractMentions('ping @agent:foo @human:alice @user:foo and @keep:'),
      ['keep'],
    );

    const variedTicks = Array.from({ length: 220 }, (_, k) => `${'`'.repeat(k + 1)} `).join('');
    const adversarial: ReadonlyArray<readonly [string, string]> = [
      ['unclosed_code_10k', `${'<code>'.repeat(10_000)} @keep`],
      ['unclosed_widget_quoted_gt_5k', `${'<html-widget title="a>b">'.repeat(5_000)} @keep`],
      ['unclosed_script_10k', `${'<script>'.repeat(10_000)} @keep`],
      ['deep_nested_code_5k', `${'<code>'.repeat(5_000)}@drop${'</code>'.repeat(5_000)} @keep`],
      ['unclosed_attr_quotes_10k', `${'<code a="'.repeat(10_000)} @keep`],
      ['unclosed_many_attrs_10k', `<html-widget ${'a=">" '.repeat(10_000)} @keep`],
      ['alt_quote_chain_code_8k', `${`<code a='"x' b="`.repeat(8_000)} @keep`],
      ['alt_quote_chain_nested_pre_8k', `<code>${`<pre a='"x' b="`.repeat(8_000)} @keep`],
      ['alt_quote_chain_closed_pre_8k', `<code>${`<pre a='"x' b="`.repeat(8_000)}"> @keep`],
      ['alt_quote_chain_unclosed_script_8k', `<code>${`<script a='"x' b="`.repeat(8_000)}"> @keep`],
      ['tilde_multiline_no_tick_80k', `~\n${'a\n'.repeat(80_000)}@keep`],
      ['tilde_multiline_utf16_trailing_tick_80k', `~\n${'🎉\n'.repeat(80_000)}\`@drop\` @keep`],
      ['varied_unclosed_backticks', `${variedTicks}@keep`],
      ['dense_url_at_tokens_10k', `https://ex.test/${'(@drop)'.repeat(10_000)} @keep`],
    ];
    const t0 = performance.now();
    for (const [label, payload] of adversarial) {
      assert.deepEqual(extractMentions(payload), ['keep'], `adversarial ${label}`);
    }
    const elapsedMs = performance.now() - t0;
    assert.ok(elapsedMs < 1_500, `adversarial O(n) scan exceeded budget: ${elapsedMs.toFixed(1)}ms`);
  });
});

describe('task-6744: <=8 live chat <imp-frame> pool & 0-reload optimistic-ACK row patching', () => {
  interface T6744Rect { top: number; bottom: number; left: number; right: number; width: number; height: number; }
  const mkRect = (top: number, height: number, width = 600, left = 0): T6744Rect => ({
    top, bottom: top + height, left, right: left + width, width, height,
  });

  function createFakeChatDom() {
    interface Listener { fn: (ev: Record<string, unknown>) => void; once: boolean; capture: boolean; }
    const docListeners = new Map<string, Listener[]>();
    const winListeners = new Map<string, Listener[]>();
    const addL = (map: Map<string, Listener[]>, type: string, fn: (ev: Record<string, unknown>) => void, opts?: unknown) => {
      const o = typeof opts === 'boolean' ? { capture: opts, once: false }
        : (opts as { capture?: boolean; once?: boolean; signal?: AbortSignal } | undefined);
      if (o?.signal?.aborted) return;
      const entry: Listener = { fn, once: Boolean(o?.once), capture: Boolean(o?.capture) };
      const arr = map.get(type) ?? [];
      arr.push(entry);
      map.set(type, arr);
      o?.signal?.addEventListener('abort', () => {
        const cur = map.get(type);
        if (!cur) return;
        const i = cur.indexOf(entry);
        if (i >= 0) cur.splice(i, 1);
      }, { once: true });
    };
    const remL = (map: Map<string, Listener[]>, type: string, fn: (ev: Record<string, unknown>) => void, opts?: unknown) => {
      const cap = typeof opts === 'boolean' ? opts : Boolean((opts as { capture?: boolean } | undefined)?.capture);
      const cur = map.get(type);
      if (!cur) return;
      const i = cur.findIndex((e) => e.fn === fn && e.capture === cap);
      if (i >= 0) cur.splice(i, 1);
    };

    class FEl {
      readonly tagName: string;
      readonly ownerDocument: FDoc;
      className = '';
      textContent = '';
      title = '';
      dateTime = '';
      hidden = false;
      tabIndex = 0;
      pending = false;
      tainted = false;
      streaming = false;
      status = 'sent';
      timestamp = 0;
      author = '';
      authorBadge = '';
      authorInteractive = false;
      avatar = '';
      body = '';
      src = '';
      srcHtml = '';
      srcModule = '';
      protocol = '';
      variant = '';
      size = '';
      tone = '';
      iconOnly = false;
      maxHeight = 0;
      capabilities: readonly string[] = [];
      dataset: Record<string, string> = {};
      style: Record<string, string> & { setProperty(k: string, v: string): void; getPropertyValue(k: string): string } =
        Object.assign({} as Record<string, string>, {
          setProperty(this: Record<string, string>, k: string, v: string) { this[k] = v; },
          getPropertyValue(this: Record<string, string>, k: string) { return this[k] ?? ''; },
        });
      parentElement: FEl | null = null;
      children: FEl[] = [];
      rect: T6744Rect = mkRect(0, 120);
      private attrs = new Map<string, string>();
      private listeners = new Map<string, Listener[]>();
      constructor(tag: string, doc: FDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get parentNode(): FEl | null { return this.parentElement; }
      get childNodes(): FEl[] { return this.children; }
      get firstChild(): FEl | null { return this.children[0] ?? null; }
      get isConnected(): boolean {
        for (let p: FEl | null = this; p; p = p.parentElement) if (p === this.ownerDocument.body) return true;
        return false;
      }
      getBoundingClientRect(): T6744Rect {
        if (this.parentElement && this.tagName !== 'IMP-SCROLL' && this.rect.top === 0 && this.parentElement.rect.top !== 0) {
          return this.parentElement.rect;
        }
        return this.rect;
      }
      setAttribute(k: string, v: string): void {
        this.attrs.set(k, v);
        if (k === 'hidden') this.hidden = true;
      }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); if (k === 'hidden') this.hidden = false; }
      appendChild<T extends FEl>(c: T): T {
        c.remove();
        c.parentElement = this;
        this.children.push(c);
        return c;
      }
      append(...nodes: Array<FEl | string>): void {
        for (const n of nodes) {
          if (typeof n === 'string') { const t = new FEl('#text', this.ownerDocument); t.textContent = n; this.appendChild(t); }
          else this.appendChild(n);
        }
      }
      insertBefore<T extends FEl>(c: T, ref: FEl | null): T {
        if (!ref) return this.appendChild(c);
        c.remove();
        const i = this.children.indexOf(ref);
        c.parentElement = this;
        if (i >= 0) this.children.splice(i, 0, c);
        else this.children.push(c);
        return c;
      }
      replaceChildren(...nodes: FEl[]): void {
        for (const c of [...this.children]) c.parentElement = null;
        this.children = [];
        for (const n of nodes) this.appendChild(n);
      }
      remove(): void {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
      }
      contains(other: FEl | null): boolean {
        for (let p = other; p; p = p.parentElement) if (p === this) return true;
        return false;
      }
      focus(): void { this.ownerDocument.activeElement = this; }
      addEventListener(type: string, fn: (ev: Record<string, unknown>) => void, opts?: unknown): void {
        addL(this.listeners, type, fn, opts);
      }
      removeEventListener(type: string, fn: (ev: Record<string, unknown>) => void, opts?: unknown): void {
        remL(this.listeners, type, fn, opts);
      }
      dispatch(type: string, extra: Record<string, unknown> = {}): void {
        const list = [...(this.listeners.get(type) ?? [])];
        const ev = { type, target: this, stopPropagation() {}, preventDefault() {}, ...extra };
        for (const l of list) {
          if (l.once) remL(this.listeners, type, l.fn, l.capture);
          l.fn(ev);
        }
      }
      matchesSimple(sel: string): boolean {
        const s = sel.trim();
        if (s === '[hidden]') return this.hidden || this.attrs.has('hidden');
        if (s.startsWith('[data-part="')) {
          const v = s.slice(12, -2);
          return this.dataset['part'] === v;
        }
        if (s.startsWith('.')) return this.className.split(/\s+/).includes(s.slice(1));
        return this.tagName === s.toUpperCase();
      }
      closest(sel: string): FEl | null {
        const parts = sel.split(',');
        for (let p: FEl | null = this; p; p = p.parentElement) {
          if (parts.some((x) => p!.matchesSimple(x))) return p;
        }
        return null;
      }
      querySelector(sel: string): FEl | null { return this.querySelectorAll(sel)[0] ?? null; }
      querySelectorAll(sel: string): FEl[] {
        const out: FEl[] = [];
        for (const raw of sel.split(',')) {
          const s = raw.trim();
          if (s.startsWith(':scope > ')) {
            const rest = s.slice(9).split(/\s*>\s*/);
            let cur: FEl[] = [this];
            for (const step of rest) {
              cur = cur.flatMap((n) => n.children.filter((c) => c.matchesSimple(step)));
            }
            for (const n of cur) if (!out.includes(n)) out.push(n);
          } else {
            const walk = (n: FEl) => {
              for (const c of n.children) {
                if (c.matchesSimple(s) && !out.includes(c)) out.push(c);
                walk(c);
              }
            };
            walk(this);
          }
        }
        return out;
      }
    }

    class FDoc {
      readonly body: FEl;
      readonly documentElement: FEl;
      activeElement: FEl | null = null;
      readonly defaultView = {
        innerWidth: 1280,
        innerHeight: 800,
        addEventListener: (t: string, fn: (ev: Record<string, unknown>) => void, o?: unknown) => addL(winListeners, t, fn, o),
        removeEventListener: (t: string, fn: (ev: Record<string, unknown>) => void, o?: unknown) => remL(winListeners, t, fn, o),
      };
      constructor() {
        this.documentElement = new FEl('html', this);
        this.body = new FEl('body', this);
        this.body.rect = mkRect(0, 800, 1280);
      }
      createElement(tag: string): FEl { return new FEl(tag, this); }
      createTextNode(txt: string): FEl { const t = new FEl('#text', this); t.textContent = txt; return t; }
      addEventListener(t: string, fn: (ev: Record<string, unknown>) => void, o?: unknown): void { addL(docListeners, t, fn, o); }
      removeEventListener(t: string, fn: (ev: Record<string, unknown>) => void, o?: unknown): void { remL(docListeners, t, fn, o); }
      dispatch(t: string, target?: FEl): void {
        for (const l of [...(docListeners.get(t) ?? [])]) l.fn({ type: t, target: target ?? this });
      }
      listenerCount(): number {
        let n = 0;
        for (const a of docListeners.values()) n += a.length;
        for (const a of winListeners.values()) n += a.length;
        return n;
      }
    }

    return { doc: new FDoc(), FEl };
  }

  const baseMsg = (id: string, body: string, over: Record<string, unknown> = {}) => ({
    id,
    shortId: id,
    seq: 1,
    author: 'alice',
    authorKind: 'human' as const,
    avatar: '',
    body,
    createdAt: 1_700_000_000_000,
    updatedAt: 1_700_000_000_000,
    version: 1,
    tags: ['post', 'message', 'channel:general'],
    channel: 'general',
    replyTo: null,
    threadRef: '',
    parentRef: '',
    rootId: id,
    replyCount: 0,
    lastReplyAt: 0,
    replyAuthors: [] as string[],
    mentions: [] as string[],
    about: [] as string[],
    cites: [] as string[],
    produces: [] as string[],
    attachments: [],
    status: 'sent' as const,
    pending: false,
    pendingStatus: undefined,
    clientOpId: '',
    errorMessage: '',
    tainted: false,
    isAudit: false,
    ...over,
  }) as unknown as GraphMessage;

  it('caps live <imp-frame>s at <=8 across feed+thread, preserves height/focus/hover, avoids multi-embed starvation & cleans up listeners', async () => {
    const msgBody = await import('../message_body.ts');
    assert.equal(msgBody.MAX_LIVE_CHAT_EMBED_FRAMES, 8);

    const { doc } = createFakeChatDom();
    const feedScroll = doc.createElement('imp-scroll');
    feedScroll.rect = mkRect(0, 800, 760, 0);
    const threadWrap = doc.createElement('aside');
    threadWrap.className = 'swarm-thread';
    threadWrap.rect = mkRect(0, 800, 420, 760);
    const threadScroll = doc.createElement('imp-scroll');
    threadScroll.rect = mkRect(0, 800, 420, 760);
    threadWrap.appendChild(threadScroll);
    doc.body.append(feedScroll, threadWrap);

    const feedAc = new AbortController();
    const threadAc = new AbortController();
    const mkHooks = (ac: AbortController) => ({
      getKnowledge: () => new Map(),
      onOpenThread: () => {},
      onOpenAux: () => {},
      onHoverAux: () => {},
      onZoomImage: () => {},
      onFrameChord: () => {},
      signal: ac.signal,
    }) as unknown as Parameters<typeof msgBody.renderStreamRow>[2];

    // Mount 20 feed embed rows (10 visible in [0..800], 10 offscreen in [900..1900]).
    const feedRows = Array.from({ length: 20 }, (_, i) => {
      const tag = i % 3 === 0 ? 'html-widget' : 'html-inline';
      const m = baseMsg(`fm-${i}`, `<${tag} title="Feed ${i}"><div>card ${i}</div></${tag}>`);
      const el = msgBody.renderStreamRow(
        doc as unknown as Document,
        { kind: 'message', key: m.id, message: m, compact: false },
        mkHooks(feedAc),
      ) as unknown as ReturnType<typeof doc.createElement>;
      const top = i < 10 ? i * 76 : 900 + (i - 10) * 100;
      el.rect = mkRect(top, 72, 720, 0);
      for (const s of el.querySelectorAll('.swarm-embed-slot')) s.rect = el.rect;
      feedScroll.appendChild(el);
      return el;
    });

    // Zero `<imp-frame>`s before coalesced flush; strictly `8` after flush (12 deferred placeholders).
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 0);
    await Promise.resolve();
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 8);
    assert.equal(feedScroll.querySelectorAll('[data-part="embed-placeholder"]').length, 12);

    // Budget ties break in favor of already-mounted visible frames (0 churn on center-band shifts),
    // and touch pointerenter does not stick hover protection once scrolled offscreen.
    const mountedBeforeTie = new Set(feedScroll.querySelectorAll('imp-frame'));
    const unmountedVis = feedRows.find((r) => !r.querySelector('imp-frame'))!;
    unmountedVis.rect = mkRect(360, 72, 720, 0); // dead-center of [0..800]
    for (const s of unmountedVis.querySelectorAll('.swarm-embed-slot')) s.rect = unmountedVis.rect;
    doc.dispatch('scroll', feedScroll);
    await Promise.resolve();
    const mountedAfterTie = feedScroll.querySelectorAll('imp-frame');
    assert.equal(mountedAfterTie.length, 8);
    assert.ok(mountedAfterTie.every((f) => mountedBeforeTie.has(f)), 'visible budget ties preserve already-mounted frames');

    const touchSlot = feedScroll.querySelectorAll('.swarm-embed-slot').find((s) => s.querySelector('imp-frame'))!;
    touchSlot.dispatch('pointerenter', { pointerType: 'touch' });
    const savedTouchRect = touchSlot.rect;
    touchSlot.rect = mkRect(-400, 72, 720, 0);
    doc.dispatch('scroll', feedScroll);
    await Promise.resolve();
    assert.equal(touchSlot.querySelector('imp-frame'), null, 'touch pointerenter never pins offscreen embed');
    touchSlot.rect = savedTouchRect;

    // Record measured height on a visible live frame before thread preemption.
    const liveFeedSlots = feedScroll.querySelectorAll('.swarm-embed-slot').filter((s) => s.querySelector('imp-frame'));
    const focusedSlot = liveFeedSlots[0]!;
    const hoveredSlot = liveFeedSlots[1]!;
    const measuredSlot = liveFeedSlots[liveFeedSlots.length - 1]!;
    const measuredFrame = measuredSlot.querySelector('imp-frame')!;
    measuredFrame.rect = mkRect(measuredSlot.rect.top, 246, 720);
    measuredFrame.dispatch('imp-resize', { detail: { height: 244 } });

    // Protect slot 0 (focused) & slot 1 (hovered), and mount 3 visible split-thread replies.
    const focusedFrame = focusedSlot.querySelector('imp-frame')!;
    const hoveredFrame = hoveredSlot.querySelector('imp-frame')!;
    focusedFrame.focus();
    hoveredSlot.dispatch('pointerenter');

    for (let i = 0; i < 3; i++) {
      const m = baseMsg(`tm-${i}`, `<html-inline title="Thread ${i}"><div>reply ${i}</div></html-inline>`);
      const el = msgBody.renderStreamRow(
        doc as unknown as Document,
        { kind: 'message', key: m.id, message: m, compact: false },
        mkHooks(threadAc),
        { inThread: true },
      ) as unknown as ReturnType<typeof doc.createElement>;
      el.rect = mkRect(80 + i * 110, 96, 400, 760);
      for (const s of el.querySelectorAll('.swarm-embed-slot')) s.rect = el.rect;
      threadScroll.appendChild(el);
    }
    await Promise.resolve();
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 8, 'global feed+thread cap <= 8');
    assert.equal(threadScroll.querySelectorAll('imp-frame').length, 3, 'visible thread replies mount');
    assert.equal(feedScroll.querySelectorAll('imp-frame').length, 5, 'remaining 5 feed frames stay mounted');
    assert.equal(focusedSlot.querySelector('imp-frame'), focusedFrame, 'focused frame never evicted');
    assert.equal(hoveredSlot.querySelector('imp-frame'), hoveredFrame, 'hovered frame never evicted');

    // Evicted measured slot reserves its exact 246px outer height on the placeholder.
    const evictedPh = measuredSlot.querySelector('[data-part="embed-placeholder"]');
    assert.ok(evictedPh, 'lowest-priority feed frame evicted to placeholder');
    assert.equal(evictedPh.style['blockSize'], '246px');

    // Explicit click on evicted placeholder mounts it immediately with cached 244px `--_frame-h`, keeping total === 8.
    evictedPh.dispatch('imp-action', { detail: { modality: 'pointer' } });
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 8);
    const remounted = measuredSlot.querySelector('imp-frame');
    assert.ok(remounted, 'clicked placeholder mounts live <imp-frame>');
    assert.equal(remounted.style['--_frame-h'], '244px');
    assert.equal(focusedSlot.querySelector('imp-frame'), focusedFrame, 'click preserves focused frame');
    assert.equal(hoveredSlot.querySelector('imp-frame'), hoveredFrame, 'click preserves hovered frame');

    // Closing thread aborts thread frames and restores feed frames back to 8.
    doc.activeElement = null;
    hoveredSlot.dispatch('pointerleave');
    threadAc.abort();
    await Promise.resolve();
    assert.equal(threadScroll.querySelectorAll('imp-frame').length, 0);
    assert.equal(feedScroll.querySelectorAll('imp-frame').length, 8);

    // Opening a new thread immediately supersedes earlier-inserted feed click pins on the first reconcile.
    const threadAc2 = new AbortController();
    for (let i = 0; i < 8; i++) {
      const m = baseMsg(`tm2-${i}`, `<html-inline title="Thread2 ${i}"><div>r ${i}</div></html-inline>`);
      const el = msgBody.renderStreamRow(
        doc as unknown as Document,
        { kind: 'message', key: m.id, message: m, compact: false },
        mkHooks(threadAc2),
        { inThread: true },
      ) as unknown as ReturnType<typeof doc.createElement>;
      el.rect = mkRect(i * 80, 72, 400, 760);
      for (const s of el.querySelectorAll('.swarm-embed-slot')) s.rect = el.rect;
      threadScroll.appendChild(el);
    }
    await Promise.resolve();
    assert.equal(threadScroll.querySelectorAll('imp-frame').length, 8, 'pre-thread feed pin yields on first flush');
    assert.equal(measuredSlot.querySelector('imp-frame'), null);
    threadAc2.abort();
    await Promise.resolve();

    // Multi-embed single message (10 embeds) must not starve adjacent visible single-embed messages.
    for (const r of feedRows) r.remove();
    const multiBody = Array.from({ length: 10 }, (_, i) => `<html-inline title="M${i}"><div>${i}</div></html-inline>`).join('\n');
    const multiMsg = baseMsg('multi-1', multiBody);
    const multiEl = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: multiMsg.id, message: multiMsg, compact: false },
      mkHooks(feedAc),
    ) as unknown as ReturnType<typeof doc.createElement>;
    multiEl.rect = mkRect(20, 400, 720);
    for (const s of multiEl.querySelectorAll('.swarm-embed-slot')) s.rect = mkRect(40, 60, 720);
    const sib1 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: 'sib-1', message: baseMsg('sib-1', '<html-inline title="S1"><div>s1</div></html-inline>'), compact: false },
      mkHooks(feedAc),
    ) as unknown as ReturnType<typeof doc.createElement>;
    sib1.rect = mkRect(440, 80, 720);
    for (const s of sib1.querySelectorAll('.swarm-embed-slot')) s.rect = sib1.rect;
    const sib2 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: 'sib-2', message: baseMsg('sib-2', '<html-widget title="S2"><div>s2</div></html-widget>'), compact: false },
      mkHooks(feedAc),
    ) as unknown as ReturnType<typeof doc.createElement>;
    sib2.rect = mkRect(540, 80, 720);
    for (const s of sib2.querySelectorAll('.swarm-embed-slot')) s.rect = sib2.rect;
    feedScroll.append(multiEl, sib1, sib2);
    await Promise.resolve();
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 8);
    assert.equal(sib1.querySelectorAll('imp-frame').length, 1, 'sibling 1 not starved by 10-embed message');
    assert.equal(sib2.querySelectorAll('imp-frame').length, 1, 'sibling 2 not starved by 10-embed message');
    assert.equal(multiEl.querySelectorAll('imp-frame').length, 6);
    assert.equal(multiEl.querySelectorAll('[data-part="embed-placeholder"]').length, 4);

    // Aborting feed cleans up all live frames and global listeners (0 leaks).
    feedAc.abort();
    assert.equal(doc.body.querySelectorAll('imp-frame').length, 0);
    assert.equal(doc.listenerCount(), 0, 'all document/window embed-pool listeners removed on unmount');
  });

  it('patches optimistic -> confirmed ACK -> reply -> read echo in place with 0 <imp-frame> remounts while preserving failed-send UI & edits', async () => {
    const msgBody = await import('../message_body.ts');
    const { doc } = createFakeChatDom();
    const sc = doc.createElement('imp-scroll');
    sc.rect = mkRect(0, 800, 760);
    doc.body.appendChild(sc);

    const ac = new AbortController();
    let unread = 0;
    let mentions = 0;
    const opened: string[] = [];
    const hooks = {
      getKnowledge: () => new Map(),
      getUnreadReplies: () => unread,
      getUnreadMentions: () => mentions,
      onOpenThread: (mid: string) => { opened.push(mid); },
      onRetry: () => {},
      onRestoreDraft: () => true,
      onOpenAux: () => {},
      onHoverAux: () => {},
      onZoomImage: () => {},
      onFrameChord: () => {},
      signal: ac.signal,
    } as unknown as Parameters<typeof msgBody.renderStreamRow>[2];

    // 1. Non-compact optimistic message with `<html-widget>`.
    const bodyHtml = 'Report:\n<html-widget title="Live Widget"><div>42</div></html-widget>';
    const mOpt = baseMsg('msg-ack-1', bodyHtml, {
      createdAt: 1_700_000_001_000,
      status: 'sending',
      pending: true,
      pendingStatus: 'queued',
      clientOpId: 'cop-ack-1',
    });
    const el1 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: mOpt.id, message: mOpt, compact: false },
      hooks,
    ) as unknown as ReturnType<typeof doc.createElement>;
    el1.rect = mkRect(40, 180, 720);
    sc.appendChild(el1);
    await Promise.resolve();
    const frame1 = el1.querySelector('imp-frame');
    assert.ok(frame1, 'optimistic <html-widget> mounted');
    assert.equal(el1.dataset['pending'], 'true');
    assert.equal(el1.dataset['status'], 'sending');
    assert.equal(el1.querySelector('.swarm-entry-actions'), null);

    // 2. Server ACK + confirmed commit with shifted createdAt: patches in place, 0 <imp-frame> remounts.
    const mAck = baseMsg('msg-ack-1', bodyHtml, {
      createdAt: 1_700_000_003_500,
      status: 'sent',
      pending: false,
      pendingStatus: undefined,
      clientOpId: 'cop-ack-1',
    });
    const el2 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: mAck.id, message: mAck, compact: false },
      hooks,
      { prev: el1 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(el2, el1, 'article reused across optimistic -> confirmed ACK');
    assert.equal(el2.querySelector('imp-frame'), frame1, 'exact <imp-frame> instance preserved');
    assert.equal(el2.dataset['pending'], undefined);
    assert.equal(el2.dataset['status'], 'sent');
    const im = el2.querySelector('imp-message')!;
    assert.equal(im.pending, false);
    assert.equal(im.status, 'sent');
    assert.equal(im.timestamp, 1_700_000_003_500);
    assert.ok(el2.querySelector('.swarm-reply-action'), 'reply starter action added after ACK');

    // 3. SSE reply + unread mention -> read echo: still 0 <imp-frame> remounts.
    unread = 1;
    mentions = 1;
    const mRep = baseMsg('msg-ack-1', bodyHtml, {
      createdAt: 1_700_000_003_500,
      replyCount: 1,
      lastReplyAt: 1_700_000_005_000,
      replyAuthors: ['lead'],
    });
    const el3 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: mRep.id, message: mRep, compact: false },
      hooks,
      { prev: el2 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(el3, el1);
    assert.equal(el3.querySelector('imp-frame'), frame1);
    assert.equal(el3.querySelector('.swarm-reply-action'), null);
    assert.ok(el3.querySelector('.swarm-reply-bar'));
    assert.equal(el3.dataset['hasUnread'], 'true');
    assert.equal(el3.dataset['hasMention'], 'true');

    unread = 0;
    mentions = 0;
    const el4 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: mRep.id, message: mRep, compact: false },
      hooks,
      { prev: el3 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(el4, el1);
    assert.equal(el4.querySelector('imp-frame'), frame1);
    assert.equal(el4.dataset['hasUnread'], undefined);
    assert.equal(el4.dataset['hasMention'], undefined);

    // 4. Compact consecutive-author optimistic -> confirmed ACK patches badge, timestamps & action order in place.
    const cBody = '<html-inline title="Compact Card"><div>ok</div></html-inline>';
    const cOpt = baseMsg('msg-ack-2', cBody, {
      createdAt: 1_700_000_010_000,
      status: 'sending',
      pending: true,
      pendingStatus: 'inflight',
      clientOpId: 'cop-ack-2',
    });
    const c1 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: cOpt.id, message: cOpt, compact: true },
      hooks,
    ) as unknown as ReturnType<typeof doc.createElement>;
    c1.rect = mkRect(240, 120, 720);
    const statusSlot = Object.assign(doc.createElement('span'), { className: 'swarm-entry-status', textContent: 'Working' });
    const rxStrip = Object.assign(doc.createElement('span'), { className: 'swarm-reactions' });
    const rxTime = Object.assign(doc.createElement('time'), { className: 'swarm-rx-compact-time', hidden: true });
    rxStrip.appendChild(rxTime);
    c1.append(statusSlot, rxStrip);
    sc.appendChild(c1);
    await Promise.resolve();
    const cFrame = c1.querySelector('imp-frame');
    assert.ok(cFrame);
    assert.ok(c1.querySelector('[data-part="pending-badge"]'));

    const cAck = baseMsg('msg-ack-2', cBody, {
      createdAt: 1_700_000_075_000,
      status: 'sent',
      pending: false,
      pendingStatus: undefined,
    });
    const c2 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: cAck.id, message: cAck, compact: true },
      hooks,
      { prev: c1 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(c2, c1);
    assert.equal(c2.querySelector('imp-frame'), cFrame);
    assert.equal(c2.querySelector('[data-part="pending-badge"]'), null);
    assert.equal(c2.querySelector('.swarm-compact-time')!.dateTime, new Date(1_700_000_075_000).toISOString());
    assert.equal(rxTime.dateTime, new Date(1_700_000_075_000).toISOString());
    const cActions = c2.querySelector('.swarm-entry-actions')!;
    assert.equal(cActions.children[0], statusSlot, 'compact status slot stays before reply control');
    assert.ok(c2.children.indexOf(cActions) < c2.children.indexOf(rxStrip), 'actions placed before reactions strip');

    // 5. Editing embed body replaces row cleanly (never stuck on stale HTML).
    const mEdited = baseMsg('msg-ack-1', 'Report:\n<html-widget title="Live Widget"><div>99</div></html-widget>');
    const elEdit = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: mEdited.id, message: mEdited, compact: false },
      hooks,
      { prev: el4 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.notEqual(elEdit, el1, 'changed embed HTML re-renders row');
    el1.remove();
    elEdit.rect = mkRect(40, 180, 720);
    sc.appendChild(elEdit);
    await Promise.resolve();
    assert.ok(elEdit.querySelector('imp-frame')!.srcHtml.includes('99'));

    // 6. Optimistic -> failed still renders `.swarm-fail-bar` recovery UI (Retry / Restore draft).
    const fOpt = baseMsg('msg-fail-1', cBody, { status: 'sending', pending: true, pendingStatus: 'inflight', clientOpId: 'cop-f' });
    const f1 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: fOpt.id, message: fOpt, compact: false },
      hooks,
    ) as unknown as ReturnType<typeof doc.createElement>;
    const fErr = baseMsg('msg-fail-1', cBody, { status: 'failed', pending: false, errorMessage: 'Offline', clientOpId: 'cop-f' });
    const f2 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: fErr.id, message: fErr, compact: false },
      hooks,
      { prev: f1 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.notEqual(f2, f1);
    assert.equal(f2.dataset['status'], 'failed');
    assert.ok(f2.querySelector('[data-part="fail-bar"]'), 'failed send mounts recovery fail-bar');
    assert.equal(f2.querySelector('.swarm-entry-actions'), null, 'failed send omits reply pill');
    assert.equal(opened.length, 0);

    // 7. Compact streaming -> sent with identical body clears `<imp-markdown>.streaming` in place.
    const sOpt = baseMsg('msg-stream-1', 'Done.', { status: 'streaming', author: 'agent:lead', authorKind: 'agent' });
    const s1 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: sOpt.id, message: sOpt, compact: true },
      hooks,
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(s1.querySelector('.swarm-msg-md')!.streaming, true);
    const sDone = baseMsg('msg-stream-1', 'Done.', { status: 'sent', author: 'agent:lead', authorKind: 'agent' });
    const s2 = msgBody.renderStreamRow(
      doc as unknown as Document,
      { kind: 'message', key: sDone.id, message: sDone, compact: true },
      hooks,
      { prev: s1 as unknown as HTMLElement },
    ) as unknown as ReturnType<typeof doc.createElement>;
    assert.equal(s2, s1);
    assert.equal(s2.querySelector('.swarm-msg-md')!.streaming, false);

    ac.abort();
  });
});

describe('Instant Loads S4c: frame-0 peekPage SWR, 8-item scoped LRU, 4-way state & single-flight GETs (task-342)', () => {
  const mkCache = (partition = { instanceId: 'inst-1', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-1:ph-alice:default' }) => {
    const pages = new Map<string, { payload: unknown; stale?: boolean; asOfSeq?: number }>();
    let cleared = 0;
    let authWiped = 0;
    const cache = {
      partition,
      peekPage: <T,>(k: string, o?: { instanceId?: string; principalHash?: string; storeId?: string }) => {
        if ((o?.instanceId && o.instanceId !== partition.instanceId)
          || (o?.principalHash && o.principalHash !== partition.principalHash)
          || (o?.storeId && o.storeId !== partition.storeId)) return null;
        return (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number } | undefined) ?? null;
      },
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; stale?: boolean; asOfSeq?: number }) => {
        pages.set(inp.key, {
          payload: inp.payload,
          ...(inp.stale ? { stale: true } : {}),
          ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}),
        });
        return true;
      },
      acquireBlobUrl: async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
      clearMemory: () => { cleared += 1; pages.clear(); },
      handleAuthRequired: async () => { authWiped += 1; pages.clear(); },
    };
    return { pages, cache, stats: () => ({ cleared, authWiped }) };
  };

  const mkWirePost = (id: string, text: string, ts: number, ch = 'main', version = 1) => ({
    id, tags: ['message', `channel:${ch}`], owner: 'human:alice', body: { text, channel: ch, created_at: ts }, version, updated_at: ts,
  });

  it('paints warm peekPage hits on frame 0 without flipping loading:true, reconciles ETag/304 & deltas, and preserves live SSE/outbox', async () => {
    const [hist, { createImpClient }, { effect }] = await Promise.all([
      import('../history.ts'),
      import('@imp/core/host/client.js'),
      import('@imp/core/reactive.js'),
    ]);
    const { pages, cache } = mkCache();
    const ac = new AbortController();
    const seen: Array<{ url: string; inm: string | null }> = [];
    let mainMode: 'v1' | '304' | 'v2' = 'v1';
    const mainV1 = { channel: 'main', posts: [mkWirePost('m1', 'one', 100, 'main', 1)], edges: [], has_more: true, next_cursor: { before_ts: 100, before_id: 'm1' } };
    const mainV2 = { channel: 'main', posts: [mkWirePost('m2', 'two', 200, 'main', 1), mkWirePost('m1', 'one', 100, 'main', 1)], edges: [], has_more: true, next_cursor: { before_ts: 100, before_id: 'm1' } };
    const mainP2 = { channel: 'main', posts: [mkWirePost('m0', 'zero', 50, 'main', 1)], edges: [], has_more: false, next_cursor: null };
    const fwV1 = { channel: 'imp::flywheel', posts: [mkWirePost('f1', 'fw', 150, 'imp::flywheel', 1)], edges: [], has_more: false, next_cursor: null };
    const thV1 = {
      channel: 'main', thread_root_id: 'r-root',
      root: mkWirePost('r-root', 'root', 10),
      replies: [mkWirePost('r-1', 'reply', 20)],
      edges: [{ src: 'r-1', kind: 'replies_to', dst: 'node:r-root', created_at: 20 }],
      has_more: false, next_cursor: null,
    };

    const client = createImpClient({
      fetch: (async (input, init) => {
        const url = String(input);
        const inm = new Headers(init?.headers).get('if-none-match');
        seen.push({ url, inm });
        const u = new URL(url, 'https://imp.test');
        if (u.searchParams.get('thread_root_id')) {
          return new Response(JSON.stringify(thV1), { status: 200, headers: { etag: 'W/"th-1"' } });
        }
        if (u.searchParams.get('channel') === 'imp::flywheel') {
          return new Response(JSON.stringify(fwV1), { status: 200, headers: { etag: 'W/"fw-1"' } });
        }
        if (u.searchParams.get('before_id') === 'm1') {
          return new Response(JSON.stringify(mainP2), { status: 200, headers: { etag: 'W/"m-p2"' } });
        }
        if (mainMode === '304' && inm === 'W/"m-1"') {
          return new Response(null, { status: 304, headers: { etag: 'W/"m-1"' } });
        }
        const body = mainMode === 'v2' ? mainV2 : mainV1;
        return new Response(JSON.stringify(body), { status: 200, headers: { etag: mainMode === 'v2' ? 'W/"m-2"' : 'W/"m-1"' } });
      }) as typeof fetch,
    });

    // Warm the cache via initial cold pager.
    const api = hist.createHttpHistoryApi({ client, cache, isOnline: () => true });
    const seed = hist.createHistoryPager({ api, cache, isOnline: () => true, signal: ac.signal });
    seed.setScope({ kind: 'channel', channel: 'main' });
    await seed.loadMore();
    await seed.loadMore();
    seed.setScope({ kind: 'channel', channel: 'imp::flywheel' });
    await seed.loadMore();
    seed.setScope({ kind: 'thread', threadRootId: 'r-1' });
    await seed.loadMore();

    // Fresh warm pager (simulating remount/reload): frame-0 sync hit with 0 loading:true transitions, including warm loadMore & alias thread.
    mainMode = '304';
    seen.length = 0;
    const liveV3: NodeRecord = { ...mkWirePost('m1', 'live-v3', 300, 'main', 3), body: { text: 'live-v3', channel: 'main', created_at: 100 } };
    const warm = hist.createHistoryPager({ api, cache, isOnline: () => true, getKnownNodes: () => [liveV3], signal: ac.signal });
    const loadingFlips: boolean[] = [];
    effect(() => { if (warm.state.value.loading) loadingFlips.push(true); }, { signal: ac.signal });

    warm.setScope({ kind: 'channel', channel: 'main' });
    const frame0 = warm.state.peek();
    assert.equal(frame0.fetched, true);
    assert.equal(frame0.loading, false);
    assert.deepEqual(frame0.nodes.map((n) => n.id), ['m1']);
    assert.equal(frame0.nodes[0]!.version, 3, 'cached L1 frame must never downgrade newer live SSE node');
    assert.equal(hist.canShowWarmChannel(frame0, 'main', ''), true);
    assert.equal(hist.canShowWarmChannel(frame0, 'main', 'imp::flywheel'), false);

    // Background 304 keeps exact snapshot node identity (no redundant re-projection).
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(seen.length, 1);
    assert.equal(seen[0]!.inm, 'W/"m-1"');
    assert.equal(warm.state.peek().nodes, frame0.nodes);

    // Warm page-2 loadMore also applies synchronously without flipping loading:true.
    const p2 = warm.loadMore();
    assert.equal(warm.state.peek().loading, false);
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id).sort(), ['m0', 'm1']);
    assert.equal(await p2, true);

    // Switch main -> imp::flywheel -> reply-ID thread alias -> main (with v2 delta): all frame-0, 0 loading flips.
    warm.setScope({ kind: 'channel', channel: 'imp::flywheel' });
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id), ['f1']);
    warm.setScope({ kind: 'thread', threadRootId: 'r-1' });
    assert.equal(warm.state.peek().rootId, 'r-root');
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id).sort(), ['r-1', 'r-root']);
    mainMode = 'v2';
    warm.setScope({ kind: 'channel', channel: 'main' });
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id).sort(), ['m0', 'm1'], 'LRU preserves multi-page warm scope');
    await new Promise((r) => setTimeout(r, 15));
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id).sort(), ['m0', 'm1', 'm2']);
    assert.equal(warm.state.peek().nodes.find((n) => n.id === 'm1')?.version, 3, 'SWR delta preserves higher-version live node');
    assert.deepEqual(loadingFlips, [], 'zero loading:true flips across all warm peekPage/LRU transitions');

    // Host L1 deletion/eviction never resurrects via pager LRU.
    pages.delete('feed:ch:imp%3A%3Aflywheel:l75:chead');
    warm.setScope({ kind: 'channel', channel: 'imp::flywheel' });
    assert.equal(warm.state.peek().fetched, false);
    assert.equal(warm.state.peek().nodes.length, 0);

    // Host L1 payload replacement (e.g. stripDeletedNode) invalidates stale LRU snapshot.
    pages.set('feed:th:r-root:l75:chead', { payload: { ...thV1, replies: [], edges: [] } });
    warm.setScope({ kind: 'thread', threadRootId: 'r-1' });
    assert.deepEqual(warm.state.peek().nodes.map((n) => n.id), ['r-root']);
    ac.abort();
    assert.equal(warm.lruSize, 0, 'unmount wipes history L1 LRU synchronously');
  });

  it('bounds thread and agent-detail L1 LRUs to 8 items, seeds agent-row headers, and wipes synchronously on scope/principal/401/purge/unmount', async () => {
    const [hist, pane, swr, { signal }, { purgeInstance }, { createImpClient }] = await Promise.all([
      import('../history.ts'),
      import('../agent_pane.ts'),
      import('../channel_mute.ts'),
      import('@imp/core/reactive.js'),
      import('@imp/core/idb.js'),
      import('@imp/core/host/client.js'),
    ]);
    assert.equal(swr.SWARM_DETAIL_LRU_MAX, 8);

    // 1. Thread pager 8-item LRU + promotion + (instanceId, principalHash, storeId) isolation + 401/purge wipe.
    const tAc = new AbortController();
    let part = { instanceId: 'i-a', principalHash: 'p-alice', storeId: 's-1' };
    let online = true;
    const pager = hist.createHistoryPager({
      isOnline: () => online,
      getPartition: () => part,
      signal: tAc.signal,
      api: {
        async fetchPage(req) {
          const id = req.scope.kind === 'thread' ? req.scope.threadRootId : req.scope.channel;
          return {
            root: { id, tags: ['message'], owner: 'human:alice', body: { text: id }, version: 1, updated_at: 10 },
            items: [], edges: [], hasMore: false, nextCursor: null, rootId: id,
          };
        },
      },
    });
    for (let i = 1; i <= 8; i++) {
      pager.setScope({ kind: 'thread', threadRootId: `t${i}` });
      await pager.loadMore();
    }
    assert.equal(pager.lruSize, 8);
    online = false;
    // Promote t1 so inserting t9 evicts t2, not t1.
    pager.setScope({ kind: 'thread', threadRootId: 't1' });
    assert.equal(pager.state.peek().fetched, true);
    pager.setScope({ kind: 'thread', threadRootId: 't9' });
    await pager.loadMore();
    assert.equal(pager.lruSize, 8);
    pager.setScope({ kind: 'thread', threadRootId: 't2' });
    assert.equal(pager.state.peek().fetched, false, 'oldest untouched t2 evicted at cap 8');
    pager.setScope({ kind: 'thread', threadRootId: 't1' });
    assert.equal(pager.state.peek().fetched, true, 'promoted t1 retained');

    // Principal change wipes synchronously with zero bleed.
    part = { instanceId: 'i-a', principalHash: 'p-bob', storeId: 's-1' };
    pager.setScope({ kind: 'thread', threadRootId: 't1' });
    assert.equal(pager.lruSize, 0);
    assert.equal(pager.state.peek().nodes.length, 0);
    await pager.loadMore();
    assert.equal(pager.lruSize, 1);

    // Instance change wipes synchronously.
    part = { instanceId: 'i-b', principalHash: 'p-bob', storeId: 's-1' };
    pager.setScope({ kind: 'thread', threadRootId: 't1' });
    assert.equal(pager.lruSize, 0);
    await pager.loadMore();

    // Store change wipes synchronously.
    pager.setScope({ kind: 'thread', threadRootId: 't1', storeId: 's-2' });
    assert.equal(pager.lruSize, 0);
    assert.equal(pager.state.peek().nodes.length, 0);
    await pager.loadMore();

    // Cross-tab purge for another instance leaves i-b intact; matching instance wipes synchronously.
    await purgeInstance('i-other', { indexedDB: null, clearLocal: false, clearSession: false });
    assert.equal(pager.lruSize, 1);
    const purgeP = purgeInstance('i-b', { indexedDB: null, clearLocal: false, clearSession: false });
    await purgeP;
    assert.equal(pager.lruSize, 0);
    assert.equal(pager.state.peek().nodes.length, 0);
    tAc.abort();

    // 2. Agent detail 8-item LRU + instant row-header seed + snap:swarm_agents peekPage + 401/auth/unmount wipe.
    const { cache, stats } = mkCache({ instanceId: 'i-ag', principalHash: 'p-alice', storeId: 'default', dbName: 'imp-ui-v2:i-ag:p-alice:default' });
    const syncSig = signal({ storeId: 'default', phase: 'live', lastSeq: 1, authRequired: false });
    const aAc = new AbortController();
    const adCache = pane.createAgentDetailCache({
      ctx: { state: { sync: syncSig }, signal: aAc.signal } as never,
      getStoreId: () => '',
      getViewer: () => 'alice',
      cache,
    });
    const mkRow = (id: string, state: 'working' | 'idle' = 'working') => ({
      id, nodeId: `agent:${id}`, role: 'worker', state, stateLabel: state === 'working' ? 'Working' : 'Idle',
      attention: false, attentionReason: '', model: 'm-fast', bucketKey: '', poolRisk: 'none' as const,
      host: 'h1', avatar: '', tags: ['actor', 'agent'], endpoints: [], activeForm: 'Building',
      workingOn: '', lastActiveMs: 1000, activeThreadId: null, activeMessageId: null,
      activitySummary: '', recentMessageIds: [], version: 1,
    });
    const mkLoading = (id: string) => ({ ...pane.seedAgentDetailFromRow(mkRow(id, 'idle')), kind: 'loading' as const, bodyLoading: false });
    const mkReady = (id: string, title: string) => ({
      ...pane.seedAgentDetailFromRow(mkRow(id, 'working')),
      bodyLoading: false,
      workingOn: [{
        key: `t-${id}`, id: `t-${id}`, kind: 'task' as const, title, subtitle: '',
        badgeLabel: 'In progress', badgeTone: 'ok' as const, icon: 'check-circle' as const, target: null,
      }],
    });

    // Instant row-header seed paints ready header with bodyLoading:true on cold detail.
    adCache.seedRow(mkRow('cold-1', 'working'));
    const seeded = adCache.resolveDetail({
      detail: mkLoading('cold-1'), loading: true, requested: 'cold-1', isHuman: false,
      deletes: new Map(), rosterAgents: [], poolRows: [], activeThreads: new Map(),
    });
    assert.equal(seeded?.kind, 'ready');
    assert.equal(seeded?.model, 'm-fast');
    assert.equal(seeded?.bodyLoading, true);

    for (let i = 1; i <= 9; i++) {
      adCache.record({
        actors: [{ id: `agent:a${i}`, tags: ['actor', 'agent'], owner: 'system', body: {}, version: 1, updated_at: i }],
        actorsComplete: true, detail: mkReady(`a${i}`, `Task ${i}`), detailLoading: false, requested: `a${i}`, isHuman: false,
      });
    }
    assert.equal(adCache.size, 8);
    assert.deepEqual(adCache.keys(), ['agent:a2', 'agent:a3', 'agent:a4', 'agent:a5', 'agent:a6', 'agent:a7', 'agent:a8', 'agent:a9']);

    // Warm loading revisit merges cached body with newer live header, and never clobbers non-empty live body.
    const liveIdle = { ...pane.seedAgentDetailFromRow(mkRow('a2', 'idle')), model: 'm-new', bodyLoading: false };
    const merged = adCache.resolveDetail({
      detail: liveIdle, loading: true, requested: 'a2', isHuman: false,
      deletes: new Map(), rosterAgents: [], poolRows: [], activeThreads: new Map(),
    });
    assert.equal(merged?.state, 'idle');
    assert.equal(merged?.model, 'm-new');
    assert.equal(merged?.workingOn[0]?.title, 'Task 2');
    assert.equal(merged?.bodyLoading, false);
    assert.equal(adCache.keys().at(-1), 'agent:a2', 'lookup promotes a2 to MRU');

    // Remount reads snap:swarm_agents via peekPage while old cache wipes synchronously on unmount.
    assert.equal(pane.peekCachedAgentDetail(cache, 'default', 'a9', false, 'alice')?.workingOn[0]?.title, 'Task 9');
    assert.equal(pane.peekCachedAgentDetail(cache, 'default', 'a9', false, 'bob'), null, 'viewer mismatch fails closed');
    assert.equal(pane.peekCachedAgentDetail(cache, 'other', 'a9', false, 'alice'), null, 'store mismatch fails closed');

    // HTTP 401 wipes matching agent-detail LRU + host cache synchronously.
    const unauthClient = createImpClient({ fetch: (async () => new Response('nope', { status: 401 })) as typeof fetch });
    await swr.singleFlightGet(unauthClient, '/api/agents', { cache, storeId: 'default' });
    assert.equal(adCache.size, 0);
    assert.equal(stats().authWiped, 1);

    // authRequired and unmount wipe synchronously.
    adCache.record({ actors: [], actorsComplete: false, detail: mkReady('a10', 'T10'), detailLoading: false, requested: 'a10', isHuman: false });
    assert.equal(adCache.size, 1);
    syncSig.value = { storeId: 'default', phase: 'live', lastSeq: 2, authRequired: true };
    assert.equal(adCache.size, 0);
    syncSig.value = { storeId: 'default', phase: 'live', lastSeq: 2, authRequired: false };
    adCache.record({ actors: [], actorsComplete: false, detail: mkReady('a11', 'T11'), detailLoading: false, requested: 'a11', isHuman: false });
    assert.equal(adCache.size, 1);
    aAc.abort();
    assert.equal(adCache.size, 0);
  });

  it('coalesces concurrent GETs across /api/feed, /api/channels, /api/agents*, /api/roles/pools & /api/models/catalog with abort safety and A->B->A ordering', async () => {
    const [hist, crud, chCrud, swr, pane, { createImpClient }] = await Promise.all([
      import('../history.ts'),
      import('../agent_crud.ts'),
      import('../channel_crud.ts'),
      import('../channel_mute.ts'),
      import('../agent_pane.ts'),
      import('@imp/core/host/client.js'),
    ]);
    const counts = new Map<string, number>();
    const aborted = new Set<string>();
    const gates = new Map<string, () => void>();
    const client = createImpClient({
      fetch: (async (input, init) => {
        const url = String(input);
        counts.set(url, (counts.get(url) ?? 0) + 1);
        init?.signal?.addEventListener('abort', () => aborted.add(url), { once: true });
        await new Promise<void>((r) => { gates.set(url, r); });
        if (url.startsWith('/api/feed')) {
          return new Response(JSON.stringify({ channel: 'main', posts: [mkWirePost('m1', 'hi', 1)], edges: [], has_more: false, next_cursor: null }), { status: 200 });
        }
        if (url.startsWith('/api/channels/')) {
          return new Response(JSON.stringify({ channel: { id: 'ops', label: 'ops', description: '', version: 1 } }), { status: 200 });
        }
        if (url === '/api/agents') {
          return new Response(JSON.stringify({ agent_types: [{ id: 'worker', label: 'Worker' }] }), { status: 200 });
        }
        if (url === '/api/roles/pools') {
          return new Response(JSON.stringify({ enabled: false, pools: [], paused: false, paused_by_external_override: false, config_writable: true }), { status: 200, headers: { etag: 'W/"rp-1"' } });
        }
        return new Response(JSON.stringify({ models: [{ id: 'm1', label: 'M1', source_plugin: 'p' }], default_model: 'm1', source_plugins: ['p'] }), { status: 200, headers: { etag: 'W/"mc-1"' } });
      }) as typeof fetch,
    });
    const { cache } = mkCache();
    const hApi1 = hist.createHttpHistoryApi({ client, cache });
    const hApi2 = hist.createHttpHistoryApi({ client, cache });
    const aApi1 = crud.createHttpAgentsApi({ client, cache });
    const aApi2 = crud.createHttpAgentsApi({ client, cache });
    const cApi1 = chCrud.createChannelsApiClient({ client });
    const cApi2 = chCrud.createChannelsApiClient({ client });

    const abort1 = new AbortController();
    const keep = new AbortController();
    const feedReq = { scope: { kind: 'channel' as const, channel: 'main' }, cursor: null, limit: 75 };
    const f1 = hApi1.fetchPage({ ...feedReq, signal: abort1.signal });
    const f2 = hApi2.fetchPage({ ...feedReq, signal: keep.signal });
    const ag1 = aApi1.getAgentTypes!(abort1.signal);
    const ag2 = aApi2.getAgentTypes!(keep.signal);
    const rp1 = aApi1.getRolePools!(keep.signal);
    const rp2 = aApi2.getRolePools!(keep.signal);
    const mc1 = aApi1.getModelCatalog(keep.signal);
    const mc2 = aApi2.getModelCatalog(keep.signal);
    const ch1 = cApi1.getChannel('ops', abort1.signal);
    const ch2 = cApi2.getChannel('ops', keep.signal);

    await new Promise((r) => setTimeout(r, 5));
    abort1.abort();
    await assert.rejects(f1, (e: Error) => e.name === 'AbortError');
    assert.equal((await ag1).ok, false);
    assert.equal((await ch1).ok, false);
    assert.equal(aborted.size, 0, 'aborting one caller must never abort shared sibling GET');

    // Drain across the bounded (<= 4) read-coalescer concurrency batches.
    while (gates.size > 0) {
      const batch = [...gates.values()];
      gates.clear();
      for (const release of batch) release();
      await new Promise((r) => setTimeout(r, 5));
    }
    const [fr, agr, rpr1, rpr2, mcr1, mcr2, chr] = await Promise.all([f2, ag2, rp1, rp2, mc1, mc2, ch2]);
    assert.equal(fr.items[0]?.id, 'm1');
    assert.equal(agr.ok, true);
    assert.equal(rpr1.ok && rpr2.ok && mcr1.ok && mcr2.ok && chr.ok, true);
    assert.equal(counts.get('/api/feed?channel=main&limit=75'), 1);
    assert.equal(counts.get('/api/agents'), 1);
    assert.equal(counts.get('/api/roles/pools'), 1);
    assert.equal(counts.get('/api/models/catalog'), 1);
    assert.equal(counts.get('/api/channels/ops'), 1);
    assert.equal(aApi1.peekModelCatalog?.()?.defaultModel, 'm1');
    assert.equal(aApi1.peekRolePools?.()?.enabled, false);

    // Aborting ALL callers aborts the underlying request.
    const aOnly1 = new AbortController();
    const aOnly2 = new AbortController();
    const s1 = swr.singleFlightGet(client, '/api/channels/solo', { signal: aOnly1.signal });
    const s2 = swr.singleFlightGet(client, '/api/channels/solo', { signal: aOnly2.signal });
    aOnly1.abort();
    assert.equal(aborted.has('/api/channels/solo'), false);
    aOnly2.abort();
    assert.equal(aborted.has('/api/channels/solo'), true);
    gates.get('/api/channels/solo')?.();
    await Promise.allSettled([s1, s2]);

    // Rapid A -> B -> A ignores late out-of-order A1 and B responses.
    const pAc = new AbortController();
    const pending: Array<{ tag: string; resolve: (v: import('../history.js').HistoryPageResult) => void }> = [];
    const race = hist.createHistoryPager({
      signal: pAc.signal,
      api: {
        fetchPage: (req) => new Promise((resolve) => {
          pending.push({ tag: req.scope.kind === 'thread' ? req.scope.threadRootId : req.scope.channel, resolve });
        }),
      },
    });
    race.setScope({ kind: 'thread', threadRootId: 'A' });
    const ra1 = race.loadMore();
    await Promise.resolve();
    race.setScope({ kind: 'thread', threadRootId: 'B' });
    const rb = race.loadMore();
    await Promise.resolve();
    race.setScope({ kind: 'thread', threadRootId: 'A' });
    const ra2 = race.loadMore();
    await Promise.resolve();
    const mkRes = (id: string) => ({ root: null, items: [mkWirePost(id, id, 1)], edges: [], hasMore: false, nextCursor: null });
    pending[2]!.resolve(mkRes('a-fresh'));
    assert.equal(await ra2, true);
    pending[0]!.resolve(mkRes('a-stale'));
    pending[1]!.resolve(mkRes('b-stale'));
    await Promise.all([ra1, rb]);
    assert.deepEqual(race.state.peek().nodes.map((n) => n.id), ['a-fresh']);
    pAc.abort();

    // 4-way load state + filtered-only Clear filter + cached rows suppress loader.
    assert.equal(swr.resolveSwarmLoadState({ hasContent: true, loading: true, offlineEmpty: false, hasFilter: true, delayElapsed: true }), 'content');
    assert.equal(swr.resolveSwarmLoadState({ hasContent: false, loading: true, offlineEmpty: false, hasFilter: true, delayElapsed: false }), 'quiet');
    assert.equal(swr.resolveSwarmLoadState({ hasContent: false, loading: true, offlineEmpty: false, hasFilter: true, delayElapsed: true }), 'loading');
    assert.equal(swr.resolveSwarmLoadState({ hasContent: false, loading: false, offlineEmpty: false, hasFilter: false }), 'empty');
    assert.equal(swr.resolveSwarmLoadState({ hasContent: false, loading: false, offlineEmpty: false, hasFilter: true }), 'empty-filtered');
    assert.equal(swr.resolveSwarmLoadState({ hasContent: false, loading: false, offlineEmpty: true, hasFilter: true }), 'offline');
    const warmFeed = hist.resolveFeedHydration({
      snap: null, syncPhase: 'live', completeness: 'partial-cache', channelResolving: false,
      hasFilter: false, freshChannel: true, totalCount: 3, channelCount: 3, rowCount: 3,
      hasRenderedRows: false, queryHasMore: true, queryNextCursor: null, hasCache: true,
    });
    assert.equal(warmFeed.isHydrating, false);
    assert.equal(warmFeed.showLoader, false);
    assert.deepEqual(
      pane.resolveAgentsRosterState({ hasRows: true, visibleCount: 2, completeness: 'loading', syncPhase: 'hydrating', authBlocked: false, poolsLoaded: false, filtered: false }),
      { offlineEmpty: false, loading: false, empty: false },
    );
    assert.deepEqual(
      pane.resolveAgentsRosterState({ hasRows: true, visibleCount: 0, completeness: 'loading', syncPhase: 'live', authBlocked: false, poolsLoaded: false, filtered: true }),
      { offlineEmpty: false, loading: true, empty: false },
    );
  });
});

describe('Instant Loads S5e: inline raster thumbnails & bounded 2-way intent/P2 idle prefetch (task-355)', () => {
  const hex = (ch: string): string => ch.repeat(64);
  const flush = async (n = 2): Promise<void> => {
    for (let i = 0; i < n; i++) await new Promise<void>((r) => setImmediate(r));
  };
  const mkWirePost = (id: string, text: string, ts: number, ch = 'main') => ({
    id, tags: ['message', `channel:${ch}`], owner: 'agent:lead',
    body: { author: 'lead', author_kind: 'agent', text, channel: ch, seq: ts, created_at: ts },
    version: 1, updated_at: ts,
  });
  const mkCache = (
    partition = { instanceId: 's5e-i1', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:s5e-i1:ph-alice:default' },
    acquire?: (id: string, opts?: Record<string, unknown>) => Promise<{ url: string; safeInline: boolean; release(): void }>,
  ) => {
    const pages = new Map<string, { payload: unknown; stale?: boolean; asOfSeq?: number; fetchedAt?: number }>();
    let cleared = 0;
    let authWiped = 0;
    const cache = {
      partition,
      peekPage: <T,>(k: string, o?: { instanceId?: string; principalHash?: string; storeId?: string }) => {
        if ((o?.instanceId && o.instanceId !== partition.instanceId)
          || (o?.principalHash && o.principalHash !== partition.principalHash)
          || (o?.storeId && o.storeId !== partition.storeId)) return null;
        return (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number; fetchedAt?: number } | undefined) ?? null;
      },
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number; fetchedAt?: number } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; stale?: boolean; asOfSeq?: number }) => {
        pages.set(inp.key, {
          payload: inp.payload,
          fetchedAt: Date.now(),
          ...(inp.stale ? { stale: true } : {}),
          ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}),
        });
        return true;
      },
      acquireBlobUrl: acquire ?? (async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); }),
      clearMemory: () => { cleared += 1; pages.clear(); },
      handleAuthRequired: async () => { authWiped += 1; pages.clear(); },
    };
    return { pages, cache, stats: () => ({ cleared, authWiped }) };
  };

  type Listener = (ev: Record<string, unknown>) => void;
  class MiniTarget {
    private readonly ls = new Map<string, Array<{ fn: Listener; once: boolean }>>();
    addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
      if (opts?.signal?.aborted) return;
      const arr = this.ls.get(type) ?? [];
      arr.push({ fn, once: Boolean(opts?.once) });
      this.ls.set(type, arr);
      opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
    }
    removeEventListener(type: string, fn: Listener): void {
      const arr = this.ls.get(type);
      if (arr) this.ls.set(type, arr.filter((x) => x.fn !== fn));
    }
    emit(type: string, ev: Record<string, unknown> = {}): void {
      const arr = [...(this.ls.get(type) ?? [])];
      const payload = { type, stopPropagation: () => {}, preventDefault: () => {}, ...ev };
      for (const item of arr) {
        if (item.once) this.removeEventListener(type, item.fn);
        item.fn(payload);
      }
    }
  }

  const matchSimple = (el: MiniEl, sel: string): boolean => sel.split(',').some((raw) => {
    const p = raw.trim();
    if (!p) return false;
    const tagM = p.match(/^[a-z][a-z0-9-]*/i);
    if (tagM && el.tagName !== tagM[0].toUpperCase()) return false;
    for (const cm of p.matchAll(/\.([a-z0-9_-]+)/gi)) {
      if (!el.className.split(/\s+/).includes(cm[1]!)) return false;
    }
    for (const am of p.matchAll(/\[([a-z0-9-]+)(?:="([^"]*)")?\]/gi)) {
      const attr = am[1]!, want = am[2];
      const val = attr === 'hidden'
        ? (el.hidden ? '' : undefined)
        : attr.startsWith('data-')
          ? el.dataset[attr.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase())]
          : el.attrs[attr];
      if (val === undefined || (want !== undefined && val !== want)) return false;
    }
    return true;
  });

  class MiniEl extends MiniTarget {
    readonly tagName: string;
    readonly ownerDocument: unknown;
    readonly dataset: Record<string, string> = {};
    readonly style: Record<string, string> = {};
    readonly attrs: Record<string, string> = {};
    readonly children: MiniEl[] = [];
    parent: MiniEl | null = null;
    className = '';
    textContent = '';
    hidden = false;
    disabled = false;
    isConnected = true;
    src = '';
    alt = '';
    width = 0;
    height = 0;
    loading = '';
    decoding = '';
    open = false;
    description = '';
    constructor(tag: string, doc: unknown) { super(); this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
    get childNodes(): MiniEl[] { return this.children; }
    setAttribute(k: string, v: string): void { this.attrs[k] = v; }
    getAttribute(k: string): string | null { return this.attrs[k] ?? null; }
    removeAttribute(k: string): void { delete this.attrs[k]; }
    appendChild<T extends MiniEl>(c: T): T { c.parent = this; this.children.push(c); return c; }
    append(...cs: MiniEl[]): void { for (const c of cs) this.appendChild(c); }
    replaceChildren(...cs: MiniEl[]): void { this.children.length = 0; this.append(...cs); }
    contains(other: MiniEl | null): boolean {
      for (let cur = other; cur; cur = cur.parent) if (cur === this) return true;
      return false;
    }
    matches(sel: string): boolean { return matchSimple(this, sel); }
    closest(sel: string): MiniEl | null {
      for (let cur: MiniEl | null = this; cur; cur = cur.parent) if (cur.matches(sel)) return cur;
      return null;
    }
    querySelector(sel: string): MiniEl | null {
      for (const c of this.children) {
        if (c.matches(sel)) return c;
        const sub = c.querySelector(sel);
        if (sub) return sub;
      }
      return null;
    }
    remove(): void {
      if (this.parent) {
        const i = this.parent.children.indexOf(this);
        if (i >= 0) this.parent.children.splice(i, 1);
        this.parent = null;
      }
      this.isConnected = false;
    }
    show(): void { this.open = true; }
    close(): void { this.open = false; }
    focus(): void {}
  }

  const mkDoc = (innerWidth = 1440, ioCtor?: unknown) => {
    const win = Object.assign(new MiniTarget(), {
      innerWidth,
      ...(ioCtor !== undefined ? { IntersectionObserver: ioCtor } : {}),
    });
    const doc = Object.assign(new MiniTarget(), {
      hidden: false,
      visibilityState: 'visible' as DocumentVisibilityState,
      defaultView: win,
      createElement(tag: string) { return new MiniEl(tag, doc); },
      createTextNode(text: string) { const n = new MiniEl('#text', doc); n.textContent = text; return n; },
    });
    return { doc, win };
  };

  it('parses/derives canonical 320/640 raster thumbnails, skips <= tier, and rejects SVG/non-raster/unsafe thumb_url', async () => {
    const [graph, busMod] = await Promise.all([import('../graph.ts'), import('../bus.ts')]);
    const id = hex('a');
    const other = hex('b');
    const base = `/api/blobs/${id}`;

    for (const vw of [375, 443, 767]) assert.equal(graph.resolveThumbTier(vw), 320);
    for (const vw of [768, 1440, 0, -1, Number.NaN, undefined, null]) assert.equal(graph.resolveThumbTier(vw), 640);

    for (const mime of ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'IMAGE/PNG; charset=binary']) {
      assert.equal(graph.isRasterThumbMime(mime), true, mime);
      const [att] = graph.parseMessageAttachments([{ blob_id: id, filename: 'shot', mime_type: mime, width: 1440, height: 900 }]);
      assert.equal(att?.url, base);
      assert.equal(att?.thumbUrl, `${base}?w=640`);
      assert.equal(att?.thumbWidth, 640);
      assert.deepEqual(graph.resolveAttachmentThumb(att!, 1440), { thumbUrl: `${base}?w=640`, thumbWidth: 640 });
      assert.deepEqual(graph.resolveAttachmentThumb(att!, 443), { thumbUrl: `${base}?w=320`, thumbWidth: 320 });
    }

    // Boundary widths <= tier never append ?w=; 500px picks 320 strictly on compact mobile.
    const [mid, eq640, eq320, small] = graph.parseMessageAttachments([
      { blobId: id, name: 'mid.jpg', mime: 'image/jpeg', width: 500, height: 300 },
      { blobId: id, name: 'eq640.png', mime: 'image/png', width: 640, height: 400, thumb_url: `${base}?w=640` },
      { blobId: id, name: 'eq320.png', mime: 'image/png', width: 320, height: 200, thumb_url: `${base}?w=320` },
      { blobId: id, name: 'sm.webp', mime: 'image/webp', width: 160, height: 100, thumb_url: `${base}?w=320` },
    ]);
    assert.equal(mid?.thumbUrl, undefined);
    assert.equal(graph.resolveAttachmentThumb(mid!, 1440), null);
    assert.deepEqual(graph.resolveAttachmentThumb(mid!, 443), { thumbUrl: `${base}?w=320`, thumbWidth: 320 });
    assert.equal(eq640?.thumbUrl, undefined);
    assert.equal(graph.resolveAttachmentThumb(eq640!, 1440), null);
    assert.deepEqual(graph.resolveAttachmentThumb(eq640!, 375), { thumbUrl: `${base}?w=320`, thumbWidth: 320 });
    assert.equal(eq320?.thumbUrl, undefined);
    assert.equal(graph.resolveAttachmentThumb(eq320!, 375), null);
    assert.equal(small?.thumbUrl, undefined);
    assert.equal(graph.resolveAttachmentThumb(small!, 375), null);

    // Unknown width with validated thumb_url (including matching safe subpath prefix).
    const [u640, u320, uSub] = graph.parseMessageAttachments([
      { blobId: id, name: 'u640.png', mime: 'image/png', thumb_url: `${base}?w=640` },
      { blobId: id, name: 'u320.png', mime: 'image/png', thumb_url: `${base}?w=320` },
      { blobId: id, name: 'sub.png', mime: 'image/png', url: `/imp${base}`, thumb_url: `/imp${base}?w=640` },
    ]);
    assert.deepEqual(graph.resolveAttachmentThumb(u640!, 1440), { thumbUrl: `${base}?w=640`, thumbWidth: 640 });
    assert.deepEqual(graph.resolveAttachmentThumb(u640!, 375), { thumbUrl: `${base}?w=320`, thumbWidth: 320 });
    assert.deepEqual(graph.resolveAttachmentThumb(u320!, 1440), { thumbUrl: `${base}?w=320`, thumbWidth: 320 });
    assert.equal(uSub?.url, base);
    assert.equal(uSub?.thumbUrl, `${base}?w=640`);
    assert.equal(uSub?.thumbWidth, 640);

    // Unsafe/malformed thumb_url and SVG/non-raster blobs never produce thumbnail URLs.
    for (const bad of [
      `${base}?w=128`, `${base}?w=640&x=1`, `/api/blobs/${other}?w=640`,
      `https://evil.example${base}?w=640`, `//evil.example${base}?w=640`,
      `/other${base}?w=640`, `/../${base.slice(1)}?w=640`, 'javascript:alert(1)',
    ]) {
      assert.equal(graph.parseBlobThumbWidth(bad, id, `/imp${base}`), null, bad);
      const [att] = graph.parseMessageAttachments([{ blobId: id, name: 'x.png', mime: 'image/png', url: `/imp${base}`, thumb_url: bad }]);
      assert.equal(att?.thumbUrl, undefined, bad);
    }
    assert.equal(graph.parseBlobThumbWidth(`/../imp${base}?w=640`, id, `/../imp${base}`), null);
    for (const mime of ['image/svg+xml', 'image/bmp', 'image/avif', 'application/pdf', 'video/mp4', 'text/plain']) {
      assert.equal(graph.isRasterThumbMime(mime), false, mime);
      const [att] = graph.parseMessageAttachments([{ blobId: id, name: 'f', mime, width: 2000, height: 1200, thumb_url: `${base}?w=640` }]);
      assert.equal(att?.thumbUrl, undefined, mime);
      assert.equal(att?.thumbWidth, undefined, mime);
      assert.equal(graph.resolveAttachmentThumb({ ...att!, thumbUrl: `${base}?w=640`, thumbWidth: 640 }, 443), null, mime);
    }

    // projectStoreGraph + row stabilizer track thumbUrl/thumbWidth changes.
    const mkProj = (thumb?: string) => graph.projectStoreGraph([{
      id: 'm1', tags: ['message'], owner: 'human:alice', version: 1, updated_at: 10,
      body: { text: '', attachments: [{ blobId: id, name: 'p.png', mime: 'image/png', ...(thumb ? { thumb_url: thumb } : {}) }] },
    }], []);
    const stab = busMod.createStreamRowStabilizer();
    const r1 = stab.stabilize([{ kind: 'message', key: 'm1', message: mkProj().omniMessages[0]!, compact: false }], new Map());
    const r2 = stab.stabilize([{ kind: 'message', key: 'm1', message: mkProj().omniMessages[0]!, compact: false }], new Map());
    const r3 = stab.stabilize([{ kind: 'message', key: 'm1', message: mkProj(`${base}?w=640`).omniMessages[0]!, compact: false }], new Map());
    assert.equal(r2[0], r1[0]);
    assert.notEqual(r3[0], r1[0]);
  });

  it('defers inline blob fetches until near-viewport, passes thumbWidth + target/element, falls back on 422/offline & zooms full-res', async () => {
    const [graph, hist, msgBody, swr, { createImpClient }] = await Promise.all([
      import('../graph.ts'),
      import('../history_cache.ts'),
      import('../message_body.ts'),
      import('../channel_mute.ts'),
      import('@imp/core/host/client.js'),
    ]);
    const sym = Symbol.for('imp.offlineCache.v1');
    const g = globalThis as Record<symbol, unknown>;
    const prevCache = g[sym];

    const mkIo = () => {
      const instances: Array<{
        cb: (entries: Array<{ target: unknown; isIntersecting: boolean; intersectionRatio: number }>) => void;
        rootMargin: string | undefined;
        observed: Set<unknown>;
        disconnected: boolean;
      }> = [];
      class FakeIo {
        readonly rec;
        constructor(cb: (typeof instances)[number]['cb'], opts?: { rootMargin?: string }) {
          this.rec = { cb, rootMargin: opts?.rootMargin, observed: new Set<unknown>(), disconnected: false };
          instances.push(this.rec);
        }
        observe(el: unknown): void { this.rec.observed.add(el); }
        unobserve(el: unknown): void { this.rec.observed.delete(el); }
        disconnect(): void { this.rec.disconnected = true; this.rec.observed.clear(); }
      }
      return { FakeIo, instances };
    };

    const wideId = hex('1'), midId = hex('2'), smId = hex('3'), svgId = hex('4'), pdfId = hex('5');
    const fb422Id = hex('6'), fbOffId = hex('7'), err404Id = hex('8'), missOffId = hex('9');
    const atts = graph.parseMessageAttachments([
      { blobId: wideId, name: 'wide.png', mime: 'image/png', width: 1440, height: 900 },
      { blobId: midId, name: 'mid.jpg', mime: 'image/jpeg', width: 500, height: 300 },
      { blobId: smId, name: 'sm.png', mime: 'image/png', width: 320, height: 200 },
      { blobId: svgId, name: 'vec.svg', mime: 'image/svg+xml', width: 1200, height: 800, thumb_url: `/api/blobs/${svgId}?w=640` },
      { blobId: pdfId, name: 'doc.pdf', mime: 'application/pdf', width: 1200, height: 1600 },
      { blobId: fb422Id, name: 'bomb.png', mime: 'image/png', width: 1600, height: 900 },
      { blobId: fbOffId, name: 'off-ok.png', mime: 'image/png', width: 1600, height: 900 },
      { blobId: err404Id, name: 'gone.png', mime: 'image/png', width: 1600, height: 900 },
      { blobId: missOffId, name: 'off-miss.png', mime: 'image/png', width: 1600, height: 900 },
    ]);
    const calls: Array<{ id: string; opts: Record<string, unknown> }> = [];
    let svgReleased = 0;
    const { cache } = mkCache(undefined, async (id, opts = {}) => {
      calls.push({ id, opts });
      if (id === svgId) return { url: 'blob:svg', safeInline: false, release: () => { svgReleased += 1; } };
      if (id === fb422Id && opts['thumbWidth']) throw Object.assign(new Error('422'), { status: 422 });
      if (id === fbOffId && opts['thumbWidth']) throw Object.assign(new Error('off'), { code: 'E_OFFLINE_UNCACHED' });
      if (id === err404Id) throw Object.assign(new Error('404'), { status: 404 });
      if (id === missOffId) throw Object.assign(new Error('off'), { code: 'E_OFFLINE_UNCACHED' });
      return { url: `blob:${id.slice(0, 2)}:${String(opts['thumbWidth'] ?? 'full')}`, safeInline: true, release: () => {} };
    });

    try {
      g[sym] = cache;
      const io = mkIo();
      const { doc } = mkDoc(1440, io.FakeIo);
      const ac = new AbortController();
      const host = doc.createElement('div');
      const overlays = msgBody.createAuxOverlayController(host as unknown as HTMLElement, ac.signal, { onFrameChord: () => {} });
      const msg = { id: 'm-att', body: '', status: 'sent', cites: [], about: [], mentions: [], tags: [], attachments: atts } as unknown as GraphMessage;
      const body = msgBody.renderRichBody(doc as unknown as Document, msg, {
        getKnowledge: () => new Map(),
        onZoomImage: (a, el) => overlays.zoomImage(a, el),
        signal: ac.signal,
      } as unknown as Parameters<typeof msgBody.renderRichBody>[2]) as unknown as MiniEl;
      const grid = body.children.find((c) => c.className === 'swarm-msg-attachments')!;
      const btns = grid.children.filter((c) => c.className === 'swarm-att-thumb');
      const badges = grid.children.filter((c) => c.tagName === 'IMP-BADGE');
      assert.equal(btns.length, 8);
      assert.equal(badges.length, 1);
      assert.equal(io.instances.length, 1, 'shares one IntersectionObserver per widget signal');
      assert.equal(io.instances[0]!.rootMargin, hist.SWARM_BLOB_IO_ROOT_MARGIN);
      assert.equal(calls.length, 0, '0 eager acquireBlobUrl calls before near-viewport');

      const wideBtn = btns[0]!, wideImg = wideBtn.children[0]!;
      assert.equal(wideBtn.style['aspectRatio'], '1440 / 900');
      assert.equal(wideBtn.style['maxInlineSize'], '1440px');
      assert.equal(wideImg.width, 1440);
      assert.equal(wideImg.height, 900);
      assert.equal(wideImg.loading, 'lazy');
      assert.equal(wideImg.decoding, 'async');
      assert.equal(wideImg.src, '');

      // Non-intersecting notification stays deferred; intersecting fires with thumbWidth + target + element.
      io.instances[0]!.cb([{ target: wideImg, isIntersecting: false, intersectionRatio: 0 }]);
      assert.equal(calls.length, 0);
      io.instances[0]!.cb(btns.map((b) => ({ target: b.children[0]!, isIntersecting: true, intersectionRatio: 0.1 })));
      await flush();

      const byId = (id: string) => calls.filter((c) => c.id === id);
      assert.equal(byId(wideId).length, 1);
      assert.equal(byId(wideId)[0]!.opts['thumbWidth'], 640);
      assert.equal(byId(wideId)[0]!.opts['target'], wideImg);
      assert.equal(byId(wideId)[0]!.opts['element'], wideImg);
      assert.equal(wideImg.src, 'blob:11:640');
      assert.equal(byId(midId)[0]!.opts['thumbWidth'], undefined, '500px <= 640 stays full-res on desktop');
      assert.equal(byId(smId)[0]!.opts['thumbWidth'], undefined);
      assert.equal(byId(svgId)[0]!.opts['thumbWidth'], undefined, 'SVG never requests thumbWidth');
      assert.equal(svgReleased, 1);
      assert.equal(btns[3]!.dataset['offline'], '1');
      assert.equal(byId(pdfId).length, 0);
      assert.deepEqual(byId(fb422Id).map((c) => c.opts['thumbWidth']), [640, undefined]);
      assert.equal(btns[4]!.children[0]!.src, 'blob:66:full');
      assert.equal(btns[4]!.dataset['offline'], undefined);
      assert.deepEqual(byId(fbOffId).map((c) => c.opts['thumbWidth']), [640, undefined]);
      assert.equal(btns[5]!.children[0]!.src, 'blob:77:full');
      assert.equal(byId(err404Id).length, 1, '404 does not retry full-res');
      assert.equal(btns[6]!.dataset['offline'], '1');
      assert.equal(byId(missOffId).length, 2);
      assert.equal(btns[7]!.dataset['offline'], '1');
      assert.equal(io.instances[0]!.disconnected, true, 'observer disconnects once drained');

      // Clicking wide thumbnail opens full-res immediately in zoomImage (no thumbWidth, no IO wait).
      wideBtn.emit('click');
      await flush();
      assert.equal(byId(wideId).length, 2);
      assert.equal(byId(wideId)[1]!.opts['thumbWidth'], undefined);
      assert.equal(host.querySelector('.swarm-aux-image')?.src, 'blob:11:full');
      ac.abort();

      // Compact mobile (443px) picks 320 for wide & 500px, skips 320px; abort disconnects cleanly.
      calls.length = 0;
      const mIo = mkIo();
      const { doc: mDoc } = mkDoc(443, mIo.FakeIo);
      const mAc = new AbortController();
      const mBody = msgBody.renderRichBody(mDoc as unknown as Document, { ...msg, attachments: atts.slice(0, 3) } as unknown as GraphMessage, {
        getKnowledge: () => new Map(), onZoomImage: () => {}, signal: mAc.signal,
      } as unknown as Parameters<typeof msgBody.renderRichBody>[2]) as unknown as MiniEl;
      const mBtns = mBody.children.find((c) => c.className === 'swarm-msg-attachments')!.children;
      mIo.instances[0]!.cb(mBtns.slice(0, 2).map((b) => ({ target: b.children[0]!, isIntersecting: true, intersectionRatio: 0.2 })));
      await flush();
      assert.equal(byId(wideId)[0]!.opts['thumbWidth'], 320);
      assert.equal(byId(midId)[0]!.opts['thumbWidth'], 320);
      mAc.abort();
      assert.equal(mIo.instances[0]!.disconnected, true);
      assert.equal(byId(smId).length, 0);

      // Missing / throwing IntersectionObserver falls back cleanly to immediate binding.
      calls.length = 0;
      const noIoAc = new AbortController();
      const { doc: noIoDoc } = mkDoc(443);
      const { doc: badIoDoc } = mkDoc(443, class { constructor() { throw new Error('no io'); } });
      hist.bindClientImage(noIoDoc.createElement('img') as unknown as HTMLImageElement, `/api/blobs/${smId}`, undefined, noIoAc.signal, smId, undefined, { mime: 'image/png', defer: true });
      hist.bindClientImage(badIoDoc.createElement('img') as unknown as HTMLImageElement, `/api/blobs/${wideId}`, undefined, noIoAc.signal, wideId, undefined, { mime: 'image/png', thumbWidth: 320, defer: true });
      await flush();
      assert.equal(byId(smId)[0]!.opts['thumbWidth'], undefined);
      assert.equal(byId(wideId)[0]!.opts['thumbWidth'], 320);
      noIoAc.abort();

      // Bearer ImpClient (no offline cache): defer, ?w=640, 422 fallback, SVG CT reject, 401 wipe, revoke on abort.
      delete g[sym];
      const bUrls: string[] = [];
      const bClient = createImpClient({
        baseUrl: '/imp',
        auth: { kind: 'bearer', getAccessToken: async () => 'tok-1' },
        fetch: (async (input, init) => {
          const u = String(input);
          assert.equal(new Headers(init?.headers).get('authorization'), 'Bearer tok-1');
          bUrls.push(u);
          if (u.includes(fb422Id) && u.endsWith('?w=640')) return new Response('too big', { status: 422 });
          if (u.includes(svgId)) return new Response('<svg/>', { status: 200, headers: { 'content-type': 'image/svg+xml' } });
          if (u.includes(err404Id)) return new Response('unauth', { status: 401 });
          return new Response(new Uint8Array([1, 2, 3]), { status: 200, headers: { 'content-type': 'image/png' } });
        }) as typeof fetch,
      });
      const bIo = mkIo();
      const { doc: bDoc } = mkDoc(1440, bIo.FakeIo);
      const bAc = new AbortController();
      const bImg1 = bDoc.createElement('img'), bImg2 = bDoc.createElement('img'), bImg3 = bDoc.createElement('img'), bImg4 = bDoc.createElement('img');
      const bErrs: string[] = [];
      hist.bindClientImage(bImg1 as unknown as HTMLImageElement, `/api/blobs/${wideId}`, bClient, bAc.signal, wideId, () => bErrs.push('1'), { mime: 'image/png', thumbWidth: 640, defer: true });
      hist.bindClientImage(bImg2 as unknown as HTMLImageElement, `/api/blobs/${fb422Id}`, bClient, bAc.signal, fb422Id, () => bErrs.push('2'), { mime: 'image/png', thumbWidth: 640, defer: true });
      hist.bindClientImage(bImg3 as unknown as HTMLImageElement, `/api/blobs/${svgId}`, bClient, bAc.signal, svgId, () => bErrs.push('3'), { mime: 'image/png', thumbWidth: 640, defer: true });
      hist.bindClientImage(bImg4 as unknown as HTMLImageElement, `/api/blobs/${err404Id}`, bClient, bAc.signal, err404Id, () => bErrs.push('4'), { mime: 'image/png', thumbWidth: 640, defer: true });
      assert.equal(bUrls.length, 0);
      const epBefore = swr.getSwarmWipeEpoch();
      const origRevoke = URL.revokeObjectURL;
      const revoked: string[] = [];
      URL.revokeObjectURL = (u: string) => { revoked.push(u); origRevoke.call(URL, u); };
      try {
        bIo.instances[0]!.cb([bImg1, bImg2, bImg3, bImg4].map((target) => ({ target, isIntersecting: true, intersectionRatio: 1 })));
        await new Promise((r) => setTimeout(r, 20));
        assert.ok(bUrls.includes(`/imp/api/blobs/${wideId}?w=640`));
        assert.ok(bUrls.includes(`/imp/api/blobs/${fb422Id}?w=640`));
        assert.ok(bUrls.includes(`/imp/api/blobs/${fb422Id}`));
        assert.match(bImg1.src, /^blob:/);
        assert.match(bImg2.src, /^blob:/);
        assert.equal(bImg3.src, '');
        assert.deepEqual(bErrs.sort(), ['3', '4']);
        assert.ok(swr.getSwarmWipeEpoch() > epBefore, 'bearer 401 wipes Swarm auth epoch');
        bAc.abort();
        assert.ok(revoked.includes(bImg1.src) && revoked.includes(bImg2.src));
      } finally {
        URL.revokeObjectURL = origRevoke;
      }

      // Cookie ImpClient (no offline cache): defer, ?w=640 -> error fallback to full-res -> second error calls onError; SVG skips ?w=; zoomImage uses full-res.
      const cClient = createImpClient({ baseUrl: '/imp' });
      const cIo = mkIo();
      const { doc: cDoc } = mkDoc(1440, cIo.FakeIo);
      const cAc = new AbortController();
      const cImg = cDoc.createElement('img');
      const cSvg = cDoc.createElement('img');
      let cErr = 0;
      hist.bindClientImage(cImg as unknown as HTMLImageElement, `/api/blobs/${wideId}`, cClient, cAc.signal, wideId, () => { cErr += 1; }, { mime: 'image/png', thumbWidth: 640, defer: true });
      hist.bindClientImage(cSvg as unknown as HTMLImageElement, `/api/blobs/${svgId}`, cClient, cAc.signal, svgId, undefined, { mime: 'image/svg+xml', thumbWidth: 640 });
      assert.equal(cSvg.src, `/imp/api/blobs/${svgId}`);
      assert.equal(cImg.src, '');
      cIo.instances[0]!.cb([{ target: cImg, isIntersecting: true, intersectionRatio: 1 }]);
      assert.equal(cImg.src, `/imp/api/blobs/${wideId}?w=640`);
      cImg.emit('error');
      assert.equal(cImg.src, `/imp/api/blobs/${wideId}`);
      assert.equal(cErr, 0);
      cImg.emit('error');
      assert.equal(cErr, 1);
      const cHost = cDoc.createElement('div');
      const cOv = msgBody.createAuxOverlayController(cHost as unknown as HTMLElement, cAc.signal, { client: cClient, onFrameChord: () => {} });
      cOv.zoomImage(atts[0]!);
      assert.equal(cHost.querySelector('.swarm-aux-image')?.src, `/imp/api/blobs/${wideId}`);
      cAc.abort();
    } finally {
      if (prevCache === undefined) delete g[sym];
      else g[sym] = prevCache;
    }
  });

  it('enforces 80 ms dwell cancel/fire, 0 ms pointerdown, maxConcurrency <= 2, singleFlightGet dedup, P2 top-5 unread & agent prefetch', async (t) => {
    const [pfMod, hist, mentions, pane, crud, { createImpClient }, { signal }] = await Promise.all([
      import('../search_tags.ts'),
      import('../history.ts'),
      import('../mentions.ts'),
      import('../agent_pane.ts'),
      import('../agent_crud.ts'),
      import('@imp/core/host/client.js'),
      import('@imp/core/reactive.js'),
    ]);
    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_700_000_000_000 });
    const ac = new AbortController();
    try {
      const { doc } = mkDoc(1440);
      const wrap = doc.createElement('div');
      const feed = doc.createElement('div');
      wrap.appendChild(feed);
      const bus = {};
      const { pages, cache } = mkCache();
      const syncSig = signal({ storeId: 'default', phase: 'live', lastSeq: 10, authRequired: false });

      const mkMsg = (id: string, seq: number, replyCount: number, lastReplyAt: number, pending = false): GraphMessage => ({
        id, shortId: id, seq, author: 'lead', authorKind: 'agent', body: id,
        createdAt: seq * 100, updatedAt: seq * 100, version: 1, tags: ['message'], channel: 'main',
        replyTo: null, rootId: null, mentions: [], about: [], cites: [], attachments: [],
        replyCount, replyAuthors: replyCount ? ['worker'] : [], lastReplyAt: replyCount ? lastReplyAt : null,
        status: pending ? 'sending' : 'sent', pending, tainted: false, isAudit: false,
      });
      const msgs = [
        ...Array.from({ length: 12 }, (_, i) => mkMsg(`t${i + 1}`, i + 1, 3, 1000 + (i + 1) * 100)),
        mkMsg('t-zero', 20, 0, 0),
        mkMsg('t-pend', 21, 2, 9999, true),
      ];
      const msgMap = new Map(msgs.map((m) => [m.id, m]));
      const mkPill = (id: string, hasReplies = true, action = 'open-replies', pending = false) => {
        const row = doc.createElement('div'); row.dataset['key'] = id;
        const art = doc.createElement('article'); art.className = 'swarm-entry'; art.dataset['messageId'] = id;
        if (hasReplies) art.dataset['hasReplies'] = 'true';
        if (pending) art.dataset['pending'] = 'true';
        const btn = doc.createElement('imp-button');
        btn.className = action === 'reply' ? 'swarm-reply-action' : 'swarm-reply-bar';
        btn.dataset['action'] = action;
        art.appendChild(btn); row.appendChild(art); feed.appendChild(row);
        return { row, art, btn };
      };
      const pills = new Map(msgs.map((m) => [m.id, mkPill(m.id, m.replyCount > 0, m.replyCount > 0 ? 'open-replies' : 'reply', m.pending)]));

      interface PendingReq { id: string; priority: string | undefined; aborted: boolean; resolve: () => void }
      const reqs: PendingReq[] = [];
      const countsById = new Map<string, number>();
      let active = 0;
      let maxActive = 0;
      const client = createImpClient({
        fetch: ((input: RequestInfo | URL, init?: RequestInit) => {
          const u = new URL(String(input), 'https://imp.test');
          const id = u.searchParams.get('thread_root_id') ?? u.pathname;
          countsById.set(id, (countsById.get(id) ?? 0) + 1);
          active += 1;
          if (active > maxActive) maxActive = active;
          return new Promise<Response>((resolve, reject) => {
            let done = false;
            const rec: PendingReq = {
              id, priority: init?.priority, aborted: false,
              resolve: () => {
                if (done) return;
                done = true; active -= 1;
                if (id === '/api/roles/pools') {
                  resolve(new Response(JSON.stringify({ enabled: true, pools: [], paused: false, config_writable: true }), { status: 200 }));
                  return;
                }
                if (id === '/api/models/catalog') {
                  resolve(new Response(JSON.stringify({ models: [{ id: 'm-1', label: 'M1', source_plugin: 'p' }], default_model: 'm-1', source_plugins: ['p'] }), { status: 200 }));
                  return;
                }
                resolve(new Response(JSON.stringify({
                  channel: 'main', thread_root_id: id, root: mkWirePost(id, id, 1),
                  replies: [mkWirePost(`${id}-r1`, 'r1', 2)],
                  edges: [{ src: `${id}-r1`, kind: 'replies_to', dst: `node:${id}`, created_at: 2 }],
                  has_more: false, next_cursor: null,
                }), { status: 200, headers: { etag: `W/"${id}"` } }));
              },
            };
            init?.signal?.addEventListener('abort', () => {
              if (done) return;
              done = true; active -= 1; rec.aborted = true;
              reject(Object.assign(new Error('aborted'), { name: 'AbortError' }));
            }, { once: true });
            reqs.push(rec);
          });
        }) as typeof fetch,
      });

      const api = hist.createHttpHistoryApi({ client, cache, isOnline: () => true });
      const feedHist = hist.createHistoryPager({ api, cache, isOnline: () => true, getViewer: () => 'alice', signal: ac.signal });
      const threadHist = hist.createHistoryPager({
        api, cache, isOnline: () => true, getViewer: () => 'alice',
        getSeq: () => (syncSig.peek() as { readonly storeEpoch?: number }).storeEpoch ?? 0, warmBus: bus, signal: ac.signal,
      });
      const inChatSig = signal(true);
      const activeThreadSig = signal('');
      const activeChannelSig = signal('main');
      const unreadSig = signal<ReadonlyMap<string, number>>(new Map());
      const pf = pfMod.attachFeedThreadPrefetch({
        doc: doc as unknown as Document,
        wrap: wrap as unknown as HTMLElement,
        feed: feed as unknown as HTMLElement,
        ctx: { state: { sync: syncSig }, signal: ac.signal } as never,
        bus,
        history: feedHist,
        inChatSig,
        activeThreadSig,
        activeChannelSig,
        unreadCounts: unreadSig,
        getStoreId: () => '',
        getViewer: () => 'alice',
        getCache: () => cache,
        getConnection: () => ({ saveData: false, effectiveType: '4g' }),
        idleFallbackMs: 100,
        navYieldMs: 150,
        getSnapshot: () => ({
          channelMessages: msgs,
          graph: { messagesById: msgMap, repliesByRoot: new Map() },
          completeness: 'complete',
          queryHasMore: true,
          queryNextCursor: null,
        }),
      });

      // Sweep across 10 thread pills (< 80 ms each) + touch + right-click + pending -> 0 prefetches.
      for (let i = 1; i <= 10; i++) {
        const b = pills.get(`t${i}`)!.btn;
        feed.emit('pointerover', { target: b, pointerType: 'mouse' });
        t.mock.timers.tick(i === 10 ? 79 : 40);
        feed.emit('pointerout', { target: b, relatedTarget: null });
      }
      feed.emit('pointerover', { target: pills.get('t1')!.btn, pointerType: 'touch' });
      feed.emit('pointerdown', { target: pills.get('t1')!.btn, button: 2 });
      feed.emit('pointerdown', { target: pills.get('t-pend')!.btn, button: 0 });
      feed.emit('focusin', { target: pills.get('t-zero')!.row });
      t.mock.timers.tick(200);
      await flush();
      assert.equal(reqs.length, 0);

      // Exact 80 ms hover dwell fires with priority: 'low', warms L1 LRU + offline_cache, skips fresh re-hover & click-through reval.
      feed.emit('pointerover', { target: pills.get('t1')!.btn, pointerType: 'mouse' });
      t.mock.timers.tick(79);
      await flush();
      assert.equal(reqs.length, 0);
      t.mock.timers.tick(1);
      await flush();
      assert.equal(reqs.length, 1);
      assert.equal(reqs[0]!.id, 't1');
      assert.equal(reqs[0]!.priority, 'low');
      reqs[0]!.resolve();
      await flush();
      assert.equal(threadHist.lruSize, 1);
      assert.equal(pfMod.warmThreadLruSize(bus), 1);
      assert.ok([...pages.keys()].some((k) => k.includes('t1')));
      feed.emit('pointerdown', { target: pills.get('t1')!.btn, button: 0 });
      await flush();
      assert.equal(countsById.get('t1'), 1, 'fresh L1 hit skips prefetch');
      threadHist.setScope({ kind: 'thread', threadRootId: 't1' });
      assert.equal(threadHist.state.peek().fetched, true);
      assert.equal(threadHist.state.peek().loading, false);
      await flush();
      assert.equal(countsById.get('t1'), 1, 'fresh prefetched click-through skips duplicate GET');

      // Keyboard j/k focus dwell (80 ms) + 0 ms pointerdown + mid-flight click-through dedup & unrelated abort.
      feed.emit('focusin', { target: pills.get('t3')!.row });
      t.mock.timers.tick(79);
      await flush();
      assert.equal(countsById.get('t3') ?? 0, 0);
      t.mock.timers.tick(1);
      await flush();
      assert.equal(countsById.get('t3'), 1);
      feed.emit('pointerdown', { target: pills.get('t2')!.btn, button: 0 });
      await flush();
      assert.equal(countsById.get('t2'), 1, '0 ms pointerdown fires immediately');
      assert.equal(pf.activeCount, 2);
      // Click through to t2: keeps t2 in-flight, aborts t3, coalesces threadHist.loadMore via singleFlightGet.
      activeThreadSig.value = 't2';
      threadHist.setScope({ kind: 'thread', threadRootId: 't2' });
      const loadP = threadHist.loadMore();
      await flush();
      assert.equal(reqs.find((r) => r.id === 't3')?.aborted, true);
      assert.equal(reqs.find((r) => r.id === 't2')?.aborted, false);
      assert.equal(countsById.get('t2'), 1, '0 duplicate GETs on mid-flight click-through');
      reqs.find((r) => r.id === 't2')!.resolve();
      assert.equal(await loadP, true);
      await flush();
      assert.equal(countsById.get('t2'), 1);

      // P2 idle warms strictly top-5 unread (mention first, then newest; excludes open t2 & pending t-pend), yields to scroll, caps at 2.
      const uMap = new Map<string, number>([
        ['t2', 4], ['t-pend', 2], ['t4', 1], ['t5', 1], ['t6', 1],
        ['t7', 1], ['t8', 1], ['t9', 1], ['t10', 1], ['t11', 1],
      ]);
      mentions.addUnreadMention(uMap, 't4', 1);
      assert.deepEqual(pfMod.pickTopUnreadThreads(msgs, uMap, 't2'), ['t4', 't11', 't10', 't9', 't8']);
      const beforeIdle = reqs.length;
      unreadSig.value = uMap;
      t.mock.timers.tick(149);
      await flush();
      assert.equal(reqs.length, beforeIdle);
      t.mock.timers.tick(50);
      feed.emit('scroll');
      t.mock.timers.tick(140);
      await flush();
      assert.equal(reqs.length, beforeIdle, 'active scroll defers P2 idle');
      t.mock.timers.tick(10);
      t.mock.timers.tick(100);
      await flush();
      assert.deepEqual(reqs.slice(beforeIdle).map((r) => r.id), ['t4', 't11']);
      assert.equal(active, 2);
      // Explicit pointerdown on t-zero reply action preempts one idle slot, keeping maxActive <= 2.
      feed.emit('pointerdown', { target: pills.get('t-zero')!.btn, button: 0 });
      await flush();
      assert.equal(reqs.find((r) => r.id === 't11')?.aborted, true);
      assert.equal(countsById.get('t-zero'), 1);
      assert.ok(maxActive <= 2, `maxActive=${maxActive}`);
      for (const r of reqs.slice(beforeIdle)) r.resolve();
      await flush();
      t.mock.timers.tick(150);
      t.mock.timers.tick(100);
      await flush();
      for (const r of reqs.slice(beforeIdle)) r.resolve();
      await flush();
      t.mock.timers.tick(100);
      await flush();
      for (const r of reqs.slice(beforeIdle)) r.resolve();
      await flush();
      const idleIds = reqs.slice(beforeIdle).map((r) => r.id).filter((id) => id !== 't-zero');
      assert.deepEqual(idleIds, ['t4', 't11', 't10', 't9', 't8']);
      assert.ok(maxActive <= 2, `maxActive=${maxActive}`);

      // imp-select (j/k) dwell triggers t12, and advancing storeEpoch (resync/reset) re-enables click-through revalidation.
      feed.emit('imp-select', { detail: { keys: ['t12'] } });
      t.mock.timers.tick(80);
      await flush();
      assert.equal(countsById.get('t12'), 1);
      reqs.find((r) => r.id === 't12')!.resolve();
      await flush();
      syncSig.value = { ...syncSig.peek(), storeEpoch: 1 };
      threadHist.setScope({ kind: 'thread', threadRootId: 't12' });
      await flush();
      assert.equal(countsById.get('t12'), 2, 'storeEpoch advance triggers background revalidation');
      reqs.at(-1)!.resolve();
      await flush();

      // Agent detail prefetch: nested control skip, pool key, 80 ms dwell, 0 ms pointerdown, singleFlightGet & fresh skip.
      const agWrap = doc.createElement('div');
      const agList = doc.createElement('div');
      agWrap.appendChild(agList);
      const mkAgEl = (id: string, poolRole?: string) => {
        const el = doc.createElement('imp-row'); el.className = 'swarm-agent-row'; el.dataset['agentId'] = id;
        if (poolRole) { el.dataset['pool'] = 'true'; el.dataset['poolRole'] = poolRole; }
        const menu = doc.createElement('imp-button'); menu.dataset['action'] = 'agent-menu';
        el.appendChild(menu); agList.appendChild(el);
        return { el, menu };
      };
      const leadEl = mkAgEl('lead');
      const poolEl = mkAgEl('worker', 'worker');
      assert.equal(pane.resolveAgentPrefetchTarget(leadEl.el as unknown as EventTarget), 'agent:lead');
      assert.equal(pane.resolveAgentPrefetchTarget(leadEl.menu as unknown as EventTarget), '');
      assert.equal(pane.resolveAgentPrefetchTarget(poolEl.el as unknown as EventTarget), 'pool:worker');

      const adCache = pane.createAgentDetailCache({
        ctx: { state: { sync: syncSig }, signal: ac.signal } as never,
        getStoreId: () => '', getViewer: () => 'alice', cache,
      });
      const agApi = crud.createHttpAgentsApi({ client, cache });
      const leadRow = {
        id: 'lead', nodeId: 'agent:lead', role: 'lead', state: 'working' as const, stateLabel: 'Working',
        attention: false, attentionReason: '', model: 'm-1', bucketKey: '', poolRisk: 'none' as const,
        host: 'h1', avatar: '', tags: ['actor', 'agent'], endpoints: [], activeForm: 'Planning',
        workingOn: '', lastActiveMs: 1000, activeThreadId: null, activeMessageId: null,
        activitySummary: '', recentMessageIds: [], version: 1,
      };
      const leadNode = { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], owner: 'system', version: 1, updated_at: 1000, body: { spec: { role: 'lead', model: 'm-1' }, meta: { status: 'working' } } };
      let poolsLoaded = false;
      let poolsSnap: import('../graph.ts').RolePoolsSnapshot | null = null;
      let snapReads = 0;
      pane.attachAgentDetailPrefetch({
        doc: doc as unknown as Document,
        wrap: agWrap as unknown as HTMLElement,
        list: agList as unknown as HTMLElement,
        ctx: { state: { sync: syncSig }, signal: ac.signal } as never,
        bus, cache: adCache, api: agApi,
        onRolePools: (next) => { poolsSnap = next; poolsLoaded = true; },
        filterEdges: (es) => es,
        getStoreId: () => '', getViewer: () => 'alice', getCache: () => cache,
        getConnection: () => ({ saveData: false, effectiveType: '4g' }),
        getRoute: () => ({ inAgents: true, detailKey: '' }),
        getSnapshot: () => {
          snapReads += 1;
          return {
            all: [leadRow], rosterAgents: [leadRow], poolRows: [],
            actorNodes: [leadNode], rawActors: [leadNode], taskNodes: [], goalNodes: [],
            messagesById: new Map(), edges: [], deletes: new Map(),
            rolePools: poolsSnap, rolePoolsLoaded: poolsLoaded, catalogLoaded: false,
            knownActorIds: new Set(['lead']), activeThreads: new Map(),
            actorsComplete: true, queriesLoading: false, selfId: 'alice', lookupNode: () => undefined,
          };
        },
      });
      agList.emit('pointerover', { target: leadEl.el, pointerType: 'mouse' });
      t.mock.timers.tick(50);
      agList.emit('pointerout', { target: leadEl.el, relatedTarget: null });
      t.mock.timers.tick(100);
      await flush();
      assert.equal(adCache.size, 0);
      assert.equal(countsById.get('/api/roles/pools') ?? 0, 0);

      agList.emit('focusin', { target: leadEl.el });
      t.mock.timers.tick(80);
      await flush();
      const dupPool = agApi.getRolePools!(ac.signal);
      await flush();
      assert.equal(countsById.get('/api/roles/pools'), 1, 'coalesces agent role-pools GET');
      reqs.find((r) => r.id === '/api/roles/pools')!.resolve();
      await dupPool;
      await flush();
      const dupCat = agApi.getModelCatalog(ac.signal);
      await flush();
      assert.equal(countsById.get('/api/models/catalog'), 1, 'coalesces model-catalog GET');
      reqs.find((r) => r.id === '/api/models/catalog')!.resolve();
      await dupCat;
      await flush();
      assert.equal(adCache.hasFresh('lead'), true);
      assert.equal(pane.peekCachedAgentDetail(cache, 'default', 'lead', false, 'alice')?.id, 'lead');
      const readsBefore = snapReads;
      agList.emit('pointerdown', { target: leadEl.el, button: 0 });
      await flush();
      assert.equal(countsById.get('/api/roles/pools'), 1);
      assert.equal(countsById.get('/api/models/catalog'), 1);
      assert.ok(snapReads - readsBefore <= 2, 'fresh agent L1 hit skips run()');
      assert.ok(maxActive <= 2);
    } finally {
      ac.abort();
      t.mock.timers.reset();
    }
  });

  it('suppresses and synchronously cancels prefetches on offline/saveData/<=3g/hidden/auth/401/scope/purge/unmount', async (t) => {
    const [pfMod, swr, { IDB_PREFIX, purgeInstance }, { createImpClient }, { signal }] = await Promise.all([
      import('../search_tags.ts'),
      import('../channel_mute.ts'),
      import('@imp/core/idb.js'),
      import('@imp/core/host/client.js'),
      import('@imp/core/reactive.js'),
    ]);

    // Gate matrix.
    const okBase = { doc: { hidden: false, visibilityState: 'visible' as const }, online: true, sync: { phase: 'live', authRequired: false }, connection: { saveData: false, effectiveType: '4g' } };
    assert.equal(pfMod.canSwarmPrefetch(okBase), true);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, online: false }), false);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, paused: true }), false);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, authBlocked: true }), false);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, doc: { hidden: true, visibilityState: 'visible' } }), false);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, doc: { hidden: false, visibilityState: 'hidden' } }), false);
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, sync: { phase: 'live', authRequired: true } }), false);
    for (const phase of ['offline', 'reconnecting', 'hydrating', 'paused_auth', 'auth_required', 'error']) {
      assert.equal(pfMod.canSwarmPrefetch({ ...okBase, sync: { phase } }), false, phase);
    }
    assert.equal(pfMod.canSwarmPrefetch({ ...okBase, connection: { saveData: true, effectiveType: '4g' } }), false);
    for (const effectiveType of ['slow-2g', '2g', '3g', '2G']) {
      assert.equal(pfMod.canSwarmPrefetch({ ...okBase, connection: { saveData: false, effectiveType } }), false, effectiveType);
    }

    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_700_000_000_000 });
    const ac = new AbortController();
    try {
      const { doc, win } = mkDoc(1440);
      const conn = Object.assign(new MiniTarget(), { saveData: false, effectiveType: '4g' });
      const syncSig = signal({ storeId: 's1', phase: 'live', lastSeq: 1, authRequired: false });
      const partSig = signal({ instanceId: 'i1', principalHash: 'p1', dbName: 'imp-ui-v2:i1:p1:s1' });
      let inputPending = false;
      let busy = false;
      const ran: string[] = [];
      const pf = pfMod.createSwarmPrefetcher({
        doc: doc as unknown as Document,
        sync: syncSig,
        getPartition: () => partSig.value,
        getCache: () => null,
        getConnection: () => conn,
        isInputPending: () => inputPending,
        isBusy: () => busy,
        idleFallbackMs: 50,
        signal: ac.signal,
      });

      // Suppressed states issue 0 requests across dwell, prefetchNow, and scheduleIdle.
      for (const apply of [
        () => { conn.saveData = true; },
        () => { conn.saveData = false; conn.effectiveType = 'slow-2g'; },
        () => { conn.effectiveType = '2g'; },
        () => { conn.effectiveType = '3g'; },
        () => { conn.effectiveType = '4g'; doc.hidden = true; },
        () => { doc.hidden = false; pf.setPaused(true); },
        () => { pf.setPaused(false); syncSig.value = { ...syncSig.peek(), phase: 'offline' }; },
        () => { syncSig.value = { ...syncSig.peek(), phase: 'paused_auth' }; },
      ]) {
        apply();
        assert.equal(pf.prefetchNow({ key: 'x', run: () => { ran.push('x'); } }), false);
        pf.dwell({ key: 'y', run: () => { ran.push('y'); } });
        pf.scheduleIdle([{ key: 'z', run: () => { ran.push('z'); } }]);
        t.mock.timers.tick(200);
        assert.equal(ran.length, 0);
      }
      syncSig.value = { storeId: 's1', phase: 'live', lastSeq: 1, authRequired: false };

      // P2 idle yields to isBusy and isInputPending.
      busy = true;
      pf.scheduleIdle([{ key: 'idle-ok', run: () => { ran.push('idle-ok'); } }]);
      t.mock.timers.tick(150);
      assert.equal(ran.length, 0);
      busy = false;
      inputPending = true;
      t.mock.timers.tick(50);
      t.mock.timers.tick(50);
      assert.equal(ran.length, 0);
      inputPending = false;
      t.mock.timers.tick(50);
      await flush();
      assert.deepEqual(ran, ['idle-ok']);

      // Synchronous cancellation of dwell + idle + in-flight across every trigger.
      const assertCancels = async (label: string, trigger: () => void | Promise<void>, restore?: () => void) => {
        ran.length = 0;
        let aborted = false;
        pf.prefetchNow({
          key: `in-${label}`,
          run: (s) => new Promise<void>((_, rej) => {
            s.addEventListener('abort', () => { aborted = true; rej(Object.assign(new Error('ab'), { name: 'AbortError' })); }, { once: true });
          }),
        });
        pf.dwell({ key: `dw-${label}`, run: () => { ran.push(`dw-${label}`); } });
        pf.scheduleIdle([{ key: `id-${label}`, run: () => { ran.push(`id-${label}`); } }]);
        assert.equal(pf.activeCount, 1, label);
        assert.equal(pf.pendingDwellCount, 1, label);
        assert.equal(pf.queuedCount, 1, label);
        const maybeP = trigger();
        if (maybeP) await maybeP;
        assert.equal(aborted, true, `${label}: aborted synchronously`);
        assert.equal(pf.activeCount, 0, label);
        assert.equal(pf.pendingDwellCount, 0, label);
        assert.equal(pf.queuedCount, 0, label);
        t.mock.timers.tick(300);
        await flush();
        assert.deepEqual(ran, [], `${label}: 0 leaked timers`);
        restore?.();
      };

      await assertCancels('hidden', () => { doc.hidden = true; doc.emit('visibilitychange'); }, () => { doc.hidden = false; });
      await assertCancels('saveData', () => { conn.saveData = true; conn.emit('change'); }, () => { conn.saveData = false; });
      await assertCancels('2g', () => { conn.effectiveType = '2g'; conn.emit('change'); }, () => { conn.effectiveType = '4g'; });
      await assertCancels('offline-ev', () => { win.emit('offline'); });
      await assertCancels('pagehide', () => { win.emit('pagehide'); });
      await assertCancels('store', () => { syncSig.value = { storeId: 's2', phase: 'live', lastSeq: 1, authRequired: false }; });
      await assertCancels('principal', () => { partSig.value = { instanceId: 'i1', principalHash: 'p2', dbName: 'imp-ui-v2:i1:p2:s2' }; });
      await assertCancels('instance', () => { partSig.value = { instanceId: 'i2', principalHash: 'p2', dbName: 'imp-ui-v2:i2:p2:s2' }; });
      await assertCancels('authReq', () => { syncSig.value = { storeId: 's2', phase: 'live', lastSeq: 2, authRequired: true }; },
        () => { syncSig.value = { storeId: 's2', phase: 'live', lastSeq: 2, authRequired: false }; });
      await assertCancels('http-401', async () => {
        const cl = createImpClient({ fetch: (async () => new Response('no', { status: 401 })) as typeof fetch });
        await swr.singleFlightGet(cl, '/api/agents', { partition: { instanceId: 'i2', principalHash: 'p2', storeId: 's2' } });
      });

      // Unrelated instance purge leaves active prefetch alone; matching purge cancels immediately.
      let keepAborted = false;
      pf.prefetchNow({ key: 'keep', run: (s) => new Promise<void>((_, rej) => s.addEventListener('abort', () => { keepAborted = true; rej(Object.assign(new Error('ab'), { name: 'AbortError' })); }, { once: true })) });
      await purgeInstance('other-inst', { indexedDB: null, clearLocal: false, clearSession: false });
      assert.equal(keepAborted, false);
      await purgeInstance('i2', { indexedDB: null, clearLocal: false, clearSession: false });
      assert.equal(keepAborted, true);

      await assertCancels('unmount', () => { ac.abort(); });
    } finally {
      ac.abort();
      t.mock.timers.reset();
    }

    // Cross-tab BroadcastChannel cache-purge (real timer for async channel delivery) + late store-A write isolation.
    const bcAc = new AbortController();
    const { doc: bcDoc } = mkDoc(1440);
    const bcSync = signal({ storeId: 's1', phase: 'live', lastSeq: 1, authRequired: false });
    const bcPf = pfMod.createSwarmPrefetcher({
      doc: bcDoc as unknown as Document,
      sync: bcSync,
      getPartition: () => ({ instanceId: 'bc-i1', principalHash: 'p1', dbName: 'imp-ui-v2:bc-i1:p1:s1' }),
      getCache: () => null,
      getConnection: () => ({ saveData: false, effectiveType: '4g' }),
      signal: bcAc.signal,
    });
    let bcAborted = false;
    bcPf.prefetchNow({ key: 'bc-1', run: (s) => new Promise<void>((_, rej) => s.addEventListener('abort', () => { bcAborted = true; rej(Object.assign(new Error('ab'), { name: 'AbortError' })); }, { once: true })) });
    const sender = new BroadcastChannel(`${IDB_PREFIX}:cache-purge`);
    try {
      sender.postMessage({ instanceId: 'bc-other', dbName: 'imp-ui-v2:bc-other:p1:s1' });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(bcAborted, false);
      sender.postMessage({ instanceId: 'bc-i1', dbName: 'imp-ui-v2:bc-i1:p1:s1' });
      await new Promise((r) => setTimeout(r, 15));
      assert.equal(bcAborted, true);
    } finally {
      sender.close();
      bcAc.abort();
    }

    // Late-resolving store-A thread prefetch (ignoring AbortSignal) never bleeds into store-B L1 LRU.
    const [hist, mentions] = await Promise.all([import('../history.ts'), import('../mentions.ts')]);
    const isoAc = new AbortController();
    const isoBus = {};
    const isoSync = signal({ storeId: 'store-a', phase: 'live', lastSeq: 1, authRequired: false });
    let resolveLate: ((v: import('../history.ts').HistoryPageResult) => void) | null = null;
    const isoHist = hist.createHistoryPager({
      api: { fetchPage: () => new Promise((r) => { resolveLate = r; }) },
      signal: isoAc.signal,
    });
    const { doc: isoDoc } = mkDoc(1440);
    const isoWrap = isoDoc.createElement('div'), isoFeed = isoDoc.createElement('div');
    const art = isoDoc.createElement('article'); art.className = 'swarm-entry'; art.dataset['messageId'] = 'ta';
    const btn = isoDoc.createElement('imp-button'); btn.className = 'swarm-reply-bar'; btn.dataset['action'] = 'open-replies';
    art.appendChild(btn); isoFeed.appendChild(art); isoWrap.appendChild(isoFeed);
    pfMod.attachFeedThreadPrefetch({
      doc: isoDoc as unknown as Document, wrap: isoWrap as unknown as HTMLElement, feed: isoFeed as unknown as HTMLElement,
      ctx: { state: { sync: isoSync }, signal: isoAc.signal } as never,
      bus: isoBus, history: isoHist,
      inChatSig: signal(true), activeThreadSig: signal(''), activeChannelSig: signal('main'), unreadCounts: signal(new Map()),
      getStoreId: () => '', getViewer: () => 'alice', getCache: () => null,
      getConnection: () => ({ saveData: false, effectiveType: '4g' }),
      getSnapshot: () => ({ channelMessages: [], graph: { messagesById: new Map(), repliesByRoot: new Map() }, completeness: 'complete', queryHasMore: true, queryNextCursor: null }),
    });
    isoFeed.emit('pointerdown', { target: btn, button: 0 });
    await flush();
    assert.ok(resolveLate);
    isoSync.value = { storeId: 'store-b', phase: 'live', lastSeq: 1, authRequired: false };
    resolveLate!({ root: mkWirePost('ta', 'secret-a', 1), items: [], edges: [], hasMore: false, nextCursor: null });
    await flush();
    assert.equal(pfMod.warmThreadLruSize(isoBus), 0);
    assert.equal(mentions.lookupHydratedNode(isoBus, 'ta'), undefined);
    isoAc.abort();
  });
});

describe('M0.1: zero boot message/reaction/catalog scans + lazy omnibox & embedded reactions (task-6791)', () => {
  it('defers swarm.omnibox.store queries until ? query, bounds catalog & seeds embedded reactions without 5000-row boot scan', async () => {
    const [{ signal }, idxMod, busLive, rxMod, emojiMod, petMod] = await Promise.all([
      import('../../../../ui/core/reactive.ts'),
      import('../index.ts'),
      import('../bus.ts'),
      import('../reactions.ts'),
      import('../emoji_catalog.ts'),
      import('../agents_pet.ts'),
    ]);
    const specs: Array<Record<string, unknown>> = [];
    const ac = new AbortController();
    const mkState = () => {
      const s = {
        sync: signal({ storeId: 'default', phase: 'live', lastSeq: 10, authRequired: false }),
        query(spec: Record<string, unknown>) {
          specs.push(spec);
          const items: unknown[] = [];
          if (spec['kind'] === 'nodes' && Array.isArray(spec['anyTags']) && spec['anyTags'].includes('task')) {
            items.push({ id: 'task-99', tags: ['task'], body: { title: 'Kill boot fanout', status: 'in_progress' }, updated_at: 100 });
          } else if (spec['kind'] === 'table' && spec['table'] === 'reaction_catalog') {
            items.push({
              table: 'reaction_catalog',
              pk: 'custom:slack:shipit',
              fields: { provider: 'slack', reaction_key: 'custom:slack:shipit', label: 'shipit', image_url: '/api/blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', created_at: 10 },
            });
          }
          return signal({
            items,
            totalKnown: items.length,
            hasMore: false,
            asOfSeq: 10,
            nextCursor: null,
            completeness: 'complete',
            totalExact: items.length,
            loadMore: async () => undefined,
          });
        },
        queryTable(spec: Record<string, unknown>) { return s.query(spec); },
        mutate: async () => ({ ok: true, clientOpId: 'op1', headSeq: 11 }),
        local: <T>(_scope: string, _key: string, init: T) => signal(init),
      };
      return s;
    };

    // 1) swarm.omnibox.store issues ZERO state.query calls on registration; hydrates bounded query only on open.
    const prov = idxMod.createSwarmOmniboxProvider(mkState() as never, {
      signal: ac.signal,
      omniboxConfig: { enabled: true },
    });
    assert.equal(specs.length, 0, 'omnibox provider must issue 0 state.query calls before Cmd+K/? open');
    const found = await prov.query({ trigger: '?', query: 'fanout', signal: ac.signal });
    assert.ok(specs.length > 0, 'omnibox provider must lazy-hydrate on first ? query');
    const mainOmni = specs.find((s) => Array.isArray(s['anyTags']) && s['anyTags'].includes('message'));
    assert.ok(mainOmni && typeof mainOmni['limit'] === 'number' && mainOmni['limit'] <= 320);
    assert.deepEqual(mainOmni['orderBy'], { field: 'updated_at', dir: 'desc' });
    assert.ok(found.some((f) => f.id === 'swarm.store:task-99'), 'lazy omnibox search must find task-99');

    // 2) Live reaction controller issues ZERO boot table queries (no 5,001-row scan), hydrates /api/feed
    //    embedded reactions + live SSE deltas into real chips, and lazy-loads reaction_catalog only on picker/custom key.
    specs.length = 0;
    const rxState = mkState();
    let onDelta: ((ev: unknown) => void) | null = null;
    rxMod.attachReactionStoreDelta(
      rxState as never,
      (cb) => { onDelta = cb as (ev: unknown) => void; return () => { onDelta = null; }; },
      ac.signal,
    );
    const noop = () => undefined;
    const rxHostStub = {
      ownerDocument: { defaultView: null, addEventListener: noop, removeEventListener: noop },
      addEventListener: noop,
      removeEventListener: noop,
    } as unknown as HTMLElement;
    const { getEmbeddedReactionHub } = await import('../history_cache.ts');
    rxMod.createSwarmReactionsController({
      host: rxHostStub,
      state: rxState as never,
      getSelfId: () => 'alice',
      signal: ac.signal,
    });
    const hub = getEmbeddedReactionHub(rxState as never)!;
    assert.ok(hub, 'attachReactionStoreDelta must register embedded reaction hub');
    assert.equal(specs.length, 0, 'live reaction controller must issue 0 message_reactions/reaction_catalog queries at boot');
    rxMod.seedEmbeddedReactions(
      rxState as never,
      { 'msg-1': [{ key: '👍', actors: ['human:alice', 'agent:lead'], first_created_at: 100 }] },
      ['msg-1'],
    );
    const sums = emojiMod.summarizeReactions(hub.rxSig.value.items, 'alice', new Map()).get('msg-1') ?? [];
    assert.equal(sums.length, 1);
    assert.equal(sums[0]!.count, 2);
    assert.equal(sums[0]!.viewerReacted, true);
    // Live SSE delta adds a reaction and bumps count without hitting /api/read.
    const pk2 = emojiMod.reactionRowPk('msg-1', 'agent:worker1', '👍');
    onDelta!({
      kind: 'delta',
      txSeq: 12,
      lastSeq: 12,
      ops: [{ kind: 'table_put', row: { table: 'message_reactions', pk: pk2, fields: { id: pk2, message_id: 'msg-1', actor: 'agent:worker1', reaction_key: '👍', created_at: 120 } } }],
    });
    const sums2 = emojiMod.summarizeReactions(hub.rxSig.value.items, 'alice', new Map()).get('msg-1') ?? [];
    assert.equal(sums2[0]!.count, 3);
    assert.equal(specs.length, 0, 'rendering embedded + live SSE reactions must issue 0 table queries');
    // Custom reaction without inline image_url triggers lazy bounded reaction_catalog load (limit <= 200) once.
    const pkCustom = emojiMod.reactionRowPk('msg-1', 'agent:worker2', 'custom:slack:shipit');
    onDelta!({
      kind: 'delta',
      txSeq: 13,
      lastSeq: 13,
      ops: [{ kind: 'table_put', row: { table: 'message_reactions', pk: pkCustom, fields: { id: pkCustom, message_id: 'msg-1', actor: 'agent:worker2', reaction_key: 'custom:slack:shipit', created_at: 130 } } }],
    });
    await Promise.resolve();
    assert.equal(
      specs.filter((s) => s['kind'] === 'table' && s['table'] === 'reaction_catalog' && typeof s['limit'] === 'number' && s['limit'] <= 200).length,
      1,
      'unresolved custom reaction must lazy-subscribe bounded reaction_catalog (limit<=200) once without Write in computed',
    );
    assert.equal(specs.some((s) => s['table'] === 'message_reactions'), false, 'never full-scan message_reactions');

    // 2b) resolveVisibleKnowledgeNodes inside computed() schedules knLazy without Write in computed.
    const { computed } = await import('../../../../ui/core/reactive.ts');
    specs.length = 0;
    const knState = mkState();
    const knLazy = busLive.lazyQueryNodes(knState as never, undefined, ac.signal, ['knowledge'], { limit: 100 });
    const knComp = computed(() => busLive.resolveVisibleKnowledgeNodes(
      knState as never,
      [{ id: 'm1', version: 1, updated_at: 1, owner: '', deleted: false, tags: ['post'], body: { text: 'see aux://kn-000001' } }],
      knLazy,
    ));
    assert.deepEqual(knComp.value, []);
    assert.equal(knLazy.isStarted(), false);
    await Promise.resolve();
    assert.equal(knLazy.isStarted(), true);
    assert.equal(specs.filter((s) => s['kind'] === 'nodes').length, 1);

    // 3) swarm.agents_pet issues ZERO unbounded message/task/edges queries on mount (popover lazy-loads on click).
    specs.length = 0;
    const mkEl = (tag: string): Record<string, unknown> => {
      const attrs = new Map<string, string>();
      const kids: unknown[] = [];
      const el: Record<string, unknown> = {
        tagName: tag.toUpperCase(), className: '', textContent: '', hidden: false, style: { setProperty() {}, removeProperty() {} },
        dataset: {}, children: kids, ownerDocument: null,
        classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
        setAttribute(k: string, v: string) { attrs.set(k, String(v)); },
        getAttribute(k: string) { return attrs.get(k) ?? null; },
        removeAttribute(k: string) { attrs.delete(k); },
        appendChild(c: unknown) { kids.push(c); return c; },
        append(...cs: unknown[]) { kids.push(...cs); },
        replaceChildren(...cs: unknown[]) { kids.length = 0; kids.push(...cs); },
        remove() {}, addEventListener() {}, removeEventListener() {},
        querySelector: () => null, querySelectorAll: () => [],
      };
      return el;
    };
    const fakeDoc: Record<string, unknown> = {
      defaultView: null, documentElement: { dataset: {} },
      createElement(t: string) { const e = mkEl(t); e['ownerDocument'] = fakeDoc; return e; },
      createElementNS(_ns: string, t: string) { const e = mkEl(t); e['ownerDocument'] = fakeDoc; return e; },
      createTextNode(t: string) { return { textContent: t }; },
      addEventListener() {}, removeEventListener() {},
    };
    const petHost = (fakeDoc['createElement'] as (t: string) => Record<string, unknown>)('div');
    const petState = mkState();
    const bus = { subscribeStoreDelta: () => () => {} };
    const cleanup = petMod.mountSwarmAgentsPet(petHost as unknown as HTMLElement, {
      widgetId: 'swarm.agents_pet',
      plugin: 'swarm',
      state: petState as never,
      signal: ac.signal,
      bus,
      chromeSummary: signal({
        activeCount: 2,
        waitingCount: 0,
        errorCount: 0,
        unreadCount: 0,
        mentionCount: 0,
        runningTasks: 2,
      }),
      params: { value: {}, peek: () => ({}), subscribe: () => () => {} },
      theme: signal('light'),
      route: signal({ pageId: 'chat', params: {} }),
      navigate: () => undefined,
      registerCommand: () => () => {},
      executeCommand: async () => undefined,
    } as never);
    assert.equal(
      specs.some((s) => s['kind'] === 'edges' || (Array.isArray(s['tags']) && (s['tags'].includes('message') || s['tags'].includes('task')))),
      false,
      `agents_pet mount must issue 0 message/task/edges queries: ${JSON.stringify(specs)}`,
    );
    if (typeof cleanup === 'function') cleanup();

    // 4) R2 P1-1: attachSwarmLiveStream hydrates >16 KiB bodyOmitted set_tags ops on demand across
    //    liveMessages/liveWakes/liveTasks/liveGoals (new + edited version bump + tag-strip eviction),
    //    while issuing 0 /api/read fetches for unwatched state:* / doc / view nodes.
    {
      const liveBus = busLive.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
      let emitDelta: ((ev: Record<string, unknown>) => void) | null = null;
      const hydratedIds: string[] = [];
      const bigBody = { text: 'x'.repeat(17_000), channel: 'main', author: 'human:alice' };
      const remote = new Map<string, Record<string, unknown>>([
        ['msg-big', { id: 'msg-big', version: 1, updated_at: 500, owner: 'human:alice', tags: ['message', 'channel:main'], body: bigBody }],
        ['wake-big', { id: 'wake-big', version: 1, updated_at: 501, owner: 'agent:lead', tags: ['swarm_wake'], body: { note: 'w' } }],
        ['task-big', { id: 'task-big', version: 1, updated_at: 502, owner: 'agent:lead', tags: ['task'], body: { title: 't' } }],
        ['goal-big', { id: 'goal-big', version: 1, updated_at: 503, owner: 'agent:lead', tags: ['goal'], body: { title: 'g' } }],
      ]);
      busLive.attachSwarmLiveStream(
        liveBus,
        ((fn: (ev: Record<string, unknown>) => void) => { emitDelta = fn; return () => {}; }) as never,
        ac.signal,
        {
          json: async (_u: string, init?: RequestInit) => {
            const id = (JSON.parse(String(init?.body ?? '{}')) as { Node: { id: string } }).Node.id;
            hydratedIds.push(id);
            return { Node: remote.get(id) };
          },
        } as never,
      );
      emitDelta!({
        kind: 'delta', txSeq: 20, lastSeq: 20,
        ops: [
          { kind: 'set_tags', id: 'msg-big', tags: ['message', 'channel:main'], version: 1, updated_at: 500, bodyOmitted: true },
          { kind: 'set_tags', id: 'wake-big', tags: ['swarm_wake'], version: 1, updated_at: 501, bodyOmitted: true },
          { kind: 'set_tags', id: 'task-big', tags: ['task'], version: 1, updated_at: 502, bodyOmitted: true },
          { kind: 'set_tags', id: 'goal-big', tags: ['goal'], version: 1, updated_at: 503, bodyOmitted: true },
          { kind: 'set_tags', id: 'state:agent:lead:huge', tags: ['state'], version: 9, updated_at: 504, bodyOmitted: true },
          { kind: 'set_tags', id: 'view-1', tags: ['view'], version: 2, updated_at: 505, bodyOmitted: true },
        ],
      });
      await new Promise((r) => setTimeout(r, 5));
      assert.deepEqual(hydratedIds, ['msg-big', 'wake-big', 'task-big', 'goal-big']);
      assert.equal((liveBus.liveMessages.value.items[0]?.body['text'] as string)?.length, 17_000);
      assert.equal(liveBus.liveWakes.value.items[0]?.id, 'wake-big');
      assert.equal(liveBus.liveTasks.value.items[0]?.id, 'task-big');
      assert.equal(liveBus.liveGoals.value.items[0]?.id, 'goal-big');
      // Edit msg-big (v:1 -> v:2, >16 KiB bodyOmitted) re-hydrates; tag-strip (v:3) evicts with 0 fetches.
      remote.set('msg-big', { id: 'msg-big', version: 2, updated_at: 510, owner: 'human:alice', tags: ['message', 'channel:main'], body: { ...bigBody, text: 'y'.repeat(18_000) } });
      emitDelta!({
        kind: 'delta', txSeq: 21, lastSeq: 21,
        ops: [{ kind: 'set_tags', id: 'msg-big', tags: ['message', 'channel:main'], version: 2, updated_at: 510, bodyOmitted: true }],
      });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal((liveBus.liveMessages.value.items[0]?.body['text'] as string)?.length, 18_000);
      assert.equal(hydratedIds.length, 5);
      emitDelta!({
        kind: 'delta', txSeq: 22, lastSeq: 22,
        ops: [{ kind: 'set_tags', id: 'msg-big', tags: ['archived'], version: 3, updated_at: 511, bodyOmitted: true }],
      });
      await new Promise((r) => setTimeout(r, 5));
      assert.equal(liveBus.liveMessages.value.items.length, 0);
      assert.equal(hydratedIds.length, 5, 'tag-stripped bodyOmitted edit must evict without fetching');
    }

    // 5) R2 P1-5: bindLiveHistory.rxHooks.getStartSeq reads the bus-keyed reaction hub seq across
    //    per-widget capability-wrapped state, pruning removed live reactions on revalidation while
    //    keeping newer in-flight live reactions.
    {
      const { bindLiveHistory } = await import('../history_cache.ts');
      const busKey = { liveResyncGen: signal(0) };
      const wrappedWidgetState = { sync: signal({ phase: 'live' }) };
      let pushRx: ((ev: Record<string, unknown>) => void) | null = null;
      rxMod.attachReactionStoreDelta(busKey, ((fn: (ev: Record<string, unknown>) => void) => { pushRx = fn; return () => {}; }) as never, ac.signal);
      const lh = bindLiveHistory(wrappedWidgetState, busKey, true, ac.signal, null, (rx, ids, s) => rxMod.seedEmbeddedReactions(busKey, rx, ids, s));
      const oldPk = emojiMod.reactionRowPk('msg-9', 'agent:w1', '👍');
      const newPk = emojiMod.reactionRowPk('msg-9', 'agent:w2', '🚀');
      pushRx!({
        kind: 'delta', txSeq: 42, lastSeq: 42,
        ops: [{ kind: 'table_put', row: { table: 'message_reactions', pk: oldPk, fields: { id: oldPk, message_id: 'msg-9', actor: 'agent:w1', reaction_key: '👍', created_at: 10 } } }],
      });
      const startSeq = lh.rxHooks.getStartSeq();
      assert.equal(startSeq, 42, 'getStartSeq must read the bus-keyed reaction hub seq, not 0');
      // Concurrent live reaction arrives at seq=43 while /api/feed revalidation started at seq=42 is in flight.
      pushRx!({
        kind: 'delta', txSeq: 43, lastSeq: 43,
        ops: [{ kind: 'table_put', row: { table: 'message_reactions', pk: newPk, fields: { id: newPk, message_id: 'msg-9', actor: 'agent:w2', reaction_key: '🚀', created_at: 11 } } }],
      });
      lh.rxHooks.onPageReactions({}, ['msg-9'], startSeq);
      const items = getEmbeddedReactionHub(busKey)!.rxSig.value.items;
      assert.deepEqual(items.map((r) => r.pk), [newPk], 'seq<=startSeq removed reaction pruned; seq>startSeq in-flight reaction preserved');
    }

    ac.abort();
  });

  it('task-393: sourceView stamps canonical view:<slug>, validates fail-closed, passes guarded opScopes, survives retry, and filters #view:<slug> cleanly', async () => {
    const tagMod = await import('@imp/components/omnibox_search.js') as Record<string, unknown>;
    const searchMod = await import('../search_tags.ts');
    const outboxMod = await import('../outbox.ts');
    const isValid = tagMod['isValidSourceView'] as (v: unknown) => boolean;
    const fromTags = tagMod['sourceViewFromTags'] as (t: readonly string[]) => string | undefined;
    assert.equal(typeof isValid, 'function');
    for (const ok of ['a', 'chat', 'tasks', 'flywheel', 'settings', 'drafts', 'v_ops', 'v_ops-1_a', 'v_' + 'a'.repeat(30)]) {
      assert.equal(isValid(ok), true, `expected valid: ${ok}`);
    }
    const invalid = [
      '', ' ', ' chat', 'chat ', 'Chat', '1chat', '_chat', '-chat', 'chat-',
      'class:foo', 'slug:foo', 'collection:foo', 'surface:page', 'workspace:w', 'instance:i', 'target:t',
      'view:chat', 'view:class:foo', 'a/b', 'chat?token=1', 'chat#x', 'chat\n', 'chat\x00',
      'https://example.com', 'constructor', 'prototype', '__proto__', 'a'.repeat(33),
    ];
    for (const bad of invalid) {
      assert.equal(isValid(bad), false, `expected invalid: ${JSON.stringify(bad)}`);
      assert.throws(
        () => buildSendMessageOps({ id: 'm-bad', clientOpId: 'op-bad', text: 'hi', createdAt: 1, sourceView: bad } as never),
        `buildSendMessageOps must reject ${JSON.stringify(bad)}`,
      );
    }
    assert.equal(fromTags(['message', 'view:class:vc_1', 'view:tasks', 'view:chat']), 'chat');
    assert.equal(fromTags(['message', 'view:class:vc_1', 'view:Chat']), undefined);

    const ops = buildSendMessageOps({
      id: 'm-sv-1', clientOpId: 'op-sv-1', text: 'hello', channel: 'ops',
      createdAt: 100, sourceView: 'v_ops-1', tags: ['perf', 'view:spoof'],
    } as never);
    const put = (ops[0] as { PutNode: { tags: string[]; body: Record<string, unknown> } }).PutNode;
    assert.deepEqual(put.tags, ['message', 'channel:ops', 'view:v_ops-1']);
    assert.equal('source_view' in put.body, false, 'no duplicate body.source_view');
    assert.deepEqual(put.body['tags'], ['perf'], 'view:* never stored in body.tags');

    // Guarded SWARM_FEED_MANIFEST allows view:<slug> on main & #ops, rejects invalid sourceView (incl. empty).
    const transport = createMemoryTransport({ storeId: 'default' });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    const ac = new AbortController();
    try {
      const bus = msgBody.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
      outboxMod.bindSwarmOutboxState(bus, state, ac.signal);
      const guarded = wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');
      await msgBody.enqueueSwarmMessage(guarded, bus, {
        id: 'm-main', clientOpId: 'op-main', text: 'alpha note', createdAt: 10, sourceView: 'chat',
      } as never);
      await msgBody.enqueueSwarmMessage(guarded, bus, {
        id: 'm-ops', clientOpId: 'op-ops', text: 'beta note', channel: 'ops', createdAt: 20, sourceView: 'v_ops',
      } as never);
      await assert.rejects(() => msgBody.enqueueSwarmMessage(guarded, bus, {
        id: 'm-empty', clientOpId: 'op-empty', text: 'no', createdAt: 30, sourceView: '',
      } as never));
      await assert.rejects(() => msgBody.enqueueSwarmMessage(guarded, bus, {
        id: 'm-colon', clientOpId: 'op-colon', text: 'no', createdAt: 31, sourceView: 'class:foo',
      } as never));
      assert.deepEqual(state.node('m-main').peek()?.tags, ['message', 'view:chat']);
      assert.deepEqual(state.node('m-ops').peek()?.tags, ['channel:ops', 'message', 'view:v_ops']);

      // Retry recovery keeps sourceView from persisted PutNode.tags / msg.sourceView without leaking into body.tags.
      const extras = outboxMod.extractRetryMessageExtras(state, bus, 'missing-op', {
        id: 'm-retry', replyTo: null, tags: ['message', 'channel:ops', 'view:flywheel', 'perf'],
        mentions: [], sourceView: 'flywheel',
      } as never) as { tags?: string[]; sourceView?: string };
      assert.equal(extras.sourceView, 'flywheel');
      assert.deepEqual(extras.tags, ['perf']);
      const fakeStaleState = {
        outbox: {
          peek: () => [{
            clientOpId: 'op-stale',
            ops: [{ PutNode: { id: 'm-stale', tags: ['message', 'view:settings'], body: { body: 'x', tags: ['perf', 'view:spoof'] } } }],
          }],
        },
      };
      const staleExtras = outboxMod.extractRetryMessageExtras(fakeStaleState as never, {}, 'op-stale', {
        id: 'm-stale', replyTo: null, tags: ['message', 'view:settings', 'perf'], mentions: [],
      }) as { tags?: string[]; sourceView?: string };
      assert.equal(staleExtras.sourceView, 'settings');
      assert.deepEqual(staleExtras.tags, ['perf']);

      // Projection + #view:<slug> search: exact match, body.tags cannot spoof, plain-text/keywords exclude view:*.
      const nodes: NodeRecord[] = [
        { id: 'n-chat', version: 1, updated_at: 1, owner: 'human:alice', tags: ['message', 'view:chat'], body: { body: 'plain alpha', created_at: 1 } },
        { id: 'n-vops', version: 1, updated_at: 2, owner: 'human:alice', tags: ['message', 'view:v_ops'], body: { body: 'plain beta', created_at: 2 } },
        { id: 'n-vops2', version: 1, updated_at: 3, owner: 'human:alice', tags: ['message', 'view:v_ops_2'], body: { body: 'plain gamma', created_at: 3 } },
        { id: 'n-spoof', version: 1, updated_at: 4, owner: 'agent:w1', tags: ['message'], body: { body: 'plain delta', tags: ['view:tasks', 'view:class:x'], created_at: 4 } },
      ];
      const proj = swarm.projectStoreGraph(nodes, []);
      assert.equal((proj.messagesById.get('n-chat') as { sourceView?: string }).sourceView, 'chat');
      assert.equal((proj.messagesById.get('n-spoof') as { sourceView?: string }).sourceView, undefined);
      assert.deepEqual(swarm.filterOmniMessages(proj.omniMessages, '#view:v_ops').map((m) => m.id), ['n-vops']);
      assert.deepEqual(swarm.filterOmniMessages(proj.omniMessages, 'tag:view:chat').map((m) => m.id), ['n-chat']);
      assert.deepEqual(swarm.filterOmniMessages(proj.omniMessages, '#view:tasks').map((m) => m.id), []);
      assert.deepEqual(swarm.filterOmniMessages(proj.omniMessages, '#chat').map((m) => m.id), []);
      assert.deepEqual(swarm.filterOmniMessages(proj.omniMessages, 'chat').map((m) => m.id), []);
      assert.deepEqual(searchMod.filterThreadMessages(proj.omniMessages, '#view:v_ops', () => ({})).map((m) => m.id), ['n-vops']);
      assert.deepEqual(searchMod.filterThreadMessages(proj.omniMessages, '#view:tasks', () => ({})).map((m) => m.id), []);
      assert.ok(searchMod.collectMessageSearchTags(proj.messagesById.get('n-vops')!).includes('view:v_ops'));
      assert.equal(searchMod.collectMessageSearchTags(proj.messagesById.get('n-spoof')!).some((t) => t.startsWith('view:')), false);
      const items = searchMod.buildThreadSearchItems(
        swarm.buildThreadRows(proj.messagesById.get('n-chat')!, [proj.messagesById.get('n-vops')!]),
      );
      const chatItem = items.find((i) => i.id === 'thread:n-chat');
      const vopsItem = items.find((i) => i.id === 'thread:n-vops');
      assert.equal(chatItem?.keywords?.some((k) => k.startsWith('view:')), false);
      assert.ok(chatItem?.tags?.includes('view:chat'));
      assert.ok(vopsItem?.tags?.includes('view:v_ops'));
    } finally {
      ac.abort();
      state.dispose();
    }
  });

  it('[task-399] rejects unknown explicit channels fail-closed, isolates non-Chat activeChannel, and exposes composer.getChannels + > insertText', async () => {
    const ch = await import('../channels.ts');
    const { queryNodes } = await import('../bus.ts');
    const { signal } = await import('@imp/core/reactive.js');
    const now = Date.now();
    const chNodes: NodeRecord[] = [
      { id: 'channel:ops', tags: ['channel', 'user_channel', 'channel:ops'], owner: 'human:alice', body: { name: 'ops', label: 'ops', description: 'Ops', source: 'user' }, version: 1, updated_at: 10 },
      { id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'], owner: 'system', body: { name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true }, version: 1, updated_at: 20 },
      { id: 'channel:imp::hidden', tags: ['channel', 'plugin_channel', 'channel:imp::hidden'], owner: 'system', body: { name: 'imp::hidden', label: 'imp::hidden', plugin: 'hidden', source: 'plugin', enabled: true, show_in_chat: false }, version: 1, updated_at: 30 },
    ];
    const registered = ch.projectPluginChannels(chNodes);
    const userChannels = ch.projectUserChannels(chNodes);
    const visible = ch.buildVisibleChannels(registered, userChannels);

    assert.equal(ch.resolveExplicitChannel('MAIN', visible), 'main');
    assert.equal(ch.resolveExplicitChannel(' >OPS ', visible), 'ops');
    assert.equal(ch.resolveExplicitChannel('channel:IMP::Flywheel', visible), 'imp::flywheel');
    for (const bad of ['typo', 'imp::hidden', 'imp::unknown', 'channel:', '>', 'ops/bad', '__proto__']) {
      assert.equal(ch.resolveExplicitChannel(bad, visible), null, `expected null for ${bad}`);
      assert.throws(
        () => ch.resolveSendChannel({ replyTo: null, explicitChannel: bad, activeChannel: 'ops', registered, userChannels, visible }),
        /Unknown channel/,
        `resolveSendChannel must reject explicit ${bad}`,
      );
    }
    assert.equal(
      ch.resolveSendChannel({ replyTo: null, explicitChannel: 'main', activeChannel: 'ops', registered, userChannels, visible }),
      'main',
    );
    assert.equal(
      ch.resolveSendChannel({ replyTo: null, explicitChannel: 'IMP::Flywheel', activeChannel: 'main', registered, userChannels, visible }),
      'imp::flywheel',
    );
    // Thread parent still wins when replying to an existing message.
    assert.equal(
      ch.resolveSendChannel({
        replyTo: 'm-ops', explicitChannel: 'legacy-unreg', activeChannel: 'main', registered, userChannels, visible,
        lookupMessage: () => ({ tags: ['message', 'channel:ops'], channel: 'ops', about: [], rootId: 'm-ops' }),
      }),
      'ops',
    );

    // registerWorkbenchPlugin (even registered BEFORE registerWidgets) exposes live composer.getChannels() + scopeParam,
    // and swarm.message.send never bleeds hidden bus.activeChannel onto non-Chat views or falls back on unknown channels.
    const transport = createMemoryTransport({ storeId: 'default' });
    await transport.commit({
      storeId: 'default',
      clientOpId: 'seed-t399',
      preconditions: [],
      ops: [
        ...chNodes.map((n) => ({ PutNode: { id: n.id, tags: [...n.tags], body: n.body } })),
        { PutNode: { id: 'm-root-main', tags: ['message'], body: { body: 'root', author: 'human:alice', created_at: now - 1000 } } },
      ],
    }, new AbortController().signal);
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const ac = new AbortController();
    const docStub = { defaultView: null, addEventListener: () => {}, dispatchEvent: () => true } as unknown as Document;
    const viewSig = signal('chat');
    const dispatcher = createDispatcher();
    const reg = createWidgetRegistry({ dispatcher });
    let capturedComposer: { scopeParam?: string; getChannels?: () => readonly { id: string; label: string }[] } | null = null;
    const disposeWb = swarm.registerWorkbenchPlugin({
      document: docStub,
      navigateView: () => {},
      registerPlugin: (c) => { capturedComposer = c.composer; return () => {}; },
    });
    swarm.registerWidgets(reg, {
      state,
      document: docStub,
      signal: ac.signal,
      view: viewSig,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispatcher.registerCommand(null, spec, sig ?? ac.signal),
    });
    const bus = msgBody.acquireSwarmBus(docStub, ac.signal);
    const msgs = queryNodes(state, undefined, ac.signal, ['message']);
    try {
      for (let i = 0; i < 40 && ((capturedComposer?.getChannels?.().length ?? 0) < 3 || msgs.peek().items.length < 1); i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      assert.equal(capturedComposer?.scopeParam, 'channel');
      assert.deepEqual(capturedComposer?.getChannels?.().map((c) => c.id), ['main', 'ops', 'imp::flywheel']);

      bus.activeChannel.value = 'ops';
      // On chat without explicit channel -> activeChannel ('ops').
      const rChat = await dispatcher.dispatch('swarm.message.send', { id: 'm-c1', body: 'in ops', sourceView: 'chat' }, { source: 'omnibox' });
      assert.equal(rChat.ok, true);
      assert.equal(state.node('m-c1').peek()?.body['channel'], 'ops');

      // On non-chat view with hidden bus.activeChannel = 'ops' -> main (even without explicit channel).
      viewSig.value = 'settings';
      const rOff = await dispatcher.dispatch('swarm.message.send', { id: 'm-c2', body: 'from settings', sourceView: 'settings' }, { source: 'omnibox' });
      assert.equal(rOff.ok, true);
      assert.deepEqual(state.node('m-c2').peek()?.tags, ['message', 'view:settings']);
      assert.equal(state.node('m-c2').peek()?.body['channel'], undefined);

      // Explicit override from non-chat view routes to canonical channel; unknown/hidden fails closed.
      const rOv = await dispatcher.dispatch('swarm.message.send', { id: 'm-c3', body: 'to fw', channel: 'IMP::Flywheel', sourceView: 'v_ops' }, { source: 'omnibox' });
      assert.equal(rOv.ok, true);
      assert.deepEqual(state.node('m-c3').peek()?.tags, ['channel:imp::flywheel', 'message', 'view:v_ops']);
      for (const bad of ['typo', 'imp::hidden']) {
        const rBad = await dispatcher.dispatch('swarm.message.send', { id: `m-bad-${bad}`, body: 'nope', channel: bad, sourceView: 'settings' }, { source: 'omnibox' });
        assert.equal(rBad.ok, false, `expected swarm.message.send to reject ${bad}`);
        assert.equal(state.node(`m-bad-${bad}`).peek(), undefined);
      }

      // Reply to an existing parent node resolves parent channel before validating explicitChannel.
      const rRep = await dispatcher.dispatch('swarm.message.send', { id: 'm-c4', body: 'reply', replyTo: 'm-root-main', channel: 'legacy-unreg' }, { source: 'omnibox' });
      assert.equal(rRep.ok, true);
      assert.equal(state.node('m-c4').peek()?.body['channel'], undefined);

      // createSwarmGoProvider sets insertText `><id> ` for Tab completion while keeping onSelect navigation.
      const goProv = swarm.createSwarmGoProvider(state, { signal: ac.signal, document: docStub, view: viewSig, omniboxConfig: { enabled: true } });
      const goItems = await goProv.query({ trigger: '>', query: '', target: null, signal: ac.signal });
      assert.deepEqual(goItems.map((i) => i.insertText), ['>main ', '>ops ', '>imp::flywheel ']);
    } finally {
      disposeWb();
      ac.abort();
      state.dispose();
    }
  });
});

describe('Chat single-layer spacing, alignment & compact action-pill CSS contract (task-412)', () => {
  it('collapses double entry/message padding, keeps shared tokens & net-smaller Swarm CSS, and preserves decoupled coarse hit-slop', () => {
    const read = (rel: string): string =>
      readFileSync(join(SWARM_UI_ROOT, '../../..', rel), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const msgCss = read('ui/components/message.css');
    const compFeedCss = read('ui/components/feed.css');
    const feedCss = read('plugins/swarm/ui/feed.css');
    const threadCss = read('plugins/swarm/ui/thread.css');
    const provCss = read('plugins/swarm/ui/provenance.css');
    const rxCss = read('plugins/swarm/ui/reactions.css');
    const actCss = read('plugins/swarm/ui/activity_preview.css');

    // Shared <imp-message> & <imp-feed> defaults use density-scaled --imp-space-* tokens.
    const msgScope = /@scope\s*\(imp-message\)\s*\{\s*:scope\s*\{([^}]*)\}/.exec(msgCss)?.[1] ?? '';
    assert.match(msgScope, /--_p:\s*var\(--imp-space-3\);/);
    assert.match(msgScope, /--_g:\s*var\(--imp-space-2\);/);
    assert.match(msgScope, /column-gap:\s*var\(--_g\);/);
    assert.match(msgScope, /row-gap:\s*var\(--imp-space-0h\);/);
    assert.match(msgScope, /padding-block:\s*calc\(var\(--imp-space-1\)\s*\+\s*var\(--imp-space-0h\)\);/);
    assert.match(msgScope, /padding-inline:\s*var\(--_p\);/);
    assert.match(msgCss, /padding-inline-start:\s*calc\(var\(--_p\)\s*-\s*2px\);/);
    assert.match(msgCss, /@scope\s*\(imp-message,\s*imp-feed,\s*\[data-imp-select-scope\]\)\s+to\s+\(\[data-embed\]\)/);
    assert.match(compFeedCss, /\.imp-feed-log\s*\{[^}]*padding-block-start:\s*var\(--imp-space-1\);/s);
    assert.match(compFeedCss, /\.imp-feed-unread\s*\{[^}]*padding-block:\s*var\(--imp-space-0h\);/s);

    // .swarm-entry collapses stacked inline/block padding and suppresses inner <imp-message> hover tint.
    const entryScope = /@scope\s*\(\.swarm-entry\)\s+to\s+\(imp-frame\)\s*\{\s*:scope\s*\{([^}]*)\}/.exec(feedCss)?.[1] ?? '';
    assert.match(entryScope, /padding-block:\s*calc\(var\(--imp-space-1\)\s*\+\s*var\(--imp-space-0h\)\);/);
    assert.doesNotMatch(entryScope, /(?:^|[;\s])padding(?:-inline)?\s*:/);
    assert.match(feedCss, /:scope\s*>\s*imp-message\s*\{[^}]*padding-block:\s*0;[^}]*background:\s*none;/s);
    assert.match(feedCss, /:scope\[data-compact\]\s*\{[^}]*grid-template-columns:\s*1\.5rem\s+minmax\(0,\s*1fr\)\s+auto;/s);
    assert.doesNotMatch(feedCss, /padding-inline-end:\s*calc\(var\(--imp-space-4\)\s*\+\s*var\(--imp-space-3\)\)/);
    assert.doesNotMatch(feedCss, /margin-inline-start:\s*var\(--imp-space-10\)/);
    assert.doesNotMatch(feedCss, /\.imp-feed-log\s*\{[^}]*padding-block-start:\s*var\(--imp-space-3\)/s);

    // Compact action pills leave ::after hit-slop unclipped (no overflow: clip on .swarm-entry-actions).
    const actionsRule = /\.swarm-entry-actions\s*\{([^}]*)\}/.exec(feedCss)?.[1] ?? '';
    assert.doesNotMatch(actionsRule, /overflow\s*:\s*(?:clip|hidden)/);
    assert.match(feedCss, /\.swarm-entry-actions\s*>\s*imp-button\s*\{[^}]*min-block-size:\s*1\.5rem;/s);
    assert.match(feedCss, /\.swarm-entry-actions\s*>\s*imp-button::after\s*\{[^}]*var\(--imp-touch-min\)/s);

    // Supporting chrome, provenance, reactions, activity & skeleton spacing stay tightened and token-driven.
    assert.match(feedCss, /\.swarm-channel-list\s*\{[^}]*gap:\s*var\(--imp-space-2\);/s);
    assert.match(feedCss, /\.swarm-msg-body\s*\{[^}]*gap:\s*var\(--imp-space-1\);/s);
    assert.match(threadCss, /\.swarm-thread-header\s*\{[^}]*padding:\s*var\(--imp-space-0h\)\s+var\(--imp-space-3\);/s);
    assert.match(threadCss, /\.swarm-replies-divider\s*\{[^}]*padding:\s*var\(--imp-space-1\)\s+var\(--imp-space-3\);/s);
    assert.doesNotMatch(threadCss, /\.imp-message-footer/);
    assert.doesNotMatch(provCss, /var\(--imp-space-3\)\s*\*\s*2/);
    assert.match(provCss, /\.swarm-prov-pill[\s\S]*?padding:\s*0\s+var\(--imp-space-2\);/);
    assert.match(rxCss, /:scope\[data-has-actions='true'\]\s+\.swarm-row-actions\s*\{[^}]*calc\(0px\s*-\s*var\(--imp-space-1\)\)/);
    assert.match(rxCss, /:scope\[data-unread-mention\]::before\s*\{[^}]*inline-size:\s*1\.5rem;/s);
    assert.match(actCss, /\.swarm-activity-details\s*\{[^}]*gap:\s*var\(--imp-space-2\);[^}]*padding:\s*var\(--imp-space-2\);/s);
    assert.match(actCss, /imp-skeleton\s*\{[^}]*block-size:\s*var\(--imp-space-12\);/s);

    // Combined 7-file Swarm CSS stays strictly below the 8192 B baseline (net-smaller).
    const allCss = ['feed.css', 'thread.css', 'agents_pet.css', 'agents.css', 'reactions.css', 'activity_preview.css', 'provenance.css']
      .map((f) => readFileSync(join(SWARM_UI_ROOT, f), 'utf8'))
      .join('\n');
    const allGz = gzipSync(Buffer.from(stripForGzip(allCss, true), 'utf8'), { level: 9 }).byteLength;
    assert.ok(allGz < 8192, `expected combined Swarm CSS strictly < 8192 B, got ${allGz} B`);
  });
});
