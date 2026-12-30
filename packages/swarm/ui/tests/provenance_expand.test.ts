// Focused unit tests for the in-modal expanded provenance node view, full blocker/DAG projection,
// Back/Escape stack, preserveDom live SSE updates, and lazy /api/read Snapshot hydration.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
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

import type { ImpClient } from '../../../../clients/web/core/host/client.ts';
import type { EdgeRecord, Handle, NodeRecord } from '../../../../clients/web/core/state.ts';

const prov = await import('../provenance.ts');
const pd = await import('../provenance_detail.ts');

const NOW = 1_798_036_000_000;
const RAW_ID_RE = /\b(?:msg|node|post|thread)-[a-z0-9._-]+\b/i;

function mkWork(
  id: string,
  kind: 'task' | 'goal',
  status: string,
  body: Record<string, unknown> = {},
  extra: { ts?: number; tags?: string[]; deleted?: boolean; waiting_on?: unknown } = {},
): NodeRecord {
  const rec: Record<string, unknown> = {
    id,
    tags: [kind, `status:${status}`, 'channel:imp::flywheel', ...(extra.tags ?? [])],
    owner: 'agent:lead',
    body: { status, channel: 'imp::flywheel', ...body },
    version: 1,
    updated_at: extra.ts ?? NOW - 60_000,
    deleted: extra.deleted ?? false,
  };
  if (extra.waiting_on !== undefined) rec['waiting_on'] = extra.waiting_on;
  return rec as unknown as NodeRecord;
}

const mkEdge = (src: string, dst: string, kind: string, ts = NOW - 60_000): EdgeRecord => ({
  src,
  dst: `node:${dst}` as Handle,
  kind,
  created_at: ts,
});

interface FakeEvt {
  key?: string;
  target?: unknown;
  defaultPrevented: boolean;
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  button?: number;
  stopPropagation(): void;
  stopImmediatePropagation(): void;
  preventDefault(): void;
}

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  type = '';
  className = '';
  textContent = '';
  hidden = false;
  open = false;
  tabIndex = -1;
  scrollTop = 0;
  trigger = '';
  placement = '';
  anchor: unknown = null;
  dataset: Record<string, string> = {};
  parentElement: FakeEl | null = null;
  children: FakeEl[] = [];
  private attrs = new Map<string, string>();
  private listeners = new Map<string, Array<(e: FakeEvt) => void>>();

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  get childNodes(): FakeEl[] { return this.children; }
  get nextSibling(): FakeEl | null {
    if (!this.parentElement) return null;
    const idx = this.parentElement.children.indexOf(this);
    return idx >= 0 ? (this.parentElement.children[idx + 1] ?? null) : null;
  }
  contains(node: FakeEl | null): boolean {
    for (let cur: FakeEl | null = node; cur; cur = cur.parentElement) {
      if (cur === this) return true;
    }
    return false;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  focus(): void { this.ownerDocument.activeElement = this; }
  addEventListener(ev: string, fn: (e: FakeEvt) => void): void {
    const arr = this.listeners.get(ev) ?? [];
    arr.push(fn);
    this.listeners.set(ev, arr);
  }
  removeEventListener(ev: string, fn: (e: FakeEvt) => void): void {
    const arr = this.listeners.get(ev);
    if (arr) this.listeners.set(ev, arr.filter((x) => x !== fn));
  }
  dispatch(ev: string, init: Partial<FakeEvt> = {}): { stopped: boolean; prevented: boolean } {
    let stopped = false;
    let imm = false;
    const payload: FakeEvt = {
      ...init,
      target: this,
      defaultPrevented: false,
      stopPropagation() { stopped = true; },
      stopImmediatePropagation() { stopped = true; imm = true; },
      preventDefault() { payload.defaultPrevented = true; },
    };
    for (let cur: FakeEl | null = this; cur && !stopped; cur = cur.parentElement) {
      for (const fn of cur.listeners.get(ev) ?? []) {
        fn(payload);
        if (imm) break;
      }
    }
    return { stopped, prevented: payload.defaultPrevented };
  }
  click(init: Partial<FakeEvt> = {}): { stopped: boolean; prevented: boolean } {
    return this.dispatch('click', init);
  }
  press(): void { this.dispatch('imp-action'); }
  appendChild(c: FakeEl): FakeEl {
    if (c.parentElement) c.remove();
    c.parentElement = this;
    this.children.push(c);
    return c;
  }
  insertBefore(c: FakeEl, ref: FakeEl | null): FakeEl {
    if (!ref) return this.appendChild(c);
    if (c.parentElement) c.remove();
    const idx = this.children.indexOf(ref);
    c.parentElement = this;
    if (idx < 0) this.children.push(c);
    else this.children.splice(idx, 0, c);
    return c;
  }
  append(...cs: FakeEl[]): void { for (const c of cs) this.appendChild(c); }
  removeChild(c: FakeEl): FakeEl { c.remove(); return c; }
  remove(): void {
    if (!this.parentElement) return;
    this.parentElement.children = this.parentElement.children.filter((x) => x !== this);
    this.parentElement = null;
  }
  hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
  walk(pred: (el: FakeEl) => boolean, out: FakeEl[] = []): FakeEl[] {
    for (const c of this.children) {
      if (pred(c)) out.push(c);
      c.walk(pred, out);
    }
    return out;
  }
  findAll(cls: string): FakeEl[] { return this.walk((e) => e.hasClass(cls)); }
  byData(key: string, val?: string): FakeEl[] {
    return this.walk((e) => (val === undefined ? e.dataset[key] !== undefined : e.dataset[key] === val));
  }
  visibleText(): string {
    if (this.hidden) return '';
    return [this.textContent, ...this.children.map((c) => c.visibleText())].filter(Boolean).join(' ');
  }
  querySelector(sel: string): FakeEl | null {
    const s = sel.trim();
    const m = /^article\.swarm-entry\[data-message-id="(.+)"\]$/.exec(s);
    if (m) return this.findAll('swarm-entry').find((e) => e.dataset['messageId'] === m[1]) ?? null;
    if (s.startsWith(':scope > .')) return this.children.find((c) => c.hasClass(s.slice(10))) ?? null;
    if (s.startsWith('.')) return this.findAll(s.slice(1))[0] ?? null;
    return null;
  }
}

class FakeDoc {
  activeElement: FakeEl | null = null;
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createTextNode(text: string): FakeEl {
    const n = new FakeEl('#text', this);
    n.textContent = text;
    return n;
  }
}

const flush = async (): Promise<void> => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

