// Focused unit tests for `@imp/components/row_helpers.js` incremental-disclosure primitives and
// Agent / Human / Role-Pool Detail disclosure projections, canonical routing, and SSE stability.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts'))).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts'))).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      const cand = specifier.endsWith('.js')
        ? resolve(baseDir, specifier.replace(/\.js$/, '.ts'))
        : (!extname(specifier) ? resolve(baseDir, `${specifier}.ts`) : '');
      if (cand && existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
    }
    return nextResolve(specifier, context);
  },
});

if (!('HTMLElement' in globalThis)) {
  Object.assign(globalThis, { HTMLElement: class {} });
}

import type { ImpRow } from '../../../../clients/web/components/row.ts';
import type { EdgeRecord, Handle, NodeRecord } from '../../../../clients/web/core/state.ts';

const rowHelpers = await import('../../../../clients/web/components/row_helpers.ts');
const graphMod = await import('../graph.ts');
const detailMod = await import('../agent_detail.ts');
const rowsMod = await import('../agent_detail_rows.ts');
const poolMod = await import('../role_pool.ts');

const NOW = Date.UTC(2026, 11, 23, 16, 0, 0);

function mkNode(
  id: string,
  tags: readonly string[],
  owner: string,
  body: Record<string, unknown>,
  updatedAt = NOW - 10_000,
): NodeRecord {
  return { id, tags: [...tags], owner, body: body as NodeRecord['body'], version: 1, updated_at: updatedAt, deleted: false };
}

function mkEdge(src: string, kind: string, dst: string, createdAt = NOW - 10_000): EdgeRecord {
  return { src, kind, dst: dst as Handle, created_at: createdAt };
}

interface FakeEv {
  target?: unknown;
  key?: string;
  button?: number;
  clientX?: number;
  clientY?: number;
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  defaultPrevented?: boolean;
  propagationStopped?: boolean;
  preventDefault(): void;
  stopPropagation(): void;
}

class MiniEl {
  readonly tagName: string;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly children: MiniEl[] = [];
  readonly listeners = new Map<string, Array<(ev: FakeEv) => void>>();
  readonly ownerDocument: MiniDoc;
  parentNode: MiniEl | null = null;
  className = '';
  id = '';
  type = '';
  title = '';
  subtitle = '';
  hidden = false;
  inert = false;
  disabled = false;
  interactive = false;
  textContent = '';
  name = '';
  size = '';
  variant = '';
  tone = '';
  direction = '';
  gap = '';
  align = '';
  axis = '';
  src = '';
  status: string | undefined;
  wrap = false;
  iconOnly = false;
  tabIndex = 0;
  scrollTop = 0;
  focusCount = 0;

  constructor(doc: MiniDoc, tag: string, text = '') {
    this.ownerDocument = doc;
    this.tagName = tag.toUpperCase();
    this.textContent = text;
  }

