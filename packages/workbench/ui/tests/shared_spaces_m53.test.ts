import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { Dispatcher } from '@imp/core/dispatch';
import type { StateController } from '@imp/core/state';

const THIS_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(THIS_DIR, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
const g = globalThis as Record<string, unknown>;
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = { get: (n: string) => reg.get(n), define: (n: string, c: unknown) => { reg.set(n, c); } };
}
if (typeof g['Event'] === 'undefined') {
  g['Event'] = class Event {
    readonly type: string;
    readonly bubbles: boolean;
    defaultPrevented = false;
    constructor(type: string, init?: { bubbles?: boolean }) {
      this.type = type;
      this.bubbles = Boolean(init?.bubbles);
    }
    preventDefault(): void { this.defaultPrevented = true; }
    stopPropagation(): void {}
  };
}

type Listener = (ev: Record<string, unknown>) => void;

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly style = { setProperty: () => {}, removeProperty: () => {} };
  readonly children: FakeEl[] = [];
  readonly listeners = new Map<string, Set<Listener>>();
  readonly classList = {
    add: (...cls: string[]) => {
      const cur = new Set(this.className.split(/\s+/).filter(Boolean));
      for (const c of cls) cur.add(c);
      this.className = [...cur].join(' ');
    },
    remove: (...cls: string[]) => {
      const rm = new Set(cls);
      this.className = this.className.split(/\s+/).filter((c) => c && !rm.has(c)).join(' ');
    },
    toggle: (c: string, force?: boolean) => {
      const has = this.classList.contains(c);
      const want = force ?? !has;
      if (want) this.classList.add(c);
      else this.classList.remove(c);
      return want;
    },
    contains: (c: string) => this.className.split(/\s+/).includes(c),
  };
  parentNode: FakeEl | null = null;
  className = '';
  id = '';
  type = '';
  title = '';
  name = '';
  size = '';
  tone = '';
  side = '';
  variant = '';
  label = '';
  icon = '';
  checked = false;
  open = false;
  hidden = false;
  disabled = false;
  inert = false;
  tabIndex = 0;
  isConnected = true;
  selectionStart = 0;
  selectionEnd = 0;
  inputElement: FakeEl | null = null;
  _text = '';
  _value = '';
  options: Array<{ value: string; label: string }> = [];
  intent: unknown = null;
  reversibility = '';
  requireMatch = '';
  onConfirm: (() => Promise<void> | void) | null = null;
  _href = '';
  target = '';
  rel = '';
  placeholder = '';
  providers: unknown[] = [];
  popupOpen = false;
  loading = false;
  submitMode = '';
  triggers: string[] = [];
  role = '';
  kind = '';
  description = '';

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    if (this.tagName === 'IMP-OMNIBOX') {
      const inp = new FakeEl('input', doc);
      this.inputElement = inp;
      const pop = new FakeEl('div', doc);
      pop.dataset['part'] = 'popup';
      const list = new FakeEl('div', doc);
      list.dataset['part'] = 'list';
      pop.append(list);
      this.append(inp, pop);
    } else if (this.tagName === 'IMP-INPUT') {
      const inp = new FakeEl('input', doc);
      this.inputElement = inp;
      this.append(inp);
    }
  }
  get value(): string { return this.inputElement ? this.inputElement._value : this._value; }
  set value(v: string) {
    const s = String(v ?? '');
    this._value = s;
    if (this.inputElement) this.inputElement._value = s;
  }
  get href(): string { return this._href; }
  set href(v: string) { this._href = v; }
  get textContent(): string {
    return this.children.length === 0 ? this._text : this._text + this.children.map((c) => c.textContent).join('');
  }
  set textContent(v: string) {
    for (const c of [...this.children]) c.parentNode = null;
    this.children.length = 0;
    this._text = String(v ?? '');
  }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  get childNodes(): FakeEl[] { return this.children; }
  get nextSibling(): FakeEl | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.children.indexOf(this);
    return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
  }
  append(...nodes: (FakeEl | string | { _textNode?: string })[]): void {
    for (const n of nodes) {
      if (typeof n === 'string') { this._text += n; continue; }
      if ('_textNode' in n && typeof n._textNode === 'string') { this._text += n._textNode; continue; }
      const el = n as FakeEl;
      if (el.parentNode) el.remove();
      el.parentNode = this;
      this.children.push(el);
    }
  }
  appendChild(n: FakeEl): FakeEl { this.append(n); return n; }
  insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
    if (n.parentNode) n.remove();
    const idx = ref ? this.children.indexOf(ref) : -1;
    n.parentNode = this;
    if (idx >= 0) this.children.splice(idx, 0, n);
    else this.children.push(n);
    return n;
  }
  replaceChildren(...nodes: (FakeEl | string)[]): void {
    for (const c of [...this.children]) c.parentNode = null;
    this.children.length = 0;
    this._text = '';
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    const i = this.parentNode.children.indexOf(this);
    if (i >= 0) this.parentNode.children.splice(i, 1);
    this.parentNode = null;
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
    if (k === 'id') this.id = v;
    if (k.startsWith('data-')) {
      const prop = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      this.dataset[prop] = v;
    }
  }
  getAttribute(k: string): string | null {
    if (k === 'id' && this.id) return this.id;
    return this.attrs.get(k) ?? null;
  }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  addEventListener(type: string, fn: Listener, opts?: { readonly once?: boolean; readonly signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    const wrap: Listener = opts?.once ? (ev) => { set!.delete(wrap); fn(ev); } : fn;
    set.add(wrap);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrap), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void { this.listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const t = String(ev['type'] ?? '');
    const wrapped = { stopPropagation() {}, stopImmediatePropagation() {}, preventDefault() { wrapped.defaultPrevented = true; }, defaultPrevented: false, target: this, ...ev };
    for (const fn of [...(this.listeners.get(t) ?? [])]) fn(wrapped);
    if (ev['bubbles'] && this.parentNode) this.parentNode.dispatchEvent(ev);
    return !wrapped.defaultPrevented;
  }
  click(): void {
    this.dispatchEvent({ type: 'click', bubbles: true });
    if (this.tagName === 'IMP-BUTTON' && !this.disabled) {
      this.dispatchEvent({
        type: 'imp-action',
        bubbles: true,
        detail: { id: this.dataset['action'] ?? this.type },
      });
    }
  }
  focus(): void { this.ownerDocument.activeElement = this; }
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
  openAndFocus(): void { this.inputElement?.focus(); }
  setSelectionRange(s: number, e: number): void { this.selectionStart = s; this.selectionEnd = e; }
  show(): void { this.open = true; }
  hide(): void { this.open = false; }
  openNow(): void { this.open = true; }
  showModal(): void { this.open = true; }
  close(): void { this.open = false; }
  getBoundingClientRect(): { top: number; left: number; width: number; height: number; bottom: number; right: number } {
    return { top: 0, left: 0, width: 100, height: 32, bottom: 32, right: 100 };
  }
  contains(node: unknown): boolean {
    if (node === this) return true;
    for (const c of this.children) if (c.contains(node)) return true;
    return false;
  }
  closest(sel: string): FakeEl | null {
    let cur: FakeEl | null = this;
    while (cur) {
      if (matchesSel(cur, sel)) return cur;
      cur = cur.parentNode;
    }
    return null;
  }
  querySelectorAll(sel: string): FakeEl[] {
    const parts = sel.split(',').map((s) => s.trim()).filter(Boolean);
    const out: FakeEl[] = [];
    const seen = new Set<FakeEl>();
    const matchChain = (el: FakeEl, chain: string[]): boolean => {
      if (chain.length === 0) return false;
      if (!matchesSel(el, chain[chain.length - 1]!)) return false;
      if (chain.length === 1) return true;
      let cur = el.parentNode;
      for (let i = chain.length - 2; i >= 0; i--) {
        while (cur && !matchesSel(cur, chain[i]!)) cur = cur.parentNode;
        if (!cur) return false;
        cur = cur.parentNode;
      }
      return true;
    };
    const walk = (el: FakeEl): void => {
      for (const c of el.children) {
        for (const p of parts) {
          const chain = p.split(/\s+/).filter(Boolean);
          if (matchChain(c, chain) && !seen.has(c)) {
            seen.add(c);
            out.push(c);
          }
        }
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
}

function matchesSel(el: FakeEl, sel: string): boolean {
  if (sel === '[hidden]') return el.hidden;
  if (sel.startsWith('#')) return el.id === sel.slice(1);
  if (sel.startsWith('.')) return el.className.split(/\s+/).includes(sel.slice(1));
  const dataM = /^\[data-([a-z0-9-]+)="([^"]+)"\]$/.exec(sel);
  if (dataM) {
    const prop = dataM[1]!.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
    return el.dataset[prop] === dataM[2];
  }
  const tagAttrM = /^([a-z-]+)\[([a-z-]+)="([^"]+)"\]$/.exec(sel);
  if (tagAttrM) {
    return el.tagName.toLowerCase() === tagAttrM[1] && el.getAttribute(tagAttrM[2]!) === tagAttrM[3];
  }
  return el.tagName.toLowerCase() === sel.toLowerCase();
}

class FakeDoc {
  body: FakeEl;
  documentElement: FakeEl;
  activeElement: FakeEl | null = null;
  readonly listeners = new Map<string, Set<Listener>>();
  readonly defaultView: Record<string, unknown>;
  adoptedStyleSheets: unknown[] = [];
  constructor(innerWidth = 1024) {
    this.documentElement = new FakeEl('html', this);
    this.body = new FakeEl('body', this);
    this.documentElement.append(this.body);
    this.defaultView = {
      innerWidth,
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      getComputedStyle: () => ({ getPropertyValue: () => '' }),
      addEventListener: () => {},
      removeEventListener: () => {},
    };
  }
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createTextNode(t: string): { _textNode: string; data: string } {
    return { _textNode: t, data: t };
  }
  addEventListener(type: string, fn: Listener, opts?: { readonly once?: boolean; readonly signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    const wrap: Listener = opts?.once ? (ev) => { set!.delete(wrap); fn(ev); } : fn;
    set.add(wrap);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrap), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void { this.listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const t = String(ev['type'] ?? '');
    const wrapped = { stopPropagation() {}, stopImmediatePropagation() {}, preventDefault() { wrapped.defaultPrevented = true; }, defaultPrevented: false, ...ev };
    for (const fn of [...(this.listeners.get(t) ?? [])]) fn(wrapped);
    return !wrapped.defaultPrevented;
  }
  querySelectorAll(sel: string): FakeEl[] { return this.body.querySelectorAll(sel); }
  querySelector(sel: string): FakeEl | null { return this.body.querySelector(sel); }
}

function installFakeDom(): { doc: Document; cleanup: () => void } {
  const fdoc = new FakeDoc();
  const prevDoc = g['document'];
  const prevWin = g['window'];
  g['document'] = fdoc;
  g['window'] = fdoc.defaultView;
  return {
    doc: fdoc as unknown as Document,
    cleanup: () => {
      g['document'] = prevDoc;
      g['window'] = prevWin;
    },
  };
}

const [
  { signal },
  { canCandidateReadChannel, findMentionIdCollisions, normalizeMentionCandidates, scopeMentionCandidates },
  { createDraftStore, mountWorkbenchOmnibox },
  { createWorkbenchApprovals },
  { matchesSpacesFilter, mountWorkbenchSettings },
  {
    createHttpSpacesSettingsApi,
    executeSharePromote,
    inspectPromoteSecrets,
    mountSpacesSettings,
    openSharePromoteGate,
    parseInviteInput,
  },
] = await Promise.all([
  import('@imp/core/reactive'),
  import('../mentions.ts'),
  import('../omnibox.ts'),
  import('../approvals.ts'),
  import('../settings.ts'),
  import('../spaces_settings.ts'),
]);

type MentionCandidate = import('../mentions.ts').MentionCandidate;
type MentionScopeTarget = import('../mentions.ts').MentionScopeTarget;
type OmniboxAttachment = import('../omnibox.ts').OmniboxAttachment;
type WorkbenchOmniboxBackend = import('../omnibox.ts').WorkbenchOmniboxBackend;
type WorkbenchOmniboxTarget = import('../omnibox.ts').WorkbenchOmniboxTarget;
type SettingsSnapshot = import('../settings.ts').SettingsSnapshot;
type WorkbenchSettingsApi = import('../settings.ts').WorkbenchSettingsApi;
type SpaceMemberInfo = import('../spaces_settings.ts').SpaceMemberInfo;
type SpaceAgentAttachmentInfo = import('../spaces_settings.ts').SpaceAgentAttachmentInfo;
type SpaceChannelAclInfo = import('../spaces_settings.ts').SpaceChannelAclInfo;
type SpacesSettingsApi = import('../spaces_settings.ts').SpacesSettingsApi;
type SharePromoteExecuteInput = import('../spaces_settings.ts').SharePromoteExecuteInput;
type LinkedWorkbenchInfo = import('../pages.ts').LinkedWorkbenchInfo;
type SpaceInfo = import('../pages.ts').SpaceInfo;

function makeSpace(over: Partial<SpaceInfo> & { id: string; displayName: string }): SpaceInfo {
  return {
    id: over.id,
    displayName: over.displayName,
    isShared: over.isShared ?? false,
    isPrimary: over.isPrimary ?? (over.id === 'personal' || over.id === 'default'),
    health: over.health ?? 'live',
    waitingForMe: over.waitingForMe ?? 0,
    openApprovals: over.openApprovals ?? 0,
    ...(over.storeUid ? { storeUid: over.storeUid } : {}),
  };
}

function makeSpacesApiStub(): SpacesSettingsApi & { calls: string[] } {
  const calls: string[] = [];
  const membersBySpace = new Map<string, SpaceMemberInfo[]>([
    ['team-alpha', [
      { principal: 'human:alice', displayName: 'Alice', role: 'owner', status: 'active' },
      { principal: 'human:bob', displayName: 'Bob', role: 'member', status: 'active' },
    ]],
  ]);
  const aclsBySpace = new Map<string, SpaceChannelAclInfo[]>([
    ['team-alpha', [
      { channel: 'general', readRoles: ['owner', 'admin', 'member'], writeRoles: ['owner', 'admin', 'member'] },
    ]],
  ]);
  const agentsBySpace = new Map<string, SpaceAgentAttachmentInfo[]>([
    ['team-alpha', [
      { agentName: 'worker1', sharedHandle: 'alice/worker1', mode: 'rw', quotaScope: 'team_or_deny' },
    ]],
  ]);
  return {
    calls,
    createSpace: async (input) => {
      calls.push(`createSpace:${input.displayName}:${input.slug}`);
      const sp = makeSpace({ id: input.slug, displayName: input.displayName, isShared: true, storeUid: `uid-${input.slug}` });
      membersBySpace.set(sp.id, [{ principal: 'human:alice', displayName: 'Alice', role: 'owner', status: 'active' }]);
      aclsBySpace.set(sp.id, []);
      agentsBySpace.set(sp.id, []);
      return { space: sp, inviteUrl: `https://wb.example/?store=${sp.id}#invite=inv-${sp.id}`, inviteCode: `inv-${sp.id}` };
    },
    previewInvite: async (input) => {
      calls.push(`previewInvite:${input.inviteToken}`);
      return {
        serverOrigin: input.serverOrigin ?? 'https://wb.example',
        storeId: input.spaceHint ?? 'team-beta',
        displayName: 'Team Beta',
        inviter: 'carol',
        role: 'member',
        storeUid: 'uid-beta',
      };
    },
    joinSpace: async (input) => {
      calls.push(`joinSpace:${input.inviteToken}`);
      return { space: makeSpace({ id: 'team-beta', displayName: 'Team Beta', isShared: true, storeUid: 'uid-beta' }) };
    },
    listMembers: async (spaceId) => {
      calls.push(`listMembers:${spaceId}`);
      return [...(membersBySpace.get(spaceId) ?? [])];
    },
    createInvite: async (spaceId, role) => {
      calls.push(`createInvite:${spaceId}:${role}`);
      return { inviteUrl: `https://wb.example/?store=${spaceId}#invite=inv-${spaceId}-${role}`, inviteCode: `inv-${spaceId}-${role}` };
    },
    changeMemberRole: async (spaceId, principal, role) => {
      calls.push(`changeMemberRole:${spaceId}:${principal}:${role}`);
      const cur = membersBySpace.get(spaceId) ?? [];
      membersBySpace.set(spaceId, cur.map((m) => (m.principal === principal ? { ...m, role } : m)));
    },
    removeMember: async (spaceId, principal) => {
      calls.push(`removeMember:${spaceId}:${principal}`);
      const cur = membersBySpace.get(spaceId) ?? [];
      membersBySpace.set(spaceId, cur.filter((m) => m.principal !== principal));
    },
    listChannelAcls: async (spaceId) => {
      calls.push(`listChannelAcls:${spaceId}`);
      return [...(aclsBySpace.get(spaceId) ?? [])];
    },
    updateChannelAcl: async (spaceId, acl) => {
      calls.push(`updateChannelAcl:${spaceId}:${acl.channel}`);
      const cur = aclsBySpace.get(spaceId) ?? [];
      aclsBySpace.set(spaceId, [...cur.filter((a) => a.channel !== acl.channel), acl]);
    },
    listMyAgents: async (spaceId) => {
      calls.push(`listMyAgents:${spaceId}`);
      return [...(agentsBySpace.get(spaceId) ?? [])];
    },
    setAgentAttachment: async (spaceId, input) => {
      calls.push(`setAgentAttachment:${spaceId}:${input.agentName}:${input.mode}`);
      const next: SpaceAgentAttachmentInfo = {
        agentName: input.agentName,
        sharedHandle: `alice/${input.agentName}`,
        mode: input.mode,
        quotaScope: input.quotaScope,
      };
      const cur = agentsBySpace.get(spaceId) ?? [];
      agentsBySpace.set(spaceId, [...cur.filter((a) => a.agentName !== input.agentName), next]);
      return next;
    },
    addLinkedWorkbench: async (link) => {
      calls.push(`addLinked:${link.label}:${link.url}`);
      return { id: 'lw-1', label: link.label, url: link.url };
    },
    removeLinkedWorkbench: async (id) => {
      calls.push(`removeLinked:${id}`);
    },
    executePromote: async (req) => {
      calls.push(`promote:${req.toStore}:${req.channel ?? ''}:${req.body}`);
      return { ok: true, promotedId: 'promoted-1' };
    },
  };
}

describe('Multi-User M5.3 Spaces Settings, Mentions, Share Gate & Approvals', () => {
  it('1. scopes @mentions by space, filters by channel ACL, handles human/agent collisions, and quick-filters', () => {
    const raw: MentionCandidate[] = [
      { id: 'alice', kind: 'human', displayName: 'Alice', role: 'owner', storeId: 'team-alpha', online: true },
      { id: 'bob', kind: 'human', displayName: 'Bob', role: 'guest', storeId: 'team-alpha', online: true },
      { id: 'sam', kind: 'human', displayName: 'Sam', role: 'member', storeId: 'team-alpha', online: true },
      { id: 'sam', kind: 'agent', controller: 'alice', storeId: 'team-alpha', online: true, channels: ['general', 'design'] },
      { id: 'worker1', kind: 'agent', controller: 'alice', storeId: 'team-alpha', online: true, channels: ['general', 'design'] },
      { id: 'worker2', kind: 'agent', controller: 'bob', readOnly: true, storeId: 'team-alpha', online: true, channels: ['design'] },
      { id: 'personal-helper', kind: 'agent', storeId: 'personal', online: true },
      { id: 'role:lead', kind: 'role', role: 'lead', storeId: 'team-alpha', online: true },
    ];
    const norm = normalizeMentionCandidates(raw);
    assert.equal(norm.find((c) => c.id === 'worker2')?.readOnly, true);
    assert.equal(norm.find((c) => c.id === 'alice')?.kind, 'human');
    assert.equal(findMentionIdCollisions(norm).has('sam'), true);

    const acl = {
      channel: 'general',
      readRoles: ['owner', 'member', 'agent'],
      denyPrincipals: ['human:bob'],
    };
    const target: MentionScopeTarget = {
      storeId: 'team-alpha',
      primaryStoreId: 'personal',
      isShared: true,
      channel: 'general',
      channelAcl: acl,
      quickFilter: 'all',
    };
    const scoped = scopeMentionCandidates(norm, target);
    // Disambiguates colliding `sam` -> `human:sam` & `agent:sam`, includes alice/worker1/role:lead, excludes denied bob & #design-only worker2 & personal-helper!
    assert.deepEqual(
      scoped.map((s) => s.token),
      ['alice', 'human:sam', 'agent:sam', 'worker1', 'role:lead'],
    );

    // Explicitly typing `@worker2` surfaces muted inaccessible hint `not in #general`
    const hinted = scopeMentionCandidates(norm, { ...target, query: 'worker2' });
    assert.equal(hinted.some((s) => s.candidate.id === 'worker2' && !s.accessible && s.hint === 'not in #general'), true);

    // Quick filter: People only
    const peopleOnly = scopeMentionCandidates(norm, { ...target, quickFilter: 'people' });
    assert.deepEqual(peopleOnly.map((s) => s.token), ['alice', 'human:sam']);

    // Quick filter: Agents only
    const agentsOnly = scopeMentionCandidates(norm, { ...target, quickFilter: 'agents' });
    assert.deepEqual(agentsOnly.map((s) => s.token), ['agent:sam', 'worker1', 'role:lead']);

    // Direct check on guest without ACL
    assert.equal(canCandidateReadChannel({ id: 'guest1', kind: 'human', role: 'guest' }, 'general', null), false);

    // Strict allowlist-only channel (readRoles: []) must NOT leak role:* candidates, and human: controller normalization must block agent:
    const strictAcl = {
      channel: 'secret',
      readRoles: [],
      allowPrincipals: ['human:alice'],
      denyPrincipals: ['human:carol'],
    };
    assert.equal(canCandidateReadChannel({ id: 'role:lead', kind: 'role', role: 'lead' }, 'secret', strictAcl), false);
    assert.equal(canCandidateReadChannel({ id: 'alice', kind: 'human', role: 'member' }, 'secret', strictAcl), true);
    assert.equal(canCandidateReadChannel({ id: 'carol-bot', kind: 'agent', controller: 'carol' }, 'secret', strictAcl), false);
  });

  it('2. renders quick filter pills in omnibox mention menu and routes Share to space… via onSharePromote', async () => {
    const { doc, cleanup } = installFakeDom();
    try {
      const host = doc.createElement('div');
      doc.body.append(host);
      const ac = new AbortController();
      const target = signal<WorkbenchOmniboxTarget>({ kind: 'omni' });
      const activeSpaceId = signal<string>('personal');
      const targetSpace = signal<SpaceInfo>(makeSpace({ id: 'personal', displayName: 'Personal', isShared: false }));
      const spaces = signal<readonly SpaceInfo[]>([
        makeSpace({ id: 'personal', displayName: 'Personal', isShared: false }),
        makeSpace({ id: 'team-alpha', displayName: 'Team Alpha', isShared: true, storeUid: 'uid-alpha' }),
      ]);
      const linked = signal<readonly LinkedWorkbenchInfo[]>([]);
      const shareCalls: Array<{ toSpaceId: string; body: string }> = [];

      const dispatcher: Dispatcher = {
        register: () => () => {},
        resolveCommand: () => undefined,
        listCommands: () => [],
        subscribe: () => () => {},
        dispatch: async () => ({ ok: true, value: {} }),
      } as unknown as Dispatcher;

      const mounted = mountWorkbenchOmnibox(host, {
        doc,
        dispatcher,
        keyEngine: {
          register: () => () => {},
          handleKeydown: () => false,
          getBindings: () => [],
        } as unknown as Parameters<typeof mountWorkbenchOmnibox>[1]['keyEngine'],
        state: {
          local: () => signal(null),
          outbox: signal([]),
          sync: signal({ storeId: 'personal' }),
        } as unknown as StateController,
        drafts: createDraftStore({ loadSync: () => ({}), save: () => {} }),
        view: signal('swarm'),
        setView: () => {},
        channel: signal('general'),
        setChannel: () => {},
        thread: signal(''),
        setThread: () => {},
        chipDismissed: signal(false),
        setChipDismissed: () => {},
        extraProviders: signal([]),
        slashAliases: [],
        target,
        signal: ac.signal,
        backend: {
          sendOmnibox: async () => ({ ok: true }),
          sendReply: async () => ({ ok: true }),
          search: async () => [],
        } as unknown as WorkbenchOmniboxBackend,
        spaces,
        linkedWorkbenches: linked,
        activeSpaceId,
        targetSpace,
        primaryStoreId: 'personal',
        onSharePromote: (req) => { shareCalls.push({ toSpaceId: req.toSpaceId, body: req.body }); },
        getMentionCandidates: () => [
          { id: 'alice', kind: 'human', displayName: 'Alice', storeId: 'personal', online: true },
          { id: 'mybot', kind: 'agent', storeId: 'personal', online: true },
        ],
      });

      assert.equal(mounted.getMentionFilter(), 'all');
      mounted.setMentionFilter('people');
      assert.equal(mounted.getMentionFilter(), 'people');

      const box = mounted.element as unknown as FakeEl;
      const input = box.inputElement!;
      box.popupOpen = true;
      input.value = '@';
      input.selectionStart = 1;
      input.selectionEnd = 1;

      const providers = box.providers as Array<{
        id: string;
        triggers?: readonly string[];
        query: (ctx: { query: string; trigger?: string }) => Promise<Array<{ id: string; label: string; onSelect?: () => void }>> | Array<{ id: string; label: string; onSelect?: () => void }>;
      }>;
      const mentionProv = providers.find((p) => p.id === 'workbench.omnibox.mentions')!;
      assert.ok(mentionProv);
      mounted.setMentionFilter('all');
      const itemsAll = await mentionProv.query({ query: '', trigger: '@' });
      assert.equal(itemsAll.some((i) => i.id.includes('alice')), true);
      assert.equal(itemsAll.some((i) => i.id.includes('mybot')), true);

      mounted.setMentionFilter('people');
      const itemsPeople = await mentionProv.query({ query: '', trigger: '@' });
      assert.equal(itemsPeople.some((i) => i.id.includes('alice')), true);
      assert.equal(itemsPeople.some((i) => i.id.includes('mybot')), false);

      mounted.setMentionFilter('agents');
      const itemsAgents = await mentionProv.query({ query: '', trigger: '@' });
      assert.equal(itemsAgents.some((i) => i.id.includes('alice')), false);
      assert.equal(itemsAgents.some((i) => i.id.includes('mybot')), true);

      const pills = [...host.querySelectorAll('.imp-omnibox-filter-chip')].map((b) => (b as unknown as FakeEl).dataset['mentionFilter']);
      assert.deepEqual(pills, ['all', 'people', 'agents']);

      // `>share` offers `Share to Team Alpha…` and triggers `onSharePromote` with draft text
      mounted.setMentionFilter('all');
      mounted.restoreDraft({ kind: 'omni' }, 'Hello shared world', [] as readonly OmniboxAttachment[]);
      const cmdItems = (await Promise.all(
        providers.filter((p) => p.triggers?.includes('>')).map((p) => p.query({ query: 'share', trigger: '>' })),
      )).flat();
      const shareItem = cmdItems.find((i) => i.label.includes('Team Alpha'));
      assert.ok(shareItem, 'Expected Share to Team Alpha… > command');
      shareItem.onSelect?.();
      assert.deepEqual(shareCalls, [{ toSpaceId: 'team-alpha', body: 'Hello shared world' }]);
      ac.abort();
    } finally {
      cleanup();
    }
  });

  it('3. detects & redacts secrets in inspectPromoteSecrets + openSharePromoteGate and blocks unconfirmed/unredacted promote', async () => {
    const { doc, cleanup } = installFakeDom();
    try {
      const text = 'Use token sk-proj-abc1234567890XYZ and Authorization: Bearer super_secret_token_999';
      const scan = inspectPromoteSecrets(text, 'My secret token=abcd12345');
      assert.equal(scan.hasSecrets, true);
      assert.equal(scan.redactedCount >= 2, true);
      assert.equal(scan.redactedBody.includes('sk-proj-'), false);
      assert.equal(scan.redactedBody.includes('super_secret_token_999'), false);
      assert.ok(scan.redactedBody.includes('[REDACTED]'));

      // Unconfirmed executeSharePromote fails closed
      const unconf = await executeSharePromote({
        fromStore: 'personal',
        toStore: 'team-alpha',
        nodeId: 'draft-0',
        body: text,
        confirmed: false,
      }, async () => ({ ok: true }));
      assert.equal(unconf.ok, false);

      // Unredacted secret fails closed
      const unred = await executeSharePromote({
        fromStore: 'personal',
        toStore: 'team-alpha',
        nodeId: 'draft-0',
        body: text,
        confirmed: true,
        redact: false,
      }, async () => ({ ok: true }));
      assert.equal(unred.ok, false);

      // parseInviteInput keeps invite tokens strictly in #hash and rejects credential URLs
      assert.equal(parseInviteInput('https://user:pass@wb.example/#invite=inv1234'), null);
      assert.deepEqual(parseInviteInput('https://wb.example/?store=team-alpha#invite=inv_1234'), {
        inviteToken: 'inv_1234',
        serverOrigin: 'https://wb.example',
        spaceHint: 'team-alpha',
      });

      // Cancel on owned #workbench-share-promote-gate invokes onDone(Cancelled), skips executePromote, and removes gate.
      let cancelPromoted = 0;
      const cancelOutcomes: Array<{ ok: boolean; error?: string }> = [];
      const cancelled = openSharePromoteGate({
        doc,
        request: {
          fromStore: 'personal',
          toStore: 'team-alpha',
          toSpaceLabel: 'Team Alpha',
          toStoreUid: 'uid-alpha',
          nodeId: 'draft-cancel',
          artifactKind: 'draft',
          channel: 'general',
          body: text,
        },
        executePromote: async () => {
          cancelPromoted += 1;
          return { ok: true, promotedId: 'should-not-run' };
        },
        onDone: (res) => { cancelOutcomes.push(res); },
      });
      assert.equal(doc.querySelector('#workbench-share-promote-gate'), cancelled.gate);
      assert.equal(cancelled.gate.open, true);
      assert.equal(cancelled.gate.reversibility, 'one-way');
      cancelled.gate.onCancel?.();
      assert.equal(cancelPromoted, 0, 'cancelling #workbench-share-promote-gate must not execute promote');
      assert.deepEqual(cancelOutcomes, [{ ok: false, error: 'Cancelled' }]);
      assert.equal(doc.querySelector('#workbench-share-promote-gate'), null, 'owned gate removed on cancel');

      let promoted: SharePromoteExecuteInput | null = null;
      const { gate } = openSharePromoteGate({
        doc,
        request: {
          fromStore: 'personal',
          toStore: 'team-alpha',
          toSpaceLabel: 'Team Alpha',
          toStoreUid: 'uid-alpha',
          nodeId: 'draft-1',
          artifactKind: 'draft',
          channel: 'general',
          body: text,
          attachments: [{ id: 'blob-1', name: 'notes.txt', size: 42 }],
        },
        executePromote: async (req) => {
          promoted = req;
          return { ok: true, promotedId: 'msg-shared-1' };
        },
      });
      assert.equal(doc.querySelector('#workbench-share-promote-gate'), gate);
      assert.equal(gate.open, true);
      assert.equal(gate.reversibility, 'one-way');

      // Confirm invokes executePromote with redacted body & store UID and removes owned gate.
      await gate.onConfirm?.();
      assert.ok(promoted !== null);
      const p = promoted as SharePromoteExecuteInput;
      assert.equal(p.toStoreUid, 'uid-alpha');
      assert.equal(p.confirm, true);
      assert.equal(p.redact, true);
      assert.equal(p.body.includes('sk-proj-'), false);
      assert.equal(doc.querySelector('#workbench-share-promote-gate'), null, 'owned gate removed on confirm');
    } finally {
      cleanup();
    }
  });

  it('4. mounts Settings -> Spaces lazily, creates/joins spaces, manages members/agents/linked workbenches, and enforces last-owner & URL safety', async () => {
    const { doc, cleanup } = installFakeDom();
    try {
      const api = makeSpacesApiStub();
      let spacesState: readonly SpaceInfo[] = [
        makeSpace({ id: 'personal', displayName: 'Personal', isShared: false }),
        makeSpace({ id: 'team-alpha', displayName: 'Team Alpha', isShared: true, storeUid: 'uid-alpha' }),
      ];
      let linkedState: readonly LinkedWorkbenchInfo[] = [];
      const host = doc.createElement('div');
      doc.body.append(host);
      const ac = new AbortController();

      const ctrl = mountSpacesSettings(host, {
        api,
        spaces: spacesState,
        linkedWorkbenches: linkedState,
        viewerHandle: 'alice',
        viewerRole: 'owner',
        onSpacesChange: (next) => { spacesState = next; },
        onLinkedWorkbenchesChange: (next) => { linkedState = next; },
        signal: ac.signal,
      });

      await new Promise((r) => setTimeout(r, 20));
      assert.ok(api.calls.includes('listMembers:team-alpha'));
      assert.ok(api.calls.includes('listChannelAcls:team-alpha'));
      assert.ok(api.calls.includes('listMyAgents:team-alpha'));

      // Create shared space + verify createdInviteRow sits outside hidden createForm, dismisses, and clears on space switch
      const openCreateBtn = host.querySelector('[data-action="open-create-space"]') as unknown as FakeEl;
      const openJoinBtn = host.querySelector('[data-action="open-join-space"]') as unknown as FakeEl;
      const createFormEl = host.querySelector('[data-part="space-create-form"]') as unknown as FakeEl;
      const joinFormEl = host.querySelector('[data-part="space-join-form"]') as unknown as FakeEl;
      const inviteRowEl = host.querySelector('[data-part="created-invite-row"]') as unknown as FakeEl;
      assert.equal(openCreateBtn.getAttribute('aria-expanded'), 'false');
      assert.equal(openJoinBtn.getAttribute('aria-expanded'), 'false');
      assert.equal(createFormEl.contains(inviteRowEl), false, 'createdInviteRow must live outside createForm');

      openCreateBtn.click();
      assert.equal(openCreateBtn.getAttribute('aria-expanded'), 'true');
      assert.equal(openCreateBtn.variant, 'secondary', 'header primary CTA demotes while form is open');
      const createInput = host.querySelector('[data-part="create-name"] input') as HTMLInputElement;
      createInput.value = 'Design Ops';
      createInput.dispatchEvent(new Event('input', { bubbles: true }));
      (host.querySelector('[data-part="space-create-form"]') as HTMLFormElement).dispatchEvent(new Event('submit', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 20));
      assert.ok(api.calls.some((c) => c.startsWith('createSpace:Design Ops')));
      assert.ok(spacesState.some((s) => s.displayName === 'Design Ops'));
      assert.equal(createFormEl.hidden, true, 'createForm hides after create');
      assert.equal(inviteRowEl.hidden, false, 'createdInviteRow stays visible after createForm hides');

      // Dismiss hides invite banner; creating invite from Members shows it while createForm remains hidden
      (host.querySelector('[data-action="dismiss-created-invite"]') as unknown as FakeEl).click();
      assert.equal(inviteRowEl.hidden, true, 'dismiss hides createdInviteRow');
      (host.querySelector('[data-action="invite-member"]') as unknown as FakeEl).click();
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(createFormEl.hidden, true, 'createForm remains hidden during Members invite');
      assert.equal(inviteRowEl.hidden, false, 'Members invite displays createdInviteRow');

      // Switching spaces clears stale invite
      ctrl.selectSpace('team-alpha');
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(inviteRowEl.hidden, true, 'switching spaces hides stale invite');

      // Symmetric open/close + Escape (IME-safe) + focus restore on Join form
      openJoinBtn.click();
      assert.equal(openJoinBtn.getAttribute('aria-expanded'), 'true');
      assert.equal(joinFormEl.hidden, false);
      joinFormEl.dispatchEvent({ type: 'keydown', key: 'Escape', isComposing: true, bubbles: true });
      assert.equal(joinFormEl.hidden, false, 'IME Escape does not close form');
      joinFormEl.dispatchEvent({ type: 'keydown', key: 'Escape', bubbles: true });
      assert.equal(joinFormEl.hidden, true, 'Escape closes Join form');
      assert.equal(openJoinBtn.getAttribute('aria-expanded'), 'false');
      assert.equal((doc as unknown as FakeDoc).activeElement, openJoinBtn, 'Escape restores focus to trigger');

      // Add invalid Linked Workbench URL (javascript:) -> rejected without calling API
      const labelInp = host.querySelector('[data-part="linked-label"] input') as HTMLInputElement;
      const urlInp = host.querySelector('[data-part="linked-url"] input') as HTMLInputElement;
      labelInp.value = 'Bad';
      urlInp.value = 'javascript:alert(1)';
      (host.querySelector('[data-part="linked-workbench-form"]') as HTMLFormElement).dispatchEvent(new Event('submit', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(linkedState.length, 0);

      // Valid https Linked Workbench -> added
      labelInp.value = 'Lab Bench';
      urlInp.value = 'https://lab.example.com/';
      (host.querySelector('[data-part="linked-workbench-form"]') as HTMLFormElement).dispatchEvent(new Event('submit', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(linkedState.length, 1);
      assert.equal(linkedState[0]!.label, 'Lab Bench');

      // Owned <imp-confirm-gate> in mountSpacesSettings gates remove-member (cancel/dismiss -> 0 calls, confirm -> removes).
      const spacesGate = host.querySelector('imp-confirm-gate') as unknown as (FakeEl & {
        reversibility?: string;
        tone?: string;
        intent?: { commandId?: string };
        onConfirm?: () => Promise<boolean>;
        onCancel?: () => void;
      }) | null;
      assert.ok(spacesGate, 'mountSpacesSettings must mount an owned imp-confirm-gate when none is supplied');
      const bobRow = host.querySelector('[data-principal="human:bob"]') as unknown as FakeEl | null;
      assert.ok(bobRow, 'expected human:bob member row');
      const bobRemoveBtn = bobRow.querySelector('[data-action="remove-member"]') as unknown as FakeEl;
      assert.equal(bobRemoveBtn.disabled, false);
      bobRemoveBtn.dispatchEvent({ type: 'imp-action', bubbles: true });
      assert.equal(spacesGate.open, true);
      assert.equal(spacesGate.reversibility, 'one-way');
      assert.equal(spacesGate.tone, 'danger');
      assert.equal(spacesGate.intent?.commandId, 'workbench.space.remove_member');
      // Dismiss/cancel without confirming must not call removeMember.
      spacesGate.onCancel?.();
      spacesGate.open = false;
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(api.calls.some((c) => c.startsWith('removeMember:')), false, 'dismissing gate must not remove member');
      // Re-open and confirm -> calls removeMember and returns true.
      bobRemoveBtn.dispatchEvent({ type: 'imp-action', bubbles: true });
      assert.equal(spacesGate.open, true);
      const removedOk = await spacesGate.onConfirm?.();
      assert.equal(removedOk, true);
      assert.ok(api.calls.includes('removeMember:team-alpha:human:bob'));

      ctrl.sync({ spaces: spacesState, linkedWorkbenches: linkedState });
      ac.abort();

      // Verify matchesSpacesFilter & lazy settings mounting
      assert.equal(matchesSpacesFilter('spaces', false, '', spacesState, linkedState), true);
      assert.equal(matchesSpacesFilter('', true, '', spacesState, linkedState), false);
      assert.equal(matchesSpacesFilter('', false, 'spaces', spacesState, linkedState), true);
      assert.equal(matchesSpacesFilter('', false, 'models', spacesState, linkedState), false);

      const sHost = doc.createElement('div');
      doc.body.append(sHost);
      const sAc = new AbortController();
      const sApi: WorkbenchSettingsApi = {
        getSettings: async () => ({
          version: 1,
          file: { path: '/tmp/config.toml', overrideCount: 0 },
          sections: [],
          pendingRestartKeys: [],
          allowRestart: false,
          schema: {},
        } as unknown as SettingsSnapshot),
        patchSettings: async () => ({
          ok: true,
          snapshot: { version: 1, file: { path: '/tmp/config.toml', overrideCount: 0 }, sections: [], pendingRestartKeys: [], allowRestart: false, schema: {} } as unknown as SettingsSnapshot,
        }),
        getRawSettings: async () => ({ path: '/tmp/config.toml', toml: '' }),
        requestRestart: async () => {},
      };
      const mountedS = mountWorkbenchSettings(sHost, {
        api: sApi,
        snapshot: signal<SettingsSnapshot | null>(null),
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal('spaces'),
        onSnapshotCommitted: () => {},
        setQuery: () => {},
        setModifiedOnly: () => {},
        spaces: {
          spaces: signal(spacesState),
          linkedWorkbenches: signal(linkedState),
          api,
        },
        signal: sAc.signal,
      });
      await new Promise((r) => setTimeout(r, 30));
      const spacesSec = sHost.querySelector('[data-part="spaces"]') as HTMLElement;
      assert.ok(spacesSec);
      assert.equal(spacesSec.hidden, false);
      sAc.abort();
    } finally {
      cleanup();
    }
  });

  it('5. qualifies approvals with Shared · <Space> pill, hides pill when filtered to that space, and attaches storeUid', async () => {
    const { doc, cleanup } = installFakeDom();
    try {
      const ac = new AbortController();
      let activeSid = 'all';
      const responded: Array<{ id: string; storeId?: string; storeUid?: string }> = [];

      const mgr = createWorkbenchApprovals({
        doc,
        signal: ac.signal,
        enabled: () => true,
        getStoreId: () => activeSid,
        getSpaceMeta: (sid) => sid === 'team-alpha' ? { displayName: 'Team Alpha', isShared: true, storeUid: 'uid-alpha' } : undefined,
        isFilteredToSpace: (sid) => activeSid === sid,
        fetchPending: async () => ({
          ok: true,
          status: 200,
          items: [
            {
              id: 'req-1',
              storeId: 'team-alpha',
              storeUid: 'uid-alpha',
              tool: 'write_file',
              scope: 'README.md',
              reason: 'Update docs',
              agent: 'worker1',
              nodeId: 'req-1',
              expiresAtMs: null,
              createdAt: 1,
              choices: ['once', 'session', 'deny'],
              decisionMode: 'binary',
              quorumRequired: 1,
              approvals: 0,
              rejections: 0,
              votes: [],
            },
          ],
        }),
        respond: async (input) => {
          responded.push({
            id: input.id,
            ...(input.storeId ? { storeId: input.storeId } : {}),
            ...(input.storeUid ? { storeUid: input.storeUid } : {}),
          });
          return { ok: false, status: 409, conflict: true, retryable: false, error: 'Store moved (store_uid_mismatch)' };
        },
      });

      await mgr.refresh({ forceProbe: true });
      const pill = mgr.element.querySelector('.imp-wb-approval-space') as HTMLElement | null;
      assert.ok(pill, 'Expected space badge when unfiltered (all)');
      assert.equal(pill.hidden, false);
      assert.ok(pill.textContent?.includes('Team Alpha'));

      // Filtering to team-alpha collapses the space label down to icon-only (hides redundant space name)
      activeSid = 'team-alpha';
      await mgr.refresh({ forceProbe: true });
      const pillFiltered = mgr.element.querySelector('.imp-wb-approval-space') as HTMLElement | null;
      assert.equal(Boolean(pillFiltered?.textContent?.includes('Team Alpha')), false);

      // Submitting decision passes storeId + storeUid
      await mgr.submit('approve');
      assert.deepEqual(responded, [{ id: 'req-1', storeId: 'team-alpha', storeUid: 'uid-alpha' }]);
      mgr.dispose();

      // P1-2: Composite (storeId, id) deduplication + All-spaces default storeId normalization + fail-closed shared missing storeId
      const mgrMulti = createWorkbenchApprovals({
        doc,
        signal: ac.signal,
        enabled: () => true,
        getStoreId: () => 'all',
        getSpaceMeta: (sid) => sid === 'team-alpha' ? { displayName: 'Team Alpha', isShared: true, storeUid: 'uid-alpha' } : undefined,
        fetchPending: async () => ({
          ok: true,
          status: 200,
          items: [
            {
              id: 'dup-1',
              storeId: 'default',
              isShared: false,
              tool: 'read_file',
              scope: 'a.txt',
              reason: 'Personal',
              agent: 'mybot',
              nodeId: 'dup-1',
              expiresAtMs: null,
              createdAt: 1,
              choices: ['once', 'deny'],
              decisionMode: 'binary',
              quorumRequired: 1,
              approvals: 0,
              rejections: 0,
              votes: [],
            },
            {
              id: 'dup-1',
              storeId: 'team-alpha',
              storeUid: 'uid-alpha',
              isShared: true,
              tool: 'write_file',
              scope: 'b.txt',
              reason: 'Shared',
              agent: 'worker1',
              nodeId: 'dup-1',
              expiresAtMs: null,
              createdAt: 2,
              choices: ['once', 'deny'],
              decisionMode: 'binary',
              quorumRequired: 1,
              approvals: 0,
              rejections: 0,
              votes: [],
            },
          ],
        }),
        respond: async (input) => {
          responded.push({
            id: input.id,
            ...(input.storeId ? { storeId: input.storeId } : {}),
            ...(input.storeUid ? { storeUid: input.storeUid } : {}),
          });
          return { ok: true, item: null };
        },
      });
      await mgrMulti.refresh({ forceProbe: true });
      assert.equal(mgrMulti.items.peek().length, 2, 'Duplicate IDs across spaces must not collide');
      mgrMulti.step(1);
      await mgrMulti.submit('allow_once');
      assert.deepEqual(responded[responded.length - 1], { id: 'dup-1', storeId: 'team-alpha', storeUid: 'uid-alpha' });
      assert.equal(mgrMulti.items.peek().length, 1);
      assert.equal(mgrMulti.items.peek()[0]!.storeId, 'default');
      mgrMulti.dispose();

      // Missing storeId in All spaces normalizes to 'default' (never 'all'), and shared item missing storeId fails closed
      const mgrFallback = createWorkbenchApprovals({
        doc,
        signal: ac.signal,
        enabled: () => true,
        getStoreId: () => 'all',
        fetchPending: async () => ({
          ok: true,
          status: 200,
          items: [
            {
              id: 'p-1',
              tool: 'read_file',
              scope: 'c.txt',
              reason: 'Personal',
              agent: 'mybot',
              nodeId: 'p-1',
              expiresAtMs: null,
              createdAt: 1,
              choices: ['once', 'deny'],
              decisionMode: 'binary',
              quorumRequired: 1,
              approvals: 0,
              rejections: 0,
              votes: [],
            },
            {
              id: 's-bad',
              isShared: true,
              tool: 'write_file',
              scope: 'd.txt',
              reason: 'Bad',
              agent: 'worker1',
              nodeId: 's-bad',
              expiresAtMs: null,
              createdAt: 2,
              choices: ['once', 'deny'],
              decisionMode: 'binary',
              quorumRequired: 1,
              approvals: 0,
              rejections: 0,
              votes: [],
            },
          ],
        }),
        respond: async (input) => {
          responded.push({
            id: input.id,
            ...(input.storeId ? { storeId: input.storeId } : {}),
            ...(input.storeUid ? { storeUid: input.storeUid } : {}),
          });
          return { ok: true, item: null };
        },
      });
      await mgrFallback.refresh({ forceProbe: true });
      const beforeFailCount = responded.length;
      await mgrFallback.submit('allow_once');
      assert.equal(responded[responded.length - 1]!.storeId, 'default');
      await mgrFallback.submit('allow_once');
      assert.equal(responded.length, beforeFailCount + 1, 'Shared approval missing storeId must fail closed');
      mgrFallback.dispose();
      ac.abort();
    } finally {
      cleanup();
    }
  });

  it('6. enforces lazy spaces_settings.js boundary and HTTP X-Imp-Store-Uid header wiring', async () => {
    const shellDist = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    const settingsDist = readFileSync(resolve(WB_UI, 'dist/settings.js'), 'utf8');
    assert.equal(/^import\s+.*spaces_settings/m.test(shellDist), false, 'dist/shell.js must not eagerly import spaces_settings');
    assert.equal(/^import\s+.*spaces_settings/m.test(settingsDist), false, 'dist/settings.js must not eagerly import spaces_settings');
    assert.equal(/import\(['"]\.\/spaces_settings\.js['"]\)/.test(settingsDist), true, 'dist/settings.js must dynamically import spaces_settings.js');

    const seen: { url: string; headers: Record<string, string>; body: string }[] = [];
    const api = createHttpSpacesSettingsApi(async (url, init) => {
      seen.push({
        url: String(url),
        headers: Object.fromEntries(new Headers(init?.headers).entries()),
        body: typeof init?.body === 'string' ? init.body : '',
      });
      return new Response(JSON.stringify({ ok: true }), { status: 200 });
    });
    await api.removeMember('team-alpha', 'human:bob', 'uid-alpha');
    assert.equal(seen[0]!.url, '/api/commit?store_id=team-alpha');
    assert.equal(seen[0]!.headers['x-imp-store-uid'], 'uid-alpha');
    assert.equal(seen[0]!.body.includes('"TableDelete"'), true);
    assert.equal(seen[0]!.body.includes('"human:bob"'), true);

    // P1-1: CSPRNG + SHA-256 token_hash invites (0 plaintext in store_invites / EmitEvent), fail-closed previewInvite, and TableRows read
    const inv = await api.createInvite('team-alpha', 'member');
    assert.ok((inv.inviteCode ?? '').length >= 32, 'Expected >=128-bit CSPRNG invite token');
    const commitBody = seen[1]!.body;
    assert.equal(seen[1]!.url, '/api/commit?store_id=team-alpha');
    assert.equal(commitBody.includes(inv.inviteCode!), false, 'Plaintext invite token must never be committed');
    assert.equal(commitBody.includes('"token_hash"'), true);

    const apiFailPreview = createHttpSpacesSettingsApi(async (url) => {
      assert.ok(String(url).startsWith('/api/read?store_id=team-alpha'));
      return new Response(JSON.stringify({ TableRows: [] }), { status: 200 });
    });
    await assert.rejects(
      () => apiFailPreview.previewInvite({ inviteToken: inv.inviteCode!, spaceHint: 'team-alpha' }),
      /not found/i,
    );

    await api.joinSpace({ inviteToken: inv.inviteCode!, spaceHint: 'team-alpha' });
    const joinBody = seen[2]!.body;
    assert.equal(joinBody.includes(inv.inviteCode!), false, 'Plaintext invite token must never be emitted over SSE');
    assert.equal(joinBody.includes('"token_hash"'), true);

    // Bare #invite= fragment parsing and canonical impi1. Store invite redemption with validated profile.
    const storeTok = 'impi1.uid_alpha_1234.secret_tok_5678';
    assert.deepEqual(parseInviteInput(`#invite=${storeTok}`), { inviteToken: storeTok });
    const redeemCalls: Array<{ url: string; body: Record<string, unknown> }> = [];
    const redeemApi = createHttpSpacesSettingsApi(async (url, init) => {
      redeemCalls.push({
        url: String(url),
        body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>,
      });
      return new Response(JSON.stringify({
        ok: true,
        store_uid: 'uid_alpha_1234',
        principal: 'human:maya',
        role: 'member',
      }), { status: 200 });
    });
    await assert.rejects(
      () => redeemApi.joinSpace({
        inviteToken: storeTok,
        spaceHint: 'team-alpha',
        principal: 'human:maya',
        profile: { displayName: 'Maya', handle: 'Bad--Handle', title: '', bio: '', avatar: '' },
      }),
      /lowercase/i,
    );
    assert.equal(redeemCalls.length, 0, 'invalid profile rejected client-side before POST /invites/redeem');
    const redeemed = await redeemApi.joinSpace({
      inviteToken: storeTok,
      spaceHint: 'team-alpha',
      principal: 'human:maya',
      profile: { displayName: '  Maya Lin ', handle: '@maya.l', title: 'Researcher', bio: '', avatar: '' },
    });
    assert.equal(redeemed.profileSaved, true);
    assert.equal(redeemed.principal, 'human:maya');
    assert.equal(redeemed.space.storeUid, 'uid_alpha_1234');
    assert.equal(redeemCalls.length, 1);
    assert.equal(redeemCalls[0]!.url, '/stores/team-alpha/api/v1/invites/redeem');
    assert.deepEqual(redeemCalls[0]!.body, {
      invite_token: storeTok,
      principal: 'human:maya',
      profile: { display_name: 'Maya Lin', handle: 'maya.l', title: 'Researcher' },
    });
  });

  it('7. places Spaces in tailSections, preserves symmetric section=spaces toggle, avoids eager sibling loads, and guards cold-load CLS', async () => {
    const { doc, cleanup } = installFakeDom();
    try {
      const mkSnap = (): SettingsSnapshot => ({
        file: { path: '/tmp/config.toml', exists: true, baseHash: 'h1', overrideCount: 0, writable: true },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        sections: [
          {
            id: 'ui',
            title: 'Appearance',
            category: 'appearance',
            order: 1,
            fields: [
              {
                path: 'ui.theme',
                key: 'theme',
                title: 'Theme',
                description: 'Color theme',
                owner: { kind: 'core', id: 'ui' },
                control: 'enum',
                schema: { enum: ['dark', 'light'] },
                effectiveValue: 'dark',
                defaultValue: 'dark',
                modified: false,
                locked: false,
                reload: 'hot',
                pendingRestart: false,
                door: 'two-way',
                source: 'default',
              },
            ],
          },
          {
            id: 'general',
            title: 'General',
            category: 'general',
            order: 2,
            fields: [
              {
                path: 'general.name',
                key: 'name',
                title: 'Name',
                description: 'Workbench name',
                owner: { kind: 'core', id: 'general' },
                control: 'string',
                schema: { type: 'string' },
                effectiveValue: 'demo',
                defaultValue: 'demo',
                modified: false,
                locked: false,
                reload: 'hot',
                pendingRestart: false,
                door: 'two-way',
                source: 'default',
              },
            ],
          },
        ],
      });

      const mkApi = (snap: SettingsSnapshot): WorkbenchSettingsApi => ({
        getSettings: async () => snap,
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: true, snapshot: snap }),
        getRawSettings: async () => ({ file: snap.file, toml: '' }),
        requestRestart: async () => false,
      });

      const mkNotifOpts = () => ({
        loadSnapshot: async () => ({
          supported: true,
          runtimeLabel: 'Web',
          status: 'default' as const,
          enabled: false,
          mode: 'e2ee_encrypted' as const,
          permission: 'default' as const,
        }),
        enable: async () => true,
        disable: async () => {},
        setMode: async () => true,
      });

      const mkOfflineOpts = () => ({
        state: signal({ phase: 'idle' as const, warmedUiVersion: null, skippedOptional: 0 }),
        clearShellCache: async () => {},
      });

      // 1) DOM order, N==1 -> N>=2 stability, and unfiltered symmetric open/close + lazy mount.
      const snap = mkSnap();
      const api = makeSpacesApiStub();
      const spacesSig = signal<readonly SpaceInfo[]>([
        makeSpace({ id: 'personal', displayName: 'Personal', isShared: false }),
      ]);
      const linksSig = signal<readonly LinkedWorkbenchInfo[]>([]);
      const querySig = signal('');
      const modSig = signal(false);
      const sectionSig = signal('');
      const snapSig = signal<SettingsSnapshot | null>(snap);
      let versionGets = 0;
      let providerGets = 0;

      const host = doc.createElement('div');
      doc.body.append(host);
      const ac = new AbortController();
      mountWorkbenchSettings(host, {
        api: mkApi(snap),
        snapshot: snapSig,
        query: querySig,
        modifiedOnly: modSig,
        section: sectionSig,
        onSnapshotCommitted: () => {},
        setQuery: (q) => { querySig.value = q; },
        setModifiedOnly: (on) => { modSig.value = on; },
        setSection: (s) => { sectionSig.value = s; },
        versions: {
          getVersion: async () => { versionGets++; return {}; },
        },
        pluginSetup: {
          listSetup: async () => { providerGets++; return { plugins: [], secret_store: { default_backend: 'vault' } }; },
          putSecret: async () => ({ ok: true }),
          verifySetup: async () => ({ ok: true, latency_ms: 1, message: 'ok' }),
          togglePlugin: async () => {},
        },
        notifications: mkNotifOpts(),
        offlineShell: mkOfflineOpts(),
        spaces: {
          spaces: spacesSig,
          linkedWorkbenches: linksSig,
          api,
        },
        signal: ac.signal,
      });

      const bodyEl = host.querySelector('.imp-wb-settings-body') as unknown as FakeEl;
      assert.ok(bodyEl, 'expected .imp-wb-settings-body');
      const idxOf = (part: string): number => bodyEl.children.findIndex((c) => c.dataset['part'] === part);
      const idxVersions = idxOf('versions-updates');
      const idxProviders = idxOf('provider-onboarding');
      const idxLoading = idxOf('loading');
      const idxContent = idxOf('sections');
      const idxSpaces = idxOf('spaces');
      const idxNotif = idxOf('notifications-bg');
      const idxOffline = idxOf('offline-shell');

      assert.ok(idxVersions >= 0 && idxProviders > idxVersions, 'versions and providers precede loading/content');
      assert.ok(idxLoading > idxProviders && idxContent > idxLoading, 'loading and content follow providers');
      assert.ok(idxSpaces > idxLoading && idxSpaces > idxContent, 'spacesSection must follow loadingEl and content');
      assert.ok(idxNotif > idxSpaces && idxOffline > idxNotif, 'spacesSection must precede notifications-bg and offline-shell');

      const spacesSec = host.querySelector('[data-part="spaces"]') as unknown as FakeEl;
      const notifSec = host.querySelector('[data-part="notifications-bg"]') as unknown as FakeEl;
      const offlineSec = host.querySelector('[data-part="offline-shell"]') as unknown as FakeEl;
      assert.equal(spacesSec.dataset['tail'], '1', 'spacesSection tagged with shared data-tail');
      assert.equal(notifSec.dataset['tail'], '1', 'notificationsSection tagged with shared data-tail');
      assert.equal(offlineSec.dataset['tail'], '1', 'offlineShellSection tagged with shared data-tail');
      const spacesBtn = host.querySelector('[data-disc-key="cat:spaces"]') as unknown as FakeEl;
      assert.equal(spacesSec.hidden, false);
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false', 'unfiltered Spaces starts collapsed');
      assert.equal(api.calls.length, 0, 'spaces_settings.js must not load while collapsed');

      // N == 1 -> N >= 2 keeps DOM position in tailSections and updates shared cue.
      spacesSig.value = [
        makeSpace({ id: 'personal', displayName: 'Personal', isShared: false }),
        makeSpace({ id: 'team-alpha', displayName: 'Team Alpha', isShared: true, storeUid: 'uid-alpha' }),
      ];
      assert.equal(idxOf('spaces'), idxSpaces, 'joining a shared space must not move spacesSection in DOM');
      assert.ok(spacesBtn.textContent.includes('1 shared'), 'sharedCount > 0 cue appears in header');

      // Unfiltered 1st click opens (and lazy mounts), 2nd closes, 3rd reopens.
      spacesBtn.click();
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'true', '1st click opens unfiltered Spaces');
      await new Promise((r) => setTimeout(r, 30));
      assert.ok(api.calls.includes('listMembers:team-alpha'), '1st expand lazily mounts spaces_settings');
      spacesBtn.click();
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false', '2nd click closes unfiltered Spaces');
      spacesBtn.click();
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'true', '3rd click reopens unfiltered Spaces');
      spacesBtn.click();
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false', 'reset unfiltered Spaces closed');

      // 2) Symmetric open/close across all 3 section aliases + filter-scope reset.
      for (const alias of ['spaces', 'space', 'linked-workbenches'] as const) {
        sectionSig.value = alias;
        assert.equal(spacesSec.hidden, false, `section=${alias} shows Spaces`);
        assert.equal(spacesBtn.getAttribute('aria-expanded'), 'true', `section=${alias} auto-opens Spaces`);
        spacesBtn.click();
        assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false', `section=${alias} collapses on click`);
        spacesBtn.click();
        assert.equal(spacesBtn.getAttribute('aria-expanded'), 'true', `section=${alias} reopens on click`);
      }

      // Filter-scope reset: collapse on 'spaces' -> '' (collapsed) -> 'spaces' (re-opens).
      sectionSig.value = 'spaces';
      spacesBtn.click();
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false');
      sectionSig.value = '';
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'false', 'returning to unfiltered restores collapsed user state');
      sectionSig.value = 'spaces';
      assert.equal(spacesBtn.getAttribute('aria-expanded'), 'true', 're-entering section=spaces resets filterClosed and opens');

      // section=general keeps both content and Spaces visible; modifiedOnly hides Spaces.
      sectionSig.value = 'general';
      const contentEl = host.querySelector('[data-part="sections"]') as unknown as FakeEl;
      assert.equal(spacesSec.hidden, false, 'section=general keeps Spaces visible');
      assert.equal(contentEl.hidden, false, 'section=general keeps matching content visible');
      modSig.value = true;
      assert.equal(spacesSec.hidden, true, 'modifiedOnly hides Spaces');
      modSig.value = false;
      sectionSig.value = '';
      assert.equal(versionGets, 0, 'versions must remain unloaded when never expanded or matched');
      assert.equal(providerGets, 0, 'providers must remain unloaded when never expanded or matched');
      ac.abort();

      // 3) Deep-link isolation on fresh mount for each alias: no eager versions/providers load, content hidden (no empty card).
      for (const alias of ['spaces', 'space', 'linked-workbenches'] as const) {
        const dHost = doc.createElement('div');
        doc.body.append(dHost);
        const dAc = new AbortController();
        let dVerCalls = 0;
        let dProvCalls = 0;
        mountWorkbenchSettings(dHost, {
          api: mkApi(snap),
          snapshot: signal<SettingsSnapshot | null>(snap),
          query: signal(''),
          modifiedOnly: signal(false),
          section: signal(alias),
          onSnapshotCommitted: () => {},
          setQuery: () => {},
          setModifiedOnly: () => {},
          versions: { getVersion: async () => { dVerCalls++; return {}; } },
          pluginSetup: {
            listSetup: async () => { dProvCalls++; return { plugins: [], secret_store: { default_backend: 'vault' } }; },
            putSecret: async () => ({ ok: true }),
            verifySetup: async () => ({ ok: true, latency_ms: 1, message: 'ok' }),
            togglePlugin: async () => {},
          },
          spaces: {
            spaces: signal(spacesSig.peek()),
            linkedWorkbenches: signal([]),
            api: makeSpacesApiStub(),
          },
          signal: dAc.signal,
        });
        await new Promise((r) => setTimeout(r, 30));
        const dSpaces = dHost.querySelector('[data-part="spaces"]') as unknown as FakeEl;
        const dContent = dHost.querySelector('[data-part="sections"]') as unknown as FakeEl;
        const dVersions = dHost.querySelector('[data-part="versions-updates"]') as unknown as FakeEl;
        const dProviders = dHost.querySelector('[data-part="provider-onboarding"]') as unknown as FakeEl;
        assert.equal(dSpaces.hidden, false, `deep-link ${alias}: spacesSection visible`);
        assert.equal(dContent.hidden, true, `deep-link ${alias}: content hidden (no false empty card)`);
        assert.equal(dContent.dataset['empty'], undefined, `deep-link ${alias}: content not marked empty`);
        assert.equal(dVersions.hidden, true, `deep-link ${alias}: versionsSection hidden`);
        assert.equal(dProviders.hidden, true, `deep-link ${alias}: providersSection hidden`);
        assert.equal(dVerCalls, 0, `deep-link ${alias}: ensureVersions must not run`);
        assert.equal(dProvCalls, 0, `deep-link ${alias}: ensureProviders must not run`);
        dAc.abort();
      }

      // 4) Omitting opts.spaces keeps spacesSection hidden in tailSections; cold-load pending state holds tailSections.
      const noSpHost = doc.createElement('div');
      doc.body.append(noSpHost);
      const noSpAc = new AbortController();
      const coldSnapSig = signal<SettingsSnapshot | null>(null);
      let resolveCold!: (s: SettingsSnapshot | null) => void;
      const coldPromise = new Promise<SettingsSnapshot | null>((r) => { resolveCold = r; });
      mountWorkbenchSettings(noSpHost, {
        api: mkApi(snap),
        snapshot: coldSnapSig,
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal(''),
        initialLoad: coldPromise,
        onSnapshotCommitted: () => {},
        setQuery: () => {},
        setModifiedOnly: () => {},
        signal: noSpAc.signal,
      });
      const noSpBody = noSpHost.querySelector('.imp-wb-settings-body') as unknown as FakeEl;
      const noSpSpaces = noSpHost.querySelector('[data-part="spaces"]') as unknown as FakeEl;
      const noSpLoading = noSpHost.querySelector('[data-part="loading"]') as unknown as FakeEl;
      assert.equal(noSpSpaces.hidden, true, 'spacesSection stays hidden when opts.spaces is omitted');
      assert.ok(
        noSpBody.children.indexOf(noSpSpaces) > noSpBody.children.indexOf(noSpLoading),
        'spacesSection follows loadingEl even when opts.spaces is omitted',
      );
      assert.equal(noSpLoading.dataset['pending'], '1', 'cold load marks loadingEl data-pending=1');
      coldSnapSig.value = snap;
      resolveCold(snap);
      assert.equal(noSpLoading.hidden, true);
      assert.equal(noSpLoading.dataset['pending'], undefined, 'settled snapshot clears data-pending');
      noSpAc.abort();

      // 5) CSS parity checks: shared unlayered [hidden] in ui/theme/base.css + tail-section panel/CLS rules in settings.css.
      const baseCss = readFileSync(resolve(REPO_ROOT, 'clients/web/theme/base.css'), 'utf8');
      assert.match(
        baseCss,
        /\[hidden\]:not\(\[hidden=['"]until-found['"]\]\)\s*\{\s*display:\s*none;\s*\}/,
        'clients/web/theme/base.css must enforce unlayered [hidden]:not([hidden="until-found"]) { display: none; }',
      );
      const css = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
      assert.match(
        css,
        /:is\([^)]*\.imp-wb-settings-cat\[data-tail\][^)]*\)\s*>\s*\.imp-wb-disc-panel\s*\{/,
        'settings.css must apply disc-panel bottom padding/border to tail sections including Spaces',
      );
      assert.match(
        css,
        /\.imp-wb-settings-loading:is\(:not\(\[hidden\]\),\s*\[data-pending='1'\]\)\s*~\s*\.imp-wb-settings-cat\[data-tail\]\s*\{\s*display:\s*none;\s*\}/,
        'settings.css must suppress tail sections including Spaces while loadingEl is visible or pending',
      );
    } finally {
      cleanup();
    }
  });
});

