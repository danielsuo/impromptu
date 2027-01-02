// Behavioral Node unit tests for packages/cos/ui/cos_cockpit.ts (mountCosCockpit).
import assert from 'node:assert/strict';
import {existsSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import type {CosControlReq, CosControlResp, CosRawSnapshot} from '../cos_model.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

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
        const cand = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

function camelToKebab(s: string): string {
  return s.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`);
}
type Listener = (ev: Record<string, unknown>) => void;

class FakeTarget {
  private readonly _l = new Map<string, Array<{ fn: Listener; once: boolean }>>();
  addEventListener(type: string, fn: Listener, opts?: boolean | { once?: boolean; signal?: AbortSignal }): void {
    const o = typeof opts === 'object' && opts ? opts : undefined;
    if (o?.signal?.aborted) return;
    const list = this._l.get(type) ?? [];
    list.push({ fn, once: Boolean(o?.once) });
    this._l.set(type, list);
    o?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void {
    const list = this._l.get(type);
    if (list) this._l.set(type, list.filter((e) => e.fn !== fn));
  }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const type = String(ev['type']);
    if (!ev['target']) ev['target'] = this;
    for (const e of [...(this._l.get(type) ?? [])]) {
      if (e.once) this.removeEventListener(type, e.fn);
      e.fn(ev);
    }
    return !ev['defaultPrevented'];
  }
}

class FakeClassList {
  private readonly _s = new Set<string>();
  sync(raw: string): void { this._s.clear(); for (const c of raw.split(/\s+/)) if (c) this._s.add(c); }
  toString(): string { return [...this._s].join(' '); }
  add(...cs: string[]): void { for (const c of cs) if (c) this._s.add(c); }
  remove(...cs: string[]): void { for (const c of cs) this._s.delete(c); }
  contains(c: string): boolean { return this._s.has(c); }
  toggle(c: string, f?: boolean): boolean { const n = f ?? !this._s.has(c); if (n) this._s.add(c); else this._s.delete(c); return n; }
}

class FakeEl extends FakeTarget {
  readonly nodeType = 1;
  readonly localName: string;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly classList = new FakeClassList();
  readonly attrs = new Map<string, string>();
  readonly dataset: Record<string, string>;
  readonly style = { setProperty() {}, removeProperty() {}, getPropertyValue: () => '' };
  children: FakeEl[] = [];
  parentNode: FakeEl | null = null;
  hidden = false;
  disabled = false;
  open = false;
  title = '';
  value = '';
  type = '';
  href = '';
  rel = '';
  isConnected = true;
  private _text = '';

  constructor(tag: string, doc: FakeDoc) {
    super();
    this.localName = tag.toLowerCase();
    this.tagName = this.localName.toUpperCase();
    this.ownerDocument = doc;
    const attrs = this.attrs;
    this.dataset = new Proxy({} as Record<string, string>, {
      get: (_t, k) => (typeof k === 'string' ? attrs.get(`data-${camelToKebab(k)}`) : undefined),
      set: (_t, k, v) => { if (typeof k === 'string') attrs.set(`data-${camelToKebab(k)}`, String(v)); return true; },
      deleteProperty: (_t, k) => { if (typeof k === 'string') attrs.delete(`data-${camelToKebab(k)}`); return true; },
    });
  }
  get parentElement(): FakeEl | null { return this.parentNode; }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  get className(): string { return this.classList.toString(); }
  set className(v: string) { this.classList.sync(v); }
  get textContent(): string {
    return this.children.length ? this._text + this.children.map((c) => c.textContent).join('') : this._text;
  }
  set textContent(v: string) { this._text = v ?? ''; this.children = []; }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  toggleAttribute(k: string, f?: boolean): boolean {
    const n = f ?? !this.attrs.has(k);
    if (n) this.attrs.set(k, ''); else this.attrs.delete(k);
    return n;
  }
  appendChild<T extends FakeEl>(c: T): T {
    c.parentNode?.removeChild(c);
    c.parentNode = this;
    this.children.push(c);
    return c;
  }
  append(...ns: Array<FakeEl | string>): void {
    for (const n of ns) {
      if (typeof n === 'string') { const t = new FakeEl('#text', this.ownerDocument); t.textContent = n; this.appendChild(t); }
      else this.appendChild(n);
    }
  }
  removeChild(c: FakeEl): FakeEl {
    const i = this.children.indexOf(c);
    if (i >= 0) { this.children.splice(i, 1); c.parentNode = null; }
    return c;
  }
  remove(): void { this.parentNode?.removeChild(this); }
  replaceChildren(...ns: Array<FakeEl | string>): void {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this._text = '';
    this.append(...ns);
  }
  matches(sel: string): boolean {
    const s = sel.trim();
    if (!s) return false;
    const m = /^([a-z0-9-]+)?(?:\.([a-z0-9_-]+))?(?:\[([a-z0-9-]+)(?:="([^"]*)")?\])?$/i.exec(s);
    if (!m) return false;
    const [, tag, cls, attr, val] = m;
    if (tag && this.localName !== tag.toLowerCase()) return false;
    if (cls && !this.classList.contains(cls)) return false;
    if (attr && (!this.attrs.has(attr) || (val !== undefined && this.attrs.get(attr) !== val))) return false;
    return true;
  }
  closest(sel: string): FakeEl | null {
    let cur: FakeEl | null = this;
    while (cur) { if (cur.matches(sel)) return cur; cur = cur.parentNode; }
    return null;
  }
  querySelectorAll(sel: string): FakeEl[] {
    const parts = sel.trim().split(/\s+/);
    const out: FakeEl[] = [];
    const last = parts[parts.length - 1]!;
    const walk = (n: FakeEl): void => {
      for (const ch of n.children) {
        if (ch.matches(last)) {
          let ok = true;
          let anc = ch.parentNode;
          for (let i = parts.length - 2; i >= 0; i--) {
            while (anc && anc !== this && !anc.matches(parts[i]!)) anc = anc.parentNode;
            if (!anc || anc === this) { ok = false; break; }
            anc = anc.parentNode;
          }
          if (ok) out.push(ch);
        }
        walk(ch);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
  focus(): void { this.ownerDocument.activeElement = this; }
  getBoundingClientRect() { return { top: 0, left: 0, right: 800, bottom: 40, width: 800, height: 40 }; }
  press(): void { this.dispatchEvent({ type: 'imp-action', target: this, detail: { id: this.dataset['action'] } }); }
}

class FakeWin extends FakeTarget {
  navigator = { onLine: true };
  matchMedia(q: string) { return { matches: false, media: q, addEventListener() {}, removeEventListener() {} }; }
  getComputedStyle() { return { getPropertyValue: () => '', position: 'static', overflowY: 'auto' }; }
  requestAnimationFrame(fn: () => void): number { fn(); return 1; }
  cancelAnimationFrame(): void {}
}

class FakeDoc extends FakeTarget {
  readonly documentElement: FakeEl;
  readonly head: FakeEl;
  readonly body: FakeEl;
  readonly defaultView = new FakeWin();
  activeElement: FakeEl | null = null;
  constructor() {
    super();
    this.documentElement = new FakeEl('html', this);
    this.head = new FakeEl('head', this);
    this.body = new FakeEl('body', this);
    this.documentElement.append(this.head, this.body);
  }
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createTextNode(t: string): FakeEl { const n = new FakeEl('#text', this); n.textContent = t; return n; }
  querySelector(sel: string): FakeEl | null { return this.documentElement.querySelector(sel); }
  querySelectorAll(sel: string): FakeEl[] { return this.documentElement.querySelectorAll(sel); }
}

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') g['HTMLElement'] = class {};
if (typeof g['Element'] === 'undefined') g['Element'] = FakeEl;
if (typeof g['CSS'] === 'undefined') g['CSS'] = { escape: (s: string) => s };
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = { get: (n: string) => reg.get(n), define: (n: string, c: unknown) => { reg.set(n, c); } };
}
if (typeof g['CustomEvent'] === 'undefined') {
  g['CustomEvent'] = class extends Event {
    readonly detail: unknown;
    constructor(t: string, init?: { detail?: unknown; bubbles?: boolean; cancelable?: boolean }) {
      super(t, init);
      this.detail = init?.detail;
    }
  };
}

const [{ mountCosCockpit }, { CosApiError }, model] = await Promise.all([
  import('../cos_cockpit.ts'),
  import('../cos_api.ts'),
  import('../cos_model.ts'),
]);

const NOW = 1_700_000_000_000;
const SHA_A = 'a'.repeat(64);
const SHA_B = 'b'.repeat(64);
function flush(ms = 10): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function findAll(root: FakeEl, pred: (e: FakeEl) => boolean): FakeEl[] {
  const out: FakeEl[] = [];
  const walk = (n: FakeEl): void => {
    for (const c of n.children) { if (pred(c)) out.push(c); walk(c); }
  };
  walk(root);
  return out;
}
function byAction(root: FakeEl, action: string): FakeEl | undefined {
  return findAll(root, (e) => e.dataset['action'] === action)[0];
}
function byPart(root: FakeEl, part: string): FakeEl | undefined {
  return findAll(root, (e) => e.dataset['part'] === part)[0];
}

function richSnapshot(): CosRawSnapshot {
  return {
    asOfSeq: 42,
    fetchedAtMs: NOW - 10_000,
    inbox: [
      {
        id: 'inbox:1',
        tags: ['inbox', 'status:pending', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW - 10,
        body: {
          scope_id: 'proj-alpha',
          attention_reason: 'decision',
          preview_summary: 'Approve reply on issue 412',
          draft_id: 'cos:draft:proj-alpha:d-1',
          approver_principal: 'human:carol',
          on_edit: 'draft_reply',
        },
      },
      {
        id: 'inbox:2',
        tags: ['inbox', 'status:pending', 'scope_id:team-core'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW - 20,
        body: {
          scope_id: 'team-core',
          attention_reason: 'triage',
          title: 'Cycle-time p90 up 2x',
          target_tool: 'flywheel.watch',
        },
      },
      {
        id: 'inbox:dec-1',
        tags: ['inbox', 'status:pending', 'decision:v1', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 2,
        updated_at: NOW - 5,
        body: {
          scope_id: 'proj-alpha',
          decision_id: 'inbox:dec-1',
          decision_status: 'pending',
          headline: 'Pick rollout window',
          context: 'Canary passed.',
          options: [
            { id: 'now', label: 'Roll out now', summary: 'Low traffic', door: 'two_way' },
            { id: 'later', label: 'Wait until Monday', summary: 'More staff', door: 'two_way' },
          ],
          recommended_option_id: 'now',
          discussion_thread_id: 'msg-thread-1',
          channel: 'ops',
        },
      },
    ],
    drafts: [
      {
        id: 'cos:draft:proj-alpha:d-1',
        tags: ['cos.draft', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 3,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_run_id: 'cos:run:proj-alpha:1',
          target_tool: 'github_issue_comment',
          stage_policy: 'always_review',
          approver_principal: 'human:carol',
          payload_sha256: SHA_A,
          preview_summary: 'Reply to issue 412',
          payload: { body: 'Hello \u202Eworld' },
          hwm_trust_class: 'untrusted_external',
          ifc_label: { compartments: ['scope:proj-alpha', 'scope:personal'] },
          created_at_ms: NOW - 500,
        },
      },
    ],
    commitments: [
      {
        id: 'cos:commit:proj-alpha:c-1',
        tags: ['cos.commitment', 'scope_id:proj-alpha'],
        owner: 'human:carol',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          title: 'Reply to design comment',
          owner_principal: 'human:carol',
          counterparty: 'human:alice',
          due_at_ms: NOW - 3_600_000,
          hwm_trust_class: 'verified_human',
        },
      },
    ],
    loopRuns: [
      {
        id: 'cos:run:proj-alpha:1',
        tags: ['cos.loop_run', 'status:sleeping', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 10,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_def_id: 'cos:loop_def:github:issue_followup',
          current_step: 'wait_reply',
          iteration: 2,
          budget: { tokens: 36400, steps: 45 },
          subject_key: 'acme/repo#412',
          hwm_trust_class: 'untrusted_external',
          updated_at_ms: NOW,
        },
      },
      {
        id: 'cos:run:proj-alpha:2',
        tags: ['cos.loop_run', 'status:paused', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 4,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_def_id: 'cos:loop_def:github:issue_followup',
          current_step: 'check',
          iteration: 1,
          pause_reason: 'manual hold',
          updated_at_ms: NOW,
        },
      },
      {
        id: 'cos:run:proj-alpha:3',
        tags: ['cos.loop_run', 'status:circuit_open', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 7,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_def_id: 'cos:loop_def:github:issue_followup',
          current_step: 'draft_reply',
          iteration: 5,
          last_error: 'rate limited',
          updated_at_ms: NOW,
        },
      },
    ],
    triggerDefs: [
      {
        id: 'cos:trigger_def:github:issue_activity',
        tags: ['cos.trigger_def', 'status:available', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'issue_activity',
          title: 'GitHub issue activity',
          provider_pkg: 'github',
          provider_ring: 'ring1a',
          provider_sha256: SHA_A,
          listener_kind: 'signal',
          coalesce_window_ms: 120_000,
        },
      },
    ],
    loopDefs: [
      {
        id: 'cos:loop_def:github:issue_followup',
        tags: ['cos.loop_def', 'status:available', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'issue_followup',
          title: 'Issue follow-up',
          provider_pkg: 'github',
          provider_ring: 'ring1a',
          provider_sha256: SHA_A,
          max_iterations: 6,
          min_cooldown_ms: 60_000,
          steps: [{ id: 'check' }, { id: 'wait_reply' }, { id: 'draft_reply' }],
        },
      },
      {
        id: 'cos:loop_def:ext:pending_upg',
        tags: ['cos.loop_def', 'status:pending_approval', 'scope_id:team-core'],
        owner: 'agent:cos',
        version: 2,
        updated_at: NOW,
        body: {
          id: 'pending_upg',
          title: 'External digest',
          provider_pkg: 'ext',
          provider_ring: 'ring2',
          provider_sha256: SHA_B,
          previous_sha256: SHA_A,
          upgrade_reason: 'sha_changed',
          steps: [{ id: 'run' }],
        },
      },
    ],
    loopBindings: [
      {
        id: 'cos:binding:proj-alpha:1',
        tags: ['cos.loop_binding', 'scope_id:proj-alpha'],
        owner: 'human:carol',
        version: 1,
        updated_at: NOW,
        body: { scope_id: 'proj-alpha', loop_def_id: 'cos:loop_def:github:issue_followup', enabled: true },
      },
    ],
    proposals: [
      {
        id: 'kn-cos-pref-1',
        tags: ['artifact', 'kb:proposed', 'cos:preference_proposal', 'status:proposed', 'scope_id:proj-alpha'],
        owner: 'human:alice',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          title: 'Quiet repeated alerts',
          category: 'nudge',
          origin: 'open_channel',
          evidence_count: 2,
          owner_principal: 'human:carol',
          proposal_sha256: SHA_A,
        },
      },
    ],
    policies: {
      'proj-alpha': null,
      'team-core': {
        id: 'policy:scope:team-core:cos',
        tags: ['policy', 'scope_id:team-core'],
        owner: 'human:carol',
        version: 2,
        updated_at: NOW,
        body: { paused: true, pause_reason: 'freeze window' },
      },
    },
  };
}

describe('packages/cos/ui/cos_cockpit.ts mountCosCockpit', () => {
  it('renders all 5 bands, filters scopes, executes draft/loop/scope/undo/snooze/promote flows, and rolls back errors', async () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    doc.body.appendChild(root);
    const ac = new AbortController();
    const controls: CosControlReq[] = [];
    const scopes: Array<string | null> = [];
    const promoted: string[] = [];
    const snoozed: Array<{ id: string; until: number }> = [];
    const navs: Array<{ cmd: string; args: unknown }> = [];
    const toasts: unknown[] = [];
    let confirmNext = true;
    let failControl: Error | null = null;
    let failLoad: Error | null = null;
    let snap: CosRawSnapshot = richSnapshot();
    let seq = 50;

    const handle = mountCosCockpit(
      root as unknown as HTMLElement,
      { signal: ac.signal, dispatch: (cmd: string, args: unknown) => { navs.push({ cmd, args }); } } as unknown as Parameters<typeof mountCosCockpit>[1],
      {
        viewerPrincipal: 'human:carol',
        now: () => NOW,
        initialSnapshot: snap,
        loadSnapshot: async () => { if (failLoad) throw failLoad; return snap; },
        invokeControl: async (req): Promise<CosControlResp> => {
          controls.push(req);
          if (failControl) throw failControl;
          seq += 1;
          return {
            ok: true,
            action: req.action,
            changed: true,
            receipt: {
              op_id: `op-${seq}`,
              store_seq: seq,
              door: req.action === 'approve_draft' || req.action === 'cancel_run' ? 'one_way' : 'two_way',
              ...(req.action === 'pause_run' ? {
                undo: {
                  label: 'Resume loop',
                  endpoint: model.COS_CONTROL_ENDPOINT,
                  action: 'resume_run',
                  payload: { action: 'resume_run', run_id: req.run_id ?? '', scope_id: req.scope_id ?? '' },
                },
              } : {}),
            } as CosControlResp['receipt'],
          };
        },
        confirm: async () => confirmNext,
        notify: (t) => { toasts.push(t); },
        onScopeChange: (s) => { scopes.push(s); },
        onPromoteCommitment: (item) => { promoted.push(item.id); },
        onSnooze: (id, until) => { snoozed.push({ id, until }); },
      },
    );
    await flush();

    // All 5 bands + scope bar + draft + 3 loop runs + proposal + commitment + trigger + routine rendered.
    assert.ok(findAll(root, (e) => Boolean(e.dataset['cosBand'])).length >= 5);
    assert.equal(findAll(root, (e) => Boolean(e.dataset['draftId'])).length, 1);
    assert.equal(findAll(root, (e) => Boolean(e.dataset['runId'])).length, 3);
    assert.equal(findAll(root, (e) => Boolean(e.dataset['commitmentId'])).length, 1);
    assert.equal(findAll(root, (e) => Boolean(e.dataset['proposalId'])).length, 1);
    assert.equal(findAll(root, (e) => Boolean(e.dataset['triggerId'])).length, 1);
    assert.ok(findAll(root, (e) => Boolean(e.dataset['loopDefId'])).length >= 1);

    // Scope chip switch & reset.
    const alphaChip = findAll(root, (e) => e.dataset['scope'] === 'proj-alpha')[0]!;
    alphaChip.dispatchEvent({ type: 'imp-change' });
    assert.deepEqual(scopes, ['proj-alpha']);
    handle.setScope(null);
    assert.deepEqual(scopes, ['proj-alpha', null]);

    // Draft approve: cancelled confirm sends 0 requests; accepted confirm sends approve_draft with sha256.
    confirmNext = false;
    byAction(root, 'approve-draft')!.press();
    await flush();
    assert.equal(controls.length, 0);

    confirmNext = true;
    byAction(root, 'approve-draft')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'approve_draft');
    assert.equal(controls.at(-1)?.expected_payload_sha256, SHA_A);
    assert.ok(byPart(root, 'proof-receipt'));

    // Draft edit prompt: open, Escape closes & restores focus, reopen, type, submit; reject prompt cancel + submit.
    byAction(root, 'edit-toggle')!.press();
    const editTa = findAll(byPart(root, 'draft-prompt')!, (e) => e.localName === 'imp-textarea')[0]!;
    editTa.dispatchEvent({ type: 'keydown', key: 'Escape', isComposing: true, preventDefault() {}, stopPropagation() {} });
    assert.ok(byPart(root, 'draft-prompt'));
    editTa.dispatchEvent({ type: 'keydown', key: 'Escape', preventDefault() {}, stopPropagation() {} });
    assert.equal(byPart(root, 'draft-prompt'), undefined);

    byAction(root, 'edit-toggle')!.press();
    const editTa2 = findAll(byPart(root, 'draft-prompt')!, (e) => e.localName === 'imp-textarea')[0]!;
    editTa2.value = 'Tighten opening';
    editTa2.dispatchEvent({ type: 'imp-input' });
    byAction(root, 'submit-edit')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'edit_draft');
    assert.equal(controls.at(-1)?.reason, 'Tighten opening');

    byAction(root, 'reject-toggle')!.press();
    byAction(root, 'cancel-prompt')!.press();
    assert.equal(byPart(root, 'draft-prompt'), undefined);
    byAction(root, 'reject-toggle')!.press();
    byAction(root, 'submit-reject')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'reject_draft');

    // Loop controls: kick, pause (+ undo receipt!), resume, reset-breaker, cancel (confirm-gated).
    byAction(root, 'kick-run')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'kick_run');

    byAction(root, 'pause-run')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'pause_run');
    byAction(root, 'undo-receipt')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'resume_run');

    byAction(root, 'resume-run')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'resume_run');

    byAction(root, 'reset-breaker')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'reset_breaker');

    byAction(root, 'cancel-run')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'cancel_run');

    // Scope pause (shown when filtered to single active scope) & resume (shown for paused scope) + 409 rollback.
    handle.setScope('proj-alpha');
    byAction(root, 'pause-scope')!.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'pause_scope');
    handle.setScope(null);
    const resumeScope = byAction(root, 'resume-scope');
    assert.ok(resumeScope);
    resumeScope.press();
    await flush();
    assert.equal(controls.at(-1)?.action, 'resume_scope');

    failControl = new CosApiError('Version conflict', 409, false);
    byAction(root, 'pause-run')!.press();
    await flush();
    const errBanner = byPart(root, 'action-error');
    assert.ok(errBanner);
    errBanner.dispatchEvent({ type: 'imp-close' });
    failControl = null;

    // Commitment promote & attention snooze.
    byAction(root, 'promote-commitment')!.press();
    await flush();
    assert.deepEqual(promoted, ['cos:commit:proj-alpha:c-1']);
    byAction(root, 'snooze')?.press();
    await flush();
    assert.equal(snoozed.length, 1);

    // Offline banner + online/offline window events + load error + retry + empty state.
    handle.setOffline(true);
    assert.ok(byAction(root, 'retry-offline'));
    doc.defaultView.dispatchEvent({ type: 'online' });
    await flush();
    doc.defaultView.dispatchEvent({ type: 'offline' });
    assert.ok(byAction(root, 'retry-offline'));
    handle.setOffline(false);

    failLoad = new CosApiError('Store unreachable', 503, false);
    await handle.refresh();
    assert.ok(byAction(root, 'retry-error'));
    failLoad = null;
    snap = model.emptySnapshot(NOW);
    byAction(root, 'retry-error')!.press();
    await flush();
    assert.ok(byPart(root, 'empty-state'));

    handle.dispose();
    assert.equal(root.children.length, 0);
    ac.abort();

    // A first load that fails never claims there is nothing to do.
    const coldRoot = doc.createElement('div');
    doc.body.appendChild(coldRoot);
    const coldAc = new AbortController();
    const cold = mountCosCockpit(
      coldRoot as unknown as HTMLElement,
      { signal: coldAc.signal, dispatch: () => {} } as unknown as Parameters<typeof mountCosCockpit>[1],
      { now: () => NOW, loadSnapshot: async () => { throw new CosApiError('Store unreachable', 503, false); } },
    );
    const coldBands = () => coldRoot.querySelectorAll('.cos-band') as unknown as { hidden: boolean }[];
    assert.ok(byPart(coldRoot, 'loading'));
    assert.ok([...coldBands()].every((b) => b.hidden));
    await flush();
    assert.ok(byAction(coldRoot, 'retry-error'));
    assert.equal(byPart(coldRoot, 'loading') ?? null, null);
    assert.ok(coldBands().length === 5 && [...coldBands()].every((b) => b.hidden));
    cold.dispose();
    coldAc.abort();

    // Non-human viewer (read-only) blocks mutations and renders cleanly.
    const roRoot = doc.createElement('div');
    doc.body.appendChild(roRoot);
    const roAc = new AbortController();
    const roHandle = mountCosCockpit(
      roRoot as unknown as HTMLElement,
      { signal: roAc.signal, dispatch: () => {} } as unknown as Parameters<typeof mountCosCockpit>[1],
      { viewerPrincipal: 'agent:observer', now: () => NOW, initialSnapshot: richSnapshot(), loadSnapshot: async () => richSnapshot() },
    );
    await flush();
    const roApprove = byAction(roRoot, 'approve-draft')!;
    assert.equal(roApprove.disabled || roApprove.hasAttribute('disabled'), true);
    roHandle.dispose();
    roAc.abort();
  });
});
