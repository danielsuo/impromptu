// Unit & contract tests for shared lazy @imp/components/decision_card (ui/components/decision_card.{ts,css}).
// Verifies DOM-less Node import safety, setDecisionLine round-trips & lineSig no-op stability,
// renderDecisionPacket deduplication (exact recommendation matching, stacked/inline layouts,
// formatText & rich-text renderValue hooks, zero I/O), EXTRA_UI_{JS,CSS} laziness, CEM/llms.txt
// parity, and CSS contract (no mobile display:none hiding, logical properties, forced-colors).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';
import {
  type AnsweredDecisionData,
  type CanonicalDecisionData,
  type DecisionActionSpec,
  type DecisionMenuLike,
  IMP_DECISION_CARD_TAG,
  ImpDecisionCard,
  buildAnsweredPingAction,
  buildCanonicalDecisionAction,
  buildDecisionSnoozePresets,
  defineDecisionCard,
  isDuplicateDecisionText,
  normalizeDecisionText,
  renderAnsweredDecisionStrip,
  renderCanonicalDecisionCard,
  renderDecisionPacket,
  resolveDecisionActionIcon,
  sanitizeDecisionEvidenceUrl,
  setDecisionLine,
  syncCanonicalDecisionHost,
  toggleDecisionSnoozeMenu,
} from '../components/decision_card.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const REPO_DIR = resolve(UI_DIR, '..');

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

class FakeEl implements FakeNode {
  readonly nodeType = 1;
  nodeValue: string | null = null;
  readonly tagName: string;
  className = '';
  hidden = false;
  title = '';
  id = '';
  type = '';
  value = '';
  placeholder = '';
  open = false;
  disabled = false;
  focused = 0;
  ownerDoc: { activeElement: FakeEl | null } | null = null;
  dataset: Record<string, string> = {};
  childNodes: FakeNode[] = [];
  attrs = new Map<string, string>();
  listeners = new Map<string, Array<(ev: unknown) => void>>();
  constructor(tag: string, ownerDoc: { activeElement: FakeEl | null } | null = null) {
    this.tagName = tag.toUpperCase();
    this.ownerDoc = ownerDoc;
  }
  get firstChild(): FakeNode | null { return this.childNodes[0] ?? null; }
  get children(): FakeEl[] { return this.childNodes.filter((n): n is FakeEl => n instanceof FakeEl); }
  get textContent(): string { return this.childNodes.map((n) => n.textContent).join(''); }
  set textContent(v: string) { this.childNodes = v ? [new FakeText(v)] : []; }
  append(...nodes: Array<FakeNode | string>): void {
    for (const n of nodes) this.childNodes.push(typeof n === 'string' ? new FakeText(n) : n);
  }
  appendChild<T extends FakeNode>(node: T): T { this.childNodes.push(node); return node; }
  replaceChildren(...nodes: Array<FakeNode | string>): void {
    this.childNodes = nodes.map((n) => (typeof n === 'string' ? new FakeText(n) : n));
  }
  addEventListener(type: string, fn: (ev: unknown) => void): void {
    const arr = this.listeners.get(type) ?? [];
    arr.push(fn);
    this.listeners.set(type, arr);
  }
  dispatch(type: string, ev: unknown = {}): void {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
  }
  focus(): void {
    this.focused += 1;
    if (this.ownerDoc) this.ownerDoc.activeElement = this;
  }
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
  }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k === 'title') this.title = '';
  }
}

function makeFakeDoc(): Document {
  const state: { activeElement: FakeEl | null } = { activeElement: null };
  return {
    get activeElement() { return state.activeElement; },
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

    // Pure zero-I/O check (flywheel_render.ts purity compatibility).
    assert.doesNotMatch(tsSrc, /\b(?:fetch|EventSource|WebSocket|localStorage|sessionStorage)\b/);
    assert.doesNotMatch(tsSrc, /innerHTML|outerHTML|insertAdjacentHTML/);
    assert.doesNotMatch(tsSrc, /:\s*any\b|@ts-/);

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

    // Options: >40 chars untruncated, primary strictly on opt-b (recommended_option_id).
    const opts = host.findAll((e) => e.dataset['part'] === 'decision-option');
    assert.equal(opts.length, 2);
    assert.equal(opts[0]!.dataset['recommended'], undefined);
    assert.equal(opts[0]!.dataset['door'], 'one_way');
    assert.equal(opts[0]!.findPart('decision-option-label')?.textContent, longOptA);
    assert.equal(opts[0]!.findAction('choose-option')?.textContent, `Choose ${longOptA}`);
    assert.equal(opts[0]!.findAction('choose-option')?.dataset['primary'], 'false');
    assert.equal(opts[1]!.dataset['recommended'], 'true');
    assert.equal(opts[1]!.dataset['door'], 'two_way');
    assert.equal(opts[1]!.findPart('decision-option-label')?.textContent, longOptB);
    assert.equal(opts[1]!.findAction('choose-option')?.textContent, `Choose ${longOptB}`);
    assert.equal(opts[1]!.findAction('choose-option')?.dataset['primary'], 'true');
    assert.match(opts[1]!.textContent, /Eliminates split-brain snooze state/);
    assert.match(opts[1]!.textContent, /Retires per-viewer local overlay/);
    assert.match(opts[1]!.textContent, /share one snooze clock/);

    // Empty Ask a question focuses input without posting.
    const inp = host.findAll((e) => e.tagName === 'INPUT')[0]!;
    assert.equal(inp.placeholder, 'Add a note...');
    host.findAction('ask-question')!.dispatch('imp-action');
    assert.equal(sent.length, 0);
    assert.equal(inp.focused, 1);

    // Failed Ask a question retains draft; succeeding clears draft and posts resolves: false.
    inp.value = 'Does this preserve existing task tags?';
    inp.dispatch('input');
    nextResult = false;
    host.findAction('ask-question')!.dispatch('imp-action');
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(inp.value, 'Does this preserve existing task tags?');
    assert.deepEqual(sent[0], {
      id: 'ask_question',
      label: 'Ask a question',
      door: 'two_way',
      method: 'POST',
      path: '/api/inbox/inb-dec-42/respond',
      body: { action: 'ask_question', question: 'Does this preserve existing task tags?', expected_version: 7 },
      resolves: false,
    });

    nextResult = true;
    host.findAction('ask-question')!.dispatch('imp-action');
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(inp.value, '');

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

    // Choose <Option> with note & Other direction & Snooze.
    const inp2 = host.findAll((e) => e.tagName === 'INPUT')[0]!;
    inp2.value = 'Ship after S2b';
    inp2.dispatch('input');
    host.findAll((e) => e.dataset['action'] === 'choose-option')[1]!.dispatch('imp-action');
    await Promise.resolve();
    await Promise.resolve();
    assert.deepEqual(sent.at(-1)?.body, {
      action: 'decide',
      option_id: 'opt-b',
      note: 'Ship after S2b',
      expected_version: 7,
    });
    const oneWaySpec = buildCanonicalDecisionAction(makeDecision(), { kind: 'choose', option: makeDecision().options[0]! }, 7);
    assert.equal(oneWaySpec.door, 'one_way');
    assert.ok(oneWaySpec.confirm?.title.includes(longOptA));

    inp2.value = 'Defer until next milestone';
    inp2.dispatch('input');
    host.findAction('other-direction')!.dispatch('imp-action');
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
});