  get firstChild(): MiniEl | null { return this.children[0] ?? null; }
  get firstElementChild(): MiniEl | null { return this.children.find((c) => c.tagName !== '#TEXT') ?? null; }
  get childNodes(): MiniEl[] { return this.children; }

  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }

  contains(other: unknown): boolean {
    let cur = other as MiniEl | null | undefined;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }

  focus(): void {
    this.focusCount++;
    this.ownerDocument.activeElement = this;
  }

  removeChild(c: MiniEl): MiniEl {
    const i = this.children.indexOf(c);
    if (i >= 0) this.children.splice(i, 1);
    c.parentNode = null;
    return c;
  }

  remove(): void {
    this.parentNode?.removeChild(this);
  }

  appendChild(c: MiniEl): MiniEl {
    if (c.parentNode) c.parentNode.removeChild(c);
    c.parentNode = this;
    this.children.push(c);
    return c;
  }

  append(...items: Array<MiniEl | string>): void {
    for (const it of items) {
      this.appendChild(typeof it === 'string' ? new MiniEl(this.ownerDocument, '#text', it) : it);
    }
  }

  replaceChildren(...items: Array<MiniEl | string>): void {
    for (const c of [...this.children]) c.parentNode = null;
    this.children.length = 0;
    this.textContent = '';
    this.append(...items);
  }

  insertBefore(c: MiniEl, ref: MiniEl | null): MiniEl {
    if (c === ref) return c;
    if (c.parentNode) c.parentNode.removeChild(c);
    c.parentNode = this;
    const i = ref ? this.children.indexOf(ref) : -1;
    if (i >= 0) this.children.splice(i, 0, c);
    else this.children.push(c);
    return c;
  }

  addEventListener(type: string, fn: (ev: FakeEv) => void, opts?: { signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
    opts?.signal?.addEventListener('abort', () => {
      const idx = list.indexOf(fn);
      if (idx >= 0) list.splice(idx, 1);
    }, { once: true });
  }

  dispatch(type: string, init: Partial<FakeEv> = {}): FakeEv {
    const ev: FakeEv = {
      target: this,
      button: 0,
      defaultPrevented: false,
      propagationStopped: false,
      ...init,
      preventDefault() { this.defaultPrevented = true; },
      stopPropagation() { this.propagationStopped = true; },
    };
    let cur: MiniEl | null = this;
    while (cur) {
      for (const fn of [...(cur.listeners.get(type) ?? [])]) fn(ev);
      if (ev.propagationStopped) break;
      cur = cur.parentNode;
    }
    return ev;
  }

  closest(sel: string): MiniEl | null {
    const parts = sel.split(',').map((s) => s.trim());
    let cur: MiniEl | null = this;
    while (cur) {
      for (const p of parts) {
        if (p === 'button' && cur.tagName === 'BUTTON') return cur;
        if (p === 'a[href]' && cur.tagName === 'A' && cur.hasAttribute('href')) return cur;
        if (p === '[role="button"]' && cur.getAttribute('role') === 'button') return cur;
        if (p === '[role="link"]' && cur.getAttribute('role') === 'link') return cur;
      }
      cur = cur.parentNode;
    }
    return null;
  }

  querySelector(sel: string): MiniEl | null {
    return this.queryAll(sel)[0] ?? null;
  }

  queryAll(sel: string): MiniEl[] {
    const out: MiniEl[] = [];
    const m = /^\[data-([a-z-]+)="([^"]+)"\]$/.exec(sel);
    const visit = (n: MiniEl): void => {
      for (const c of n.children) {
        if (m && c.dataset[m[1]!] === m[2]) out.push(c);
        else if (sel.toUpperCase() === c.tagName) out.push(c);
        visit(c);
      }
    };
    visit(this);
    return out;
  }
}

class MiniDoc {
  activeElement: MiniEl | null = null;
  selection: { isCollapsed: boolean; text: string; anchorNode: MiniEl | null; focusNode: MiniEl | null } | null = null;
  readonly openedUrls: string[] = [];
  readonly defaultView = {
    getSelection: () => this.selection
      ? {
          isCollapsed: this.selection.isCollapsed,
          anchorNode: this.selection.anchorNode,
          focusNode: this.selection.focusNode,
          toString: () => this.selection?.text ?? '',
        }
      : null,
    open: (url: string) => { this.openedUrls.push(url); },
  };
  createElement(tag: string): MiniEl { return new MiniEl(this, tag); }
  createTextNode(text: string): MiniEl { return new MiniEl(this, '#text', text); }
}

