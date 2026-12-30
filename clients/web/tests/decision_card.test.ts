// Unit & contract tests for shared lazy @imp/components/decision_card (ui/components/decision_card.{ts,css}).
// Verifies DOM-less Node import safety, setDecisionLine round-trips & lineSig no-op stability,
// renderDecisionPacket deduplication (exact recommendation matching, stacked/inline layouts,
// formatText & rich-text renderValue hooks, zero I/O), EXTRA_UI_{JS,CSS} laziness, CEM/llms.txt
// parity, and CSS contract (no mobile display:none hiding, logical properties, forced-colors).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';
import type {
  AnsweredDecisionData,
  CanonicalDecisionData,
  DecisionActionSpec,
  DecisionMenuLike,
} from '../components/decision_card.ts';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const cand = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const {
  IMP_DECISION_CARD_TAG,
  ImpDecisionCard,
  PROTECTED_ROOT_APPROVALS_NODE_ID,
  buildAnsweredPingAction,
  buildCanonicalDecisionAction,
  buildCanonicalDecisionRespondCommit,
  buildDecisionSnoozePresets,
  defineDecisionCard,
  deriveDecisionDiscussionThreadId,
  formatDecisionDiscussionSeed,
  isCanonicalDecision,
  isDuplicateDecisionText,
  normalizeDecisionText,
  parseCanonicalDecisionRespondPath,
  projectCanonicalDecisionNode,
  projectLegacyDecisionNode,
  renderAnsweredDecisionStrip,
  renderCanonicalDecisionCard,
  renderDecisionPacket,
  resolveDecisionActionIcon,
  sanitizeDecisionEvidenceUrl,
  setDecisionLine,
  syncCanonicalDecisionHost,
  toggleDecisionSnoozeMenu,
} = await import('../components/decision_card.ts');

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..', '..');

interface FakeNode {
  readonly nodeType: number;
  nodeValue: string | null;
  textContent: string;
}

class FakeText implements FakeNode {
  readonly nodeType = 3;
  nodeValue: string;
  constructor(v: string) { this.nodeValue = v; }
  get textContent(): string { return this.nodeValue; }
  set textContent(v: string) { this.nodeValue = v; }
}

interface FakeDocState {
  activeElement: FakeEl | null;
  body: FakeEl | null;
  documentElement: FakeEl | null;
}

class FakeEl implements FakeNode {
  readonly nodeType = 1;
  nodeValue: string | null = null;
  readonly tagName: string;
  className = '';
  hidden = false;
  inert = false;
  title = '';
  id = '';
  type = '';
  value = '';
  placeholder = '';
  open = false;
  disabled = false;
  name = '';
  size = '';
  focused = 0;
  lastFocusOpts: FocusOptions | undefined = undefined;
  blurred = 0;
  disconnected = false;
  parentElement: FakeEl | null = null;
  ownerDoc: FakeDocState | null = null;
  dataset: Record<string, string> = {};
  childNodes: FakeNode[] = [];
  attrs = new Map<string, string>();
  listeners = new Map<string, Array<(ev: unknown) => void>>();
  constructor(tag: string, ownerDoc: FakeDocState | null = null) {
    this.tagName = tag.toUpperCase();
    this.ownerDoc = ownerDoc;
  }
  get ownerDocument(): FakeDocState | null { return this.ownerDoc; }
  get isConnected(): boolean {
    let cur: FakeEl | null = this;
    while (cur) {
      if (cur.disconnected) return false;
      cur = cur.parentElement;
    }
    return true;
  }
  get firstChild(): FakeNode | null { return this.childNodes[0] ?? null; }
  get children(): FakeEl[] { return this.childNodes.filter((n): n is FakeEl => n instanceof FakeEl); }
  get textContent(): string { return this.childNodes.map((n) => n.textContent).join(''); }
  set textContent(v: string) { this.childNodes = v ? [new FakeText(v)] : []; }
  append(...nodes: Array<FakeNode | string>): void {
    for (const n of nodes) {
      if (n instanceof FakeEl) n.parentElement = this;
      this.childNodes.push(typeof n === 'string' ? new FakeText(n) : n);
    }
  }
  appendChild<T extends FakeNode>(node: T): T {
    if (node instanceof FakeEl) node.parentElement = this;
    this.childNodes.push(node);
    return node;
  }
  replaceChildren(...nodes: Array<FakeNode | string>): void {
    for (const old of this.childNodes) {
      if (old instanceof FakeEl && old.parentElement === this) old.parentElement = null;
    }
    this.childNodes = nodes.map((n) => {
      if (n instanceof FakeEl) n.parentElement = this;
      return typeof n === 'string' ? new FakeText(n) : n;
    });
  }
  remove(): void {
    this.disconnected = true;
    if (this.parentElement) {
      this.parentElement.childNodes = this.parentElement.childNodes.filter((c) => c !== this);
      this.parentElement = null;
    }
    if (this.ownerDoc?.activeElement === this) this.ownerDoc.activeElement = this.ownerDoc.body;
  }
  contains(other: unknown): boolean {
    let cur: FakeEl | null = other instanceof FakeEl ? other : null;
    while (cur) { if (cur === this) return true; cur = cur.parentElement; }
    return false;
  }
  querySelector(sel: string): FakeEl | null {
    const up = sel.toUpperCase();
    return this.findAll((e) => e.tagName === up)[0] ?? null;
  }
  addEventListener(type: string, fn: (ev: unknown) => void): void {
    const arr = this.listeners.get(type) ?? [];
    arr.push(fn);
    this.listeners.set(type, arr);
  }
  dispatch(type: string, ev: unknown = {}): void {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
  }
  dispatchEvent(ev: { readonly type: string }): boolean {
    this.dispatch(ev.type, ev);
    return true;
  }
  focus(opts?: FocusOptions): void {
    if (this.disabled) return;
    this.focused += 1;
    this.lastFocusOpts = opts;
    if (this.ownerDoc) this.ownerDoc.activeElement = this;
  }
  blur(): void {
    this.blurred += 1;
    if (this.ownerDoc?.activeElement === this) this.ownerDoc.activeElement = this.ownerDoc.body;
  }
  setSelectionRange(): void {}
  findAll(pred: (el: FakeEl) => boolean): FakeEl[] {
    const out: FakeEl[] = [];
    const walk = (n: FakeEl): void => {
      for (const c of n.children) {
        if (pred(c)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  findPart(part: string): FakeEl | undefined { return this.findAll((e) => e.dataset['part'] === part)[0]; }
  findAction(action: string): FakeEl | undefined { return this.findAll((e) => e.dataset['action'] === action)[0]; }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
    if (k === 'title') this.title = v;
    if (k === 'disabled') {
      this.disabled = true;
      if (this.ownerDoc?.activeElement === this) this.ownerDoc.activeElement = this.ownerDoc.body;
    }
    if (k === 'hidden') this.hidden = true;
    if (k === 'inert') this.inert = true;
  }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k === 'title') this.title = '';
    if (k === 'disabled') this.disabled = false;
    if (k === 'hidden') this.hidden = false;
    if (k === 'inert') this.inert = false;
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const on = force === undefined ? !this.attrs.has(k) : force;
    if (on) this.setAttribute(k, ''); else this.removeAttribute(k);
    return on;
  }
}

function makeFakeDoc(): Document {
  const state: FakeDocState = { activeElement: null, body: null, documentElement: null };
  const docEl = new FakeEl('html', state);
  const body = new FakeEl('body', state);
  docEl.appendChild(body);
  state.documentElement = docEl;
  state.body = body;
  state.activeElement = body;
  return {
    get activeElement() { return state.activeElement; },
    get body() { return state.body; },
    get documentElement() { return state.documentElement; },
    createElement: (tag: string) => new FakeEl(tag, state) as unknown as HTMLElement,
    createTextNode: (v: string) => new FakeText(v) as unknown as Text,
  } as unknown as Document;
}

describe('@imp/components/decision_card pure helpers & DOM contract', () => {
  it('imports safely in DOM-less Node and exposes <imp-decision-card> custom element', () => {
    assert.equal(IMP_DECISION_CARD_TAG, 'imp-decision-card');
    assert.equal(typeof ImpDecisionCard, 'function');
    assert.equal(defineDecisionCard(), ImpDecisionCard);
    assert.deepEqual([...ImpDecisionCard.observedAttributes], ['kind', 'selected']);
  });

  it('setDecisionLine handles empty hiding, lineSig no-op DOM stability, formatText, and label round-trips', () => {
    const doc = makeFakeDoc();
    const el = doc.createElement('span') as unknown as FakeEl;
    el.dataset['part'] = 'card-fix';

    // Labeled render sets .imp-decision-card-key + space + .imp-decision-card-text + title + lineSig.
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Fix:', 'Apply fix X'), true);
    assert.equal(el.hidden, false);
    assert.equal(el.title, 'Apply fix X');
    assert.equal(el.dataset['part'], 'card-fix', 'preserves existing data-part');
    assert.equal(el.children.length, 2);
    const span0 = el.children[0]!;
    const val0 = el.children[1]!;
    assert.equal(span0.className, 'imp-decision-card-key');
    assert.equal(span0.textContent, 'Fix:');
    assert.equal(val0.className, 'imp-decision-card-text');
    assert.equal(val0.textContent, 'Apply fix X');
    assert.equal(el.childNodes[1]?.nodeType, 3, 'whitespace separator stays a text node for inline + grid parity');
    assert.equal(el.childNodes[1]?.nodeValue, ' ');
    assert.equal(el.textContent, 'Fix: Apply fix X');
    assert.ok(el.dataset['lineSig']);

    // Identical consecutive call is a strict DOM no-op (reuses exact key and text spans).
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Fix:', 'Apply fix X'), true);
    assert.equal(el.children[0], span0, 'identical consecutive setDecisionLine must keep key span untouched');
    assert.equal(el.children[1], val0, 'identical consecutive setDecisionLine must keep text span untouched');

    // Round-trip A: labeled -> empty -> labeled restores prefix cleanly without stale lineSig.
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Fix:', '   '), false);
    assert.equal(el.hidden, true);
    assert.equal(el.title, '');
    assert.equal(el.dataset['lineSig'], undefined);
    assert.equal(el.childNodes.length, 0);

    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Fix:', 'Apply fix X'), true);
    assert.equal(el.hidden, false);
    assert.equal(el.children[0]?.textContent, 'Fix:');
    assert.equal(el.textContent, 'Fix: Apply fix X');

    // Round-trip B: labeled -> unlabeled (null) -> labeled (matches Flywheel attention-row contract).
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Why:', 'Shared reason'), true);
    assert.equal(el.children[0]?.textContent, 'Why:');
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, null, 'Shared reason'), true);
    assert.equal(el.children.length, 0, 'unlabeled mode removes label span');
    assert.equal(el.textContent, 'Shared reason');
    assert.equal(el.dataset['lineSig'], undefined, 'unlabeled mode clears dataset.lineSig');
    const txt0 = el.firstChild;
    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, null, 'Shared reason'), true);
    assert.equal(el.firstChild, txt0, 'unlabeled no-op preserves text node');

    assert.equal(setDecisionLine(doc, el as unknown as HTMLElement, 'Why:', 'Shared reason'), true);
    assert.equal(el.children[0]?.textContent, 'Why:');
    assert.equal(el.textContent, 'Why: Shared reason');

    // Custom formatText & labelClass hooks (Flywheel escapeFwTriageText compatibility).
    const esc = (s: string): string => s.replace(/[\x00-\x1f]/g, ' ').trim();
    assert.equal(
      setDecisionLine(doc, el as unknown as HTMLElement, 'Trade-off:', '  Adds\t1.2s  ', {
        formatText: esc,
        labelClass: 'fw-att-k',
      }),
      true,
    );
    assert.equal(el.children[0]?.className, 'fw-att-k');
    assert.equal(el.textContent, 'Trade-off: Adds 1.2s');
    // formatText returning blank hides the line cleanly.
    assert.equal(
      setDecisionLine(doc, el as unknown as HTMLElement, 'Why:', 'bad', { formatText: () => '   ' }),
      false,
    );
    assert.equal(el.hidden, true);
  });

  it('renderDecisionPacket deduplicates cleanly with exact recommendation comparison and supports stacked rich-text hooks', () => {
    const doc = makeFakeDoc();
    assert.equal(normalizeDecisionText('  Option   B '), 'option b');
    assert.equal(isDuplicateDecisionText('>ch', 'Pick >ch or #ch?', false), true);
    assert.equal(isDuplicateDecisionText('>ch', 'Pick >ch or #ch?', true), false);
    assert.equal(isDuplicateDecisionText('>ch', '  >CH ', true), true);

    // Inline packet (Brief detail): keeps short recommendation ">ch" even when question mentions ">ch",
    // drops exact duplicate recommendation, and omits blank/duplicate rows.
    const host = doc.createElement('div') as unknown as FakeEl;
    host.className = 'imp-decision-card-packet';
    renderDecisionPacket(
      doc,
      {
        title: 'Choose channel syntax',
        why: 'Unblocks 2 queued UI slices.',
        question: 'Pick >ch or #ch?',
        recommendation: '>ch',
        downsides: 'Breaks muscle memory for # users.',
      },
      { host: host as unknown as HTMLElement },
    );
    assert.equal(host.hidden, false);
    assert.deepEqual(
      host.children.map((c) => [c.dataset['part'], c.textContent, c.dataset['emphasis'] ?? '']),
      [
        ['packet-why', 'Why: Unblocks 2 queued UI slices.', ''],
        ['packet-question', 'Decide: Pick >ch or #ch?', 'primary'],
        ['packet-recommendation', 'Recommended: >ch', ''],
        ['packet-tradeoff', 'Trade-off: Breaks muscle memory for # users.', ''],
      ],
    );

    // Exact duplicate recommendation is dropped; empty packet hides host.
    renderDecisionPacket(
      doc,
      {
        why: 'Option B',
        question: 'Option B',
        recommendation: 'option b',
      },
      { host: host as unknown as HTMLElement },
    );
    assert.deepEqual(
      host.children.map((c) => c.textContent),
      ['Why: Option B'],
    );
    renderDecisionPacket(doc, { why: '   ', question: '' }, { host: host as unknown as HTMLElement });
    assert.equal(host.hidden, true);
    assert.equal(host.children.length, 0);

    // Stacked packet with caller-provided rich-text renderValue hook (Tasks renderTaskDecisionPacket fit).
    const mounted: Array<{ slot: string; text: string }> = [];
    const stacked = renderDecisionPacket(
      doc,
      {
        why: 'Needs owner sign-off',
        question: 'Approve Option A or Option B?',
        recommendation: 'Option B',
      },
      {
        embedded: true,
        layout: 'stacked',
        labels: { why: 'Why blocked', question: 'Decision', recommendation: 'Recommendation' },
        renderValue: (slot, valEl, text) => {
          mounted.push({ slot, text });
          const strong = doc.createElement('strong');
          strong.textContent = text;
          valEl.append(strong);
        },
      },
    ) as unknown as FakeEl;
    assert.equal(stacked.dataset['embedded'], 'true');
    assert.equal(stacked.dataset['layout'], 'stacked');
    assert.deepEqual(mounted, [
      { slot: 'decision:why', text: 'Needs owner sign-off' },
      { slot: 'decision:question', text: 'Approve Option A or Option B?' },
      { slot: 'decision:rec', text: 'Option B' },
    ]);
    assert.equal(stacked.children.length, 3);
    assert.equal(stacked.children[0]!.children[0]!.textContent, 'Why blocked');
    assert.equal(stacked.children[1]!.children[1]!.dataset['emphasis'], 'primary');

    // plainText: true bypasses renderValue and writes plain textContent safely.
    let hookCalls = 0;
    const plain = renderDecisionPacket(
      doc,
      { why: 'Reason', question: '<script>alert(1)</script>' },
      {
        layout: 'stacked',
        plainText: true,
        renderValue: () => { hookCalls += 1; },
      },
    ) as unknown as FakeEl;
    assert.equal(hookCalls, 0);
    assert.equal(plain.children[1]!.children[1]!.textContent, '<script>alert(1)</script>');

    // Non-idempotent formatText runs once (not twice) on question and fix values.
    const formatted = renderDecisionPacket(
      doc,
      { why: 'a\\b', question: 'c\\d', fix: 'e\\f' },
      { formatText: (s) => s.replace(/\\/g, '\\\\') },
    ) as unknown as FakeEl;
    assert.deepEqual(
      formatted.children.map((c) => c.textContent),
      ['Why: a\\\\b', 'Decide: c\\\\d', 'Fix: e\\\\f'],
    );
  });
});