describe('provenance in-modal expanded node view & DAG inspection', () => {
  it('1. expands in place, keeps list top banner intact, walks multi-hop DAG (incl. external dep), caps stack at 16, and unwinds via Back/Escape restoring scrollTop & focus', () => {
    const rootId = 'msg-root-1';
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    host.appendChild(art);

    const nodes = new Map<string, NodeRecord>();
    const put = (n: NodeRecord) => nodes.set(n.id, n);
    put(mkWork('task-1', 'task', 'blocked', {
      title: 'Ship `ui/pages` verifier gate',
      priority: 1,
      thread_id: 'node-th-1',
      origin_message_id: rootId,
      parked_reason: 'Waiting on upstream cutover.',
    }));
    put(mkWork('task-2', 'task', 'in_progress', {
      title: 'Cut over shell pages',
      dispatched_worker: 'worker-task-2',
      active_form: 'Wiring dynamic page registry',
      pending_change: '1051999',
      thread_id: 'node-th-2',
      origin_message_id: rootId,
    }));
    put(mkWork('task-3', 'task', 'done', {
      title: 'External schema prerequisite',
      submitted_change: 1051001,
      active_form: 'Stale review note that must stay hidden',
      thread_id: 'node-th-3',
    }));
    put(mkWork('task-4', 'task', 'blocked', {
      title: 'Downstream showcase',
      thread_id: 'node-th-4',
    }));
    const edges: EdgeRecord[] = [
      mkEdge('task-1', rootId, 'derived_from'),
      mkEdge('task-2', rootId, 'derived_from'),
      mkEdge('task-1', 'task-2', 'depends_on'),
      mkEdge('task-2', 'task-3', 'depends_on'),
      mkEdge('task-4', 'task-1', 'depends_on'),
      mkEdge('task-3', 'task-2', 'relates_to'),
    ];
    const proj = prov.projectDerivedWork({ workNodes: [...nodes.values()], edges });

    const ac = new AbortController();
    const navs: unknown[] = [];
    const openedTasks: string[] = [];
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: (t) => navs.push(t),
      onOpenTask: (id) => openedTasks.push(id),
      canOpenTask: () => true,
      getWorkById: () => proj.workById,
      getWorkNode: (id) => nodes.get(id),
      getWorkEdges: (id) => edges.filter((e) => e.src === id || e.dst === `node:${id}`),
      now: () => NOW,
    } as Parameters<typeof prov.createProvenanceController>[0]);

    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    const pill = art.querySelector('.swarm-prov-pill')!;
    pill.click();

    const pop = host.querySelector('.swarm-prov-popover')!;
    const body = pop.querySelector('.swarm-prov-pop-body')!;
    const topNote = pop.byData('part', 'blocked-note')[0]!;
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'list');
    assert.equal(topNote.hidden, false, 'list-view top blocked summary banner stays visible');
    assert.equal(topNote.dataset['tone'], 'danger');
    assert.match(topNote.textContent, /^1 task is in Blocked status/);

    const listRows = body.findAll('swarm-prov-pop-item');
    const row1 = listRows.find((r) => r.dataset['workId'] === 'task-1')!;
    const row2 = listRows.find((r) => r.dataset['workId'] === 'task-2')!;
    body.scrollTop = 142;

    // Tap task-1 -> expands in modal without navigating.
    row1.click();
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'detail');
    assert.deepEqual(navs, []);
    assert.deepEqual(openedTasks, []);
    assert.equal(body.scrollTop, 0);
    assert.equal(topNote.hidden, true, 'list banner hidden in detail view to avoid duplicate banner');
    const backBtn = pop.byData('action', 'back-popover')[0]!;
    assert.equal(backBtn.hidden, false);
    assert.equal(doc.activeElement, backBtn);
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-1');
    assert.equal(pop.byData('relHead', 'blocked_by')[0]?.textContent, 'Blocked by 1 task');
    assert.equal(pop.byData('relHead', 'unblocks')[0]?.textContent, 'Unblocks 1 task');

    // Hop to task-2 (in-list dep) -> preserves task-1 scrollTop.
    body.scrollTop = 55;
    const dep2 = pop.byData('rel', 'blocked_by')[0]!;
    assert.equal(dep2.dataset['workId'], 'task-2');
    dep2.click();
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-2');
    assert.match(pop.byData('part', 'work-doing')[0]!.visibleText(), /Wiring dynamic page registry/);
    assert.match(pop.byData('part', 'work-facts')[0]!.visibleText(), /Pending change 1051999/);
    assert.equal(pop.byData('relHead', 'done_deps')[0]?.textContent, 'Completed prerequisites (1)');
    assert.equal(pop.byData('relHead', 'unblocks')[0]?.textContent, 'Unblocks 1 task');

    // Hop to task-3 (external dep outside rollup) -> done node hides stale active_form.
    pop.byData('rel', 'done_deps')[0]!.click();
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-3');
    assert.equal(pop.byData('part', 'work-doing')[0]?.hidden ?? true, true);
    assert.doesNotMatch(pop.visibleText(), /Stale review note/);
    assert.match(pop.byData('part', 'work-facts')[0]!.visibleText(), /Landed 1051001/);
    assert.deepEqual(navs, []);

    // Escape unwinds task-3 -> task-2, Back unwinds task-2 -> task-1 (scrollTop 55), Escape unwinds -> list (scrollTop 142, same row DOM & focus).
    const esc1 = backBtn.dispatch('keydown', { key: 'Escape' });
    assert.equal(esc1.prevented, true);
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-2');
    backBtn.click();
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-1');
    assert.equal(body.scrollTop, 55);
    const esc2 = backBtn.dispatch('keydown', { key: 'Escape' });
    assert.equal(esc2.prevented, true);
    assert.equal(pop.dataset['view'], 'list');
    assert.equal(backBtn.hidden, true);
    assert.equal(topNote.hidden, false, 'list-view top blocked banner restored on Back');
    assert.equal(pop.querySelector('.swarm-prov-pop-note'), topNote, 'preserveDom top banner');
    assert.equal(body.scrollTop, 142);
    assert.equal(body.findAll('swarm-prov-pop-item')[0], row1, 'preserveDom list row 1');
    assert.equal(body.findAll('swarm-prov-pop-item')[1], row2, 'preserveDom list row 2');
    assert.equal(doc.activeElement, row1, 'focus restored to originating list row');

    // Escape in list view is NOT consumed by detail view (left to imp-popover dismiss).
    assert.equal(row1.dispatch('keydown', { key: 'Escape' }).prevented, false);

    // Cycle hops cap stack depth at 16 while preserving originating row1 focus on full unwind.
    row1.click();
    pop.byData('rel', 'blocked_by')[0]!.click(); // task-2 (depth 2)
    for (let i = 0; i < 20; i++) {
      const cur = pop.byData('part', 'work-detail')[0]!.dataset['workId'];
      if (cur === 'task-2') pop.byData('rel', 'done_deps')[0]!.click();
      else pop.byData('rel', 'unblocks')[0]!.click();
    }
    let pops = 0;
    while (pop.dataset['view'] === 'detail' && pops < 30) {
      backBtn.click();
      pops++;
    }
    assert.equal(pops, 16, 'Back stack caps strictly at 16 entries');
    assert.equal(doc.activeElement, row1, 'originating list row still receives focus after capped unwind');

    // Explicit Open task and Open thread click-through actions.
    row1.click();
    pop.byData('action', 'open-task')[0]!.press();
    assert.equal(pop.open, false);
    assert.deepEqual(openedTasks, ['task-1']);
    assert.deepEqual(navs, []);

    pill.click();
    body.findAll('swarm-prov-pop-item')[0]!.click();
    pop.byData('action', 'open-thread')[0]!.press();
    assert.equal(pop.open, false);
    assert.deepEqual(navs, [{ threadId: 'node-th-1', channel: 'imp::flywheel' }]);
    ac.abort();
  });

  it('2. shows full unclipped blocker reason, hides stale active_form, surfaces queued circuit_open error, separates Mentioned in reason from typed depends_on, and marks missing deps Unavailable without raw IDs', () => {
    const extract = pd.extractWorkMentions;
    assert.equal(typeof extract, 'function');
    assert.deepEqual(
      extract('See task-240, worker-task-99-a2, pm-task-12, task-240-a1, goal-7, task-239, and TASK-240.', 'task-239'),
      ['task-240', 'goal-7'],
    );

    const rootId = 'msg-root-2';
    const longReason = 'Sequenced immediately after task-240 (Workbench + first-party plugin UI dynamic page cutover) lands at @HEAD; unpark to status:todo as soon as task-240 ships (ignore task-999 and worker-task-238-a1).';
    assert.ok(longReason.length > 180);

    const nodes = new Map<string, NodeRecord>([
      ['task-235', mkWork('task-235', 'goal', 'active', {
        title: 'Plugin-owned pages',
        summary: 'Goal summary paragraph explaining the migration.',
        owner: 'agent:pm-task-235',
        origin_message_id: rootId,
      })],
      ['task-239', mkWork('task-239', 'task', 'blocked', {
        title: 'Enforce `[[ui.pages]]` in `doctor.sh` and add `create-plugin` scaffolding',
        goal_id: 'task-235',
        active_form: 'Awaiting 1/1 review on stale change',
        parked_reason: longReason,
        description: 'Lead description paragraph for slice 4.\n\n### Must-Handle Edge Cases\n1. Omitted second paragraph.',
        steps: ['[x] Audit gates', '[~] Wire scaffold', '[ ] Run checks'],
        thread_id: 'node-th-239',
        origin_message_id: rootId,
      })],
      ['task-240', mkWork('task-240', 'task', 'todo', {
        title: 'Cut over shell UI',
        goal_id: 'task-235',
        active_form: 'Stale queued active form',
        parked_stage: 'dispatch',
        circuit_open: true,
        last_dispatch_error: "worker 'worker-task-240-a2' exited: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
        thread_id: 'node-th-240',
        origin_message_id: rootId,
      })],
      ['task-238', mkWork('task-238', 'task', 'in_progress', {
        title: 'Active retry task',
        goal_id: 'task-235',
        active_form: 'Running retry cleanly',
        last_dispatch_error: 'old attempt 1 error',
        thread_id: 'node-th-238',
        origin_message_id: rootId,
      })],
      ['task-250', mkWork('task-250', 'task', 'blocked', {
        title: 'Blocked on missing prereq',
        thread_id: 'node-th-250',
        origin_message_id: rootId,
      })],
      ['node-dead-99', mkWork('node-dead-99', 'task', 'todo', { title: 'Deleted' }, { deleted: true })],
    ]);
    const edges: EdgeRecord[] = [
      mkEdge('task-239', 'task-235', 'step_of'),
      mkEdge('task-250', 'node-dead-99', 'depends_on'),
    ];
    const proj = prov.projectDerivedWork({ workNodes: [...nodes.values()], edges });

    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    host.appendChild(art);
    const ac = new AbortController();
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: () => {},
      getWorkById: () => proj.workById,
      getWorkNode: (id) => nodes.get(id),
      getWorkEdges: (id) => edges.filter((e) => e.src === id || e.dst === `node:${id}`),
      now: () => NOW,
    } as Parameters<typeof prov.createProvenanceController>[0]);

    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    art.querySelector('.swarm-prov-pill')!.click();
    const pop = host.querySelector('.swarm-prov-popover')!;
    const body = pop.querySelector('.swarm-prov-pop-body')!;
    const openRow = (id: string) => body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === id)!.click();

    // task-239: full unclipped parked_reason, no stale active_form, Mentioned in reason (NOT Blocked by), Parent, Progress, Details.
    openRow('task-239');
    const blk = pop.byData('part', 'work-blocker')[0]!;
    assert.equal(blk.dataset['tone'], 'danger');
    assert.match(blk.visibleText(), /Why blocked · Parked/);
    assert.match(blk.visibleText(), /ships \(ignore task-999/);
    assert.doesNotMatch(pop.visibleText(), /Awaiting 1\/1 review/);
    assert.equal(pop.byData('relHead', 'blocked_by').length, 0, 'prose-only ref must not appear as typed Blocked by');
    assert.equal(pop.byData('relHead', 'mentioned')[0]?.textContent, 'Mentioned in reason (1)');
    assert.deepEqual(pop.byData('rel', 'mentioned').map((e) => e.dataset['workId']), ['task-240']);
    assert.deepEqual(pop.byData('rel', 'parent').map((e) => e.dataset['workId']), ['task-235']);
    const refs = blk.byData('workRef');
    assert.deepEqual(refs.map((r) => r.dataset['workRef']), ['task-240', 'task-240']);
    assert.match(pop.visibleText(), /Progress \(1\/3\)/);
    assert.match(pop.byData('part', 'work-summary')[0]!.visibleText(), /Lead description paragraph for slice 4\./);
    assert.doesNotMatch(pop.visibleText(), /Omitted second paragraph/);

    // Cmd-click on inline ref preserves native new-tab; plain click inspects task-240 in-modal.
    assert.equal(refs[0]!.click({ metaKey: true }).prevented, false);
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-239');
    assert.equal(refs[0]!.click().prevented, true);
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-240');
    const qBlk = pop.byData('part', 'work-blocker')[0]!;
    assert.equal(qBlk.dataset['tone'], 'warn');
    assert.match(qBlk.visibleText(), /Last attempt · Dispatch failed/);
    assert.match(qBlk.visibleText(), /turn step cap reached: step 101 exceeds max_steps_per_turn 100/);
    assert.match(qBlk.visibleText(), /circuit open/i);
    assert.doesNotMatch(pop.visibleText(), /Stale queued active form/);

    // Hop to parent goal task-235 -> shows 3 subtasks (deduped across step_of + goal_id).
    pop.byData('rel', 'parent')[0]!.click();
    assert.equal(pop.byData('relHead', 'children')[0]?.textContent, 'Subtasks (3)');
    assert.deepEqual(pop.byData('rel', 'children').map((e) => e.dataset['workId']).sort(), ['task-238', 'task-239', 'task-240']);

    // Hop to active retry task-238 -> shows active_form, NO stale last_dispatch_error banner.
    pop.byData('rel', 'children').find((e) => e.dataset['workId'] === 'task-238')!.click();
    assert.equal(pop.byData('part', 'work-blocker').length, 0);
    assert.match(pop.byData('part', 'work-doing')[0]!.visibleText(), /Running retry cleanly/);

    // Reopen and inspect task-250 -> missing/deleted typed dep renders non-clickable Unavailable with zero raw IDs.
    ctrl.close();
    art.querySelector('.swarm-prov-pill')!.click();
    openRow('task-250');
    const miss = pop.byData('rel', 'blocked_by')[0]!;
    assert.equal(miss.dataset['missing'], 'true');
    assert.equal(miss.getAttribute('role'), null);
    assert.match(miss.visibleText(), /Unavailable/);
    assert.doesNotMatch(pop.visibleText(), RAW_ID_RE);
    miss.click();
    assert.equal(pop.byData('part', 'work-detail')[0]?.dataset['workId'], 'task-250');
    ac.abort();
  });

  it('3. handles self-thread, threadless goal, tasks-disabled footer states, and @agent link isolation', () => {
    const rootId = 'msg-root-3';
    const goal = mkWork('goal-1', 'goal', 'active', { title: 'Threadless goal', origin_message_id: rootId });
    const task = mkWork('task-1', 'task', 'in_progress', {
      title: 'Current task',
      dispatched_worker: 'worker-task-1',
      thread_id: 'node-cur',
      origin_message_id: rootId,
    });
    const proj = prov.projectDerivedWork({ workNodes: [goal, task], edges: [] });
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    host.appendChild(art);

    let tasksEnabled = false;
    let curThread = 'node-cur';
    const agents: string[] = [];
    const ac = new AbortController();
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: () => {},
      onOpenTask: () => {},
      canOpenTask: () => tasksEnabled,
      getCurrentThreadId: () => curThread,
      onOpenAgent: (h) => agents.push(h),
      now: () => NOW,
    } as Parameters<typeof prov.createProvenanceController>[0]);

    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    const pill = art.querySelector('.swarm-prov-pill')!;
    pill.click();
    const pop = host.querySelector('.swarm-prov-popover')!;
    const body = pop.querySelector('.swarm-prov-pop-body')!;
    const foot = pop.byData('slot', 'footer')[0]!;
    const openThread = pop.byData('action', 'open-thread')[0]!;
    const openTask = pop.byData('action', 'open-task')[0]!;
    const back = pop.byData('action', 'back-popover')[0]!;

    // Threadless goal with tasks disabled -> footer hidden.
    body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'goal-1')!.click();
    assert.equal(foot.hidden, true);
    assert.equal(openThread.hidden, true);
    assert.equal(openTask.hidden, true);

    // Self-thread task with tasks disabled -> Current thread note, no Open thread/task.
    back.click();
    body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'task-1')!.click();
    assert.equal(foot.hidden, false);
    assert.equal(openThread.hidden, true);
    assert.equal(openTask.hidden, true);
    assert.match(foot.visibleText(), /Current thread/);

    // Self-thread task with tasks enabled -> Open task becomes primary alongside Current thread.
    tasksEnabled = true;
    ctrl.resync(host as unknown as ParentNode);
    assert.equal(openTask.hidden, false);
    assert.equal(openTask.getAttribute('variant'), 'primary');
    assert.equal(openThread.hidden, true);

    // Other-thread task with tasks enabled -> Open thread primary, Open task secondary.
    curThread = 'node-other';
    ctrl.resync(host as unknown as ParentNode);
    assert.equal(openThread.hidden, false);
    assert.equal(openThread.getAttribute('variant'), 'primary');
    assert.equal(openTask.getAttribute('variant'), 'secondary');

    // @agent link in list row closes popover without expanding.
    back.click();
    const agentLink = body.findAll('swarm-agent-ref')[0]!;
    agentLink.click();
    assert.equal(pop.open, false);
    assert.deepEqual(agents, ['worker-task-1']);
    ac.abort();
  });

  it('4. hydrates lazily via /api/read Snapshot (0 RTT on open, <=32 neighbor cap, store_id, abort on switch/close, error note, live SSE override & delete pop-back)', async () => {
    const loadSnap = pd.loadWorkReadSnapshot;
    assert.equal(typeof loadSnap, 'function');

    // Verify loadWorkReadSnapshot forwards store_id, filters DAG edge kinds, and caps neighbor reads at 32.
    const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const manyEdges = Array.from({ length: 40 }, (_, i) => mkEdge('task-1', `task-${100 + i}`, 'depends_on'));
    manyEdges.push(mkEdge('task-1', 'msg-ignored', 'derived_from'));
    const fakeClient = {
      async json<T>(url: string, init?: RequestInit): Promise<T> {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        calls.push({ url, body });
        if (calls.length === 1) {
          return {
            Snapshot: {
              results: [
                { Node: mkWork('task-1', 'task', 'blocked', { title: 'Root', parked_reason: 'See task-999' }) },
                { Edges: manyEdges },
                { Edges: [] },
              ],
            },
          } as T;
        }
        const reads = ((body['Snapshot'] as Record<string, unknown>)['reads'] as Array<{ Node: { id: string } }>);
        return {
          Snapshot: {
            results: reads.map((r, i) => ({
              Node: i === 0 ? mkWork(r.Node.id, 'task', 'in_progress', { title: 'First dep' }) : null,
            })),
          },
        } as T;
      },
    } as unknown as ImpClient;

    const snap = await loadSnap(fakeClient, 'task-1', {
      storeId: 'team/alpha',
      signal: new AbortController().signal,
      hasNode: (id) => id === 'task-100',
    });
    assert.equal(calls.length, 2);
    assert.equal(calls[0]!.url, '/api/read?store_id=team%2Falpha');
    assert.equal(snap.edges.length, 40, 'non-DAG derived_from edge filtered out');
    const secondReads = ((calls[1]!.body['Snapshot'] as Record<string, unknown>)['reads'] as Array<{ Node: { id: string } }>);
    assert.equal(secondReads.length, 32, 'neighbor Snapshot capped at 32 reads');
    assert.equal(secondReads.some((r) => r.Node.id === 'task-100'), false, 'already-known node skipped');
    assert.equal(snap.nodes.length, 1);
    assert.equal(snap.missingIds.length, 31);

    // Controller: 0 RTT on open, abort on switch, live SSE overrides older cached snapshot, HTTP failure shows quiet note, delete pops back.
    const rootId = 'msg-root-4';
    const t1 = mkWork('task-1', 'task', 'blocked', { title: 'One', thread_id: 'node-1', origin_message_id: rootId }, { ts: NOW - 5000 });
    const t2 = mkWork('task-2', 'task', 'in_progress', { title: 'Two', thread_id: 'node-2', origin_message_id: rootId }, { ts: NOW - 5000 });
    const liveNodes = new Map<string, NodeRecord>([['task-1', t1], ['task-2', t2]]);
    let proj = prov.projectDerivedWork({ workNodes: [...liveNodes.values()], edges: [] });

    const requests: Array<{ id: string; signal: AbortSignal; resolve: (v: unknown) => void; reject: (e: unknown) => void }> = [];
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    host.appendChild(art);
    const ac = new AbortController();
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: () => {},
      getWorkById: () => proj.workById,
      getWorkNode: (id) => liveNodes.get(id),
      loadWorkSnapshot: (id: string, signal: AbortSignal) => new Promise((resolve, reject) => {
        requests.push({ id, signal, resolve, reject });
      }),
      now: () => NOW,
    } as Parameters<typeof prov.createProvenanceController>[0]);

    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    art.querySelector('.swarm-prov-pill')!.click();
    assert.equal(requests.length, 0, 'zero snapshot reads on popover open');

    const pop = host.querySelector('.swarm-prov-popover')!;
    const body = pop.querySelector('.swarm-prov-pop-body')!;
    const back = pop.byData('action', 'back-popover')[0]!;

    // Inspect task-1, then immediately go back -> aborts request 0.
    body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'task-1')!.click();
    assert.equal(requests.length, 1);
    assert.equal(pop.byData('part', 'work-loading').length, 1);
    back.click();
    assert.equal(requests[0]!.signal.aborted, true);

    // Inspect task-2 -> reject -> quiet error note, local view stays intact.
    body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'task-2')!.click();
    requests[1]!.reject(new Error('HTTP 503'));
    await flush();
    assert.equal(pop.dataset['view'], 'detail');
    assert.equal(pop.byData('part', 'work-loading').length, 0);
    assert.equal(pop.byData('part', 'work-load-error').length, 1);

    // Inspect task-1 -> resolve snapshot with remote dep task-99 & full reason.
    back.click();
    body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'task-1')!.click();
    const detailCard = pop.byData('part', 'work-detail')[0]!;
    requests[2]!.resolve({
      node: mkWork('task-1', 'task', 'blocked', { title: 'One', parked_reason: 'Remote full reason', thread_id: 'node-1' }, { ts: NOW - 4000 }),
      edges: [mkEdge('task-1', 'task-99', 'depends_on')],
      nodes: [mkWork('task-99', 'task', 'in_progress', { title: 'Remote dep' }, { ts: NOW - 4000 })],
      missingIds: [],
    });
    await flush();
    assert.equal(pop.byData('part', 'work-detail')[0], detailCard, 'preserveDom detail card after hydration');
    assert.match(pop.byData('part', 'work-blocker')[0]!.visibleText(), /Remote full reason/);
    assert.deepEqual(pop.byData('rel', 'blocked_by').map((e) => e.dataset['workId']), ['task-99']);

    // Newer live SSE update overrides cached snapshot in place while keeping detail view open.
    liveNodes.set('task-1', mkWork('task-1', 'task', 'blocked', {
      title: 'One updated',
      parked_reason: 'Newer SSE reason',
      thread_id: 'node-1',
      origin_message_id: rootId,
    }, { ts: NOW - 1000 }));
    proj = prov.projectDerivedWork({ workNodes: [...liveNodes.values()], edges: [] });
    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    assert.equal(pop.dataset['view'], 'detail');
    assert.equal(pop.byData('part', 'work-detail')[0], detailCard);
    assert.match(pop.byData('part', 'work-blocker')[0]!.visibleText(), /Newer SSE reason/);

    // Deleting inspected task-1 via live SSE pops back cleanly to list view.
    liveNodes.set('task-1', mkWork('task-1', 'task', 'blocked', { title: 'One' }, { ts: NOW, deleted: true }));
    proj = prov.projectDerivedWork({ workNodes: [...liveNodes.values()], edges: [] });
    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    assert.equal(pop.open, true);
    assert.equal(pop.dataset['view'], 'list');
    assert.deepEqual(body.findAll('swarm-prov-pop-item').map((r) => r.dataset['workId']), ['task-2']);
    assert.equal(doc.activeElement, pop.byData('action', 'close-popover')[0], 'focus leaves hidden Back button');

    // Closing popover while a snapshot read is in flight aborts it; bindFeedProvenance skips /api/read when offline.
    body.findAll('swarm-prov-pop-item')[0]!.click();
    assert.equal(requests.length, 4);
    ctrl.close();
    assert.equal(requests[3]!.signal.aborted, true);

    const { signal } = await import('../../../../clients/web/core/reactive.ts');
    const { acquireSwarmBus } = await import('../bus.ts');
    const offDoc = new FakeDoc();
    const offHost = offDoc.createElement('div');
    const offArt = offDoc.createElement('article');
    offArt.className = 'swarm-entry';
    offArt.dataset['messageId'] = rootId;
    offHost.appendChild(offArt);
    let offCalls = 0;
    const offClient = { async json() { offCalls++; throw new Error('should not fetch offline'); } } as unknown as ImpClient;
    const syncSig = signal({ storeId: 'default', phase: 'offline' });
    const emptyQ = signal({ items: [] as NodeRecord[] });
    const offAc = new AbortController();
    const offPane = prov.bindFeedProvenance({
      doc: offDoc as unknown as Document,
      host: offHost as unknown as HTMLElement,
      feed: offHost as unknown as ParentNode,
      ctx: {
        state: { sync: syncSig, node: (id: string) => signal(liveNodes.get(id)) } as never,
        dispatch: async () => ({ ok: true }) as never,
        signal: offAc.signal,
        owner: null as never,
      },
      bus: acquireSwarmBus(offDoc as unknown as Document, offAc.signal),
      client: offClient,
      getThread: () => '',
      getSelf: () => 'alice',
      getMsgs: () => new Map(),
    });
    offPane.start(
      signal({ items: [t2] }),
      emptyQ,
      signal({ graph: { messagesById: new Map(), repliesByRoot: new Map() } }),
      signal({ derivedGoals: new Map(), threadOrigins: [] }),
      () => {},
    );
    offArt.querySelector('.swarm-prov-pill')!.click();
    const offPop = offHost.querySelector('.swarm-prov-popover')!;
    offPop.querySelector('.swarm-prov-pop-item')!.click();
    assert.equal(offPop.dataset['view'], 'detail');
    assert.equal(offCalls, 0, 'offline skips /api/read Snapshot');
    assert.equal(offPop.byData('part', 'work-loading').length, 0);
    assert.equal(offPop.byData('part', 'work-load-error').length, 0);
    offAc.abort();
    ac.abort();
  });

  it('slots thread provenance inline in desktop/drawer headers and below on stack, preserving DOM, focus, and open popover', async () => {
    const g = globalThis as Record<string, unknown>;
    const hadHtmlElement = 'HTMLElement' in g;
    if (!hadHtmlElement) g['HTMLElement'] = class {};
    try {
      const threadMod = await import('../thread.ts') as {
        syncThreadProvenanceSlot?: (opts: {
          layout: 'split' | 'drawer' | 'stack';
          headerHidden: boolean;
          header: HTMLElement;
          wrap: HTMLElement;
          bar: HTMLElement;
          inlineBefore: Node;
          stackBefore: Node;
        }) => boolean;
      };
      assert.equal(typeof threadMod.syncThreadProvenanceSlot, 'function', 'syncThreadProvenanceSlot must be exported');
      const sync = threadMod.syncThreadProvenanceSlot!;

      const doc = new FakeDoc();
      const wrap = doc.createElement('aside');
      const header = doc.createElement('header');
      const title = doc.createElement('h2');
      const count = doc.createElement('span');
      const unread = doc.createElement('imp-badge');
      const close = doc.createElement('imp-button');
      const offline = doc.createElement('div');
      const feed = doc.createElement('imp-feed');
      header.append(title, count, unread, close);

      const ac = new AbortController();
      const ctrl = prov.createProvenanceController({
        host: wrap as unknown as HTMLElement,
        signal: ac.signal,
        onNavigate: () => {},
      });
      const bar = prov.createThreadProvenanceBar(doc as unknown as Document, ctrl);
      const barEl = bar.el as unknown as FakeEl;
      wrap.append(header, barEl, offline, feed);

      const t1 = prov.summarizeWorkNode(mkWork('task-1', 'task', 'in_progress', { title: 'Inline header', active_form: 'Step 1' }))!;
      const t1Next = prov.summarizeWorkNode(mkWork('task-1', 'task', 'in_progress', { title: 'Inline header', active_form: 'Step 2' }))!;
      bar.update([t1], []);
      const pill = barEl.querySelector('.swarm-prov-pill')!;

      // Track header visibility at the instant insertBefore moves bar, and simulate non-moveBefore blur.
      const moveLog: Array<{ to: string; headerHiddenDuringMove: boolean }> = [];
      for (const [label, el] of [['header', header], ['wrap', wrap]] as const) {
        const orig = el.insertBefore.bind(el);
        el.insertBefore = (c: FakeEl, ref: FakeEl | null) => {
          moveLog.push({ to: label, headerHiddenDuringMove: header.hidden });
          if (c.contains(doc.activeElement)) doc.activeElement = null;
          return orig(c, ref);
        };
      }

      const run = (layout: 'split' | 'drawer' | 'stack', headerHidden: boolean) => sync({
        layout,
        headerHidden,
        header: header as unknown as HTMLElement,
        wrap: wrap as unknown as HTMLElement,
        bar: barEl as unknown as HTMLElement,
        inlineBefore: count as unknown as Node,
        stackBefore: offline as unknown as Node,
      });

      // Desktop split moves bar inline between title and count; repeat calls are zero-mutation no-ops.
      pill.focus();
      assert.equal(run('split', false), true);
      assert.deepEqual(header.children, [title, barEl, count, unread, close]);
      assert.deepEqual(wrap.children, [header, offline, feed]);
      assert.equal(doc.activeElement, pill, 'focus preserved when moving inline');
      assert.equal(run('split', false), false);
      assert.equal(run('drawer', false), false, 'drawer (768..1023px) stays inline without DOM churn');
      assert.deepEqual(moveLog, [{ to: 'header', headerHiddenDuringMove: false }]);

      // Open popover while inline, scroll it, and apply a live task update: stays open with same row and scrollTop.
      pill.click();
      const pop = wrap.querySelector('.swarm-prov-popover')!;
      const body = pop.querySelector('.swarm-prov-pop-body')!;
      const row = body.querySelector('.swarm-prov-pop-item')!;
      body.scrollTop = 64;
      bar.update([t1Next], []);
      ctrl.resync(feed as unknown as ParentNode);
      assert.equal(pop.open, true);
      assert.equal(pop.anchor, pill);
      assert.equal(body.querySelector('.swarm-prov-pop-item'), row);
      assert.equal(body.scrollTop, 64);
      assert.match(row.visibleText(), /Step 2/);

      // Mobile in-shell stack moves bar out BEFORE hiding header, keeping bar visible and focus/popover intact.
      pill.focus();
      assert.equal(run('stack', true), true);
      assert.equal(header.hidden, true);
      assert.equal(barEl.hidden, false);
      assert.deepEqual(header.children, [title, count, unread, close]);
      assert.deepEqual(wrap.children, [header, barEl, offline, feed, pop]);
      assert.equal(doc.activeElement, pill, 'focus preserved when moving out to stack strip');
      assert.equal(pop.open, true);
      assert.equal(pop.anchor, pill);
      assert.deepEqual(moveLog[1], { to: 'wrap', headerHiddenDuringMove: false });
      assert.equal(run('stack', true), false);

      // Standalone non-shell stack shows header while keeping bar on its own row below.
      assert.equal(run('stack', false), false);
      assert.equal(header.hidden, false);
      assert.equal(barEl.parentElement, wrap);
      assert.equal(moveLog.length, 2);

      // Return from hidden-header mobile stack to desktop split: reveals header BEFORE moving bar inline.
      assert.equal(run('stack', true), false);
      assert.equal(header.hidden, true);
      pill.focus();
      assert.equal(run('split', false), true);
      assert.equal(header.hidden, false);
      assert.deepEqual(header.children, [title, barEl, count, unread, close]);
      assert.deepEqual(moveLog[2], { to: 'header', headerHiddenDuringMove: false });
      assert.equal(doc.activeElement, pill);

      // Zero linked tasks hides the inline bar cleanly and closes the popover on resync.
      bar.clear();
      ctrl.resync(feed as unknown as ParentNode);
      assert.equal(barEl.hidden, true);
      assert.equal(pop.open, false);

      // Connected moveBefore path is preferred when supported.
      const movedVia: string[] = [];
      Object.assign(wrap, {
        isConnected: true,
        getRootNode: () => doc,
        moveBefore(c: FakeEl, ref: FakeEl | null) {
          movedVia.push('moveBefore');
          FakeEl.prototype.insertBefore.call(wrap, c, ref);
        },
      });
      Object.assign(barEl, { isConnected: true, getRootNode: () => doc });
      assert.equal(run('stack', true), true);
      assert.deepEqual(movedVia, ['moveBefore']);
      assert.equal(moveLog.length, 3, 'insertBefore skipped when moveBefore is available');
      ac.abort();
    } finally {
      if (!hadHtmlElement) delete g['HTMLElement'];
    }
  });

  it('orders provenance above waiting regardless of hydration order without moving or blurring mounted pills', async () => {
    const waiting = await import('../waiting.ts');
    const work = prov.summarizeWorkNode(mkWork('task-1', 'task', 'in_progress', { title: 'Sync cache' }))!;
    const workNext = prov.summarizeWorkNode(mkWork('task-1', 'task', 'done', { title: 'Sync cache' }))!;
    const waitItem = {
      key: 'me',
      target: { kind: 'human' as const, id: 'alex', wait_target: 'human:alex' },
      targets: [{ kind: 'human' as const, id: 'alex', wait_target: 'human:alex' }],
      isMe: true,
      sources: [{ nodeId: 'm-1', waitTarget: 'human:alex' }],
    };
    const makeArticle = (doc: FakeDoc, id: string): { art: FakeEl; moves: string[] } => {
      const art = doc.createElement('article');
      art.className = 'swarm-entry';
      art.dataset['messageId'] = id;
      art.appendChild(doc.createElement('imp-message'));
      const moves: string[] = [];
      const origInsert = art.insertBefore.bind(art);
      art.insertBefore = (c: FakeEl, ref: FakeEl | null) => {
        moves.push(`insert:${c.className}`);
        if (c.contains(doc.activeElement)) doc.activeElement = null;
        return origInsert(c, ref);
      };
      const origAppend = art.appendChild.bind(art);
      art.appendChild = (c: FakeEl) => {
        moves.push(`append:${c.className}`);
        if (c.contains(doc.activeElement)) doc.activeElement = null;
        return origAppend(c);
      };
      return { art, moves };
    };
    const slotOrder = (art: FakeEl): string[] =>
      art.children.slice(1).map((c) => c.className);

    // 1. Provenance first, then waiting.
    const docA = new FakeDoc();
    const { art: artA } = makeArticle(docA, 'm-a');
    assert.equal(prov.applyEntryProvenance(artA as unknown as HTMLElement, [work], () => {}), true);
    const provSlotA = artA.querySelector(':scope > .swarm-entry-provenance')!;
    const provPillA = provSlotA.querySelector('.swarm-prov-pill')!;
    provPillA.focus();
    assert.equal(waiting.applyEntryWaiting(artA as unknown as HTMLElement, [waitItem], () => {}, undefined, { onActivate: () => {} }, 'm-a'), true);
    assert.deepEqual(slotOrder(artA), ['swarm-entry-provenance', 'swarm-entry-waiting']);
    assert.equal(artA.dataset['hasProvenance'], 'true');
    assert.equal(artA.dataset['hasWaiting'], 'true');
    assert.equal(docA.activeElement, provPillA);

    // 2. Waiting first, then provenance (must insert before waiting without touching waiting or its focus).
    const docB = new FakeDoc();
    const { art: artB, moves } = makeArticle(docB, 'm-b');
    assert.equal(waiting.applyEntryWaiting(artB as unknown as HTMLElement, [waitItem], () => {}, undefined, { onActivate: () => {} }, 'm-b'), true);
    const waitSlotB = artB.querySelector(':scope > .swarm-entry-waiting')!;
    const waitActB = waitSlotB.querySelector('.swarm-wait-action')!;
    const waitClrB = waitSlotB.querySelector('.swarm-wait-clear')!;
    waitActB.focus();
    moves.length = 0;

    assert.equal(prov.applyEntryProvenance(artB as unknown as HTMLElement, [work], () => {}), true);
    const provSlotB = artB.querySelector(':scope > .swarm-entry-provenance')!;
    const provPillB = provSlotB.querySelector('.swarm-prov-pill')!;
    assert.deepEqual(slotOrder(artB), ['swarm-entry-provenance', 'swarm-entry-waiting']);
    assert.deepEqual(moves, ['insert:swarm-entry-provenance']);
    assert.equal(artB.querySelector(':scope > .swarm-entry-waiting'), waitSlotB);
    assert.equal(artB.dataset['hasProvenance'], 'true');
    assert.equal(artB.dataset['hasWaiting'], 'true');
    assert.equal(docB.activeElement, waitActB, 'focus inside waiting pill stays intact');

    // Updating already-mounted provenance patches in place with zero slot moves.
    moves.length = 0;
    assert.equal(prov.applyEntryProvenance(artB as unknown as HTMLElement, [workNext], () => {}), true);
    assert.deepEqual(moves, []);
    assert.equal(artB.querySelector(':scope > .swarm-entry-provenance'), provSlotB);
    assert.equal(provSlotB.querySelector('.swarm-prov-pill'), provPillB);
    assert.equal(docB.activeElement, waitActB);

    // 3. Remove and re-add provenance while waiting clear button holds focus.
    waitClrB.focus();
    assert.equal(prov.applyEntryProvenance(artB as unknown as HTMLElement, null, () => {}), true);
    assert.deepEqual(slotOrder(artB), ['swarm-entry-waiting']);
    assert.equal(artB.dataset['hasProvenance'], undefined);
    assert.equal(artB.dataset['hasWaiting'], 'true');
    assert.equal(docB.activeElement, waitClrB);

    moves.length = 0;
    assert.equal(prov.applyEntryProvenance(artB as unknown as HTMLElement, [work], () => {}), true);
    const provSlotB2 = artB.querySelector(':scope > .swarm-entry-provenance')!;
    assert.deepEqual(slotOrder(artB), ['swarm-entry-provenance', 'swarm-entry-waiting']);
    assert.deepEqual(moves, ['insert:swarm-entry-provenance']);
    assert.equal(artB.dataset['hasProvenance'], 'true');
    assert.equal(artB.dataset['hasWaiting'], 'true');
    assert.equal(docB.activeElement, waitClrB);

    // 4. Remove and re-add waiting while provenance stays mounted and focused.
    const provPillB2 = provSlotB2.querySelector('.swarm-prov-pill')!;
    provPillB2.focus();
    assert.equal(waiting.applyEntryWaiting(artB as unknown as HTMLElement, null, () => {}), true);
    assert.deepEqual(slotOrder(artB), ['swarm-entry-provenance']);
    assert.equal(artB.dataset['hasProvenance'], 'true');
    assert.equal(artB.dataset['hasWaiting'], undefined);
    assert.equal(waiting.applyEntryWaiting(artB as unknown as HTMLElement, [waitItem], () => {}, undefined, { onActivate: () => {} }, 'm-b'), true);
    assert.deepEqual(slotOrder(artB), ['swarm-entry-provenance', 'swarm-entry-waiting']);
    assert.equal(artB.dataset['hasProvenance'], 'true');
    assert.equal(artB.dataset['hasWaiting'], 'true');
    assert.equal(artB.querySelector(':scope > .swarm-entry-provenance'), provSlotB2);
    assert.equal(docB.activeElement, provPillB2);

    // 5. Minimal element without insertBefore falls back cleanly to appendChild.
    const docC = new FakeDoc();
    const { art: artC } = makeArticle(docC, 'm-c');
    assert.equal(waiting.applyEntryWaiting(artC as unknown as HTMLElement, [waitItem], () => {}), true);
    Object.defineProperty(artC, 'insertBefore', { value: undefined });
    assert.equal(prov.applyEntryProvenance(artC as unknown as HTMLElement, [work], () => {}), true);
    assert.equal(artC.dataset['hasProvenance'], 'true');
    assert.equal(artC.children.length, 3);
  });

  it('wraps provenance list and detail heads+items in <section> containers for sticky push-off while preserving data-part and preserveDom', () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const rootId = 'msg-sec-root';
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = rootId;
    host.appendChild(art);

    const nodes = new Map<string, NodeRecord>();
    const put = (n: NodeRecord): void => { nodes.set(n.id, n); };
    put(mkWork('goal-1', 'goal', 'in_progress', {
      title: 'Sticky headers rollout',
      summary: 'Roll out sticky headers across secondary drawers and popovers.',
      steps: ['[x] Audit views', '[~] Wire CSS', '[ ] Run CDP'],
      thread_id: 'th-goal-1',
    }));
    put(mkWork('task-step-1', 'task', 'done', { title: 'Step one', goal_id: 'goal-1', thread_id: 'th-s1' }));
    put(mkWork('task-step-2', 'task', 'in_progress', { title: 'Step two', goal_id: 'goal-1', thread_id: 'th-s2' }));
    put(mkWork('task-dep-1', 'task', 'blocked', { title: 'Dep one', thread_id: 'th-d1' }));

    const edges: EdgeRecord[] = [
      mkEdge('goal-1', rootId, 'derived_from'),
      mkEdge('goal-1', 'task-dep-1', 'depends_on'),
    ];
    const proj = prov.projectDerivedWork({ workNodes: [...nodes.values()], edges });
    const ac = new AbortController();
    const origins = [{ messageId: rootId, threadId: rootId, channel: 'imp::flywheel', primary: true, snippet: 'Origin ask', deleted: false }];
    let includeOrigins = true;
    const ctrl = prov.createProvenanceController({
      host: host as unknown as HTMLElement,
      signal: ac.signal,
      onNavigate: () => {},
      getWorkById: () => proj.workById,
      getWorkNode: (id) => nodes.get(id),
      getWorkEdges: (id) => edges.filter((e) => e.src === id || e.dst === `node:${id}`),
      getOriginsForWork: () => (includeOrigins ? origins : []),
      now: () => NOW,
    } as Parameters<typeof prov.createProvenanceController>[0]);

    ctrl.sync(host as unknown as ParentNode, proj.byMessage);
    art.querySelector('.swarm-prov-pill')!.click();
    const pop = host.querySelector('.swarm-prov-popover')!;
    const body = pop.querySelector('.swarm-prov-pop-body')!;

    // List view wraps Steps and Provenance in dedicated <section> elements (head + items inside same parent).
    const listSections = body.children.filter((c) => c.tagName === 'SECTION');
    assert.equal(listSections.length, 2, 'goal list view wraps Steps and Provenance in 2 <section> containers');
    assert.equal(listSections[0]!.children[0]?.className, 'swarm-prov-pop-head');
    assert.match(listSections[0]!.children[0]!.textContent, /^Steps \(2\)$/);
    assert.equal(listSections[0]!.children.length, 3, 'Steps section owns head + 2 step rows');
    assert.equal(listSections[1]!.children[0]?.className, 'swarm-prov-pop-head');
    assert.equal(listSections[1]!.children[0]!.textContent, 'Provenance');
    assert.equal(listSections[1]!.children.length, 2, 'Provenance section owns head + origin row');

    // Empty/hidden sections drop their <section> completely leaving zero gap while preserving surviving section DOM.
    const stepsSecRef = listSections[0]!;
    includeOrigins = false;
    ctrl.resync(host as unknown as ParentNode);
    const afterHide = body.children.filter((c) => c.tagName === 'SECTION');
    assert.equal(afterHide.length, 1, 'empty origins section removed with zero empty <section> gap');
    assert.equal(afterHide[0], stepsSecRef, 'preserveDom keeps existing Steps <section> node');

    // Detail view wraps Blocked by, Subtasks, Progress, and Details in <section> containers without breaking data-part.
    const goalRow = body.findAll('swarm-prov-pop-item').find((r) => r.dataset['workId'] === 'goal-1')!;
    goalRow.click();
    assert.equal(pop.dataset['view'], 'detail');
    const detSections = body.children.filter((c) => c.tagName === 'SECTION');
    assert.equal(detSections.length, 4, 'detail view wraps Blocked by, Subtasks, Progress, and Details in 4 <section> containers');
    assert.equal(detSections[0]!.children[0]?.dataset['relHead'], 'blocked_by');
    assert.equal(detSections[1]!.children[0]?.dataset['relHead'], 'children');
    assert.equal(detSections[2]!.children[0]?.textContent, 'Progress (1/3)');
    assert.equal(detSections[2]!.children[1]?.dataset['part'], 'work-steps');
    assert.equal(detSections[3]!.children[0]?.textContent, 'Details');
    assert.equal(detSections[3]!.children[1]?.dataset['part'], 'work-summary');
    assert.ok(pop.byData('part', 'work-steps')[0], 'data-part="work-steps" remains queryable');
    assert.ok(pop.byData('part', 'work-summary')[0], 'data-part="work-summary" remains queryable');

    ac.abort();
  });

  it('keeps provenance_detail.js and @imp/components/frame.js out of static cold-boot imports', async () => {
    const { readFileSync } = await import('node:fs');
    const provDist = readFileSync(resolve(SWARM_UI_ROOT, 'dist/provenance.js'), 'utf8');
    const embedDist = readFileSync(resolve(SWARM_UI_ROOT, 'dist/embed_pool.js'), 'utf8');
    const msgDist = readFileSync(resolve(SWARM_UI_ROOT, 'dist/message_body.js'), 'utf8');
    assert.equal(/from\s*['"]\.\/provenance_detail\.js['"]/.test(provDist), false, 'provenance.js must lazy-import provenance_detail.js');
    assert.match(provDist, /import\(\s*['"]\.\/provenance_detail\.js['"]\s*\)/, 'provenance.js must dynamically import provenance_detail.js');
    assert.equal(/from\s*['"]@imp\/components\/frame(?:\.js)?['"]|import\s*['"]@imp\/components\/frame(?:\.js)?['"]/.test(embedDist), false, 'embed_pool.js must not statically import @imp/components/frame.js');
    assert.equal(/from\s*['"]@imp\/components\/frame(?:\.js)?['"]|import\s*['"]@imp\/components\/frame(?:\.js)?['"]/.test(msgDist), false, 'message_body.js must not statically import @imp/components/frame.js');
  });
});