describe('@imp/components/row_helpers incremental-disclosure contract', () => {
  it('stays domain-free, free of unsafe sinks, packed in asset_manifest.json, and <= 12 KiB gz', () => {
    const src = readFileSync(resolve(UI_ROOT, 'components/row_helpers.ts'), 'utf8');
    assert.doesNotMatch(src, /\b(?:attachShadow|shadowRoot|innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/);
    assert.doesNotMatch(src, /\beval\s*\(|\bnew\s+Function\b|:\s*any\b|\bas\s+any\b|@ts-(?:ignore|expect-error|nocheck)/);
    assert.doesNotMatch(src, /\b(?:session_id|agent_id|turn_id|tool_call|task_id|swarm|kanban)\b/i);
    const dist = readFileSync(resolve(UI_ROOT, 'components/dist/row_helpers.js'));
    assert.ok(gzipSync(dist, { level: 9 }).byteLength <= 12 * 1024);
    const manifest = JSON.parse(readFileSync(resolve(UI_ROOT, 'dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    assert.ok('ui/components/row_helpers.js' in manifest.assets);
  });

  it('tracks, prunes, and scope-resets expanded keys via createDisclosureState', () => {
    const st = rowHelpers.createDisclosureState('agent-a');
    assert.equal(st.toggle('k1'), true);
    assert.equal(st.set('k2', true), true);
    assert.equal(st.set('k2', true), false);
    assert.equal(st.reset('agent-a'), false, 'same scope preserves expanded keys');
    assert.deepEqual(st.keys(), ['k1', 'k2']);
    assert.equal(st.prune(new Set(['k2', 'k3'])), 1);
    assert.deepEqual(st.keys(), ['k2']);
    assert.equal(st.reset('agent-b'), true, 'scope change clears expanded keys');
    assert.equal(st.size, 0);
    assert.equal(st.scope, 'agent-b');
  });

  it('separates sibling toggle and open controls, blocks unsafe URLs, preserves selection/drag, and omits empty controls', () => {
    const doc = new MiniDoc();
    const ac = new AbortController();
    const row = doc.createElement('imp-row');
    row.interactive = true;
    const body = doc.createElement('div');
    body.dataset['part'] = 'body';
    const title = doc.createElement('span', 'Build widget');
    title.dataset['part'] = 'title';
    body.appendChild(title);
    row.appendChild(body);

    const toggles: boolean[] = [];
    let opens = 0;
    const h = rowHelpers.attachRowDisclosure(row as unknown as ImpRow, {
      doc: doc as unknown as Document,
      signal: ac.signal,
      onToggle: (next) => toggles.push(next),
      onOpen: () => { opens++; },
    });

    // Sparse + unsafe href -> neither toggle/panel nor open link/cue is mounted.
    h.sync({ label: 'Build widget', expandable: false, expanded: true, href: 'javascript:alert(1)' });
    assert.equal(row.interactive, false);
    assert.equal(row.querySelector('[data-part="disclosure-toggle"]'), null);
    assert.equal(row.querySelector('[data-part="disclosure-panel"]'), null);
    assert.equal(row.querySelector('[data-part="disclosure-open"]'), null);
    assert.equal(row.querySelector('[data-part="disclosure-cue"]'), null);
    title.dispatch('click');
    assert.equal(opens, 0);

    // Expandable + safe href -> strictly sibling controls, zero nesting, panel linked via ARIA.
    h.sync({ label: 'Build widget', expandable: true, expanded: false, href: '/?view=tasks&task=task-1' });
    const toggle = h.toggle as unknown as MiniEl;
    const openLink = h.openLink as unknown as MiniEl;
    const panel = h.panel as unknown as MiniEl;
    assert.equal(toggle.parentNode, row);
    assert.equal(openLink.parentNode, row);
    assert.equal(panel.parentNode, row);
    assert.equal(toggle.contains(openLink), false);
    assert.equal(openLink.contains(toggle), false);
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    assert.equal(toggle.getAttribute('aria-controls'), panel.id);
    assert.equal(panel.getAttribute('role'), 'region');
    assert.equal(panel.getAttribute('aria-labelledby'), toggle.id);
    assert.equal(panel.hidden, true);
    assert.equal(row.children[0], toggle);
    assert.equal(row.children[1], openLink);
    assert.equal(row.children[row.children.length - 1], panel);

    // Toggle click expands without navigating.
    toggle.dispatch('click');
    assert.deepEqual(toggles, [true]);
    assert.equal(opens, 0);

    h.sync({ label: 'Build widget', expandable: true, expanded: true, href: '/?view=tasks&task=task-1' });
    assert.equal(toggle.getAttribute('aria-expanded'), 'true');
    assert.equal(panel.hidden, false);

    // Clicking inside expanded panel prose does NOT navigate the row.
    (h.body as unknown as MiniEl).dispatch('click');
    assert.equal(opens, 0);

    // Active text selection suppresses navigation; drag-select suppresses navigation.
    doc.selection = { isCollapsed: false, text: 'Build', anchorNode: title, focusNode: title };
    title.dispatch('click');
    openLink.dispatch('click');
    assert.equal(opens, 0);
    doc.selection = null;

    title.dispatch('pointerdown', { clientX: 10, clientY: 10 });
    title.dispatch('pointerup', { clientX: 40, clientY: 10 });
    title.dispatch('click');
    assert.equal(opens, 0);

    // Clean click on title, openLink, and Space on openLink navigate without toggling.
    title.dispatch('click');
    openLink.dispatch('click');
    openLink.dispatch('keydown', { key: ' ' });
    assert.equal(opens, 3);
    assert.deepEqual(toggles, [true]);

    // Modified click on title opens new tab without calling onOpen.
    title.dispatch('click', { metaKey: true, button: 0 });
    assert.equal(opens, 3);
    assert.deepEqual(doc.openedUrls, ['/?view=tasks&task=task-1']);

    // Re-syncing expandable=false removes toggle & panel cleanly; dispose detaches listeners.
    h.sync({ label: 'Build widget', expandable: false, expanded: false, href: null });
    assert.equal(toggle.parentNode, null);
    assert.equal(panel.parentNode, null);
    assert.equal(openLink.parentNode, null);
    h.dispose();
  });

  it('preserves descendant focus and DOM identity in reconcileDisclosureChildren and createDisclosureBody', () => {
    const doc = new MiniDoc();
    const ac = new AbortController();
    const parent = doc.createElement('div');
    const a = doc.createElement('div');
    const aBtn = doc.createElement('button');
    a.appendChild(aBtn);
    const b = doc.createElement('div');
    parent.append(a, b);
    aBtn.focus();
    const before = aBtn.focusCount;
    // Move `a` before `b` after inserting `c` so `a` itself is relocated while its child is focused.
    parent.replaceChildren(b, a);
    rowHelpers.reconcileDisclosureChildren(parent as unknown as HTMLElement, [a, b] as unknown as HTMLElement[], doc as unknown as Document);
    assert.deepEqual(parent.children, [a, b]);
    assert.equal(aBtn.focusCount, before + 1);

    const bodyEl = doc.createElement('div');
    const hits: string[] = [];
    const drawer = rowHelpers.createDisclosureBody<string>(doc as unknown as Document, bodyEl as unknown as HTMLElement, {
      signal: ac.signal,
      onNavigate: (t) => hits.push(t),
    });
    drawer.update({
      banner: { tone: 'warn', text: 'Waiting on review' },
      prose: 'Full paragraph',
      fields: [
        { key: 'id', label: 'Item', value: 'item-1', mono: true, href: '/?view=tasks&task=item-1', target: 'item-1' },
        { key: 'empty', label: 'Empty', value: '' },
        { key: 'elapsed', label: 'Elapsed', value: '12s' },
      ],
      checklistLabel: 'Checklist (1/2)',
      checklist: [{ state: 'done', text: 'One' }, { state: 'active', text: 'Two' }],
      actions: [
        { key: 'open', label: 'Open', icon: 'check-circle', href: '/?view=tasks&task=item-1', target: 'open' },
        { key: 'bad', label: 'Bad', icon: 'link', href: 'javascript:void(0)', target: 'bad' },
      ],
    });
    const idLink = bodyEl.querySelector('[data-field="id"]')!.children[0]!;
    assert.equal(bodyEl.querySelector('[data-field="empty"]'), null, 'empty fields omitted');
    assert.equal(bodyEl.queryAll('[data-part="disclosure-link"]').length, 1, 'unsafe action href dropped');
    drawer.update({
      prose: 'Full paragraph',
      fields: [
        { key: 'id', label: 'Item', value: 'item-1', mono: true, href: '/?view=tasks&task=item-1', target: 'item-1' },
        { key: 'elapsed', label: 'Elapsed', value: '15s' },
      ],
    });
    assert.strictEqual(bodyEl.querySelector('[data-field="id"]')!.children[0], idLink, 'unchanged link reused');
    assert.equal(bodyEl.querySelector('[data-field="elapsed"]')!.textContent, '15s');
    assert.equal(bodyEl.querySelector('[data-part="disclosure-banner"]')!.hidden, true);
    idLink.dispatch('click');
    assert.deepEqual(hits, ['item-1']);
    ac.abort();
  });
});

describe('Agent, Human & Pool Detail disclosure projections and canonical routing', () => {
  it('resolves canonical routes and gates cleanly on disabled plugins', () => {
    const all = { tasks: true, chat: true, agents: true };
    const noTasks = { tasks: false, chat: true, agents: true };
    const none = { tasks: false, chat: false, agents: false };

    assert.deepEqual(
      rowsMod.resolveAgentRoute({ taskId: 'task-247', threadId: 'msg-1', channel: 'ops' }, all),
      { kind: 'task', taskId: 'task-247', href: '/?view=tasks&task=task-247' },
    );
    assert.deepEqual(
      rowsMod.resolveAgentRoute({ taskId: 'task-247', threadId: 'msg-1', channel: 'ops' }, noTasks),
      { kind: 'chat', channel: 'ops', threadId: 'msg-1', focusId: '', href: '/?channel=ops&thread=msg-1' },
    );
    assert.equal(rowsMod.resolveAgentRoute({ taskId: 'task-247' }, noTasks), null, 'threadless task unlinked when tasks disabled');
    assert.deepEqual(
      rowsMod.resolveAgentRoute({ threadId: 'msg-1', focusId: 'msg-1', channel: 'main' }, all),
      { kind: 'chat', channel: '', threadId: 'msg-1', focusId: 'msg-1', href: '/?thread=msg-1' },
    );
    assert.deepEqual(
      rowsMod.resolveAgentRoute({ channel: 'imp::flywheel', threadId: 'th-9', focusId: 'm-2' }, all),
      { kind: 'chat', channel: 'imp::flywheel', threadId: 'th-9', focusId: 'm-2', href: '/?channel=imp%3A%3Aflywheel&thread=th-9&focus=m-2' },
    );
    assert.deepEqual(
      rowsMod.resolveAgentRoute({ agentId: 'agent:lead' }, all),
      { kind: 'agent', agentId: 'lead', href: '/?view=agents&agent=lead' },
    );
    assert.deepEqual(
      rowsMod.resolveAgentRoute({ humanId: 'human:alex' }, all),
      { kind: 'human', humanId: 'alex', href: '/?view=agents&human=alex' },
    );
    assert.equal(rowsMod.resolveAgentRoute({ agentId: 'lead', taskId: 'task-1', threadId: 't-1' }, none), null);
  });

  it('projects PM-shepherded goal nodes, subtask rollups, origin_thread_id, and last_turn_summary (pm-task-247 root cause)', () => {
    const pmActor = mkNode('agent:pm-task-247', ['actor', 'agent', 'channel:main', 'ephemeral', 'ephemeral_for:task-247', 'role:pm'], 'agent:pm-task-247', {
      spec: { role: 'pm', model: 'model-pro' },
      meta: {
        parent_agent_id: 'lead',
        channel: 'main',
        scope_kind: 'goal',
        scope_id: 'task-247',
        goal_id: 'task-247',
        ephemeral_for: 'task-247',
        origin_thread_id: 'msg-orig-247',
        last_turn_ms: NOW - 3_600_000,
        last_turn_status: 'completed',
        last_turn_summary: 'Re-queued task-256 and task-300 after inspecting the latest slice status with @lead.',
      },
      heartbeat_ms: NOW - 20_000,
    }, NOW - 20_000);
    const goal = mkNode('task-247', ['goal', 'status:active', 'channel:main'], 'agent:lead', {
      title: 'Build Diff Mode end-to-end',
      status: 'active',
      owner: 'agent:pm-task-247',
      channel: 'main',
      summary: 'Deliver physical file/hunk review, conceptual tour, and patch/git provider in small slices.',
      origin_message_id: 'msg-orig-247',
      origin_thread_id: 'msg-orig-247',
    }, NOW - 50_000);
    const c1 = mkNode('task-256', ['task', 'status:todo', 'channel:ops'], 'agent:pm-task-247', {
      title: 'Align wire contract', status: 'todo', goal_id: 'task-247', thread_id: 'th-256', channel: 'ops',
    }, NOW - 30_000);
    const c2 = mkNode('task-257', ['task', 'status:done'], 'agent:pm-task-247', {
      title: 'Land schema spec', status: 'done', thread_id: 'th-257',
    }, NOW - 40_000);
    const c3 = mkNode('task-300', ['task', 'status:blocked'], 'agent:pm-task-247', {
      title: 'Wire viewer pane', status: 'blocked', goal_id: 'task-247', blocked_reason: 'Waiting on task-256',
    }, NOW - 25_000);
    const edges = [
      mkEdge('agent:pm-task-247', 'working_on', 'node:task-247'),
      mkEdge('task-257', 'subtask_of', 'node:task-247'),
    ];
    const agents = graphMod.projectAgents([pmActor], edges, NOW);
    const model = detailMod.projectAgentDetail({
      requested: 'pm-task-247',
      agents,
      actorNodes: [pmActor],
      taskAndReviewNodes: [goal, c1, c2, c3],
      messagesById: new Map(),
      edges,
      loading: false,
      offline: false,
    });

    assert.equal(model.workingOn.length, 1);
    const w = model.workingOn[0]!;
    assert.equal(w.kind, 'goal');
    assert.equal(w.taskId, 'task-247');
    assert.equal(w.title, 'Build Diff Mode end-to-end');
    assert.equal(w.badgeLabel, 'Goal');
    assert.match(w.subtitle, /task-247 · 1\/3 done · 1 task blocked · 1 to do/);
    assert.deepEqual(w.target, { taskId: 'task-247', threadId: 'msg-orig-247', channel: '' });
    assert.ok(w.detail);
    assert.match(w.detail.body ?? '', /Deliver physical file\/hunk review/);
    assert.equal(w.detail.subtasks?.length, 3);
    assert.deepEqual(w.detail.subtasks?.map((s) => s.key), ['task-300', 'task-256', 'task-257']);
    assert.equal(w.detail.fields.find((f) => f.key === 'rollup')?.value, '1/3 done · 1 task blocked · 1 to do');

    const live = model.activity[0]!;
    assert.equal(live.kind, 'live');
    assert.equal(live.title, 'Working on task-247');
    assert.deepEqual(live.target, { taskId: 'task-247', threadId: 'msg-orig-247', channel: '' });
    assert.ok(live.detail);
    assert.match(live.detail.body ?? '', /Re-queued task-256 and task-300/);
    assert.equal(live.detail.fields.find((f) => f.key === 'turn')?.value, 'Last turn completed');
    assert.deepEqual(live.detail.fields.find((f) => f.key === 'parent')?.target, { agentId: 'lead' });
    assert.equal(live.detail.fields.find((f) => f.key === 'target')?.value, 'task-247 · Build Diff Mode end-to-end');
  });

  it('projects rich task/live/message/review details, omits sparse details, and enriches human & pool profiles', () => {
    const longMsg = 'A'.repeat(180) + ' tail-marker-untruncated';
    const worker = mkNode('agent:w1', ['actor', 'agent', 'role:worker', 'ephemeral', 'pool:worker', 'ephemeral_for:task-10'], 'agent:w1', {
      spec: { role: 'worker', model: 'model-fast' },
      meta: {
        active_turn: true,
        active_phase: 'working',
        active_tool: 'run_shell_command',
        active_form: 'Running suite',
        active_turn_started_ms: NOW - 95_000,
        active_thread: 'th-10',
        task_id: 'task-10',
        channel: 'ops',
        last_turn_ms: NOW - 95_000,
      },
      heartbeat_ms: NOW - 2_000,
    });
    const richTask = mkNode('task-10', ['task', 'status:in_progress', 'priority:1', 'channel:ops'], 'agent:lead', {
      title: 'Implement disclosure rows',
      status: 'in_progress',
      priority: 1,
      owner: 'agent:w1',
      summary: 'Shared primitive with sibling toggle and open link.',
      active_form: 'Running suite',
      steps: ['[x] Design', '[~] Code', '[ ] Verify'],
      pending_change: 'rev-401',
      submitted_change: { label: 'rev-399' },
      reviewers: ['agent:rev1'],
      thread_id: 'th-10',
      origin_thread_id: 'th-orig',
      channel: 'ops',
      rollup: { leaf_counts: { done: 2, in_progress: 1 } },
    }, NOW - 5_000);
    const sparseTask = mkNode('task-11', ['task', 'status:todo'], 'agent:lead', {
      title: 'Bare task', status: 'todo', owner: 'agent:w1',
    }, NOW - 8_000);
    const revNode = mkNode('rev-1', ['review'], 'agent:w1', {
      task_id: 'task-10', reviewer: 'agent:w1', verdict: 'changes', defect_class: 'missing_test',
      comment: 'Please add a regression test for disabled-plugin fallback.\n\nSecond paragraph kept intact.',
      created_ms: NOW - 6_000,
    }, NOW - 6_000);
    const msgNodes = [
      mkNode('m-long', ['message', 'channel:ops'], 'agent:w1', {
        author: 'agent:w1', body: longMsg, channel: 'ops', parent_id: 'th-10', created_at: NOW - 4_000,
      }, NOW - 4_000),
      mkNode('m-sparse', ['message'], 'agent:w1', {
        author: 'agent:w1', body: 'Done', created_at: NOW - 7_000,
      }, NOW - 7_000),
      mkNode('m-human', ['message', 'channel:ops'], 'human:alex', {
        author: 'human:alex', body: 'Please ship **disclosure** rows soon.', channel: 'ops', created_at: NOW - 3_000,
      }, NOW - 3_000),
    ];
    const graph = graphMod.projectStoreGraph(msgNodes, []);
    const agents = graphMod.projectAgents([worker], [], NOW, { activityById: graph.agentActivityById });
    const w = detailMod.projectAgentDetail({
      requested: 'w1',
      agents,
      actorNodes: [worker],
      taskAndReviewNodes: [richTask, sparseTask, revNode],
      messagesById: graph.messagesById,
      edges: [],
      loading: false,
      offline: false,
    });

    const rt = w.workingOn.find((i) => i.taskId === 'task-10')!;
    assert.equal(rt.detail?.fields.find((f) => f.key === 'priority')?.value, 'P1');
    assert.equal(rt.detail?.fields.find((f) => f.key === 'pending')?.value, 'rev-401');
    assert.equal(rt.detail?.fields.find((f) => f.key === 'submitted')?.value, 'rev-399');
    assert.equal(rt.detail?.fields.find((f) => f.key === 'rollup')?.value, '2/3 done · 1 in progress');
    assert.equal(rt.detail?.stepsLabel, 'Checklist (1/3)');
    assert.equal(rt.detail?.steps?.length, 3);
    assert.ok(rt.detail?.actions?.some((a) => a.key === 'origin:th-orig'));

    const st = w.workingOn.find((i) => i.taskId === 'task-11')!;
    assert.equal(st.detail, undefined, 'sparse task omits empty disclosure drawer');
    assert.deepEqual(st.target, { taskId: 'task-11' });

    const live = w.activity.find((a) => a.key === 'live')!;
    assert.equal(live.detail?.elapsedSinceMs, NOW - 95_000);
    assert.equal(live.detail?.fields.find((f) => f.key === 'tool')?.value, 'run_shell_command');

    const lm = w.activity.find((a) => a.key === 'msg:m-long')!;
    assert.ok(lm.title.length <= 140);
    assert.match(lm.detail?.body ?? '', /tail-marker-untruncated/);
    assert.deepEqual(lm.target, { threadId: 'th-10', focusId: 'm-long', channel: 'ops' });

    const sm = w.activity.find((a) => a.key === 'msg:m-sparse')!;
    assert.equal(sm.detail, undefined, 'sparse message omits empty disclosure drawer');

    const rv = w.activity.find((a) => a.key === 'rev:rev-1')!;
    assert.equal(rv.detail?.fields.find((f) => f.key === 'defect')?.value, 'missing test');
    assert.match(rv.detail?.body ?? '', /Second paragraph kept intact/);

    // Sparse unlinked live turn -> no target and no disclosure detail.
    const bareActor = mkNode('agent:bare', ['actor', 'agent'], 'agent:bare', {
      status: 'working', active_turn: true, heartbeat_ms: NOW - 1_000,
    });
    const bare = detailMod.projectAgentDetail({
      requested: 'bare',
      agents: graphMod.projectAgents([bareActor], [], NOW),
      actorNodes: [bareActor],
      taskAndReviewNodes: [],
      messagesById: new Map(),
      edges: [],
      loading: false,
      offline: false,
    });
    assert.equal(bare.activity[0]?.target, null);
    assert.equal(bare.activity[0]?.detail, undefined);

    // Human profile receives enriched taskId target + task/message disclosure details.
    const humanTask = mkNode('task-20', ['task', 'status:in_progress', 'channel:ops'], 'human:alex', {
      title: 'Alex task', status: 'in_progress', priority: 2, owner: 'agent:w1', thread_id: 'th-20', channel: 'ops',
    });
    const human = poolMod.projectHumanDetail({
      requested: 'alex',
      actorNodes: [],
      messageNodes: msgNodes,
      messagesById: graph.messagesById,
      workNodes: [humanTask],
      edges: [],
      loading: false,
      offline: false,
      selfId: 'alex',
      cleanPreview: detailMod.cleanPreviewText,
    });
    assert.deepEqual(human.workingOn[0]?.target, { taskId: 'task-20', threadId: 'th-20', channel: 'ops' });
    assert.equal(human.workingOn[0]?.detail?.fields.find((f) => f.key === 'priority')?.value, 'P2');
    assert.deepEqual(human.workingOn[0]?.detail?.fields.find((f) => f.key === 'assignee')?.target, { agentId: 'w1' });
    assert.ok(human.activity[0]?.detail);

    // Role pool detail enriches active instance with agentId target and latest run with taskId target + detail.
    const pool = poolMod.parseRolePool({
      role: 'worker', lifecycle: 'scoped', scope: 'task', binding: 'task_claim',
      active_count: 1, max_concurrent: 2, active_principals: ['w1'], effective_model: 'model-fast',
      latest_run: {
        role: 'worker', scope_kind: 'task', scope_id: 'task-10', scope_title: 'Implement disclosure rows',
        thread_id: 'th-10', principal: 'w1', round: 2, attempt: 1, outcome: 'handed_off',
        started_at_ms: NOW - 120_000, finished_at_ms: NOW - 60_000, summary: 'Uploaded draft and passed tests.',
      },
    })!;
    const poolDet = detailMod.projectAgentDetail({
      requested: 'pool:worker',
      agents,
      actorNodes: [worker],
      taskAndReviewNodes: [],
      messagesById: new Map(),
      edges: [],
      loading: false,
      offline: false,
      rolePools: {
        enabled: true, disabledReason: '', pools: [pool], paused: false, pauseReason: '',
        pausedAtMs: null, pausedByExternalOverride: false, configWritable: true, configWritableReason: '',
      },
    });
    assert.equal(poolDet.workingOn[0]?.target?.agentId, 'w1');
    assert.ok(poolDet.workingOn[0]?.detail);
    assert.deepEqual(poolDet.activity[0]?.target, { taskId: 'task-10', threadId: 'th-10' });
    assert.equal(poolDet.activity[0]?.detail?.fields.find((f) => f.key === 'duration')?.value, '1m');
  });

  it('retains expanded rows across SSE ticks, prunes removed keys, and resets on agent switch', () => {
    const doc = new MiniDoc();
    const ac = new AbortController();
    const opened: unknown[] = [];
    let caps = { tasks: true, chat: true, agents: true };
    const view = detailMod.createAgentDetailView(doc as unknown as Document, ac.signal, {
      onBack: () => {},
      onMessage: () => {},
      onOpenModel: () => {},
      onOpenTarget: (t) => opened.push(t),
      getNavCaps: () => caps,
    });
    const mkTaskModel = (key: string, includeSparse = true, activeForm = 'Step A') => {
      const t1 = mkNode('task-1', ['task', 'status:in_progress'], 'agent:lead', {
        title: 'Task one', status: 'in_progress', owner: key, active_form: activeForm, priority: 1,
      });
      const t2 = mkNode('task-2', ['task', 'status:todo'], 'agent:lead', {
        title: 'Task two', status: 'todo', owner: key,
      });
      return detailMod.projectAgentDetail({
        requested: key, agents: [], actorNodes: [],
        taskAndReviewNodes: includeSparse ? [t1, t2] : [t1],
        messagesById: new Map(), edges: [], loading: false, offline: false,
      });
    };

    view.update(mkTaskModel('w1'), NOW);
    const root = view.element as unknown as MiniEl;
    const list = root.querySelector('[data-part="working-list"]')!;
    const r1 = list.children[0]!;
    const r2 = list.children[1]!;
    assert.equal(r2.querySelector('[data-part="disclosure-toggle"]'), null);
    assert.equal(r2.querySelector('[data-part="disclosure-open"]')?.getAttribute('href'), '/?view=tasks&task=task-2');

    // Expand r1, then disable tasks plugin and tick SSE -> r1 stays expanded, same DOM, r2 becomes non-clickable.
    const tgl = r1.querySelector('[data-part="disclosure-toggle"]')!;
    tgl.dispatch('click');
    assert.equal(tgl.getAttribute('aria-expanded'), 'true');
    assert.equal(opened.length, 0);

    caps = { tasks: false, chat: true, agents: true };
    view.update(mkTaskModel('w1', true, 'Step B'), NOW + 5_000);
    assert.strictEqual(list.children[0], r1);
    assert.equal(tgl.getAttribute('aria-expanded'), 'true');
    assert.equal(r1.querySelector('[data-field="active"]')?.textContent, 'Step B');
    assert.equal(r2.querySelector('[data-part="disclosure-open"]'), null);

    // Switch to w2 and back to w1 -> expanded state resets cleanly.
    view.update(mkTaskModel('w2', false), NOW + 6_000);
    assert.equal(list.children[0]!.querySelector('[data-part="disclosure-toggle"]')?.getAttribute('aria-expanded'), 'false');
    view.update(mkTaskModel('w1', false), NOW + 7_000);
    assert.equal(list.children[0]!.querySelector('[data-part="disclosure-toggle"]')?.getAttribute('aria-expanded'), 'false');
    // Verify sticky section attributes on Working on & Recent activity.
    for (const secId of ['working-on', 'recent-activity']) {
      const s = root.querySelector(`[data-section="${secId}"]`);
      assert.ok(s, `missing section ${secId}`);
      assert.equal(s.dataset['impStickySection'], '1');
      const hdr = s.children[0]!;
      assert.equal(hdr.dataset['impStickyHead'], '1');
      assert.equal(hdr.dataset['impStickyCollapsed'], 'false');
    }
    const detailSrc = readFileSync(resolve(SWARM_UI_ROOT, 'agent_detail.ts'), 'utf8');
    assert.match(detailSrc, /html\[data-imp-host='ios'\] \[data-slot='main'\] \.swarm-agents:not\(:has\(> \.swarm-agents-bar:not\(\[hidden\]\)\)\)/);
    assert.match(detailSrc, /--_sticky-base:var\(--imp-reserve-top,0px\)/);
    assert.match(detailSrc, /:not\(\[data-imp-sticky-trail\]\)::before/);
    ac.abort();
  });
});