describe('@imp/components/decision_card asset laziness, budgets & CSS contract', () => {
  it('lives in EXTRA_UI_{JS,CSS}, keeps zero I/O, meets <= 12 KiB gz and <= 16 KiB llms.txt, and upholds CSS guards', () => {
    const tsSrc = readFileSync(join(UI_DIR, 'components', 'decision_card.ts'), 'utf8');
    const cssSrc = readFileSync(join(UI_DIR, 'components', 'decision_card.css'), 'utf8');
    const distJs = join(UI_DIR, 'components', 'dist', 'decision_card.js');
    assert.equal(existsSync(distJs), true, 'decision_card.js compiled');
    const jsGz = gzipSync(readFileSync(distJs), { level: 9 }).byteLength;
    const cssGz = gzipSync(Buffer.from(cssSrc, 'utf8'), { level: 9 }).byteLength;
    assert.ok(jsGz <= 12 * 1024, `decision_card.js gz ${jsGz} > 12 KiB`);
    assert.ok(cssGz <= 12 * 1024, `decision_card.css gz ${cssGz} > 12 KiB`);

    const commitSrc = readFileSync(join(UI_DIR, 'components', 'decision_commit.ts'), 'utf8');
    const commitDistJs = join(UI_DIR, 'components', 'dist', 'decision_commit.js');
    assert.equal(existsSync(commitDistJs), true, 'decision_commit.js compiled');
    assert.equal(existsSync(join(UI_DIR, 'components', 'decision_commit.css')), false, '0 paired CSS for decision_commit');
    const commitGz = gzipSync(readFileSync(commitDistJs), { level: 9 }).byteLength;
    assert.ok(commitGz > 0 && commitGz <= 12 * 1024, `decision_commit.js gz ${commitGz} > 12 KiB`);

    // Pure zero-I/O check (flywheel_render.ts purity compatibility).
    for (const src of [tsSrc, commitSrc]) {
      assert.doesNotMatch(src, /\b(?:fetch|EventSource|WebSocket|localStorage|sessionStorage)\b/);
      assert.doesNotMatch(src, /innerHTML|outerHTML|insertAdjacentHTML/);
      assert.doesNotMatch(src, /:\s*any\b|@ts-/);
    }

    // CSS contract: @layer components + @scope (imp-decision-card), logical properties, forced-colors,
    // no !important, no raw colors, and no mobile @media display:none hiding context lines.
    assert.match(cssSrc, /^@layer components \{/);
    assert.match(cssSrc, /@scope \(imp-decision-card\)/);
    assert.match(cssSrc, /@media \(forced-colors: active\)/);
    assert.match(cssSrc, /@media \(any-pointer: coarse\)/);
    assert.match(cssSrc, /@media \(forced-colors: none\)/);
    assert.match(cssSrc, /container-type:\s*inline-size/);
    assert.match(cssSrc, /@container \(max-inline-size:/);
    assert.match(cssSrc, /\.imp-decision-card-fields\b/);
    assert.match(cssSrc, /background-clip:\s*padding-box/);
    assert.match(cssSrc, /\.imp-decision-card-header\s*\{[^}]*gap:\s*var\(--imp-space-2\)/);
    assert.doesNotMatch(cssSrc, /!important|#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch)\s*\(/i);
    for (const m of cssSrc.matchAll(/@(?:media[^{]*max-width|container[^{]*max-inline-size)[^{]*\{/gi)) {
      let depth = 1;
      let i = m.index! + m[0].length;
      while (i < cssSrc.length && depth > 0) {
        if (cssSrc[i] === '{') depth++;
        else if (cssSrc[i] === '}') depth--;
        i++;
      }
      const mediaBody = cssSrc.slice(m.index! + m[0].length, i - 1);
      assert.doesNotMatch(mediaBody, /display\s*:\s*none/i, 'narrow @media/@container block must not hide decision-card lines');
    }

    // Narrow/coarse rules inside @scope (imp-decision-card) sit directly under @scope (not inside a style rule),
    // and :scope itself never sets overflow: hidden (keeps future swipe surfaces and focus rings unclipped).
    const scopeStart = cssSrc.indexOf('@scope (imp-decision-card)');
    assert.ok(scopeStart >= 0);
    const scopeOpen = cssSrc.indexOf('{', scopeStart);
    let sDepth = 1;
    let sEnd = scopeOpen + 1;
    while (sEnd < cssSrc.length && sDepth > 0) {
      if (cssSrc[sEnd] === '{') sDepth++;
      else if (cssSrc[sEnd] === '}') sDepth--;
      sEnd++;
    }
    const scopeBody = cssSrc.slice(scopeOpen + 1, sEnd - 1);
    assert.match(scopeBody, /\n    @media \(max-width: 768px\)\s*\{[\s\S]*?-webkit-line-clamp:\s*2/);
    assert.match(scopeBody, /\n    @container \(max-inline-size:[^)]+\)\s*\{[\s\S]*?-webkit-line-clamp:\s*2/);
    assert.doesNotMatch(scopeBody, /-webkit-line-clamp:\s*1\b/);
    assert.match(scopeBody, /\n    @media \(any-pointer: coarse\)\s*\{[\s\S]*?background-clip:\s*padding-box/);
    const hostRule = scopeBody.match(/:scope\s*\{([^}]*)\}/)?.[1] ?? '';
    assert.doesNotMatch(hostRule, /overflow\s*:\s*hidden/i);

    // Registered in EXTRA_UI_{JS,CSS} (zero cold / shell bundle impact) and CEM / llms.txt.
    const assetPack = readFileSync(join(UI_DIR, 'src', 'asset_pack.rs'), 'utf8');
    assert.match(assetPack, /EXTRA_UI_CSS[\s\S]*?"ui\/components\/decision_card\.css"/);
    assert.match(assetPack, /EXTRA_UI_JS[\s\S]*?"ui\/components\/decision_card\.js"/);

    const llms = readFileSync(join(UI_DIR, 'dist', 'llms.txt'), 'utf8');
    assert.ok(Buffer.byteLength(llms, 'utf8') <= 16 * 1024, 'llms.txt <= 16 KiB');
    assert.match(llms, /^- `<imp-decision-card>` \(`ui\/components\/decision_card\.js`\)/m);

    const embedded = readFileSync(join(UI_DIR, 'dist', 'embedded_assets.in'), 'utf8');
    assert.ok(embedded.includes('"ui/components/decision_card.js"'));
    assert.ok(embedded.includes('"ui/components/decision_card.css"'));

    // Gallery fixture present.
    assert.equal(existsSync(join(UI_DIR, 'gallery', 'fixtures', 'decision_card.fixture.ts')), true);

    // Brief adopts @imp/components/decision_card without polluting cold swarm index.js.
    const briefSrc = readFileSync(join(REPO_DIR, 'packages', 'swarm', 'ui', 'brief.ts'), 'utf8');
    const detailSrc = readFileSync(join(REPO_DIR, 'packages', 'swarm', 'ui', 'brief_detail.ts'), 'utf8');
    const swarmIdx = readFileSync(join(REPO_DIR, 'packages', 'swarm', 'ui', 'dist', 'index.js'), 'utf8');
    assert.match(briefSrc, /from '@imp\/components\/decision_card\.js'/);
    assert.match(detailSrc, /from '@imp\/components\/decision_card\.js'/);
    assert.doesNotMatch(swarmIdx, /decision_card/);
  });
});

describe('@imp/components/decision_card S3 canonical DecisionCard, Answered strip & Snooze', () => {
  const longOptA = 'Keep separate Brief and Flywheel decision queues with manual cross-sync';
  const longOptB = 'Collapse to one canonical Decision model across Brief, Inbox, and Tasks';

  const makeDecision = (over: Partial<CanonicalDecisionData> = {}): CanonicalDecisionData => ({
    decision_id: 'inb-dec-42',
    decision_status: 'open',
    headline: 'Choose how to unify the decision inbox',
    context: 'Two separate snooze stores currently let hidden items linger in Tasks and Inbox.',
    if_ignored: 'Queued UI slices stay blocked waiting on a single snooze contract.',
    evidence: [
      { kind: 'diff', label: 'PR #42 diff', url: '/?view=diff&id=42', snippet: '+120/-240' },
      { kind: 'log', label: 'Build log', url: 'https://example.com/logs/42' },
      { kind: 'link', label: 'Spec', url: 'http://example.com/spec' },
      { kind: 'error', label: 'Unsafe JS', url: 'javascript:alert(1)', snippet: 'E_SPLIT' },
      { kind: 'thread', label: 'Protocol-rel', url: '//evil.example/x' },
      { kind: 'toString' as never, label: 'Proto kind', url: 'data:text/html,hi' },
    ],
    technical_details: 'node=inb-dec-42\nfield=snoozed_until_ms',
    options: [
      {
        id: 'opt-a',
        label: longOptA,
        summary: 'Leaves both overlays in place.',
        tradeoff: 'Higher drift risk.',
        what_happens_next: 'Drops canonical migration permanently.',
        door: 'one_way',
      },
      {
        id: 'opt-b',
        label: longOptB,
        summary: 'Writes snoozed_until_ms directly on the subject node.',
        tradeoff: 'Retires per-viewer local overlay.',
        what_happens_next: 'Brief, Inbox, and Tasks share one snooze clock.',
        door: 'two_way',
      },
    ],
    recommended_option_id: 'opt-b',
    recommendation_rationale: 'Eliminates split-brain snooze state with one reversible field.',
    clarifications: [],
    ...over,
  });

  it('builds unified 1h / 4h / Tomorrow 9 AM / 1 week snooze presets and sanitizes evidence URLs', () => {
    for (const now of [
      new Date(2026, 11, 28, 10, 15, 0, 0).getTime(),
      new Date(2026, 11, 28, 23, 45, 0, 0).getTime(),
    ]) {
      const presets = buildDecisionSnoozePresets(now);
      assert.deepEqual(presets.map((p) => [p.id, p.label]), [
        ['1h', '1h'],
        ['4h', '4h'],
        ['tomorrow', 'Tomorrow 9 AM'],
        ['1w', '1 week'],
      ]);
      assert.equal(presets[0]!.untilMs, now + 3_600_000);
      assert.equal(presets[1]!.untilMs, now + 4 * 3_600_000);
      const tom = new Date(presets[2]!.untilMs);
      assert.equal(tom.getHours(), 9);
      assert.equal(tom.getMinutes(), 0);
      assert.ok(presets[2]!.untilMs > presets[1]!.untilMs);
      assert.equal(presets[3]!.untilMs, now + 168 * 3_600_000);
    }

    assert.deepEqual(sanitizeDecisionEvidenceUrl('https://example.com/a'), { href: 'https://example.com/a', external: true });
    assert.deepEqual(sanitizeDecisionEvidenceUrl('/?view=diff'), { href: '/?view=diff', external: false });
    assert.deepEqual(sanitizeDecisionEvidenceUrl('?q=1'), { href: '?q=1', external: false });
    assert.deepEqual(sanitizeDecisionEvidenceUrl('#sec'), { href: '#sec', external: false });
    for (const bad of ['', '   ', 'ht tp://example.com', 'https ://example.com', 'javascript:alert(1)', 'java\tscript:alert(1)', 'data:text/html,x', 'vbscript:x', '//evil.test', '/ /evil.test', '/\\evil.test', '/ \\evil.test']) {
      assert.equal(sanitizeDecisionEvidenceUrl(bad), null, `must reject ${JSON.stringify(bad)}`);
    }

    // Shared snooze menu toggles symmetrically and invokes selected preset.
    const doc = makeFakeDoc();
    const anchor = doc.createElement('button');
    const picked: Array<[number, string]> = [];
    const menu = {
      open: false,
      anchor: null as HTMLElement | null,
      placement: '',
      trigger: '',
      items: [] as readonly { id: string; label: string; onSelect: () => void }[],
      show(a: HTMLElement) { this.open = true; this.anchor = a; },
      hide() { this.open = false; },
    } as unknown as DecisionMenuLike;
    const t0 = new Date(2026, 11, 28, 12, 0, 0).getTime();
    toggleDecisionSnoozeMenu(menu, anchor, t0, (u, l) => picked.push([u, l]));
    assert.equal(menu.open, true);
    assert.equal(menu.items.length, 4);
    (menu.items[2] as { onSelect: () => void }).onSelect();
    assert.equal(menu.open, false);
    assert.equal(picked[0]?.[1], 'Tomorrow 9 AM');
    toggleDecisionSnoozeMenu(menu, anchor, t0, () => {});
    toggleDecisionSnoozeMenu(menu, anchor, t0, () => {});
    assert.equal(menu.open, false);

    assert.equal(resolveDecisionActionIcon('snooze-tomorrow', 'snooze'), 'hourglass');
    assert.equal(resolveDecisionActionIcon('action', 'primary', { id: 'nudge' }), 'send');
    assert.notEqual(resolveDecisionActionIcon('dismiss', 'dismiss'), 'eye-off');
  });

  it('renders full untruncated >40-char options, strict recommended_option_id, safe evidence, and Clarifying Q&A preserving options', async () => {
    const doc = makeFakeDoc();
    const host = doc.createElement('div') as unknown as FakeEl;
    const sent: DecisionActionSpec[] = [];
    let nextResult = true;
    let snoozed = 0;

    const render = (dec: CanonicalDecisionData) => syncCanonicalDecisionHost(
      doc,
      host as unknown as HTMLElement,
      dec,
      {
        requestedBy: 'lead',
        snoozeMenuId: 'snz-1',
        actions: [{ id: 'option:0', body: { expected_version: 7 } }],
        formatTime: () => '2m',
        onAction: async (spec) => { sent.push(spec); return nextResult; },
        onSnooze: () => { snoozed += 1; },
      },
    );

    assert.equal(render(makeDecision()), true);
    assert.equal(host.hidden, false);
    assert.equal(host.findPart('decision-headline')?.textContent, 'Choose how to unify the decision inbox');
    assert.match(host.findPart('decision-context')?.textContent ?? '', /Two separate snooze stores/);
    assert.match(host.textContent, /Queued UI slices stay blocked/);
    assert.doesNotMatch(host.textContent, /Accept default/);
    assert.doesNotMatch(host.textContent, /Hide from Brief/);
    assert.equal(host.findAction('dismiss'), undefined);

    // Evidence chips: safe links become <a> (external gets noopener), unsafe become <span>.
    const chips = host.findPart('decision-evidence')!.children;
    assert.equal(chips.length, 6);
    assert.equal(chips[0]!.tagName, 'A');
    assert.equal(chips[0]!.getAttribute('href'), '/?view=diff&id=42');
    assert.equal(chips[0]!.getAttribute('target'), null);
    assert.equal(chips[1]!.tagName, 'A');
    assert.equal(chips[1]!.getAttribute('rel'), 'noopener noreferrer');
    assert.equal(chips[3]!.tagName, 'SPAN');
    assert.equal(chips[3]!.getAttribute('href'), null);
    assert.equal(chips[4]!.tagName, 'SPAN');
    assert.equal(chips[5]!.tagName, 'SPAN');
    assert.equal(chips[5]!.children[0]!.textContent, 'Link');

    // Collapsible technical_details defaults closed and preserves open across re-render.
    const details = host.findAll((e) => e.tagName === 'DETAILS')[0]!;
    assert.equal(details.open, false);
    assert.match(details.textContent, /field=snoozed_until_ms/);
    details.open = true;
    details.dispatch('toggle');

    // Options: >40 chars untruncated, 1-click <button> rows (no radios/nested buttons), primary strictly on opt-b.
    const opts = host.findAll((e) => e.dataset['part'] === 'decision-option');
    assert.equal(opts.length, 2);
    assert.equal(host.findAll((e) => e.getAttribute('role') === 'radio' || e.getAttribute('role') === 'radiogroup').length, 0);
    assert.equal(opts[0]!.tagName, 'BUTTON');
    assert.equal(opts[0]!.dataset['action'], 'choose-option');
    assert.equal(opts[0]!.dataset['recommended'], undefined);
    assert.equal(opts[0]!.dataset['door'], 'one_way');
    assert.equal(opts[0]!.dataset['primary'], 'false');
    assert.equal(opts[0]!.findPart('decision-option-label')?.textContent, longOptA);
    assert.equal(opts[0]!.findPart('decision-door-badge')?.textContent, 'One-way');
    assert.equal(opts[0]!.findAll((e) => e.tagName === 'IMP-BUTTON' || e.tagName === 'P' || e.tagName === 'DIV').length, 0);
    assert.equal(opts[1]!.tagName, 'BUTTON');
    assert.equal(opts[1]!.dataset['action'], 'choose-option');
    assert.equal(opts[1]!.dataset['recommended'], 'true');
    assert.equal(opts[1]!.dataset['door'], 'two_way');
    assert.equal(opts[1]!.dataset['primary'], 'true');
    assert.equal(opts[1]!.findPart('decision-option-label')?.textContent, longOptB);
    assert.equal(opts[1]!.findPart('decision-recommended-badge')?.textContent, 'Recommended');
    assert.equal(opts[1]!.findPart('decision-door-badge'), undefined, 'two-way omits noisy door badge');
    assert.equal(opts[1]!.querySelector('imp-icon')?.name, 'chevron-right');
    assert.match(opts[1]!.textContent, /Eliminates split-brain snooze state/);
    assert.match(opts[1]!.textContent, /Retires per-viewer local overlay/);
    assert.match(opts[1]!.textContent, /share one snooze clock/);

    // No separate footer buttons; Snooze is tucked in header; inline composer defaults to other_direction without onDiscuss.
    assert.equal(host.findPart('decision-compose-actions'), undefined);
    assert.equal(host.findAction('other-direction'), undefined);
    assert.equal(host.findAction('discuss'), undefined);
    assert.equal(host.findAction('ask-question'), undefined);
    assert.ok(host.findPart('decision-head')?.findAction('snooze'));
    assert.equal(host.dataset['dockSnooze'], undefined);

    const inp = host.findAll((e) => e.tagName === 'INPUT')[0]!;
    const sendBtn = host.findAction('submit-other')!;
    assert.equal(host.findPart('decision-composer')?.dataset['mode'], 'other');
    assert.equal(inp.placeholder, 'Something else\u2026');
    assert.equal(sendBtn.dataset['part'], 'send');
    assert.equal(sendBtn.querySelector('imp-icon')?.name, 'arrow-up');
    assert.equal(sendBtn.disabled, true);
    assert.equal(sendBtn.hasAttribute('data-ready'), false);

    // Empty Enter focuses input with inline alert without posting.
    inp.dispatch('keydown', { key: 'Enter', isComposing: false, preventDefault: () => {} });
    assert.equal(sent.length, 0);
    assert.equal(inp.focused, 1);
    assert.equal(host.findPart('decision-other-error')?.hidden, false);

    // ask_question action contract stays non-resolving; sole onAskQuestion caller renders ask-mode composer.
    assert.deepEqual(
      buildCanonicalDecisionAction(makeDecision(), { kind: 'ask_question', question: 'Does this preserve existing task tags?' }, 7),
      {
        id: 'ask_question',
        label: 'Ask a question',
        door: 'two_way',
        method: 'POST',
        path: '/api/inbox/inb-dec-42/respond',
        body: { action: 'ask_question', question: 'Does this preserve existing task tags?', expected_version: 7 },
        resolves: false,
      },
    );
    const asked: string[] = [];
    const askHost = renderCanonicalDecisionCard(doc, makeDecision(), {
      onAskQuestion: async (q) => { asked.push(q); return nextResult; },
    }) as unknown as FakeEl;
    const askInp = askHost.findPart('decision-note-input')!;
    assert.equal(askHost.findPart('decision-composer')?.dataset['mode'], 'ask');
    assert.equal(askInp.placeholder, 'Ask a question\u2026');
    askInp.dispatch('keydown', { key: 'Enter', isComposing: false, preventDefault: () => {} });
    assert.match(askHost.findPart('decision-other-error')?.textContent ?? '', /Enter a question/);
    askInp.value = 'Does this preserve existing task tags?';
    askInp.dispatch('input');
    assert.equal(askHost.findAction('submit-other')?.disabled, false);
    assert.equal(askHost.findAction('submit-other')?.hasAttribute('data-ready'), true);
    nextResult = false;
    askHost.findAction('submit-other')!.dispatch('click');
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(askInp.value, 'Does this preserve existing task tags?', 'failed submit retains draft');
    nextResult = true;
    askHost.findAction('submit-other')!.dispatch('click');
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(askInp.value, '');
    assert.equal(askHost.findAction('submit-other')?.disabled, true);
    assert.equal(askHost.findAction('submit-other')?.hasAttribute('data-ready'), false);
    assert.equal(asked.length, 2);

    // Transition to clarifying -> banner + inline Q&A thread, options intact, <details> still open.
    render(makeDecision({
      decision_status: 'clarifying',
      clarifications: [
        {
          id: 'q-1',
          question: 'Does this preserve existing task tags?',
          asked_by: 'human:owner',
          asked_at_ms: 1_000,
          answer: 'Yes, only snoozed_until_ms is updated.',
          answered_by: 'agent:lead',
          answered_at_ms: 2_000,
        },
        {
          id: 'q-2',
          question: 'What about unsnooze?',
          asked_by: 'human:owner',
          asked_at_ms: 3_000,
        },
      ],
    }));
    assert.equal(host.dataset['decisionStatus'], 'clarifying');
    assert.ok(host.findPart('decision-clarifying-banner'));
    const qaItems = host.findAll((e) => e.dataset['part'] === 'decision-qa-item');
    assert.equal(qaItems.length, 2);
    assert.match(qaItems[0]!.textContent, /Yes, only snoozed_until_ms is updated/);
    assert.ok(qaItems[1]!.findPart('decision-qa-pending'));
    assert.equal(host.findAll((e) => e.dataset['part'] === 'decision-option').length, 2, 'options stay intact while clarifying');
    assert.equal(host.findAll((e) => e.tagName === 'DETAILS')[0]!.open, true, 'details open state preserved');

    // 1-click option row with note, one-way confirm payload, custom Other direction & header Snooze.
    const inp2 = host.findAll((e) => e.tagName === 'INPUT')[0]!;
    inp2.value = 'Ship after S2b';
    inp2.dispatch('input');
    host.findAll((e) => e.dataset['action'] === 'choose-option')[1]!.dispatch('click');
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(sent.at(-1)?.body, {
      action: 'decide',
      option_id: 'opt-b',
      note: 'Ship after S2b',
      expected_version: 7,
    });
    host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!.dispatch('click');
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(sent.at(-1)?.door, 'one_way');
    assert.ok(sent.at(-1)?.confirm?.title.includes(longOptA));

    inp2.value = 'Defer until next milestone';
    inp2.dispatch('input');
    host.findAction('submit-other')!.dispatch('click');
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(sent.at(-1)?.body, {
      action: 'decide',
      other_direction: 'Defer until next milestone',
      expected_version: 7,
    });

    host.findAction('snooze')!.dispatch('imp-action');
    assert.equal(snoozed, 1);

    // Unmatched recommended_option_id highlights ZERO options (never falls back to options[0]).
    const noRec = renderCanonicalDecisionCard(doc, makeDecision({ recommended_option_id: 'missing-id' })) as unknown as FakeEl;
    assert.equal(noRec.findAll((e) => e.dataset['recommended'] === 'true').length, 0);
    assert.equal(noRec.findAll((e) => e.dataset['primary'] === 'true').length, 0);

    // Legacy / non-canonical payload hides and clears host cleanly.
    assert.equal(syncCanonicalDecisionHost(doc, host as unknown as HTMLElement, undefined), false);
    assert.equal(host.hidden, true);
    assert.equal(host.children.length, 0);
  });

  it('renders calm Answered · waiting on agent strip with 15-min SLA Ping lead indicator', () => {
    const doc = makeFakeDoc();
    const host = doc.createElement('section') as unknown as FakeEl;
    const pinged: Array<[string, DecisionActionSpec]> = [];
    const opened: string[] = [];

    renderAnsweredDecisionStrip(doc, [], { host: host as unknown as HTMLElement });
    assert.equal(host.hidden, true);

    const items: AnsweredDecisionData[] = [
      {
        id: 'inb-a1',
        decision_status: 'answered',
        headline: 'Pick storage format',
        requested_by: 'lead',
        chosen_option_id: 'opt-b',
        chosen_option_label: longOptB,
        answered_at_ms: 10_000,
        agent_waiting_sla_exceeded: false,
        route: '/?view=tasks&task=t-1',
        links: { task_id: 't-1' },
      },
      {
        id: 'inb-a2',
        decision_status: 'answered',
        headline: 'Approve rollout window',
        answer_text: 'Run Tuesday morning',
        answered_at_ms: 1_000,
        agent_waiting_sla_exceeded: true,
        route: '/?view=tasks&task=t-2',
        links: { task_id: 't-2' },
      },
    ];

    renderAnsweredDecisionStrip(doc, items, {
      host: host as unknown as HTMLElement,
      formatTime: (ms) => (ms === 10_000 ? '3m' : '18m'),
      onPingLead: (it, act) => pinged.push([it.id, act]),
      onOpen: (it) => opened.push(it.route),
    });
    assert.equal(host.hidden, false);
    assert.match(host.findPart('answered-heading')?.textContent ?? '', /Answered \u00b7 waiting on agent/);
    const rows = host.findAll((e) => e.dataset['part'] === 'answered-item');
    assert.equal(rows.length, 2);
    assert.equal(rows[0]!.findPart('answered-choice')?.textContent, longOptB);
    assert.equal(rows[0]!.findPart('answered-sla'), undefined, 'no SLA indicator under 15m');
    rows[0]!.findPart('answered-headline')!.dispatch('click');
    assert.deepEqual(opened, ['/?view=tasks&task=t-1']);

    assert.equal(rows[1]!.findPart('answered-choice')?.textContent, 'Run Tuesday morning');
    const sla = rows[1]!.findPart('answered-sla')!;
    assert.match(sla.textContent, /Still waiting on lead \u00b7/);
    const pingBtn = sla.findAction('ping-lead')!;
    assert.equal(pingBtn.textContent, 'Ping lead');
    pingBtn.dispatch('imp-action');
    assert.equal(pinged.length, 1);
    assert.equal(pinged[0]![1].path, '/api/tasks/t-2/nudge');
    assert.equal(pinged[0]![1].resolves, false);

    // Cooldown disables Ping lead; standalone inbox answer falls back to /api/reply.
    renderAnsweredDecisionStrip(doc, items, {
      host: host as unknown as HTMLElement,
      formatTime: () => '18m',
      pingState: () => ({ label: 'Pinged', disabled: true }),
      onPingLead: (it, act) => pinged.push([it.id, act]),
    });
    const cdBtn = host.findAll((e) => e.dataset['action'] === 'ping-lead')[0]!;
    assert.equal(cdBtn.textContent, 'Pinged');
    cdBtn.dispatch('imp-action');
    assert.equal(pinged.length, 1, 'disabled Ping lead must not fire');

    const soloPing = buildAnsweredPingAction({ ...items[1]!, links: { thread_id: 'th-9', inbox_id: 'inb-a2' } });
    assert.equal(soloPing.path, '/api/reply');
    assert.equal(soloPing.resolves, false);
  });

  it('parses canonical decision respond paths without new retired-v1 literals and builds exact decision:v1 commits', () => {
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox/inb-dec-42/respond'), 'inb-dec-42');
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox/inbox%3Adec%2F1/respond'), 'inbox:dec/1');
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox/inb-dec-42/respond?store_id=s1'), 'inb-dec-42');
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox/inb-dec-42/approve'), null);
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox//respond'), null);
    assert.equal(parseCanonicalDecisionRespondPath('/api/inbox/a/b/respond'), null);
    assert.equal(parseCanonicalDecisionRespondPath('/api/tasks/t-1/respond'), null);

    const bigTech = 'x'.repeat(20_000);
    const baseNode = (over: Partial<{
      id: string;
      owner: string;
      tags: string[];
      version: number;
      body: Record<string, unknown>;
    }> = {}) => ({
      id: 'inbox_decision_7',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1', 'waiting:human:alice', 'channel:ops'],
      version: 4,
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        attention_reason: 'decision',
        blocked_kind: 'decision_request',
        decision_status: 'open',
        requested_by: 'agent:lead',
        title: 'Choose rollout strategy',
        prompt: 'Choose rollout strategy',
        context: 'Canary vs immediate cutover.',
        decision_packet: {
          headline: 'Choose rollout strategy',
          context: 'Canary vs immediate cutover.',
          technical_details: bigTech,
          options: [
            { id: 'opt-a', label: 'Canary first', door: 'two_way' },
            { id: 'opt-b', label: 'Immediate cutover', door: 'one_way' },
          ],
          recommended_option_id: 'opt-a',
        },
        ...(over.body ?? {}),
      },
      ...(over.id !== undefined ? { id: over.id } : {}),
      ...(over.owner !== undefined ? { owner: over.owner } : {}),
      ...(over.tags !== undefined ? { tags: over.tags } : {}),
      ...(over.version !== undefined ? { version: over.version } : {}),
    });

    // 1. decide (option_id + note): status='responded', strips attention:*, preserves owner/waiting/channel & >16 KiB technical_details, emits decision.answered + decision.resolved.
    const rOpt = buildCanonicalDecisionRespondCommit(
      baseNode(),
      { action: 'decide', option_id: 'opt-a', note: 'Start at 5%', expected_version: 4, client_op_id: 'op-1' },
      'human:alice',
      1_700_000_001_000,
    );
    assert.equal(rOpt.ok, true);
    if (!rOpt.ok) return;
    assert.equal(rOpt.decisionStatus, 'answered');
    assert.equal(rOpt.inboxStatus, 'responded');
    assert.equal(rOpt.changed, true);
    assert.deepEqual(rOpt.preconditions, [{ NodeVersion: { id: 'inbox_decision_7', expected: 4 } }]);
    assert.equal(rOpt.ops.length, 3);
    const putOpt = rOpt.ops[0]!['PutNode'] as { id: string; owner: string; tags: string[]; body: Record<string, unknown> };
    assert.equal(putOpt.id, 'inbox_decision_7');
    assert.equal(putOpt.owner, 'agent:lead');
    assert.ok(putOpt.tags.includes('inbox'));
    assert.ok(putOpt.tags.includes('decision:v1'));
    assert.ok(putOpt.tags.includes('status:responded'));
    assert.ok(putOpt.tags.includes('waiting:human:alice'));
    assert.ok(putOpt.tags.includes('channel:ops'));
    assert.equal(putOpt.tags.some((t) => t === 'status:pending' || t.startsWith('attention:')), false);
    assert.equal(putOpt.body['status'], 'responded');
    assert.equal(putOpt.body['decision_status'], 'answered');
    assert.equal(putOpt.body['chosen_option_id'], 'opt-a');
    assert.equal(putOpt.body['answer_text'], 'Start at 5%');
    assert.equal(putOpt.body['answered_by'], 'human:alice');
    assert.equal(putOpt.body['answered_at_ms'], 1_700_000_001_000);
    assert.equal(putOpt.body['answer'], 'Canary first');
    assert.deepEqual(putOpt.body['response'], {
      option_id: 'opt-a',
      label: 'Canary first',
      value: 'opt-a',
      text: 'Canary first',
      note: 'Start at 5%',
    });
    assert.equal(putOpt.body['resolved_by'], 'human:alice');
    assert.equal(putOpt.body['resolved_at'], 1_700_000_001_000);
    assert.equal((putOpt.body['decision_packet'] as Record<string, unknown>)['technical_details'], bigTech);
    assert.equal(Object.hasOwn(putOpt.body, 'action'), false);
    assert.equal(Object.hasOwn(putOpt.body, 'expected_version'), false);
    assert.equal(Object.hasOwn(putOpt.body, 'client_op_id'), false);

    const evAns = rOpt.ops[1]!['EmitEvent'] as { kind: string; actor: string; target: string; payload: Record<string, unknown> };
    const evRes = rOpt.ops[2]!['EmitEvent'] as { kind: string; actor: string; target: string; payload: Record<string, unknown> };
    assert.equal(evAns.kind, 'decision.answered');
    assert.equal(evAns.actor, 'human:alice');
    assert.equal(evAns.target, 'inbox_decision_7');
    assert.equal(evAns.payload['prev_decision_status'], 'open');
    assert.equal(evAns.payload['decision_status'], 'answered');
    assert.equal(evAns.payload['status'], 'responded');
    assert.equal(evAns.payload['chosen_option_id'], 'opt-a');
    assert.equal(evAns.payload['answer_text'], 'Start at 5%');
    assert.deepEqual(evAns.payload['handles'], ['node:inbox_decision_7', 'agent:lead']);

    assert.equal(evRes.kind, 'decision.resolved');
    assert.equal(evRes.payload['status'], 'responded');
    assert.equal(evRes.payload['decision_status'], 'answered');
    assert.equal(evRes.payload['cancelled'], false);
    assert.equal(evRes.payload['answer'], 'Canary first');
    assert.deepEqual(evRes.payload['response'], putOpt.body['response']);
    assert.deepEqual(evRes.payload['handles'], ['node:inbox_decision_7', 'agent:lead']);

    // 2. ask_question -> clarifying -> ask_question -> other_direction (clears chosen_option_id & handles dedupe).
    const rAsk1 = buildCanonicalDecisionRespondCommit(
      baseNode({ body: { requested_by: 'node:inbox_decision_7' } }),
      { action: 'ask_question', question: '  What is the rollback time?  ', question_message_id: 'qmsg-1' },
      'alice',
      1_700_000_002_000,
    );
    assert.equal(rAsk1.ok, true);
    if (!rAsk1.ok) return;
    assert.equal(rAsk1.decisionStatus, 'clarifying');
    assert.equal(rAsk1.inboxStatus, 'pending');
    assert.equal(rAsk1.ops.length, 2);
    const putAsk1 = rAsk1.ops[0]!['PutNode'] as { tags: string[]; body: Record<string, unknown> };
    assert.ok(putAsk1.tags.includes('status:pending'));
    assert.ok(putAsk1.tags.includes('attention:decision'));
    assert.ok(putAsk1.tags.includes('waiting:human:alice'));
    assert.equal(putAsk1.body['status'], 'pending');
    assert.equal(putAsk1.body['decision_status'], 'clarifying');
    assert.deepEqual(putAsk1.body['clarifications'], [{
      question: 'What is the rollback time?',
      asked_by: 'human:alice',
      asked_at_ms: 1_700_000_002_000,
      question_message_id: 'qmsg-1',
    }]);
    const evClar = rAsk1.ops[1]!['EmitEvent'] as { kind: string; payload: Record<string, unknown> };
    assert.equal(evClar.kind, 'decision.clarifying');
    assert.deepEqual(evClar.payload['handles'], ['node:inbox_decision_7']);

    // Idempotent replay on matching question_message_id returns changed=false with zero ops.
    const rAskDup = buildCanonicalDecisionRespondCommit(
      { ...baseNode(), tags: putAsk1.tags, body: putAsk1.body, version: 5 },
      { action: 'ask_question', question: 'Duplicate?', message_id: 'qmsg-1' },
      'human:alice',
      1_700_000_002_500,
    );
    assert.equal(rAskDup.ok, true);
    if (rAskDup.ok) {
      assert.equal(rAskDup.changed, false);
      assert.equal(rAskDup.ops.length, 0);
    }

    // Second clarifying question allowed (clarifying -> clarifying), then clarifying -> answered with other_direction clearing chosen_option_id.
    const rAsk2 = buildCanonicalDecisionRespondCommit(
      { ...baseNode(), tags: putAsk1.tags, body: putAsk1.body, version: 5 },
      { action: 'ask_question', question: 'Any DB schema change?' },
      'human:alice',
      1_700_000_003_000,
    );
    assert.equal(rAsk2.ok, true);
    if (!rAsk2.ok) return;
    const putAsk2 = rAsk2.ops[0]!['PutNode'] as { tags: string[]; body: Record<string, unknown> };
    assert.equal((putAsk2.body['clarifications'] as unknown[]).length, 2);

    const rOther = buildCanonicalDecisionRespondCommit(
      { ...baseNode(), tags: putAsk2.tags, body: { ...putAsk2.body, chosen_option_id: 'opt-a' }, version: 6 },
      { action: 'decide', other_direction: '  Freeze rollout until Monday  ' },
      'human:alice',
      1_700_000_004_000,
    );
    assert.equal(rOther.ok, true);
    if (!rOther.ok) return;
    const putOther = rOther.ops[0]!['PutNode'] as { body: Record<string, unknown> };
    assert.equal(Object.hasOwn(putOther.body, 'chosen_option_id'), false);
    assert.equal(putOther.body['answer_text'], 'Freeze rollout until Monday');
    assert.equal(putOther.body['answer'], 'Freeze rollout until Monday');
    assert.deepEqual(putOther.body['response'], {
      other_direction: 'Freeze rollout until Monday',
      text: 'Freeze rollout until Monday',
      value: 'Freeze rollout until Monday',
    });

    // 3. Fail-closed errors: missing/deleted (404), CAS mismatch (409), invalid transition (409), unknown option/blank text/quorum/command_id/computer-approval/truncated (400/409).
    const rMissing = buildCanonicalDecisionRespondCommit(null, { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.deepEqual(rMissing.ok ? null : rMissing.status, 404);

    const rDeleted = buildCanonicalDecisionRespondCommit({ ...baseNode(), deleted: true }, { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.deepEqual(rDeleted.ok ? null : rDeleted.status, 404);

    const rCas = buildCanonicalDecisionRespondCommit(baseNode(), { action: 'decide', option_id: 'opt-a', expected_version: 99 }, 'human:alice', 1000);
    assert.equal(rCas.ok, false);
    if (!rCas.ok) { assert.equal(rCas.status, 409); assert.equal(rCas.code, 'E_CAS_CONFLICT'); }

    const rTrunc = buildCanonicalDecisionRespondCommit(baseNode({ body: { body_truncated: true } }), { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.equal(rTrunc.ok, false);
    if (!rTrunc.ok) { assert.equal(rTrunc.status, 409); assert.equal(rTrunc.code, 'E_BODY_TRUNCATED'); }

    const rAlready = buildCanonicalDecisionRespondCommit(
      baseNode({ tags: ['inbox', 'status:responded', 'decision:v1'], body: { status: 'responded', decision_status: 'answered' } }),
      { action: 'decide', option_id: 'opt-a' },
      'human:alice',
      1000,
    );
    assert.equal(rAlready.ok, false);
    if (!rAlready.ok) assert.equal(rAlready.status, 409);

    const rBadOpt = buildCanonicalDecisionRespondCommit(baseNode(), { action: 'decide', option_id: 'opt-missing' }, 'human:alice', 1000);
    assert.equal(rBadOpt.ok, false);
    if (!rBadOpt.ok) assert.equal(rBadOpt.status, 400);

    const rBlankOther = buildCanonicalDecisionRespondCommit(baseNode(), { action: 'decide', other_direction: '   ' }, 'human:alice', 1000);
    assert.equal(rBlankOther.ok, false);
    if (!rBlankOther.ok) assert.equal(rBlankOther.status, 400);

    const rBlankQ = buildCanonicalDecisionRespondCommit(baseNode(), { action: 'ask_question', question: '  ' }, 'human:alice', 1000);
    assert.equal(rBlankQ.ok, false);
    if (!rBlankQ.ok) assert.equal(rBlankQ.status, 400);

    const rCmdId = buildCanonicalDecisionRespondCommit(baseNode({ body: { command_id: 'cmd-1' } }), { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.equal(rCmdId.ok, false);
    if (!rCmdId.ok) assert.equal(rCmdId.status, 400);

    const rQuorum = buildCanonicalDecisionRespondCommit(baseNode({ body: { approval_policy: { rule: 'quorum', quorum_count: 2 } } }), { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.equal(rQuorum.ok, false);
    if (!rQuorum.ok) assert.equal(rQuorum.status, 400);

    const rReqApp = buildCanonicalDecisionRespondCommit(baseNode({ body: { required_approvals: 2 } }), { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.equal(rReqApp.ok, false);
    if (!rReqApp.ok) assert.equal(rReqApp.status, 400);

    const rCu = buildCanonicalDecisionRespondCommit(baseNode({ body: { metadata: { trigger: 'host_session_open' } } }), { action: 'decide', option_id: 'opt-a' }, 'human:alice', 1000);
    assert.equal(rCu.ok, false);
    if (!rCu.ok) assert.equal(rCu.status, 400);
  });

  it('refuses cos.draft bypass, supports cancel without chosen_option_id, co-commits policy_grant step 1, and registers decision.* verbs', async () => {
    const mkDec = (extraBody: Record<string, unknown> = {}) => ({
      id: 'inb-v2',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice', 'attention:decision'],
      version: 2,
      body: {
        status: 'pending',
        decision_status: 'open',
        inbox_kind: 'decision_request',
        decision_packet: {
          headline: 'Approve core edit?',
          context: 'Needed for fix',
          options: [
            { id: 'approve', label: 'Approve', door: 'one_way' },
            { id: 'reject', label: 'Reject', door: 'two_way' },
          ],
        },
        ...extraBody,
      },
    });

    // cos.draft-linked inbox refuses direct bypass (must go through cos.control).
    const rDraft = buildCanonicalDecisionRespondCommit(mkDec({ draft_id: 'cos:draft:a:1' }), { action: 'decide', option_id: 'approve' }, 'human:alice', 5000);
    assert.equal(rDraft.ok, false);
    const rDraftRef = buildCanonicalDecisionRespondCommit(mkDec({ target_ref: 'node:cos:draft:a:1' }), { action: 'decide', option_id: 'approve' }, 'human:alice', 5000);
    assert.equal(rDraftRef.ok, false);

    // cancel emits decision.closed without inventing chosen_option_id.
    const rCancel = buildCanonicalDecisionRespondCommit(mkDec(), { action: 'cancel', reason: 'superseded', expected_version: 2 }, 'human:alice', 5000);
    assert.equal(rCancel.ok, true);
    if (rCancel.ok) {
      const put = rCancel.ops.find((o) => 'PutNode' in o) as { PutNode: { body: Record<string, unknown> } };
      assert.equal(put.PutNode.body['decision_status'], 'cancelled');
      assert.equal(put.PutNode.body['chosen_option_id'], undefined);
      assert.ok(rCancel.ops.some((o) => (o as { EmitEvent?: { kind?: string } }).EmitEvent?.kind === 'decision.closed'));
    }

    // policy_grant step 1 co-commit: requires policyNode, direct human:*, one_way option, never touches task_id/origin_message_id.
    const grant = { task_id: 'task-9', origin_message_id: 'msg-orig', roots: ['core'], reason: 'owner approved' };
    const pgNode = mkDec({ metadata: { policy_grant: grant, message_id: 'msg-orig' } });
    const rNeed = buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 5000);
    assert.equal(rNeed.ok, false);
    if (!rNeed.ok) assert.equal(rNeed.code, 'E_POLICY_NODE_REQUIRED');

    const rAgent = buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'approve' }, 'agent:lead', 5000, { policyNode: null });
    assert.equal(rAgent.ok, false);

    const rReject = buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'reject' }, 'human:alice', 5000);
    assert.equal(rReject.ok, true);
    if (rReject.ok) {
      assert.equal(rReject.ops.some((o) => (o as { PutNode?: { id?: string } }).PutNode?.id === 'policy:flywheel.protected_root_approvals'), false);
    }

    const rMismatch = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 5000,
      { policyNode: null, policyGrant: { ...grant, roots: ['imp'] } },
    );
    assert.equal(rMismatch.ok, false);

    const rGrant = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 5000,
      {
        policyNode: null,
        linkedMessage: { id: 'msg-orig', owner: 'human:alice', tags: ['message', 'waiting:human:alice'], version: 1, body: { decision_id: 'inb-v2' } },
      },
    );
    assert.equal(rGrant.ok, true);
    if (rGrant.ok) {
      const polPut = rGrant.ops[0] as { PutNode: { id: string; tags: string[]; body: { schema_version: number; grants: Array<Record<string, unknown>> } } };
      assert.equal(polPut.PutNode.id, 'policy:flywheel.protected_root_approvals');
      assert.deepEqual(polPut.PutNode.tags, ['kind:policy']);
      assert.equal(polPut.PutNode.body.schema_version, 1);
      assert.equal(polPut.PutNode.body.grants[0]!['granted_by'], 'human:alice');
      // Must NOT mutate task_id or origin_message_id in step 1.
      for (const op of rGrant.ops) {
        const rec = op as Record<string, { id?: string }>;
        for (const k of ['PutNode', 'PatchNode', 'RemoveTags', 'AddTags']) {
          assert.notEqual(rec[k]?.id, 'task-9');
          assert.notEqual(rec[k]?.id, 'msg-orig');
        }
      }
    }

    // Registered decision.cancel builder works through dispatchProtocolVerb.
    const { dispatchProtocolVerb } = await import('../core/commands.ts');
    let seenOps = 0;
    const vr = await dispatchProtocolVerb(
      { async commit(req) { seenOps = req.ops.length; return { ok: true, headSeq: 9 }; } },
      { storeId: 's1', verb: 'decision.cancel', target_ref: 'inb-v2', expected_rev: 2, door: 'two_way', actor: 'human:alice', node: mkDec(), params: { reason: 'done' } },
      new AbortController().signal,
    );
    assert.equal(vr.ok, true);
    assert.ok(seenOps >= 2);

    // P1-2: decision.resolve rejects door != 'one_way' for a one_way option (no unconfirmed bypass).
    let bypassCommits = 0;
    const rBypass = await dispatchProtocolVerb(
      { async commit() { bypassCommits += 1; return { ok: true, headSeq: 10 }; } },
      { storeId: 's1', verb: 'decision.resolve', target_ref: 'inb-v2', expected_rev: 2, door: 'two_way', actor: 'human:alice', node: mkDec(), params: { option_id: 'approve' } },
      new AbortController().signal,
    );
    assert.equal(rBypass.ok, false);
    if (!rBypass.ok) { assert.equal(rBypass.status, 400); assert.equal(rBypass.code, 'E_DOOR_MISMATCH'); }
    assert.equal(bypassCommits, 0);

    // P1-2: policy_grant via dispatchProtocolVerb requires explicit human:* actor & retries once via readNode.
    const pgReads: string[] = [];
    const pgCommits: Array<{ ops: readonly unknown[]; preconditions: readonly unknown[] }> = [];
    const pgTx = {
      async read(_s: string, q: { readonly kind: 'node'; readonly id: string }) {
        pgReads.push(q.id);
        return { kind: 'node' as const, node: null, asOfSeq: 10 };
      },
      async commit(req: { ops: readonly unknown[]; preconditions: readonly unknown[] }) {
        pgCommits.push(req);
        return { ok: true as const, headSeq: 11 };
      },
    };
    const rNoActor = await dispatchProtocolVerb(
      pgTx,
      { storeId: 's1', verb: 'decision.resolve', target_ref: 'inb-v2', expected_rev: 2, door: 'one_way', confirmed: true, node: pgNode, params: { option_id: 'approve' } },
      new AbortController().signal,
    );
    assert.equal(rNoActor.ok, false);
    if (!rNoActor.ok) { assert.equal(rNoActor.status, 403); assert.equal(rNoActor.code, 'E_FORBIDDEN'); }
    assert.equal(pgReads.length, 0);
    assert.equal(pgCommits.length, 0);

    const rAgentVerb = await dispatchProtocolVerb(
      pgTx,
      { storeId: 's1', verb: 'decision.resolve', target_ref: 'inb-v2', expected_rev: 2, door: 'one_way', confirmed: true, actor: 'agent:lead', approvedBy: 'human:alice', node: pgNode, params: { option_id: 'approve' } },
      new AbortController().signal,
    );
    assert.equal(rAgentVerb.ok, false);
    assert.equal(pgCommits.length, 0);

    const rPgOk = await dispatchProtocolVerb(
      pgTx,
      { storeId: 's1', verb: 'decision.resolve', target_ref: 'inb-v2', expected_rev: 2, door: 'one_way', confirmed: true, actor: 'human:alice', node: pgNode, nowMs: 5000, params: { option_id: 'approve' } },
      new AbortController().signal,
    );
    assert.equal(rPgOk.ok, true);
    assert.deepEqual(pgReads, ['policy:flywheel.protected_root_approvals']);
    assert.equal(pgCommits.length, 1);
    const pgPol = pgCommits[0]!.ops[0] as { PutNode: { id: string; body: { grants: Array<Record<string, unknown>> } } };
    assert.equal(pgPol.PutNode.id, 'policy:flywheel.protected_root_approvals');
    assert.equal(pgPol.PutNode.body.grants[0]!['granted_by'], 'human:alice');
  });

  it('task-7502: matches Rust golden discussion IDs/seed, builds atomic start_discussion, guards idempotency/CAS/legacy/cos.draft', () => {
    // Bit-for-bit parity with packages/services/src/decision.rs::discussion_thread_id_and_seed_match_ts_golden_vectors.
    assert.equal(deriveDecisionDiscussionThreadId('inb-dec-42'), 'msg-discuss-74824fa6f4f4e512');
    assert.equal(deriveDecisionDiscussionThreadId('  inb-dec-42 '), 'msg-discuss-74824fa6f4f4e512');
    assert.equal(deriveDecisionDiscussionThreadId('inbox:a'), 'msg-discuss-7c7e6cf6e068f75a');
    assert.equal(deriveDecisionDiscussionThreadId('inbox_a'), 'msg-discuss-717298773368a5f3');
    assert.equal(deriveDecisionDiscussionThreadId('inbox_decision_legacy_1'), 'msg-discuss-4b8cf1e4032545b0');

    const seed = formatDecisionDiscussionSeed(
      'Allow startup-order fix in protected wiring file?',
      'Diagnostics caught a startup race.',
      [{
        id: 'opt-a',
        label: 'Fix startup order only (keep 5s timeout)',
        summary: 'Minimal scoped fix.',
        tradeoff: 'Timeout test may still flake under load.',
        door: 'two_way',
      }],
      'opt-a',
    );
    assert.ok(seed.startsWith('**Decision:** Allow startup-order fix in protected wiring file?'));
    assert.ok(seed.includes('- **Fix startup order only (keep 5s timeout)** *(Recommended)* \u2014 Minimal scoped fix. (Trade-off: Timeout test may still flake under load.)'));
    assert.equal(formatDecisionDiscussionSeed('Open question', 'No fixed options.', [], '').includes('**Options:**'), false);

    const openNode = {
      id: 'inb-dec-42',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:owner'],
      version: 3,
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        decision_status: 'open',
        thread_id: 'msg-origin-77',
        task_id: 'task-77',
        channel: 'ops',
        decision_packet: {
          headline: 'Pick rollout window',
          context: 'Canary passed 48h.',
          options: [
            { id: 'morning', label: 'Tomorrow 9 AM', summary: 'Low traffic.', door: 'two_way' },
            { id: 'monday', label: 'Monday 10 AM', door: 'two_way' },
          ],
          recommended_option_id: 'morning',
        },
      },
    };
    const tid = 'msg-discuss-74824fa6f4f4e512';
    const disc = buildCanonicalDecisionRespondCommit(
      openNode,
      { action: 'start_discussion', expected_version: 3, client_op_id: `disc-${tid}` },
      'human:alice',
      9_000,
    );
    assert.equal(disc.ok, true);
    if (!disc.ok) return;
    assert.equal(disc.changed, true);
    assert.equal(disc.discussionThreadId, tid);
    assert.equal(disc.channel, 'ops');
    assert.deepEqual(disc.preconditions, [
      { NodeVersion: { id: 'inb-dec-42', expected: 3 } },
      { NodeVersion: { id: tid, expected: 0 } },
    ]);
    const puts = disc.ops.filter((o) => 'PutNode' in o).map((o) => (o as { PutNode: { id: string; tags: string[]; body: Record<string, unknown> } }).PutNode);
    const decPut = puts.find((p) => p.id === 'inb-dec-42')!;
    const msgPut = puts.find((p) => p.id === tid)!;
    assert.equal(decPut.body['decision_status'], 'clarifying');
    assert.equal(decPut.body['discussion_thread_id'], tid);
    assert.equal(decPut.body['thread_id'], 'msg-origin-77', 'origin thread_id preserved');
    assert.equal(decPut.tags.includes('waiting:human:owner'), true);
    for (const forbidden of ['decision_id', 'discussion_for_decision_id', 'work_id', 'task_id', 'reply_to']) {
      assert.equal(forbidden in msgPut.body, false, `root message must omit ${forbidden}`);
    }
    assert.equal(msgPut.body['channel'], 'ops');
    assert.ok(String(msgPut.body['body']).includes('**Decision:** Pick rollout window'));
    const edges = disc.ops.filter((o) => 'PutEdge' in o).map((o) => (o as { PutEdge: { src: string; dst: string; kind: string } }).PutEdge);
    assert.deepEqual(edges, [{ src: tid, dst: 'node:inb-dec-42', kind: 'about' }]);
    const evKinds = disc.ops.filter((o) => 'EmitEvent' in o).map((o) => (o as { EmitEvent: { kind: string } }).EmitEvent.kind);
    assert.ok(evKinds.includes('decision.clarifying'));
    assert.ok(evKinds.includes('decision.discussion_started'));
    assert.ok(evKinds.includes('message'));

    // Idempotent repeat (even with stale expected_version) returns existing thread with 0 ops.
    const discNode = { ...openNode, version: 4, tags: decPut.tags, body: decPut.body };
    const repeat = buildCanonicalDecisionRespondCommit(
      discNode,
      { action: 'start_discussion', expected_version: 3 },
      'human:alice',
      9_500,
    );
    assert.equal(repeat.ok, true);
    if (repeat.ok) {
      assert.equal(repeat.changed, false);
      assert.equal(repeat.discussionThreadId, tid);
      assert.equal(repeat.ops.length, 0);
    }

    // Resolve after Discuss preserves discussion_thread_id; stale CAS fails 409; client_op_id replays cleanly.
    const stale = buildCanonicalDecisionRespondCommit(discNode, { action: 'decide', option_id: 'morning', expected_version: 3 }, 'human:alice', 10_000);
    assert.equal(stale.ok, false);
    if (!stale.ok) assert.equal(stale.status, 409);

    const resolved = buildCanonicalDecisionRespondCommit(
      discNode,
      { action: 'decide', other_direction: 'Ship Wednesday noon', expected_version: 4, client_op_id: 'op-wed-1' },
      'human:alice',
      10_000,
    );
    assert.equal(resolved.ok, true);
    if (!resolved.ok) return;
    const resPut = (resolved.ops.find((o) => 'PutNode' in o) as { PutNode: { tags: string[]; body: Record<string, unknown> } }).PutNode;
    assert.equal(resPut.body['discussion_thread_id'], tid);
    assert.equal(resPut.body['decision_status'], 'answered');
    const ansNode = { ...discNode, version: 5, tags: resPut.tags, body: resPut.body };
    const sameReplay = buildCanonicalDecisionRespondCommit(
      ansNode,
      { action: 'decide', other_direction: 'Ship Wednesday noon', expected_version: 4, client_op_id: 'op-wed-1' },
      'human:alice',
      10_500,
    );
    assert.equal(sameReplay.ok, true);
    if (sameReplay.ok) assert.equal(sameReplay.changed, false);
    const diffReplay = buildCanonicalDecisionRespondCommit(
      ansNode,
      { action: 'decide', option_id: 'monday', expected_version: 5, client_op_id: 'op-mon-2' },
      'human:alice',
      10_500,
    );
    assert.equal(diffReplay.ok, false);
    if (!diffReplay.ok) assert.equal(diffReplay.status, 409);

    // Legacy zero-option decision_request: fails closed without allowLegacy, works with allowLegacy.
    const legNode = {
      id: 'inbox_decision_legacy_1',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending'],
      version: 1,
      body: { inbox_kind: 'decision_request', status: 'pending', title: 'Release window', context: 'No fixed options yet.', options: [] },
    };
    assert.equal(buildCanonicalDecisionRespondCommit(legNode, { action: 'start_discussion' }, 'human:alice', 11_000).ok, false);
    const legDisc = buildCanonicalDecisionRespondCommit(legNode, { action: 'start_discussion' }, 'human:alice', 11_000, { allowLegacy: true });
    assert.equal(legDisc.ok, true);
    if (legDisc.ok) {
      assert.equal(legDisc.discussionThreadId, 'msg-discuss-4b8cf1e4032545b0');
      const lp = legDisc.ops.find((o) => 'PutNode' in o) as { PutNode: { tags: string[]; body: Record<string, unknown> } };
      assert.equal('decision_packet' in lp.PutNode.body, false);
      assert.equal('decision_status' in lp.PutNode.body, false);
      assert.equal(lp.PutNode.tags.includes('decision:v1'), false);
    }
    const legAns = buildCanonicalDecisionRespondCommit(legNode, { action: 'decide', other_direction: 'Friday 2 PM' }, 'human:alice', 11_500, { allowLegacy: true });
    assert.equal(legAns.ok, true);
    assert.equal(projectLegacyDecisionNode(legNode)?.options.length, 0);
    assert.equal(projectCanonicalDecisionNode(discNode)?.discussion_thread_id, tid);

    // cos.draft-linked decisions fail closed (must use cos.control).
    for (const draftNode of [
      { ...openNode, body: { ...openNode.body, target_ref: 'node:cos:draft:default:d1' } },
      { ...openNode, body: { ...openNode.body, draft_id: 'cos:draft:default:d1' } },
      { ...openNode, body: { ...openNode.body, metadata: { subject_kind: 'cos.draft' } } },
      { ...openNode, outEdges: [{ kind: 'inbox_for', dst: 'node:cos:draft:default:d1' }] },
    ]) {
      const r = buildCanonicalDecisionRespondCommit(draftNode, { action: 'start_discussion' }, 'human:alice', 12_000, { allowLegacy: true });
      assert.equal(r.ok, false);
      if (!r.ok) assert.equal(r.code, 'E_COS_DRAFT_BYPASS');
    }
    assert.equal(projectLegacyDecisionNode({ ...legNode, body: { ...legNode.body, draft_id: 'cos:draft:s:1' } }), undefined);
    assert.equal(projectLegacyDecisionNode({ ...legNode, body: { ...legNode.body, command_id: 'cmd-1' } }), undefined);
    assert.equal(projectLegacyDecisionNode({ ...legNode, body: { ...legNode.body, metadata: { trigger: 'host_session_open' } } }), undefined);
    assert.equal(projectCanonicalDecisionNode({ ...openNode, body: { ...openNode.body, draft_id: 'cos:draft:s:1' } }), undefined);

    // R2 parity: imp::<plugin> channel + empty body.channel fallthrough, superseded replay 409, legacy choices seed.
    const pluginCh = buildCanonicalDecisionRespondCommit(
      { ...openNode, tags: [...openNode.tags, 'channel:imp::flywheel'], body: { ...openNode.body, channel: '   ' } },
      { action: 'start_discussion' },
      'human:alice',
      12_500,
    );
    assert.equal(pluginCh.ok, true);
    if (pluginCh.ok) assert.equal(pluginCh.channel, 'imp::flywheel');
    assert.equal(buildCanonicalDecisionRespondCommit(openNode, { action: 'start_discussion', channel: 'imp::' }, 'human:alice', 12_500).ok, false);
    assert.equal(buildCanonicalDecisionRespondCommit(openNode, { action: 'start_discussion', channel: 'other:ns' }, 'human:alice', 12_500).ok, false);
    const supReplay = buildCanonicalDecisionRespondCommit(
      { ...ansNode, body: { ...ansNode.body, decision_status: 'superseded' } },
      { action: 'decide', other_direction: 'Ship Wednesday noon', client_op_id: 'op-wed-1' },
      'human:alice',
      12_600,
    );
    assert.equal(supReplay.ok, false);
    if (!supReplay.ok) assert.equal(supReplay.status, 409);
    const legChoices = buildCanonicalDecisionRespondCommit(
      { ...legNode, body: { inbox_kind: 'decision_request', status: 'pending', title: 'Pick tier', choices: ['Fast', 'Safe'] } },
      { action: 'start_discussion' },
      'human:alice',
      12_700,
      { allowLegacy: true },
    );
    assert.equal(legChoices.ok, true);
    if (legChoices.ok) {
      const mp = legChoices.ops.filter((o) => 'PutNode' in o).map((o) => (o as { PutNode: { id: string; body: Record<string, unknown> } }).PutNode).find((p) => p.id !== legNode.id)!;
      assert.ok(String(mp.body['body']).includes('- **Fast**'));
      assert.ok(String(mp.body['body']).includes('- **Safe**'));
    }
  });

  it('task-7502: renders Something else… composer (IME/Escape/validation), gated Discuss -> Open thread →, terminal & legacy 0-option XSS-safe states', async () => {
    const doc = makeFakeDoc();
    const base: CanonicalDecisionData = {
      decision_id: 'inb-dec-42',
      decision_status: 'open',
      headline: 'Pick <img src=x onerror=alert(1)> mode',
      context: 'Choose safely.',
      evidence: [],
      options: [
        { id: 'a', label: 'Safe <script>x</script> default', door: 'two_way' },
        { id: 'b', label: 'Manual check', door: 'two_way' },
      ],
      recommended_option_id: 'a',
      clarifications: [],
    };

    // Without onDiscuss/onOpenThread (e.g. Tasks caller), no dead Discuss button renders.
    const noDisc = renderCanonicalDecisionCard(doc, base, { onAction: () => true }) as unknown as FakeEl;
    assert.equal(noDisc.findAction('discuss'), undefined);
    assert.equal(noDisc.findAction('open-discussion-thread'), undefined);
    assert.equal(noDisc.findAll((e) => e.tagName === 'IMG' || e.tagName === 'SCRIPT').length, 0);
    assert.equal(noDisc.findPart('decision-headline')?.textContent, 'Pick <img src=x onerror=alert(1)> mode');

    // With onAction + onOpenThread: collapsed inline composer (discuss mode), shared dictation target,
    // IME/Escape/blank validation, imp-before-submit stop-on-send, and double-submit in-flight guard.
    const { observeDictationTargets } = await import('../components/omnibox_helpers.ts');
    const dictDoc = makeFakeDoc();
    let dictActive = false;
    let dictCancels = 0;
    let dictMounts = 0;
    let dictDestroys = 0;
    let lastTarget: { root: unknown; insertBefore: unknown; statusContainer?: unknown; inputs: readonly unknown[] } | null = null;
    const stopObs = observeDictationTargets(dictDoc, (t) => {
      dictMounts += 1;
      lastTarget = t;
      return {
        cancelActive: () => { if (!dictActive) return false; dictActive = false; dictCancels += 1; return true; },
        destroy: () => { dictDestroys += 1; },
      };
    });
    const calls: DecisionActionSpec[] = [];
    const opened: Array<[string, string | undefined]> = [];
    let releaseDisc: ((ok: boolean) => void) | null = null;
    const ac = new AbortController();
    const host = renderCanonicalDecisionCard(dictDoc, base, {
      channel: 'ops',
      expectedVersion: 3,
      signal: ac.signal,
      onAction: (sp, onDone) => {
        calls.push(sp);
        if (sp.id === 'start_discussion') {
          return new Promise<boolean>((res) => {
            releaseDisc = (ok) => {
              if (ok) onDone?.({ discussion_thread_id: 'msg-discuss-74824fa6f4f4e512', channel: 'ops' });
              res(ok);
            };
          });
        }
        return true;
      },
      onOpenThread: (tid, ch) => opened.push([tid, ch]),
    }) as unknown as FakeEl;

    const comp = host.findPart('decision-composer')!;
    const meta = host.findPart('decision-composer-meta')!;
    const inp = host.findPart('decision-note-input')!;
    const send = host.findAction('submit-other')!;
    const errEl = host.findPart('decision-other-error')!;
    assert.equal(comp.dataset['mode'], 'discuss');
    assert.equal(inp.placeholder, 'Something else or discuss\u2026');
    assert.equal(meta.hidden, true);
    assert.equal(errEl.hidden, true);
    assert.equal(send.disabled, true);
    assert.equal(dictMounts, 1);
    assert.equal(lastTarget?.root, comp);
    assert.equal(lastTarget?.insertBefore, send);
    assert.equal(lastTarget?.statusContainer, meta);
    assert.deepEqual(lastTarget?.inputs, [inp]);

    let beforeSubmits = 0;
    comp.addEventListener('imp-before-submit', () => { beforeSubmits += 1; });

    // Blank/whitespace keeps send disabled and rejects Enter inline with role="alert".
    inp.value = '   ';
    inp.dispatch('input');
    assert.equal(send.disabled, true);
    assert.equal(send.hasAttribute('data-ready'), false);
    inp.dispatch('keydown', { key: 'Enter', isComposing: false, preventDefault: () => {} });
    assert.equal(calls.length, 0);
    assert.equal(errEl.hidden, false);
    assert.equal(meta.hidden, false);
    assert.equal(errEl.getAttribute('role'), 'alert');
    assert.match(errEl.textContent, /Enter a response/);

    // Typing clears error & arms data-ready; IME Enter is ignored.
    inp.value = 'Can we stage 10% first?';
    inp.dispatch('input');
    assert.equal(errEl.hidden, true);
    assert.equal(meta.hidden, true);
    assert.equal(send.disabled, false);
    assert.equal(send.hasAttribute('data-ready'), true);
    inp.dispatch('keydown', { key: 'Enter', isComposing: true });
    inp.dispatch('keydown', { key: 'Enter', isComposing: false, keyCode: 229 });
    assert.equal(calls.length, 0);

    // Escape stops propagation: cancels active dictation first, then clears error & blurs.
    dictActive = true;
    let prevented = false, stopped = false;
    inp.dispatch('keydown', {
      key: 'Escape',
      isComposing: false,
      preventDefault: () => { prevented = true; },
      stopPropagation: () => { stopped = true; },
    });
    assert.equal(prevented, true);
    assert.equal(stopped, true);
    assert.equal(dictCancels, 1);
    assert.equal(inp.blurred, 0);
    inp.dispatch('keydown', { key: 'Escape', isComposing: false, preventDefault: () => {}, stopPropagation: () => {} });
    assert.equal(inp.blurred, 1);

    // Submit via Enter stops dictation, fires start_discussion with message, and guards double-submit in flight.
    inp.dispatch('keydown', { key: 'Enter', isComposing: false, preventDefault: () => {} });
    send.dispatch('click');
    assert.equal(beforeSubmits, 1);
    assert.equal(calls.length, 1);
    assert.equal(calls[0]!.id, 'start_discussion');
    assert.equal(calls[0]!.resolves, false);
    assert.equal(calls[0]!.body['message'], 'Can we stage 10% first?');
    assert.equal(send.getAttribute('aria-busy'), 'true');
    assert.equal(send.dataset['busy'], 'true');
    assert.equal(send.disabled, true);
    releaseDisc!(true);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(opened, [['msg-discuss-74824fa6f4f4e512', 'ops']]);
    assert.equal(inp.value, '');
    assert.equal(send.getAttribute('aria-busy'), 'false');
    assert.equal(send.dataset['busy'], 'false');

    // Busy disposes dictation target & disables input/options/send; un-busy re-binds; abort/clear disposes.
    renderCanonicalDecisionCard(dictDoc, base, {
      host: host as unknown as HTMLElement, channel: 'ops', expectedVersion: 3, busy: true, signal: ac.signal,
      onAction: () => true, onOpenThread: () => {},
    });
    assert.equal(dictDestroys, 1);
    assert.equal(inp.disabled, true);
    renderCanonicalDecisionCard(dictDoc, base, {
      host: host as unknown as HTMLElement, channel: 'ops', expectedVersion: 3, busy: false, signal: ac.signal,
      onAction: () => true, onOpenThread: () => {},
    });
    assert.equal(dictMounts, 2);
    assert.equal(inp.disabled, false);
    // 1-click option also emits imp-before-submit; abort disposes dictation target.
    host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!.dispatch('click');
    assert.equal(beforeSubmits, 2);
    ac.abort();
    assert.equal(dictDestroys, 2);
    stopObs();

    // Seeded thread appends **Reply:** only when initialMessage is non-empty.
    const plainSeed = formatDecisionDiscussionSeed('Pick mode', 'Ctx', [{ id: 'a', label: 'Auto' }], 'a');
    assert.equal(formatDecisionDiscussionSeed('Pick mode', 'Ctx', [{ id: 'a', label: 'Auto' }], 'a', '   '), plainSeed);
    assert.equal(
      formatDecisionDiscussionSeed('Pick mode', 'Ctx', [{ id: 'a', label: 'Auto' }], 'a', 'Stage 10%'),
      `${plainSeed}\n\n**Reply:** Stage 10%`,
    );
    const seededCommit = buildCanonicalDecisionRespondCommit(
      {
        id: 'inb-dec-42', owner: 'agent:lead', tags: ['inbox', 'status:pending', 'decision:v1'], version: 3,
        body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', decision_packet: { headline: 'Pick mode', context: 'Ctx', options: [{ id: 'a', label: 'Auto' }] } },
      },
      { action: 'start_discussion', channel: 'ops', message: 'Stage 10%', expected_version: 3 },
      'human:owner',
      1_000,
    );
    assert.equal(seededCommit.ok && seededCommit.changed, true);
    if (seededCommit.ok) {
      const msgPut = seededCommit.ops.find((o) => (o['PutNode'] as { id?: string } | undefined)?.id === 'msg-discuss-74824fa6f4f4e512')!['PutNode'] as { body: Record<string, unknown> };
      assert.match(String(msgPut.body['body']), /\*\*Reply:\*\* Stage 10%$/);
      const discEv = seededCommit.ops.find((o) => (o['EmitEvent'] as { kind?: string } | undefined)?.kind === 'decision.discussion_started')!['EmitEvent'] as { payload: Record<string, unknown> };
      assert.equal(discEv.payload['message'], 'Stage 10%');
    }

    // Discussing state keeps options live, puts Open thread → in banner, and switches composer to custom-reply resolve.
    const discCalls: DecisionActionSpec[] = [];
    const discHost = renderCanonicalDecisionCard(
      doc,
      { ...base, decision_status: 'clarifying', discussion_thread_id: 'msg-discuss-74824fa6f4f4e512' },
      { channel: 'ops', expectedVersion: 4, onAction: (sp) => { discCalls.push(sp); return true; }, onOpenThread: (tid, ch) => opened.push([tid, ch]) },
    ) as unknown as FakeEl;
    const discBanner = discHost.findPart('decision-discussing-banner')!;
    assert.ok(discBanner);
    assert.equal(discBanner.findAction('open-discussion-thread')?.textContent, 'Open thread \u2192');
    assert.equal(discHost.findAll((e) => e.dataset['action'] === 'choose-option').length, 2);
    assert.equal(discHost.findPart('decision-composer')?.dataset['mode'], 'other');
    const discInp = discHost.findPart('decision-note-input')!;
    assert.equal(discInp.placeholder, 'Custom reply to decide\u2026');
    discInp.value = 'Custom plan';
    discInp.dispatch('input');
    discHost.findAction('submit-other')!.dispatch('click');
    assert.deepEqual(discCalls[0]?.body, { action: 'decide', other_direction: 'Custom plan', expected_version: 4 });
    discHost.findAction('open-discussion-thread')!.dispatch('imp-action');
    assert.equal(opened.length, 2);

    // Terminal states show badge + chosen/quoted text, hide composer, retain Open thread →.
    for (const [st, extra, expectRe] of [
      ['answered', { chosen_option_id: 'b' }, /Answered.*Manual check/],
      ['resolved', { answer_text: 'Use <b>staged</b> rollout' }, /Resolved.*\u201cUse <b>staged<\/b> rollout\u201d/],
      ['cancelled', { close_reason: 'No longer needed' }, /Cancelled.*No longer needed/],
      ['superseded', {}, /Superseded.*Closed without action/],
    ] as const) {
      const th = renderCanonicalDecisionCard(
        doc,
        { ...base, decision_status: st, discussion_thread_id: 'msg-discuss-74824fa6f4f4e512', ...extra },
        { onAction: () => true, onOpenThread: () => {} },
      ) as unknown as FakeEl;
      assert.match(th.findPart('decision-resolved-banner')?.textContent ?? '', expectRe);
      assert.equal(th.findPart('decision-composer'), undefined);
      assert.equal(th.findAll((e) => e.dataset['action'] === 'choose-option').length, 0);
      assert.ok(th.findAction('open-discussion-thread'));
      assert.equal(th.findAll((e) => e.tagName === 'B').length, 0);
    }

    // Legacy 0-option decision: no empty options container, inline composer directly (discuss -> other once discussing).
    const legHost = renderCanonicalDecisionCard(
      doc,
      { ...base, options: [], recommended_option_id: undefined },
      { legacy: true, onAction: () => true, onOpenThread: () => {} },
    ) as unknown as FakeEl;
    assert.equal(legHost.findPart('decision-options'), undefined);
    assert.equal(legHost.findPart('decision-composer')?.dataset['mode'], 'discuss');
    assert.ok(legHost.findPart('decision-note-input'));
    assert.ok(legHost.findAction('submit-other'));
    assert.equal(legHost.findAction('ask-question'), undefined);

    // Snooze menu ARIA is gated on snoozeMenuId; direct snooze honors snoozeLabel; dockSnooze only on hideHeadline + plain Snooze.
    const directSnz = renderCanonicalDecisionCard(doc, base, { snoozeLabel: 'Snooze 3h', onSnooze: () => {} }) as unknown as FakeEl;
    assert.equal(directSnz.findAction('snooze')?.textContent, 'Snooze 3h');
    assert.equal(directSnz.findAction('snooze')?.getAttribute('aria-haspopup'), null);
    assert.equal(directSnz.findAction('snooze')?.getAttribute('aria-expanded'), null);
    assert.equal(directSnz.dataset['dockSnooze'], undefined);
    const menuSnz = renderCanonicalDecisionCard(doc, base, { hideHeadline: true, snoozeMenuId: 'snz-1', onSnooze: () => {} }) as unknown as FakeEl;
    assert.equal(menuSnz.findAction('snooze')?.getAttribute('aria-haspopup'), 'menu');
    assert.equal(menuSnz.findAction('snooze')?.getAttribute('aria-controls'), 'snz-1');
    assert.equal(menuSnz.dataset['dockSnooze'], 'true');
    const pingSnz = renderCanonicalDecisionCard(doc, base, { hideHeadline: true, onPingLead: () => {}, onSnooze: () => {} }) as unknown as FakeEl;
    assert.equal(pingSnz.dataset['dockSnooze'], undefined);
  });

  it('projects & discloses metadata.policy_grant, guards policyNode fail-closed, and exposes door/hasPolicyGrant', () => {
    const mkNode = (extraBody: Record<string, unknown> = {}, optsOverride?: readonly Record<string, unknown>[]) => ({
      id: 'inb-pg-1',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:alice', 'attention:decision'],
      version: 3,
      body: {
        status: 'pending',
        decision_status: 'open',
        inbox_kind: 'decision_request',
        decision_packet: {
          headline: 'Approve protected-root edit?',
          context: 'Needed to fix event hook ordering.',
          options: optsOverride ?? [
            { id: 'approve', label: 'Approve grant', door: 'one_way', what_happens_next: 'Unblocks worker.' },
            { id: 'abandon', label: 'Abandon slice', door: 'one_way', what_happens_next: 'Drops pending change.' },
            { id: 'decline', label: 'Decline', door: 'two_way', summary: 'Keep task parked.' },
          ],
        },
        ...extraBody,
      },
    });
    const serializeDom = (n: FakeNode): unknown => {
      if (n instanceof FakeEl) {
        return {
          tag: n.tagName,
          cls: n.className,
          title: n.title,
          hidden: n.hidden,
          dataset: { ...n.dataset },
          attrs: [...n.attrs.entries()].sort(([a], [b]) => a.localeCompare(b)),
          children: n.childNodes.map(serializeDom),
        };
      }
      return n.nodeValue;
    };

    // 1. Pinned option_id vs. unpinned grant vs. two_way option.
    const pinnedGrant = {
      task_id: 'task-927',
      origin_message_id: 'msg-orig-1',
      roots: ['core'] as const,
      option_id: 'approve',
      wait_target: 'external:core-root-grant',
      reason: 'owner sign-off',
    };
    const pinnedDec = projectCanonicalDecisionNode(mkNode({ metadata: { policy_grant: pinnedGrant } }))!;
    assert.ok(pinnedDec);
    assert.equal(isCanonicalDecision(pinnedDec), true);
    assert.deepEqual(pinnedDec.policy_grant, pinnedGrant);

    const [optApprove, optAbandon, optDecline] = pinnedDec.options as [
      CanonicalDecisionData['options'][number],
      CanonicalDecisionData['options'][number],
      CanonicalDecisionData['options'][number],
    ];
    const actApprove = buildCanonicalDecisionAction(pinnedDec, { kind: 'choose', option: optApprove }, 3);
    assert.equal(actApprove.door, 'one_way');
    assert.equal(
      actApprove.confirm?.message,
      `Grants protected root core for task-927 in ${PROTECTED_ROOT_APPROVALS_NODE_ID}. Unblocks worker.`,
    );
    const actAbandon = buildCanonicalDecisionAction(pinnedDec, { kind: 'choose', option: optAbandon }, 3);
    assert.equal(actAbandon.door, 'one_way');
    assert.equal(actAbandon.confirm?.message, 'Drops pending change.');
    assert.equal(actAbandon.confirm?.message.includes(PROTECTED_ROOT_APPROVALS_NODE_ID), false);
    const actDecline = buildCanonicalDecisionAction(pinnedDec, { kind: 'choose', option: optDecline }, 3);
    assert.equal(actDecline.door, 'two_way');
    assert.equal(actDecline.confirm, undefined);

    const doc = makeFakeDoc();
    const pinnedHost = renderCanonicalDecisionCard(doc, pinnedDec, { onAction: () => true }) as unknown as FakeEl;
    const pinnedRows = pinnedHost.findAll((e) => e.dataset['part'] === 'decision-option');
    const approveBadge = pinnedRows[0]!.findPart('decision-policy-grant-badge')!;
    assert.ok(approveBadge);
    assert.equal(approveBadge.tagName, 'IMP-BADGE');
    assert.equal(approveBadge.getAttribute('size'), 'sm');
    assert.equal(approveBadge.getAttribute('tone'), 'warn');
    assert.equal(approveBadge.getAttribute('dir'), 'auto');
    assert.equal(approveBadge.textContent, 'Grants core for task-927');
    assert.equal(approveBadge.title, `Grants protected root core for task-927 in ${PROTECTED_ROOT_APPROVALS_NODE_ID}.`);
    assert.equal(approveBadge.children.length, 0, 'plain-text DOM only');
    assert.equal(pinnedRows[1]!.findPart('decision-policy-grant-badge'), undefined, 'non-matching one_way option excluded');
    assert.equal(pinnedRows[2]!.findPart('decision-policy-grant-badge'), undefined, 'two_way option excluded');

    // Grant pinned to a two_way option still never decorates or adds confirm on that two_way option.
    const twoWayPinned = projectCanonicalDecisionNode(
      mkNode({ metadata: { policy_grant: { ...pinnedGrant, option_id: 'decline' } } }),
    )!;
    const twoWayHost = renderCanonicalDecisionCard(doc, twoWayPinned, { onAction: () => true }) as unknown as FakeEl;
    assert.equal(twoWayHost.findAll((e) => e.dataset['part'] === 'decision-policy-grant-badge').length, 0);
    assert.equal(buildCanonicalDecisionAction(twoWayPinned, { kind: 'choose', option: twoWayPinned.options[2]! }).confirm, undefined);

    // Unpinned grant matches all and only door === 'one_way' options.
    const unpinnedGrant = { task_id: 'task-929', origin_message_id: 'msg-orig-2', roots: ['core', 'imp'] as const };
    const unpinnedDec = projectCanonicalDecisionNode(mkNode({ metadata: { policy_grant: unpinnedGrant } }))!;
    const unpinnedHost = renderCanonicalDecisionCard(doc, unpinnedDec, { onAction: () => true }) as unknown as FakeEl;
    const unpinnedRows = unpinnedHost.findAll((e) => e.dataset['part'] === 'decision-option');
    assert.equal(unpinnedRows[0]!.findPart('decision-policy-grant-badge')?.textContent, 'Grants core, imp for task-929');
    assert.equal(unpinnedRows[1]!.findPart('decision-policy-grant-badge')?.textContent, 'Grants core, imp for task-929');
    assert.equal(unpinnedRows[2]!.findPart('decision-policy-grant-badge'), undefined);
    for (const o of [unpinnedDec.options[0]!, unpinnedDec.options[1]!]) {
      const msg = buildCanonicalDecisionAction(unpinnedDec, { kind: 'choose', option: o }).confirm?.message ?? '';
      assert.ok(msg.startsWith(`Grants protected roots core, imp for task-929 in ${PROTECTED_ROOT_APPROVALS_NODE_ID}.`));
      assert.doesNotMatch(msg, /[\r\n]/, 'avoids literal \\n escape in confirm_gate escapeApprovalText');
    }
    assert.equal(buildCanonicalDecisionAction(unpinnedDec, { kind: 'choose', option: unpinnedDec.options[2]! }).confirm, undefined);

    // 2. Agent-authored prose cannot suppress or inject markup into disclosure (present, empty, and XSS payload).
    const xssTask = 'task-<img src=x onerror=alert(1)>';
    const xssDec = projectCanonicalDecisionNode(
      mkNode(
        {
          metadata: { policy_grant: { task_id: xssTask, origin_message_id: 'msg-x', roots: ['core', 'imp'] } },
          decision_packet: {
            headline: 'Approve?',
            context: '',
            options: [
              { id: 'empty', label: 'Empty prose', door: 'one_way', what_happens_next: '' },
              { id: 'noisy', label: 'Noisy prose', door: 'one_way', what_happens_next: '<b>Harmless</b> no-op.' },
            ],
          },
        },
      ),
    )!;
    const expectedXssPrefix = `Grants protected roots core, imp for ${xssTask} in ${PROTECTED_ROOT_APPROVALS_NODE_ID}.`;
    assert.equal(
      buildCanonicalDecisionAction(xssDec, { kind: 'choose', option: xssDec.options[0]! }).confirm?.message,
      expectedXssPrefix,
    );
    assert.equal(
      buildCanonicalDecisionAction(xssDec, { kind: 'choose', option: xssDec.options[1]! }).confirm?.message,
      `${expectedXssPrefix} <b>Harmless</b> no-op.`,
    );
    const xssHost = renderCanonicalDecisionCard(doc, xssDec, { onAction: () => true }) as unknown as FakeEl;
    assert.equal(xssHost.findAll((e) => e.tagName === 'IMG' || e.tagName === 'B').length, 0);
    const xssBadge = xssHost.findPart('decision-policy-grant-badge')!;
    assert.equal(xssBadge.childNodes.length, 1);
    assert.equal(xssBadge.childNodes[0]?.nodeType, 3);
    assert.equal(xssBadge.textContent, `Grants core, imp for ${xssTask}`);

    // Re-rendering the same host when policy_grant changes refreshes the badge (sig includes policy_grant).
    const sharedHost = doc.createElement('div') as unknown as FakeEl;
    renderCanonicalDecisionCard(doc, pinnedDec, { host: sharedHost as unknown as HTMLElement });
    assert.equal(sharedHost.findPart('decision-policy-grant-badge')?.textContent, 'Grants core for task-927');
    renderCanonicalDecisionCard(doc, unpinnedDec, { host: sharedHost as unknown as HTMLElement });
    assert.equal(sharedHost.findPart('decision-policy-grant-badge')?.textContent, 'Grants core, imp for task-929');

    // 3. Truncated or malformed policyNode vs. absent (null) / deleted / valid policyNode.
    const pgNode = mkNode({ metadata: { policy_grant: pinnedGrant } });
    const mkPol = (body: unknown, extra: Record<string, unknown> = {}) => ({
      id: PROTECTED_ROOT_APPROVALS_NODE_ID,
      owner: 'human:owner',
      tags: ['kind:policy'],
      version: 14,
      body: body as Readonly<Record<string, unknown>>,
      ...extra,
    });
    for (const pn of [null, mkPol({ body_truncated: true, schema_version: 2, grants: 'bad' }, { deleted: true })]) {
      const r = buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000, { policyNode: pn });
      assert.equal(r.ok, true);
      if (r.ok) {
        assert.deepEqual(r.preconditions[1], { NodeVersion: { id: PROTECTED_ROOT_APPROVALS_NODE_ID, expected: 0 } });
        const polPut = r.ops[0] as { PutNode: { body: { schema_version: number; grants: Array<Record<string, unknown>> } } };
        assert.equal(polPut.PutNode.body.schema_version, 1);
        assert.equal(polPut.PutNode.body.grants.length, 1);
        assert.equal(polPut.PutNode.body.grants[0]!['task_id'], 'task-927');
      }
    }
    const rUndefPol = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000, { policyNode: undefined },
    );
    assert.equal(rUndefPol.ok, false);
    if (!rUndefPol.ok) assert.equal(rUndefPol.code, 'E_POLICY_NODE_REQUIRED');

    const rPolTrunc = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000,
      { policyNode: mkPol({ body_truncated: true, schema_version: 1, grants: [] }) },
    );
    assert.equal(rPolTrunc.ok, false);
    assert.equal('ops' in rPolTrunc, false);
    if (!rPolTrunc.ok) {
      assert.equal(rPolTrunc.status, 409);
      assert.equal(rPolTrunc.code, 'E_BODY_TRUNCATED');
      assert.match(rPolTrunc.error, /policy:flywheel\.protected_root_approvals/);
    }

    for (const badBody of [
      null,
      'corrupt',
      { schema_version: 2, grants: [] },
      { schema_version: null, grants: [] },
      { schema_version: '1', grants: [] },
      { schema_version: 1, grants: 'bad' },
      { schema_version: 1, grants: null },
      { schema_version: 1, grants: [null] },
      { schema_version: 1, grants: [[]] },
      { schema_version: 1, grants: [{ task_id: 'task-1' }, 'oops'] },
    ]) {
      const rBad = buildCanonicalDecisionRespondCommit(
        pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000,
        { policyNode: mkPol(badBody) },
      );
      assert.equal(rBad.ok, false, `expected fail-closed for ${JSON.stringify(badBody)}`);
      assert.equal('ops' in rBad, false);
      if (!rBad.ok) {
        assert.equal(rBad.status, 400);
        assert.equal(rBad.code, 'E_VALIDATION');
      }
    }

    // Valid existing policyNode preserves prior grants and allows omitted schema_version/grants.
    const rKeep = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000,
      { policyNode: mkPol({ schema_version: 1, grants: [{ task_id: 'task-100', roots: ['imp'] }] }) },
    );
    assert.equal(rKeep.ok, true);
    if (rKeep.ok) {
      assert.deepEqual(rKeep.preconditions[1], { NodeVersion: { id: PROTECTED_ROOT_APPROVALS_NODE_ID, expected: 14 } });
      const polPut = rKeep.ops[0] as { PutNode: { body: { grants: Array<Record<string, unknown>> } } };
      assert.deepEqual(polPut.PutNode.body.grants.map((g) => g['task_id']), ['task-100', 'task-927']);
    }
    const rEmptyObj = buildCanonicalDecisionRespondCommit(
      pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000,
      { policyNode: mkPol({}) },
    );
    assert.equal(rEmptyObj.ok, true);

    // 4. Malformed metadata.policy_grant & isCanonicalDecision compatibility + identical non-grant DOM.
    const plainDec = projectCanonicalDecisionNode(mkNode())!;
    assert.equal('policy_grant' in plainDec, false);
    assert.equal(isCanonicalDecision(plainDec), true);
    const plainHost = renderCanonicalDecisionCard(doc, plainDec, { onAction: () => true }) as unknown as FakeEl;
    assert.equal(plainHost.findAll((e) => e.dataset['part'] === 'decision-policy-grant-badge').length, 0);
    const plainApproveBadges = plainHost.findAll((e) => e.dataset['part'] === 'decision-option')[0]!
      .findAll((e) => e.tagName === 'IMP-BADGE');
    assert.deepEqual(plainApproveBadges.map((b) => b.dataset['part']), ['decision-door-badge']);
    const plainDom = serializeDom(plainHost);

    for (const badGrant of [
      'nope',
      [],
      { task_id: '', origin_message_id: 'm', roots: ['core'] },
      { task_id: 't', origin_message_id: 'm', roots: [] },
      { task_id: 't', origin_message_id: 'm', roots: ['ui'] },
      { task_id: 't', origin_message_id: 'm', roots: ['core', 'core'] },
      { task_id: 't', origin_message_id: 'm', roots: [Object.create(null)] },
      { task_id: 't', origin_message_id: 'm', roots: ['core'], option_id: '   ' },
      { task_id: 't', origin_message_id: 'm', roots: ['core'], option_id: 123 },
      { task_id: 't', origin_message_id: 'm', roots: ['core'], reason: 'x'.repeat(513) },
    ]) {
      const badNode = mkNode({ metadata: { policy_grant: badGrant } });
      const proj = projectCanonicalDecisionNode(badNode)!;
      assert.equal('policy_grant' in proj, false);
      assert.equal(isCanonicalDecision(proj), true);
      const projHost = renderCanonicalDecisionCard(doc, proj, { onAction: () => true }) as unknown as FakeEl;
      assert.deepEqual(serializeDom(projHost), plainDom);
      const rBad = buildCanonicalDecisionRespondCommit(
        badNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000, { policyNode: null },
      );
      assert.equal(rBad.ok, false);
      if (!rBad.ok) {
        assert.equal(rBad.status, 400);
        assert.equal(rBad.code, 'E_VALIDATION');
      }
    }

    // 5. Resolved door / hasPolicyGrant across actions (including idempotent replay & non-matching one_way).
    const assertDoor = (
      res: ReturnType<typeof buildCanonicalDecisionRespondCommit>,
      door: 'two_way' | 'one_way',
      hasPolicyGrant: boolean,
    ) => {
      assert.equal(res.ok, true);
      if (res.ok) {
        assert.equal(res.door, door);
        assert.equal(res.hasPolicyGrant, hasPolicyGrant);
      }
    };
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'ask_question', question: 'Why core?' }, 'human:alice', 6000), 'two_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'cancel', reason: 'no longer needed' }, 'human:alice', 6000), 'two_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'start_discussion' }, 'human:alice', 6000), 'two_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'decline' }, 'human:alice', 6000), 'two_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', other_direction: 'Use plugin hook' }, 'human:alice', 6000), 'two_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(mkNode(), { action: 'decide', option_id: 'approve' }, 'human:alice', 6000), 'one_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'abandon' }, 'human:alice', 6000), 'one_way', false);
    assertDoor(buildCanonicalDecisionRespondCommit(pgNode, { action: 'decide', option_id: 'approve' }, 'human:alice', 6000, { policyNode: null }), 'one_way', true);
    // Idempotent replay short-circuits before E_POLICY_NODE_REQUIRED and preserves resolved door/hasPolicyGrant.
    const answeredPg = mkNode({
      status: 'responded',
      decision_status: 'answered',
      chosen_option_id: 'approve',
      resolution_client_op_id: 'op-pg-1',
      metadata: { policy_grant: pinnedGrant },
    });
    const replay = buildCanonicalDecisionRespondCommit(
      answeredPg, { action: 'decide', option_id: 'approve', client_op_id: 'op-pg-1' }, 'human:alice', 6000,
    );
    assertDoor(replay, 'one_way', true);
    if (replay.ok) assert.equal(replay.changed, false);
  });

  it('restores trigger focus after cancelled or rejected async onAction without stealing moved focus or focusing dead/disabled triggers', async () => {
    const flush = async (): Promise<void> => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    };
    const mkDec = (): CanonicalDecisionData => ({
      decision_id: 'inb-dec-focus-1',
      decision_status: 'open',
      headline: 'Approve irreversible rollout?',
      context: 'Confirms focus restoration when async one-way confirm gates are dismissed or fail.',
      options: [
        { id: 'opt-one-way', label: 'Roll out permanently', door: 'one_way' },
        { id: 'opt-two-way', label: 'Keep staged', door: 'two_way' },
      ],
      recommended_option_id: 'opt-two-way',
    });

    // 1. Async cancel (false) when onAction synchronously steals focus into a modal confirm-gate
    //    and restores while the option button is still disabled -> runCardSubmit restores focus
    //    with { preventScroll: true } after syncCardBusy re-enables it; duplicate click ignored while pending.
    {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      const modalBtn = doc.createElement('button') as unknown as FakeEl;
      body.appendChild(modalBtn);
      let calls = 0;
      let resolveAct!: (ok: boolean) => void;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: () => {
          calls += 1;
          // Simulate <imp-confirm-gate> synchronously taking focus before runCardSubmit runs.
          modalBtn.focus();
          return new Promise<boolean>((res) => {
            resolveAct = (ok) => {
              // Simulate confirmGate._onClosed() calling _restoreOpener() synchronously BEFORE res(false),
              // while the triggering option button is still disabled (so focus falls back to document.body).
              modalBtn.blur();
              optBtn.focus(); // no-op while disabled
              res(ok);
            };
          });
        },
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!;
      optBtn.focus();
      const beforeFocus = optBtn.focused;
      optBtn.dispatch('click');
      assert.equal(optBtn.disabled, true, 'option button disabled while pending');
      optBtn.dispatch('click');
      assert.equal(calls, 1, 'duplicate click ignored while pending');

      resolveAct(false);
      assert.equal(doc.activeElement, doc.body, 'pre-then activeElement fell back to body while disabled');
      await flush();
      assert.equal(optBtn.disabled, false);
      assert.equal(doc.activeElement, optBtn as unknown as Element, 'focus restored to invoking option trigger on cancel');
      assert.equal(optBtn.focused, beforeFocus + 1);
      assert.deepEqual(optBtn.lastFocusOpts, { preventScroll: true });
    }

    // 2. Async rejection restores focus when activeElement is null or documentElement.
    for (const fallback of ['null', 'documentElement'] as const) {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      let rejectAct!: (err: Error) => void;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: () => new Promise<boolean>((_, rej) => { rejectAct = rej; }),
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!;
      optBtn.focus();
      optBtn.dispatch('click');
      if (fallback === 'null') optBtn.ownerDoc!.activeElement = null;
      else optBtn.ownerDoc!.activeElement = optBtn.ownerDoc!.documentElement;
      rejectAct(new Error('409 conflict'));
      await flush();
      assert.equal(optBtn.disabled, false);
      assert.equal(doc.activeElement, optBtn as unknown as Element, `focus restored on rejection from ${fallback}`);
      assert.deepEqual(optBtn.lastFocusOpts, { preventScroll: true });
    }

    // 3. User moved focus to another interactive element -> never steal focus.
    {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      const otherInput = doc.createElement('input') as unknown as FakeEl;
      body.appendChild(otherInput);
      let resolveAct!: (ok: boolean) => void;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: () => new Promise<boolean>((res) => { resolveAct = res; }),
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!;
      optBtn.focus();
      const beforeFocus = optBtn.focused;
      optBtn.dispatch('click');
      otherInput.focus();
      resolveAct(false);
      await flush();
      assert.equal(doc.activeElement, otherInput as unknown as Element, 'must not steal focus from another active control');
      assert.equal(optBtn.focused, beforeFocus);
    }

    // 4. Disconnected, hidden, inert, or still-busy-disabled trigger -> no throw and no focus.
    for (const deadMode of ['disconnected', 'hidden', 'inert', 'still-busy'] as const) {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      let resolveAct!: (ok: boolean) => void;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: () => new Promise<boolean>((res) => { resolveAct = res; }),
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!;
      optBtn.focus();
      const beforeFocus = optBtn.focused;
      optBtn.dispatch('click');
      if (deadMode === 'disconnected') {
        optBtn.remove();
      } else if (deadMode === 'hidden') {
        host.hidden = true;
      } else if (deadMode === 'inert') {
        host.inert = true;
      } else {
        renderCanonicalDecisionCard(doc, mkDec(), {
          host: host as unknown as HTMLElement,
          busy: true,
          onAction: () => false,
        });
      }
      resolveAct(false);
      await flush();
      assert.equal(doc.activeElement, doc.body, `${deadMode} trigger must not receive focus`);
      assert.equal(optBtn.focused, beforeFocus, `${deadMode} trigger must not call focus()`);
    }

    // 5. ok === true on option button does not refocus the option trigger; composer keepFocus still works.
    {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      let resolveOpt!: (ok: boolean) => void;
      let resolveComposer!: (ok: boolean) => void;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: (sp) => new Promise<boolean>((res) => {
          if (sp.body['action'] === 'decide' && typeof sp.body['option_id'] === 'string') resolveOpt = res;
          else resolveComposer = res;
        }),
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[1]!;
      optBtn.focus();
      const beforeOptFocus = optBtn.focused;
      optBtn.dispatch('click');
      assert.equal(doc.activeElement, doc.body);
      resolveOpt(true);
      await flush();
      assert.equal(doc.activeElement, doc.body, 'ok === true on option button must not yank focus back');
      assert.equal(optBtn.focused, beforeOptFocus);

      // Composer Enter submit with ok === true still delegates to settleComposerFocusAfterSend (retains input focus).
      const inp = host.findPart('decision-note-input')!;
      inp.value = 'Custom direction';
      inp.dispatch('input');
      inp.focus();
      const beforeInpFocus = inp.focused;
      inp.dispatch('keydown', { key: 'Enter', isComposing: false, preventDefault: () => {} });
      assert.equal(inp.disabled, true);
      assert.equal(doc.activeElement, doc.body);
      resolveComposer(true);
      await flush();
      assert.equal(inp.value, '');
      assert.equal(doc.activeElement, inp as unknown as Element, 'composer keepFocus still restores input focus on ok === true');
      assert.equal(inp.focused, beforeInpFocus + 1);
    }

    // 6. Synchronous false return does not unexpectedly alter focus.
    {
      const doc = makeFakeDoc();
      const body = doc.body as unknown as FakeEl;
      const host = renderCanonicalDecisionCard(doc, mkDec(), {
        onAction: () => false,
      }) as unknown as FakeEl;
      body.appendChild(host);
      const optBtn = host.findAll((e) => e.dataset['action'] === 'choose-option')[0]!;
      const beforeFocus = optBtn.focused;
      optBtn.dispatch('click');
      assert.equal(optBtn.disabled, false);
      assert.equal(optBtn.focused, beforeFocus, 'synchronous false return leaves focus untouched');
    }
  });
});
