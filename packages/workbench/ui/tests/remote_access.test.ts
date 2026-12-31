// Unit tests for Settings Remote Access & unified Connect Phone QR pairing panel (task-433, Tailscale M2).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { PairStartRequest, SettingsSnapshot } from '../index.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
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

const [{ createImpClient }, { signal }, { MISSING_VALUE, formatRelativeTime }, settings, directStore] = await Promise.all([
  import('@imp/core/host/client'),
  import('@imp/core/reactive'),
  import('@imp/core/format'),
  import('../settings.ts'),
  import('../direct_store.ts'),
]);

type Listener = (ev: Record<string, unknown>) => void;

class FakeText {
  readonly nodeType = 3;
  data: string;
  parentNode: FakeEl | null = null;
  constructor(data: string) { this.data = data; }
  get textContent(): string { return this.data; }
  set textContent(v: string) { this.data = v; }
  remove(): void {
    if (!this.parentNode) return;
    this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
    this.parentNode = null;
  }
}

type FakeNode = FakeEl | FakeText;

class FakeEl {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly listeners = new Map<string, Set<{ fn: Listener; once: boolean }>>();
  readonly styleMap = new Map<string, string>();
  readonly style = {
    setProperty: (k: string, v: string) => { this.styleMap.set(k, v); },
    removeProperty: (k: string) => { this.styleMap.delete(k); },
    getPropertyValue: (k: string) => this.styleMap.get(k) ?? '',
  };
  childNodes: FakeNode[] = [];
  parentNode: FakeEl | null = null;
  className = '';
  id = '';
  type = '';
  size = '';
  variant = '';
  tone = '';
  kind = '';
  title = '';
  description = '';
  placeholder = '';
  value = '';
  checked = false;
  dot = false;
  confirmLabel = '';
  cancelLabel = '';
  reversibility = '';
  options: unknown[] = [];
  onConfirm: unknown = null;
  onCancel: unknown = null;
  hidden = false;
  disabled = false;
  loading = false;
  clearable = false;
  open = false;
  dismissed = false;
  clientHeight = 600;
  clientWidth = 800;
  scrollHeight = 600;
  scrollTop = 0;
  scrolledIntoView = 0;
  readonly classList = {
    add: (...cs: string[]) => {
      const cur = new Set(this.className.split(/\s+/).filter(Boolean));
      for (const c of cs) cur.add(c);
      this.className = [...cur].join(' ');
    },
    remove: (...cs: string[]) => {
      const cur = new Set(this.className.split(/\s+/).filter(Boolean));
      for (const c of cs) cur.delete(c);
      this.className = [...cur].join(' ');
    },
    contains: (c: string) => this.className.split(/\s+/).includes(c),
  };
  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get isConnected(): boolean {
    let cur: FakeEl | null = this;
    while (cur) {
      if (cur === this.ownerDocument.body) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  get children(): FakeEl[] { return this.childNodes.filter((n): n is FakeEl => n instanceof FakeEl); }
  get textContent(): string { return this.childNodes.map((n) => n.textContent).join(''); }
  set textContent(v: string) {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = v ? [new FakeText(v)] : [];
    for (const c of this.childNodes) c.parentNode = this;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  append(...nodes: FakeNode[]): void {
    for (const n of nodes) {
      if (n.parentNode) n.remove();
      n.parentNode = this;
      this.childNodes.push(n);
    }
  }
  insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
    if (node.parentNode) node.remove();
    node.parentNode = this;
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx >= 0) this.childNodes.splice(idx, 0, node);
    else this.childNodes.push(node);
    return node;
  }
  replaceChildren(...nodes: FakeNode[]): void {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = [];
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
    this.parentNode = null;
  }
  contains(node: FakeNode | null): boolean {
    let cur: FakeNode | null = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  closest(_sel: string): FakeEl | null { return null; }
  querySelector(_sel: string): FakeEl | null { return null; }
  querySelectorAll(_sel: string): FakeEl[] { return []; }
  focus(): void { this.ownerDocument.activeElement = this; }
  scrollIntoView(): void { this.scrolledIntoView++; }
  addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const set = this.listeners.get(type) ?? new Set();
    const rec = { fn, once: Boolean(opts?.once) };
    set.add(rec);
    this.listeners.set(type, set);
    opts?.signal?.addEventListener('abort', () => { set.delete(rec); }, { once: true });
  }
  removeEventListener(type: string, fn: Listener): void {
    const set = this.listeners.get(type);
    if (!set) return;
    for (const rec of [...set]) {
      if (rec.fn === fn) set.delete(rec);
    }
  }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const type = String(ev['type'] ?? '');
    const set = this.listeners.get(type);
    if (!set) return true;
    for (const rec of [...set]) {
      if (rec.once) set.delete(rec);
      rec.fn({ target: this, currentTarget: this, preventDefault() {}, stopPropagation() {}, ...ev });
    }
    return true;
  }
  click(): void {
    if (this.disabled) return;
    this.dispatchEvent({ type: 'click' });
  }
  show(): void { this.open = true; }
  close(): void {
    if (!this.open) return;
    this.open = false;
    this.dispatchEvent({ type: 'imp-close', detail: { reason: 'programmatic' } });
  }
}

class FakeDoc {
  readonly body: FakeEl;
  readonly documentElement: FakeEl;
  readonly defaultView: {
    readonly innerWidth: number;
    readonly navigator: { readonly onLine: boolean };
    readonly location: { hash: string; origin?: string };
    addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void;
    dispatchEvent(ev: Record<string, unknown>): void;
  };
  activeElement: FakeEl | null = null;
  private readonly winListeners = new Map<string, Set<Listener>>();
  constructor(initialHash = '', initialOrigin?: string) {
    this.body = new FakeEl('body', this);
    this.documentElement = new FakeEl('html', this);
    const self = this;
    this.defaultView = {
      innerWidth: 1280,
      navigator: { onLine: true },
      location: { hash: initialHash, ...(initialOrigin !== undefined ? { origin: initialOrigin } : {}) },
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }) {
        if (opts?.signal?.aborted) return;
        const set = self.winListeners.get(type) ?? new Set();
        set.add(fn);
        self.winListeners.set(type, set);
        opts?.signal?.addEventListener('abort', () => { set.delete(fn); }, { once: true });
      },
      dispatchEvent(ev: Record<string, unknown>) {
        const set = self.winListeners.get(String(ev['type'] ?? ''));
        if (!set) return;
        for (const fn of [...set]) fn(ev);
      },
    };
  }
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
  createTextNode(text: string): FakeText { return new FakeText(text); }
  querySelectorAll(_sel: string): FakeEl[] { return []; }
  addEventListener(): void {}
  removeEventListener(): void {}
}

function findAll(root: FakeEl, pred: (el: FakeEl) => boolean): FakeEl[] {
  const out: FakeEl[] = [];
  const walk = (el: FakeEl): void => {
    if (pred(el)) out.push(el);
    for (const c of el.children) walk(c);
  };
  walk(root);
  return out;
}
const byPart = (root: FakeEl, part: string): FakeEl | undefined => findAll(root, (el) => el.dataset['part'] === part)[0];
const byAction = (root: FakeEl, action: string): FakeEl | undefined => findAll(root, (el) => el.dataset['action'] === action)[0];

function makeSnap(deviceAuth = true): import('../settings.ts').SettingsSnapshot {
  return {
    file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
    pendingRestartKeys: [],
    allowRestart: false,
    unmodeledSections: [],
    sections: [{
      id: 'ui',
      category: 'general',
      title: 'UI',
      order: 1,
      fields: [{
        path: 'ui.device_auth',
        key: 'device_auth',
        title: 'Device Auth',
        description: 'Require per-device tokens',
        owner: { kind: 'core', id: 'ui' },
        control: 'boolean',
        schema: { type: 'boolean' },
        defaultValue: false,
        effectiveValue: deviceAuth,
        source: deviceAuth ? 'user' : 'default',
        locked: false,
        modified: deviceAuth,
        reload: 'restart',
        pendingRestart: false,
        door: 'one-way',
      }],
    }],
  };
}

describe('Settings Remote Access & Connect Phone QR pairing (task-433)', () => {
  it('1. sanitizes RemoteAccessStatus, web_pair_url, platform labels, search filters, and zero-secret cache', async () => {
    const mod = settings as unknown as Record<string, unknown>;
    assert.equal(typeof mod['sanitizeRemoteAccessStatus'], 'function', 'sanitizeRemoteAccessStatus must be exported');
    assert.equal(typeof mod['remoteAccessBadgeSpec'], 'function', 'remoteAccessBadgeSpec must be exported');
    assert.equal(typeof mod['sanitizeWebPairUrl'], 'function', 'sanitizeWebPairUrl must be exported');

    const sanitizeRa = mod['sanitizeRemoteAccessStatus'] as (raw: unknown) => Record<string, unknown> | null;
    const badgeSpec = mod['remoteAccessBadgeSpec'] as (state: string) => { label: string; tone: string; cliCmd: string };
    const sanitizeWeb = mod['sanitizeWebPairUrl'] as (raw: unknown) => string | null;

    // All 8 states map to canonical badge labels and non-mutating CLI commands.
    assert.equal(badgeSpec('off').label, 'Off');
    assert.equal(badgeSpec('not_installed').label, 'Off');
    assert.equal(badgeSpec('daemon_stopped').label, 'Off');
    assert.equal(badgeSpec('needs_login').label, 'Needs sign-in');
    assert.equal(badgeSpec('needs_machine_auth').label, 'Needs sign-in');
    assert.equal(badgeSpec('cert_pending').label, 'Certificate pending');
    assert.equal(badgeSpec('active').label, 'Active');
    assert.equal(badgeSpec('active').tone, 'ok');
    assert.equal(badgeSpec('active').cliCmd, 'imp down --tailscale-off');
    assert.equal(badgeSpec('funnel_warning').label, 'Funnel warning');
    assert.equal(badgeSpec('funnel_warning').tone, 'danger');
    assert.equal(badgeSpec('funnel_warning').cliCmd, 'imp down --tailscale-off');
    assert.equal(badgeSpec('off').cliCmd, 'imp up --tailscale');

    // RemoteAccessStatus allowlist rejects invalid states, unsafe URLs, and drops unknown secret keys.
    assert.equal(sanitizeRa({ ok: true, items: [] }), null);
    assert.equal(sanitizeRa({ state: 'bogus' }), null);
    const cleaned = sanitizeRa({
      ok: true,
      state: 'active',
      https_url: 'https://studio.tail1234.ts.net',
      public_url: 'javascript:alert(1)',
      dns_name: 'studio.tail1234.ts.net',
      tailnet_name: 'tail1234.ts.net',
      device_auth: true,
      trusted_proxies_configured: true,
      allow_funnel: false,
      funnel_allow_paths: [],
      funnel_active: false,
      hints: ['Pair a phone with `imp pair`.'],
      auth_token: 'SECRET-LEAK',
      AuthURL: 'https://login.tailscale.com/secret',
      web_pair_url: 'https://studio.tail1234.ts.net/pair#code=LEAK',
    })!;
    assert.ok(cleaned);
    assert.equal(cleaned['state'], 'active');
    assert.equal(cleaned['https_url'], 'https://studio.tail1234.ts.net');
    assert.equal(cleaned['public_url'], null);
    assert.equal(JSON.stringify(cleaned).includes('SECRET-LEAK'), false);
    assert.equal(JSON.stringify(cleaned).includes('LEAK'), false);

    // web_pair_url sanitizer: allows https and loopback http /pair#code=..., rejects query secrets & non-loopback http.
    assert.equal(
      sanitizeWeb('https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn'),
      'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn',
    );
    assert.equal(
      sanitizeWeb('http://127.0.0.1:7700/pair#code=K7M4P9Q2abcdefghijklmn'),
      'http://127.0.0.1:7700/pair#code=K7M4P9Q2abcdefghijklmn',
    );
    assert.equal(
      sanitizeWeb('http://[::1]:7700/imp/pair#code=K7M4P9Q2abcdefghijklmn'),
      'http://[::1]:7700/imp/pair#code=K7M4P9Q2abcdefghijklmn',
    );
    for (const bad of [
      'http://studio.tail1234.ts.net/pair#code=abc',
      'http://192.168.1.5:7700/pair#code=abc',
      'https://studio.tail1234.ts.net/pair?code=abc#code=abc',
      'https://studio.tail1234.ts.net/pair#other=abc',
      'https://studio.tail1234.ts.net/other#code=abc',
      'https://user:pass@studio.tail1234.ts.net/pair#code=abc',
      'javascript:alert(1)#code=abc',
    ]) {
      assert.equal(sanitizeWeb(bad), null, `must reject unsafe web_pair_url: ${bad}`);
    }

    // Search queries and section aliases resolve directly.
    for (const q of ['tailscale', 'remote access', 'pair', 'qr', 'devices']) {
      assert.equal(settings.matchesPairedDevicesFilter(q, false, '', []), true, `query "${q}" must match`);
    }
    for (const sec of ['paired-devices', 'remote-access', 'tailscale', 'devices']) {
      assert.equal(settings.matchesPairedDevicesFilter('', false, sec, []), true, `section "${sec}" must match`);
    }

    // Cache sanitizer keeps tailscale_login + remoteAccess while stripping pairing secrets.
    const cached = settings.sanitizePairedDevicesForCache({
      enabled: true,
      devices: [{
        device_id: 'dev_1',
        label: 'iPhone Safari',
        platform: 'ios_pwa',
        app_version: null,
        tailscale_login: 'alice@example.com',
        principal: 'human:owner',
        scopes: ['owner'],
        created_at_ms: 1000,
        last_seen_ms: 2000,
        refresh_expires_at_ms: 9000,
        revoked_at_ms: null,
        revoke_reason: null,
        current: true,
        web_pair_url: 'https://studio.tail1234.ts.net/pair#code=SECRET',
        qr_code: 'SECRET_QR',
        code: 'K7M4-P9Q2',
      }],
      remoteAccess: cleaned,
      web_pair_url: 'https://studio.tail1234.ts.net/pair#code=TOP_SECRET',
    });
    assert.ok(cached);
    const dumped = JSON.stringify(cached);
    assert.equal(dumped.includes('SECRET'), false);
    assert.equal(dumped.includes('K7M4-P9Q2'), false);
    assert.equal(dumped.includes('alice@example.com'), true);
    assert.equal(dumped.includes('studio.tail1234.ts.net'), true);

    // HTTP API wrapper calls GET /api/auth/remote-access with cache: no-store and parses web_pair_url + tailscale_login.
    const calls: Array<{ url: string; cache: string | undefined }> = [];
    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (input, init) => {
        const url = String(input);
        calls.push({ url, cache: init?.cache });
        const ok = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
        if (url === '/imp/api/auth/remote-access') return ok(cleaned);
        if (url === '/imp/api/auth/devices') {
          return ok({
            ok: true,
            devices: [{
              device_id: 'dev_pwa', label: 'iPhone Home Screen', platform: 'ios_pwa', app_version: null,
              tailscale_login: 'alice@example.com', principal: 'human:owner', scopes: ['owner'],
              created_at_ms: 1000, last_seen_ms: 0, refresh_expires_at_ms: 9000,
              revoked_at_ms: null, revoke_reason: null, current: false,
            }],
          });
        }
        if (url === '/imp/api/auth/pair/start') {
          return ok({
            pairing_id: 'pair_web',
            code: 'K7M4-P9Q2',
            qr_code: 'K7M4P9Q2abcdefghijklmn',
            qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fstudio.tail1234.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=inst_1',
            web_pair_url: 'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn',
            instance_id: 'inst_1',
            principal: 'human:owner',
            scopes: ['owner'],
            label: 'Phone',
            expires_in: 300,
            expires_at_ms: 1_700_000_300_000,
          });
        }
        return new Response('not found', { status: 404 });
      },
    });
    const httpApi = settings.createHttpDeviceAuthApi(client);
    const ra = await httpApi.getRemoteAccess!();
    assert.equal(ra?.state, 'active');
    assert.equal(ra?.https_url, 'https://studio.tail1234.ts.net');
    const devs = await httpApi.listDevices();
    assert.equal(devs[0]?.tailscale_login, 'alice@example.com');
    const offer = await httpApi.startPairing({ scope: 'owner', label: 'Phone' });
    assert.equal(offer.web_pair_url, 'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn');
    assert.ok(calls.every((c) => c.cache === 'no-store'));

    // Static hygiene: zero raw colors, !important, @ts-*, : any, //.*§ in settings.{ts,css}.
    const tsSrc = readFileSync(resolve(WB_UI, 'settings.ts'), 'utf8');
    const cssSrc = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    assert.equal(/@ts-(?:ignore|expect-error|nocheck)/.test(tsSrc), false);
    assert.equal(/:\s*any\b/.test(tsSrc), false);
    assert.equal(/!important/.test(cssSrc), false);
    assert.equal(/\/\/[^\n]*§/.test(tsSrc), false);

    // Every imp-wb-device-* class assigned in settings.ts has an explicit CSS selector in settings.css or SETTINGS_EDITOR_CSS.
    const devClasses = new Set<string>();
    for (const m of tsSrc.matchAll(/imp-wb-device-[a-z-]+/g)) devClasses.add(m[0]);
    const combinedCss = `${cssSrc}\n${tsSrc.slice(tsSrc.indexOf('const SETTINGS_EDITOR_CSS'), tsSrc.indexOf('const settingsStyledDocs'))}`;
    for (const cls of devClasses) {
      assert.ok(combinedCss.includes(`.${cls}`), `selector-less class .${cls} found in settings.ts`);
    }
  });

  it('2. renders all 8 Remote Access states, cert_pending QR gate, unified web_pair_url QR + native switch, device row polish & revoke rollback', async (t) => {
    const baseNow = 1_700_000_000_000;
    t.mock.timers.enable({ apis: ['setInterval', 'Date'], now: baseNow });
    const flush = async (): Promise<void> => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    };

    const doc = new FakeDoc('#paired-devices');
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const snap = signal<import('../settings.ts').SettingsSnapshot | null>(makeSnap(true));
    const syncPhase = signal<import('../settings.ts').SettingsSyncPhase>('live');
    let raMode: 'ok' | '403' | '404' = 'ok';
    let raState: import('../settings.ts').RemoteAccessState = 'cert_pending';
    let revokeShouldFail = true;
    const savedCaches: unknown[] = [];

    let serverDevices: import('../settings.ts').PairedDeviceSummary[] = [
      {
        device_id: 'dev_pwa',
        label: 'iPhone Home Screen',
        platform: 'ios_pwa',
        app_version: null,
        tailscale_login: 'alice@example.com',
        principal: 'human:owner',
        scopes: ['owner'],
        created_at_ms: baseNow - 120_000,
        last_seen_ms: 0,
        refresh_expires_at_ms: baseNow + 86_400_000,
        revoked_at_ms: null,
        revoke_reason: null,
        current: false,
      },
      {
        device_id: 'dev_cur',
        label: 'Workstation',
        platform: 'macos_web',
        app_version: null,
        tailscale_login: null,
        principal: 'human:owner',
        scopes: ['owner'],
        created_at_ms: baseNow - 600_000,
        last_seen_ms: baseNow - 120_000,
        refresh_expires_at_ms: baseNow + 86_400_000,
        revoked_at_ms: null,
        revoke_reason: null,
        current: true,
      },
    ];

    const mounted = settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getSettings: async () => snap.peek()!,
        getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
        requestRestart: async () => false,
        getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
        getRemoteAccess: async () => {
          if (raMode === '403') throw Object.assign(new Error('forbidden'), { status: 403 });
          if (raMode === '404') throw Object.assign(new Error('not found'), { status: 404 });
          const serving = raState === 'active' || raState === 'cert_pending' || raState === 'funnel_warning';
          return {
            ok: true,
            state: raState,
            https_url: serving ? 'https://studio.tail1234.ts.net' : null,
            public_url: serving ? 'https://studio.tail1234.ts.net' : null,
            dns_name: 'studio.tail1234.ts.net',
            tailnet_name: 'tail1234.ts.net',
            device_auth: true,
            trusted_proxies_configured: true,
            allow_funnel: false,
            funnel_allow_paths: [],
            funnel_active: raState === 'funnel_warning',
            hints: raState === 'funnel_warning'
              ? ['Tailscale Funnel is enabled; disable public exposure with `tailscale funnel --https=443 off`.']
              : raState === 'cert_pending'
                ? ['Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.']
                : ['Run `imp up --tailscale` on this host.'],
          };
        },
        listDevices: async () => serverDevices.map((d) => ({ ...d })),
        startPairing: async (req) => ({
          pairing_id: 'pair_unified',
          code: 'K7M4-P9Q2',
          qr_code: 'K7M4P9Q2abcdefghijklmn',
          qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fstudio.tail1234.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=inst_1',
          web_pair_url: 'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn',
          instance_id: 'inst_1',
          principal: 'human:owner',
          scopes: [req.scope],
          label: req.label ?? null,
          expires_in: 300,
          expires_at_ms: Date.now() + 300_000,
        }),
        revokeDevice: async (id) => {
          if (revokeShouldFail) {
            throw Object.assign(new Error('backend busy'), { status: 500 });
          }
          serverDevices = serverDevices.map((d) =>
            d.device_id === id ? { ...d, revoked_at_ms: Date.now(), revoke_reason: 'revoked' } : d,
          );
          return { ok: true, device_id: id, revoked: true, already_revoked: false };
        },
      },
      snapshot: snap,
      query: signal(''),
      modifiedOnly: signal(false),
      section: signal(''),
      syncPhase,
      devicesCache: {
        peek: () => null,
        save: (v: unknown) => { savedCaches.push(v); },
        clear: () => {},
      },
      setQuery: () => {},
      setModifiedOnly: () => {},
      onSnapshotCommitted: () => {},
      signal: ac.signal,
    });
    await flush();

    // #paired-devices hash deep-link auto-expanded the section and set id="paired-devices".
    const sec = byPart(root, 'paired-devices')!;
    assert.equal(sec.id, 'paired-devices');
    assert.equal(byAction(sec, 'toggle-disclosure')!.getAttribute('aria-expanded'), 'true');

    // cert_pending renders badge, remediation callout, and gates Connect Phone QR generation.
    const raBox = byPart(sec, 'remote-access')!;
    assert.equal(raBox.hidden, false);
    assert.equal(byPart(raBox, 'remote-access-badge')!.textContent, 'Certificate pending');
    assert.equal(byPart(raBox, 'remote-access-callout')!.hidden, false);

    // Open Connect Phone dialog while cert_pending -> QR generation gated with remediation & recheck.
    byAction(sec, 'pair-device')!.click();
    const dlg = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
    assert.ok(dlg && dlg.open);
    assert.equal(byPart(dlg, 'pair-cert-gate')!.hidden, false);
    assert.equal(byAction(dlg, 'pair-generate')!.disabled, true);

    // Recheck transitions cert_pending -> active -> enables generation, defaults QR to web_pair_url, switch flips to native qr_uri.
    raState = 'active';
    byAction(dlg, 'pair-recheck-cert')!.click();
    await flush();
    assert.equal(byPart(dlg, 'pair-cert-gate')!.hidden, true);
    assert.equal(byAction(dlg, 'pair-generate')!.disabled, false);

    byAction(dlg, 'pair-generate')!.click();
    await flush();
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairQrMode'], 'web');
    assert.equal(byPart(dlg, 'pair-server-url')!.textContent, 'https://studio.tail1234.ts.net');
    assert.equal(byPart(dlg, 'pair-server-row')!.hidden, false);
    assert.equal(byPart(dlg, 'pair-uri')!.textContent, 'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn');
    const qrPathWeb = findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!.getAttribute('d');
    assert.ok((qrPathWeb ?? '').length > 100);

    // Flip optional native impromptu:// switch -> QR & URI switch cleanly without re-calling startPairing.
    const nativeSw = byPart(dlg, 'pair-native-switch')!;
    assert.equal(nativeSw.hidden, false);
    nativeSw.checked = true;
    nativeSw.dispatchEvent({ type: 'imp-change', detail: { checked: true } });
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairQrMode'], 'native');
    assert.match(byPart(dlg, 'pair-uri')!.textContent, /^impromptu:\/\/pair\?v=1/);
    const qrPathNative = findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!.getAttribute('d');
    assert.notEqual(qrPathNative, qrPathWeb);

    // Secrets never leaked into devicesCache.
    assert.equal(JSON.stringify(savedCaches).includes('K7M4P9Q2'), false);
    assert.equal(JSON.stringify(savedCaches).includes('#code='), false);

    // Close dialog -> wipes secrets & restores focus to trigger.
    byAction(dlg, 'pair-done')!.click();
    assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
    assert.equal(byPart(dlg, 'pair-uri')!.textContent, '');
    assert.equal(doc.activeElement, byAction(sec, 'pair-device'));

    // Funnel warning renders prominent warning callout + copyable URL + --off CLI.
    raState = 'funnel_warning';
    await mounted.refreshDevices();
    await flush();
    assert.equal(byPart(raBox, 'remote-access-badge')!.textContent, 'Funnel warning');
    assert.equal(byPart(raBox, 'remote-access-callout')!.hidden, false);
    assert.match(byPart(raBox, 'remote-access-callout')!.textContent, /tailscale funnel --https=443 off/);
    assert.equal(byPart(raBox, 'remote-access-cli')!.textContent, 'imp down --tailscale-off');

    // Graceful omission on 403 and 404 (never crashes or hides devices).
    raMode = '403';
    await mounted.refreshDevices();
    await flush();
    assert.equal(raBox.hidden, true);
    assert.equal(byPart(sec, 'devices-list')!.hidden, false);
    raMode = '404';
    await mounted.refreshDevices();
    await flush();
    assert.equal(raBox.hidden, true);

    // Device rows show browser/PWA platform, advisory tailscale_login, and relative last-seen ('—' when absent).
    const rows = byPart(sec, 'devices-list')!.children;
    const curRow = rows[0]!;
    const pwaRow = rows[1]!;
    assert.equal(byPart(curRow, 'device-platform')!.textContent, 'macOS Browser');
    assert.equal(byPart(curRow, 'device-last-seen')!.children[0]!.textContent, formatRelativeTime(baseNow - 120_000, { style: 'short', now: baseNow }));
    assert.equal(byPart(pwaRow, 'device-platform')!.textContent, 'iOS PWA');
    assert.equal(byPart(pwaRow, 'device-tailscale-login')!.hidden, false);
    assert.equal(byPart(pwaRow, 'device-tailscale-login')!.textContent, 'alice@example.com');
    assert.equal(byPart(pwaRow, 'device-last-seen')!.children[0]!.textContent, MISSING_VALUE);

    // Symmetric device detail disclosure (aria-expanded + hidden panel + preserveDom across refresh).
    const curDetToggle = byAction(curRow, 'toggle-device-detail')!;
    const curDetPanel = findAll(curRow, (el) => el.classList.contains('imp-wb-device-detail'))[0]!;
    assert.ok(curDetToggle, 'device row must expose toggle-device-detail disclosure button');
    assert.equal(curDetToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(curDetPanel.hidden, true);
    curDetToggle.dispatchEvent({ type: 'imp-action', detail: { id: 'toggle-device-detail' } });
    assert.equal(curDetToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(curDetPanel.hidden, false);
    assert.equal(byPart(curRow, 'device-id')!.textContent, 'dev_cur');
    assert.equal(byPart(curRow, 'device-principal')!.textContent, 'human:owner');
    // Silent refresh preserves open disclosure state and DOM identity.
    await mounted.refreshDevices({ silent: true });
    await flush();
    assert.equal(byPart(sec, 'devices-list')!.children[0], curRow);
    assert.equal(curDetToggle.getAttribute('aria-expanded'), 'true');
    assert.equal(curDetPanel.hidden, false);
    // Second toggle closes symmetrically.
    curDetToggle.dispatchEvent({ type: 'imp-action', detail: { id: 'toggle-device-detail' } });
    assert.equal(curDetToggle.getAttribute('aria-expanded'), 'false');
    assert.equal(curDetPanel.hidden, true);

    // Revoke rollback on error: confirms via <imp-confirm-gate>, fails on server -> rolls back row to active.
    const gate = findAll(root, (el) => el.id === 'workbench-settings-confirm')[0]!;
    byAction(pwaRow, 'revoke-device')!.click();
    assert.equal(gate.open, true);
    gate.open = false;
    gate.dispatchEvent({ type: 'imp-close', detail: { confirmed: true } });
    await flush();
    assert.equal(pwaRow.dataset['revoked'], 'false', 'failed revoke must roll back optimistic revoked state');
    assert.equal(byAction(pwaRow, 'revoke-device')!.hidden, false);

    // Revoke succeeds on retry.
    revokeShouldFail = false;
    byAction(pwaRow, 'revoke-device')!.click();
    gate.open = false;
    gate.dispatchEvent({ type: 'imp-close', detail: { confirmed: true } });
    await flush();
    assert.equal(pwaRow.dataset['revoked'], 'true');

    // Offline disables revoke and marks E_OFFLINE_ONE_WAY.
    syncPhase.value = 'offline';
    await flush();
    assert.equal(byAction(curRow, 'revoke-device')!.disabled, true);
    assert.equal(byAction(curRow, 'revoke-device')!.dataset['offlineCode'], 'E_OFFLINE_ONE_WAY');

    ac.abort();
  });

  it('3. task-7500: aligns pairing URI sanitizers 1:1 with clients/mobile/src/pairing.ts and decodes SVG QR paths across short/medium/200+ URLs', () => {
    const validWeb = [
      {
        uri: 'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn',
        server: 'https://studio.tail1234.ts.net',
      },
      {
        uri: 'https://studio.tail1234.ts.net/stores/default/pair#code=K7M4P9Q2abcdefghijklmn',
        server: 'https://studio.tail1234.ts.net/stores/default',
      },
      {
        uri: 'https://studio.tail1234.ts.net/imp/pair#store=%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmn&v=1&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
        server: 'https://studio.tail1234.ts.net/imp/stores/default',
      },
      {
        uri: 'https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/pair#v=1&store=%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
        server: 'https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/stores/default',
      },
    ];
    for (const { uri, server } of validWeb) {
      assert.equal(settings.sanitizeWebPairUrl(uri), uri);
      assert.equal(settings.extractPairingServerUrl(uri), server);
      assert.equal(settings.extractPairingServerUrl(uri)!.includes('K7M4P9Q2'), false);
    }
    for (const bad of [
      'https://studio.tail1234.ts.net/pair?#code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn&evil=1',
      'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn&code=dup',
      'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn#extra',
      'https://studio.tail1234.ts.net/pair#v=2&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#store=http%3A%2F%2Fevil.example&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#store=javascript%3Aalert(1)&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#store=%2Fetc%2Fpasswd&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net\\pair#code=K7M4P9Q2abcdefghijklmn',
    ]) {
      assert.equal(settings.sanitizeWebPairUrl(bad), null, `must reject web pair URL: ${bad}`);
    }

    const validNative = [
      {
        uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net%2Fimp&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
        server: 'https://box.example.ts.net/imp',
      },
      {
        uri: 'impromptu://pair#v=1&store=https%3A%2F%2Fstore.tail1234.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
        server: 'https://store.tail1234.ts.net',
      },
      {
        uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fworkstation-alpha-01.tailnet-example-9876.ts.net%3A8443%2Fworkspace%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
        server: 'https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/stores/default',
      },
    ];
    for (const { uri, server } of validNative) {
      assert.equal(settings.sanitizePairUri(uri), uri);
      assert.equal(settings.extractPairingServerUrl(uri), server);
    }
    for (const bad of [
      'impromptu://pair?v=1&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn#frag',
      'impromptu://pair#store=https%3A%2F%2Fbox.ts.net&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair#store=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn&v=2',
      'impromptu://pair#store=https%3A%2F%2Fbox.ts.net?x=1&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=2&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&v=1&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&url=javascript%3Aalert(1)&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&url=https%3A%2F%2Fu%3Ap%40box.ts.net&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=',
    ]) {
      assert.equal(settings.sanitizePairUri(bad), null, `must reject native pair URI: ${bad}`);
    }

    // New discoverability search queries and section/hash aliases.
    for (const q of ['connect mobile', 'state server', 'store url', 'ios', 'android', 'scan']) {
      assert.equal(settings.matchesPairedDevicesFilter(q, false, '', []), true, `query "${q}" must match`);
    }
    for (const sec of ['connect-mobile', 'connect_mobile', 'pair', 'pair-device', 'qr']) {
      assert.equal(settings.matchesPairedDevicesFilter('', false, sec, []), true, `section "${sec}" must match`);
    }

    // Independent SVG path rasterizer + 4-module quiet zone + finder + ISO/IEC 18004 BCH & RS-syndrome decoder.
    const ecPerBlock = [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28];
    const numBlocksTbl = [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10];
    const totalCwTbl = [26, 44, 70, 100, 134, 172, 196, 242, 292, 346, 404, 466, 532, 581, 655, 733];
    const exp = new Uint8Array(512);
    const log = new Uint8Array(256);
    for (let i = 0, x = 1; i < 255; i++) {
      exp[i] = x;
      exp[i + 255] = x;
      log[x] = i;
      x = (x << 1) ^ (x & 0x80 ? 0x11d : 0);
    }
    const gfMul = (a: number, b: number): number => (a === 0 || b === 0 ? 0 : exp[log[a]! + log[b]!]!);
    const polyMod = (val: number, gen: number, deg: number): number => {
      let r = val;
      for (let b = 30; b >= deg; b--) if ((r >>> b) & 1) r ^= gen << (b - deg);
      return r;
    };
    const decodeSvgQr = (d: string, dim: number, quiet = 4): string => {
      const grid = new Uint8Array(dim * dim);
      const re = /M(\d+) (\d+)h(\d+)v1h-(\d+)z/g;
      let consumed = 0;
      for (const m of d.matchAll(re)) {
        assert.equal(m.index, consumed, 'unexpected SVG path token');
        consumed += m[0].length;
        const x = Number(m[1]);
        const y = Number(m[2]);
        const w = Number(m[3]);
        assert.equal(w, Number(m[4]));
        assert.ok(x >= quiet && y >= quiet && x + w <= dim - quiet && y < dim - quiet, 'quiet zone violated');
        for (let k = 0; k < w; k++) grid[y * dim + x + k] = 1;
      }
      assert.equal(consumed, d.length, 'trailing SVG path tokens');
      const n = dim - quiet * 2;
      const v = (n - 17) / 4;
      assert.ok(Number.isInteger(v) && v >= 1 && v <= 16);
      const get = (x: number, y: number): number => grid[(y + quiet) * dim + (x + quiet)]!;
      // Verify 3 finders + separators and mark function modules.
      const isFunc = new Uint8Array(n * n);
      const mark = (x: number, y: number): void => { if (x >= 0 && y >= 0 && x < n && y < n) isFunc[y * n + x] = 1; };
      for (const [cx, cy] of [[3, 3], [n - 4, 3], [3, n - 4]] as const) {
        for (let dy = -4; dy <= 4; dy++) {
          for (let dx = -4; dx <= 4; dx++) {
            const x = cx + dx;
            const y = cy + dy;
            if (x < 0 || y < 0 || x >= n || y >= n) continue;
            const dist = Math.max(Math.abs(dx), Math.abs(dy));
            assert.equal(get(x, y), dist !== 2 && dist !== 4 ? 1 : 0, `finder (${x},${y})`);
            mark(x, y);
          }
        }
      }
      for (let i = 0; i < n; i++) { mark(i, 6); mark(6, i); }
      if (v >= 2) {
        const cnt = Math.floor(v / 7) + 2;
        const step = Math.ceil((n - 13) / (2 * cnt - 2)) * 2;
        const pos = [6];
        for (let i = 0, p = n - 7; i < cnt - 1; i++, p -= step) pos.splice(1, 0, p);
        for (let i = 0; i < pos.length; i++) {
          for (let j = 0; j < pos.length; j++) {
            if ((i === 0 && j === 0) || (i === 0 && j === pos.length - 1) || (i === pos.length - 1 && j === 0)) continue;
            for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) mark(pos[i]! + dx, pos[j]! + dy);
          }
        }
      }
      for (let i = 0; i < 9; i++) { mark(8, i); mark(i, 8); }
      for (let i = 0; i < 8; i++) { mark(n - 1 - i, 8); mark(8, n - 1 - i); }
      assert.equal(get(8, 4 * v + 9), 1);
      if (v >= 7) {
        let vi1 = 0;
        let vi2 = 0;
        for (let i = 0; i < 18; i++) {
          const a = n - 11 + (i % 3);
          const b = Math.floor(i / 3);
          vi1 |= get(a, b) << i;
          vi2 |= get(b, a) << i;
          mark(a, b);
          mark(b, a);
        }
        assert.equal(vi1, vi2);
        assert.equal(polyMod(vi1, 0x1f25, 12), 0);
        assert.equal(vi1 >>> 12, v);
      }
      let fmt = 0;
      for (let i = 0; i <= 5; i++) fmt |= get(8, i) << i;
      fmt |= (get(8, 7) << 6) | (get(8, 8) << 7) | (get(7, 8) << 8);
      for (let i = 9; i < 15; i++) fmt |= get(14 - i, 8) << i;
      const unmasked = fmt ^ 0x5412;
      assert.equal(polyMod(unmasked, 0x537, 10), 0);
      assert.equal(unmasked >>> 13, 0);
      const mask = (unmasked >>> 10) & 7;
      const maskBit = (x: number, y: number): number => {
        switch (mask) {
          case 0: return (x + y) % 2 === 0 ? 1 : 0;
          case 1: return y % 2 === 0 ? 1 : 0;
          case 2: return x % 3 === 0 ? 1 : 0;
          case 3: return (x + y) % 3 === 0 ? 1 : 0;
          case 4: return (Math.floor(x / 3) + Math.floor(y / 2)) % 2 === 0 ? 1 : 0;
          case 5: return ((x * y) % 2) + ((x * y) % 3) === 0 ? 1 : 0;
          case 6: return (((x * y) % 2) + ((x * y) % 3)) % 2 === 0 ? 1 : 0;
          default: return (((x + y) % 2) + ((x * y) % 3)) % 2 === 0 ? 1 : 0;
        }
      };
      const totalCw = totalCwTbl[v - 1]!;
      const cws = new Uint8Array(totalCw);
      let bi = 0;
      for (let right = n - 1; right >= 1; right -= 2) {
        if (right === 6) right = 5;
        const up = ((right + 1) & 2) === 0;
        for (let vert = 0; vert < n; vert++) {
          const y = up ? n - 1 - vert : vert;
          for (let j = 0; j < 2; j++) {
            const x = right - j;
            if (isFunc[y * n + x]) continue;
            const bit = get(x, y) ^ maskBit(x, y);
            if (bi < totalCw * 8) cws[bi >>> 3] = cws[bi >>> 3]! | (bit << (7 - (bi & 7)));
            bi++;
          }
        }
      }
      const ecLen = ecPerBlock[v - 1]!;
      const nb = numBlocksTbl[v - 1]!;
      const dataCw = totalCw - ecLen * nb;
      const shortLen = Math.floor(dataCw / nb);
      const numShort = nb - (dataCw % nb);
      const blocks: number[][] = Array.from({ length: nb }, () => []);
      let p = 0;
      for (let i = 0; i <= shortLen; i++) {
        for (let b = 0; b < nb; b++) if (i < shortLen + (b >= numShort ? 1 : 0)) blocks[b]!.push(cws[p++]!);
      }
      const data: number[] = blocks.flat();
      for (let i = 0; i < ecLen; i++) for (let b = 0; b < nb; b++) blocks[b]!.push(cws[p++]!);
      for (const blk of blocks) {
        for (let i = 0; i < ecLen; i++) {
          let syn = 0;
          for (const c of blk) syn = gfMul(syn, exp[i]!) ^ c;
          assert.equal(syn, 0, `RS syndrome S_${i} != 0`);
        }
      }
      let off = 0;
      const readBits = (len: number): number => {
        let out = 0;
        for (let i = 0; i < len; i++, off++) out = (out << 1) | ((data[off >>> 3]! >>> (7 - (off & 7))) & 1);
        return out;
      };
      assert.equal(readBits(4), 0b0100);
      const count = readBits(v <= 9 ? 8 : 16);
      const bytes = new Uint8Array(count);
      for (let i = 0; i < count; i++) bytes[i] = readBits(8);
      return new TextDecoder().decode(bytes);
    };

    const payloads = ['https://a.ts.net', validNative[0]!.uri, validNative[2]!.uri, validWeb[3]!.uri];
    assert.ok(validNative[2]!.uri.length > 200 && validWeb[3]!.uri.length > 200);
    for (const payload of payloads) {
      const qr = settings.encodeQrMatrix(payload)!;
      assert.ok(qr);
      const d = settings.qrMatrixToSvgPath(qr, 4);
      assert.equal(decodeSvgQr(d, qr.size + 8, 4), payload);
    }
  });

  it('4. task-7500: routes boundClient getRemoteAccess via Direct-Store and renders URL-only fallback + targeted setup hint', async () => {
    const flush = async (): Promise<void> => {
      for (let i = 0; i < 3; i++) await new Promise((r) => setTimeout(r, 0));
    };
    const mkSnap = (publicUrl?: string): import('../index.ts').SettingsSnapshot => ({
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
      sections: [{
        id: 'ui', category: 'general', title: 'UI', order: 1,
        fields: [
          {
            path: 'ui.device_auth', key: 'device_auth', title: 'Device Auth', description: 'Per-device auth',
            owner: { kind: 'core', id: 'ui' }, control: 'boolean', schema: { type: 'boolean' },
            defaultValue: false, effectiveValue: false, source: 'default', locked: false, modified: false,
            reload: 'restart', pendingRestart: false, door: 'one-way',
          },
          ...(publicUrl ? [{
            path: 'store.http.public_url', key: 'public_url', title: 'Store Public URL', description: 'Public URL',
            owner: { kind: 'core' as const, id: 'store' }, control: 'text' as const, schema: { type: 'string' },
            defaultValue: '', effectiveValue: publicUrl, source: 'user' as const, locked: false, modified: true,
            reload: 'restart' as const, pendingRestart: false, door: 'two-way' as const,
          }] : []),
        ],
      }],
    });

    // (a) boundClient fallback (no api.getRemoteAccess, mirroring shell.ts) routes through Direct-Store.
    {
      const seen: string[] = [];
      const client = createImpClient({
        baseUrl: '',
        fetch: async (input) => {
          const url = String(input);
          seen.push(url);
          if (url === '/stores/default/api/auth/remote-access') {
            return new Response(JSON.stringify({
              ok: true, state: 'active', https_url: 'https://box.tail99.ts.net',
              device_auth: true, trusted_proxies_configured: true,
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
        },
      });
      const cfg = { stores: [{ id: 'default', url: '/stores/default' }] };
      await directStore.resolveDirectStoreBinding(client, { config: cfg, basePath: '' });
      (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = cfg;
      const ac = new AbortController();
      try {
        const doc = new FakeDoc('#connect-mobile');
        const root = doc.createElement('div');
        doc.body.append(root);
        const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap());
        const getHello = async () => ({ capabilities: ['auth.device_tokens'] });
        settings.bindDeviceAuthClient(getHello, client);
        settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
          api: {
            getHello,
            listDevices: async () => [],
            getSettings: async () => snap.peek()!,
            getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
            patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
            requestRestart: async () => false,
          },
          versions: false,
          cloud: false,
          pluginSetup: false,
          snapshot: snap,
          query: signal(''),
          modifiedOnly: signal(false),
          section: signal(''),
          setQuery: () => {},
          setModifiedOnly: () => {},
          onSnapshotCommitted: () => {},
          signal: ac.signal,
        });
        await flush();
        assert.ok(seen.includes('/stores/default/api/auth/remote-access'), `expected direct-store hit, got ${JSON.stringify(seen)}`);
        assert.equal(seen.includes('/api/auth/remote-access'), false, 'must not hit static-host /api/auth/remote-access');
        const sec = byPart(root, 'paired-devices')!;
        assert.equal(byPart(sec, 'remote-access-url')!.textContent, 'https://box.tail99.ts.net');
      } finally {
        ac.abort();
        delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
      }
    }

    // (b) External auth / HTTPS origin with device_auth disabled surfaces URL-only Show QR without calling listDevices.
    {
      const doc = new FakeDoc('#qr', 'https://app.example.com');
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap('https://store.tail99.ts.net'));
      let listCalls = 0;
      const mounted = settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getHello: async () => ({ auth_modes: ['tailscale'], capabilities: ['store.http_v1'] }),
          listDevices: async () => { listCalls++; return []; },
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal(''),
        setQuery: () => {},
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();
      const sec = byPart(root, 'paired-devices')!;
      assert.equal(sec.hidden, false);
      assert.equal(listCalls, 0);
      assert.equal(byPart(sec, 'devices-state')!.title, 'Connect via server URL');
      assert.match(String(byPart(sec, 'devices-state')!.description ?? ''), /install the PWA/);
      assert.doesNotMatch(String(byPart(sec, 'devices-state')!.description ?? ''), /iOS\/Android/);
      assert.equal(byAction(sec, 'show-server-qr')!.hidden, false);
      assert.equal(byAction(sec, 'copy-server-url')!.hidden, false);
      byAction(sec, 'show-server-qr')!.click();
      const dlg = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
      assert.ok(dlg && dlg.open);
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'url-only');
      assert.equal(byPart(dlg, 'pair-uri')!.textContent, 'https://store.tail99.ts.net');
      assert.equal(byPart(dlg, 'pair-secret')!.getAttribute('data-imp-secret'), null);
      assert.ok((findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!.getAttribute('d') ?? '').length > 50);
      // Background reprobe keeps the secret-free URL-only dialog open.
      await mounted.refreshDevices({ reprobe: true });
      await flush();
      assert.equal(dlg.open, true);
      assert.equal(listCalls, 0);
      byAction(dlg, 'pair-done')!.click();
      assert.equal(doc.activeElement, byAction(sec, 'show-server-qr'));
      ac.abort();
    }

    // (c) Loopback with device_auth disabled stays hidden until explicitly searched for pairing/QR.
    {
      const doc = new FakeDoc('', 'http://127.0.0.1:7700');
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap());
      const q = signal('');
      settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getHello: async () => ({ auth_modes: ['bearer_token'], capabilities: ['store.http_v1'] }),
          listDevices: async () => [],
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        query: q,
        modifiedOnly: signal(false),
        section: signal(''),
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();
      const sec = byPart(root, 'paired-devices')!;
      assert.equal(sec.hidden, true);
      q.value = 'a';
      await flush();
      assert.equal(sec.hidden, true, 'single-char query must not pop up disabled pairing section');
      q.value = 'connect mobile';
      await flush();
      assert.equal(sec.hidden, false);
      if (byAction(sec, 'toggle-disclosure')!.getAttribute('aria-expanded') === 'false') {
        byAction(sec, 'toggle-disclosure')!.click();
      }
      assert.equal(byPart(sec, 'devices-state')!.title, 'Device pairing is off');
      assert.match(String(byPart(sec, 'devices-state')!.description ?? ''), /PWA on Android/);
      assert.doesNotMatch(String(byPart(sec, 'devices-state')!.description ?? ''), /iOS\/Android/);
      assert.equal(byAction(sec, 'show-server-qr')!.hidden, true);
      ac.abort();
    }
  });

  it('5. task-7607: 1-click Pairing Mode, full URL+code QR payload, Regenerate, Read-only re-mint, loopback callout, 429 recovery, silent 404 suppression & proxied URL rewrite', async (t) => {
    const assertWebPairUrlAndCode = (raw: string | null, wantServer: string, wantCode: string): void => {
      assert.ok(raw, 'expected non-null web_pair_url');
      assert.equal(settings.sanitizeWebPairUrl(raw), raw);
      assert.equal(settings.extractPairingServerUrl(raw), wantServer);
      const u = new URL(raw);
      assert.equal(u.search, '', 'pairing code must never be in query string');
      assert.equal(new URLSearchParams(u.hash.slice(1)).get('code'), wantCode);
    };
    const expectedQrPath = (payload: string): string => {
      const m = settings.encodeQrMatrix(payload);
      assert.ok(m, `expected encodable QR payload: ${payload}`);
      return settings.qrMatrixToSvgPath(m, 4);
    };

    // (a) Discoverability: search terms & section aliases (including onboarding's 'remote' link).
    for (const q of ['pairing', 'pairing mode', 'device pairing', 'pair a device', 'enter pairing mode', 'qr code']) {
      assert.equal(settings.matchesPairedDevicesFilter(q, false, '', []), true, `query "${q}" must match`);
    }
    for (const alias of ['remote', 'pairing', 'pairing-mode', 'pairing_mode', 'device-pairing', 'device_pairing']) {
      assert.equal(settings.matchesPairedDevicesFilter('', false, alias, []), true, `alias "${alias}" must match`);
    }

    // (b) resolveProxiedPairingUrls: always carries BOTH reachable server URL and pairing code.
    const iid = 'inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2';
    const secret = 'K7M4P9Q2abcdefghijklmn';
    const ephemOffer = {
      code: 'K7M4-P9Q2',
      qr_code: secret,
      web_pair_url: `http://127.0.0.1:54321/stores/default/pair#code=${secret}`,
      qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:54321/stores/default')}&code=${secret}&iid=${iid}`,
      instance_id: iid,
    };
    const rewrittenLocal = settings.resolveProxiedPairingUrls(ephemOffer, {
      proxiedStorePath: '/stores/default',
      proxiedUseRoot: true,
      connectUrl: 'http://127.0.0.1:7700',
      browserOrigin: 'http://127.0.0.1:7700',
    });
    assert.equal(rewrittenLocal.webPairUrl, `http://127.0.0.1:7700/pair#code=${secret}`);
    assert.equal(
      rewrittenLocal.qrUri,
      `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:7700')}&code=${secret}&iid=${iid}`,
    );
    assertWebPairUrlAndCode(rewrittenLocal.webPairUrl, 'http://127.0.0.1:7700', secret);

    const rewrittenTs = settings.resolveProxiedPairingUrls(ephemOffer, {
      proxiedStorePath: '/stores/default',
      proxiedUseRoot: true,
      connectUrl: 'https://studio.tail1234.ts.net',
      browserOrigin: 'https://studio.tail1234.ts.net',
    });
    assert.equal(rewrittenTs.webPairUrl, `https://studio.tail1234.ts.net/pair#code=${secret}`);
    assertWebPairUrlAndCode(rewrittenTs.webPairUrl, 'https://studio.tail1234.ts.net', secret);

    // Non-root proxied store preserves /stores/work target in both web and native payloads.
    const rewrittenWork = settings.resolveProxiedPairingUrls(
      {
        code: 'K7M4-P9Q2',
        qr_code: secret,
        web_pair_url: `http://127.0.0.1:54321/stores/work/pair#code=${secret}`,
        qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:54321/stores/work')}&code=${secret}&iid=${iid}`,
        instance_id: iid,
      },
      {
        proxiedStorePath: '/stores/work',
        proxiedUseRoot: false,
        connectUrl: 'https://studio.tail1234.ts.net',
        browserOrigin: 'https://studio.tail1234.ts.net',
      },
    );
    assert.equal(rewrittenWork.webPairUrl, `https://studio.tail1234.ts.net/pair#code=${secret}&store=%2Fstores%2Fwork`);
    assertWebPairUrlAndCode(rewrittenWork.webPairUrl, 'https://studio.tail1234.ts.net/stores/work', secret);
    const rewrittenWorkPrefixed = settings.resolveProxiedPairingUrls(
      {
        code: 'K7M4-P9Q2',
        qr_code: secret,
        web_pair_url: `http://127.0.0.1:54321/stores/work/pair#code=${secret}`,
        qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:54321/stores/work')}&code=${secret}&iid=${iid}`,
        instance_id: iid,
      },
      {
        proxiedStorePath: '/stores/work',
        proxiedUseRoot: false,
        connectUrl: 'https://studio.tail1234.ts.net/stores/work',
        browserOrigin: 'https://studio.tail1234.ts.net',
      },
    );
    assert.equal(rewrittenWorkPrefixed.webPairUrl, `https://studio.tail1234.ts.net/stores/work/pair#code=${secret}`);
    assert.equal(
      rewrittenWorkPrefixed.qrUri,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://studio.tail1234.ts.net/stores/work')}&code=${secret}&iid=${iid}`,
    );

    // Root-mounted ephemeral loopback (supervised `imp state` on 127.0.0.1:52342, post-161648)
    // is rewritten to the UI endpoint and never leaks the internal store port.
    const rootEphemeralOffer = {
      code: 'K7M4-P9Q2',
      qr_code: secret,
      web_pair_url: `http://127.0.0.1:52342/pair#code=${secret}`,
      qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:52342')}&code=${secret}&iid=${iid}`,
      instance_id: iid,
    };
    const rewrittenRootLo = settings.resolveProxiedPairingUrls(rootEphemeralOffer, {
      proxiedStorePath: '/stores/primary',
      proxiedUseRoot: true,
      connectUrl: 'http://127.0.0.1:7700',
      browserOrigin: 'http://localhost:7700',
    });
    assert.equal(rewrittenRootLo.webPairUrl, `http://127.0.0.1:7700/pair#code=${secret}`);
    assert.equal(
      rewrittenRootLo.qrUri,
      `impromptu://pair?v=1&url=${encodeURIComponent('http://127.0.0.1:7700')}&code=${secret}&iid=${iid}`,
    );
    const rewrittenRootLan = settings.resolveProxiedPairingUrls(rootEphemeralOffer, {
      proxiedStorePath: '/stores/primary',
      proxiedUseRoot: true,
      connectUrl: 'http://192.168.1.42:7700',
      browserOrigin: 'http://192.168.1.42:7700',
    });
    assert.equal(rewrittenRootLan.webPairUrl, null, 'must never keep leaked 127.0.0.1:52342 web_pair_url on LAN');
    assert.equal(
      rewrittenRootLan.qrUri,
      `impromptu://pair?v=1&url=${encodeURIComponent('http://192.168.1.42:7700')}&code=${secret}&iid=${iid}`,
    );
    // Same-port loopback (127.0.0.1:7700 viewed from localhost:7700) stays verbatim.
    assert.equal(
      settings.resolveProxiedPairingUrls(
        { qr_code: secret, web_pair_url: `http://127.0.0.1:7700/pair#code=${secret}`, qr_uri: null, instance_id: iid },
        { proxiedStorePath: '/stores/primary', proxiedUseRoot: true, connectUrl: 'http://localhost:7700', browserOrigin: 'http://localhost:7700' },
      ).webPairUrl,
      `http://127.0.0.1:7700/pair#code=${secret}`,
    );

    // Same-origin loopback and non-loopback server URLs stay verbatim.
    const sameOriginUrl = `http://127.0.0.1:7700/stores/default/pair#code=${secret}`;
    assert.equal(
      settings.resolveProxiedPairingUrls(
        { qr_code: secret, web_pair_url: sameOriginUrl, qr_uri: null, instance_id: iid },
        { proxiedStorePath: '/stores/default', proxiedUseRoot: true, connectUrl: 'http://127.0.0.1:7700', browserOrigin: 'http://127.0.0.1:7700' },
      ).webPairUrl,
      sameOriginUrl,
    );
    const remoteUrl = `https://other.tail1234.ts.net/pair#code=${secret}`;
    assert.equal(
      settings.resolveProxiedPairingUrls(
        { qr_code: secret, web_pair_url: remoteUrl, qr_uri: null, instance_id: iid },
        { proxiedStorePath: '/stores/default', proxiedUseRoot: true, connectUrl: 'http://127.0.0.1:7700', browserOrigin: 'http://127.0.0.1:7700' },
      ).webPairUrl,
      remoteUrl,
    );

    // Omitted URLs with a valid code synthesize <connectUrl>/pair#code=<code> (never URL-only); unsafe URIs stay null.
    const synthesized = settings.resolveProxiedPairingUrls(
      { code: 'K7M4-P9Q2', qr_code: '', web_pair_url: null, qr_uri: null, instance_id: iid },
      { proxiedStorePath: null, proxiedUseRoot: true, connectUrl: 'https://studio.tail1234.ts.net', browserOrigin: 'https://studio.tail1234.ts.net' },
    );
    assert.equal(synthesized.webPairUrl, 'https://studio.tail1234.ts.net/pair#code=K7M4-P9Q2');
    assert.match(synthesized.qrUri!, /^impromptu:\/\/pair\?v=1&url=https%3A%2F%2Fstudio\.tail1234\.ts\.net&code=K7M4-P9Q2/);
    const rejected = settings.resolveProxiedPairingUrls(
      { code: 'K7M4-P9Q2', qr_code: secret, web_pair_url: 'javascript:alert(1)', qr_uri: 'https://evil.example/pair', instance_id: iid },
      { proxiedStorePath: null, proxiedUseRoot: true, connectUrl: 'https://studio.tail1234.ts.net', browserOrigin: 'https://studio.tail1234.ts.net' },
    );
    assert.deepEqual(rejected, { webPairUrl: null, qrUri: null });

    // (c) End-to-end Pairing Mode controller lifecycle.
    const baseNow = 1_760_000_000_000;
    t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: baseNow });
    const flush = async (): Promise<void> => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    };
    const doc = new FakeDoc('#pairing-mode', 'http://127.0.0.1:7700');
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const syncPhase = signal<'live' | 'reconnecting' | 'offline'>('live');
    const snap = signal<SettingsSnapshot | null>({
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
      sections: [],
    });

    let raCalls = 0;
    let mintSeq = 0;
    let offerMode: 'ephem' | 'https' | '429' | 'short-ttl' = 'ephem';
    const startReqs: PairStartRequest[] = [];
    const codes = ['K7M4-P9Q2', 'N3W8-R5T6', 'C2D4-F6G8', 'H9J2-M4N6', 'P3Q5-S7T9', 'V2W4-X6Y8'];
    const secrets = codes.map((c, i) => `${c.replace('-', '')}secretpad0000${i}`);
    const mounted = settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getHello: async () => ({
          instance_id: iid,
          capabilities: ['auth.device_tokens'],
          store_proxied_path: '/stores/default',
          store_proxied_root: true,
        }),
        getRemoteAccess: async () => {
          raCalls++;
          throw Object.assign(new Error('not found'), { status: 404 });
        },
        listDevices: async () => [],
        startPairing: async (req) => {
          startReqs.push(req);
          if (offerMode === '429') {
            throw Object.assign(new Error('too many active pairing codes'), { status: 429 });
          }
          const idx = mintSeq++;
          const code = codes[idx]!;
          const qrCode = secrets[idx]!;
          const base = offerMode === 'https' ? 'https://studio.tail1234.ts.net' : 'http://127.0.0.1:54321/stores/default';
          const ttl = offerMode === 'short-ttl' ? 2 : 300;
          return {
            pairing_id: `pair_${idx + 1}`,
            code,
            qr_code: qrCode,
            web_pair_url: `${base}/pair#code=${qrCode}`,
            qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent(base)}&code=${qrCode}&iid=${iid}`,
            instance_id: iid,
            principal: 'human:owner',
            scopes: [req.scope],
            label: req.label ?? null,
            expires_in: ttl,
            expires_at_ms: Date.now() + ttl * 1000,
          };
        },
        getSettings: async () => snap.peek()!,
        getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
        requestRestart: async () => false,
      },
      pluginSetup: false,
      snapshot: snap,
      query: signal(''),
      modifiedOnly: signal(false),
      section: signal(''),
      syncPhase,
      setQuery: () => {},
      setModifiedOnly: () => {},
      onSnapshotCommitted: () => {},
      signal: ac.signal,
    });
    await flush();

    const sec = byPart(root, 'paired-devices')!;
    assert.equal(sec.hidden, false);
    assert.equal(byAction(sec, 'toggle-disclosure')!.getAttribute('aria-expanded'), 'true');
    assert.match(byAction(sec, 'toggle-disclosure')!.textContent, /Device Pairing & Remote Access/);
    const emptyPairBtn = byAction(sec, 'pair-device-empty')!;
    assert.equal(emptyPairBtn.textContent, 'Pair a device');
    assert.equal(raCalls, 1);

    // 1-click Pair a device enters loading (no form flash) -> active QR with rewritten URL + code + loopback callout.
    emptyPairBtn.click();
    const dlg = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
    assert.equal(dlg.title, 'Pairing Mode');
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'starting');
    assert.equal(byPart(dlg, 'pair-loading')!.hidden, false);
    assert.equal(byPart(dlg, 'pair-form')!.hidden, true);
    await flush();

    const fullUrl1 = `http://127.0.0.1:7700/pair#code=${secrets[0]}`;
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'active');
    assert.equal(byPart(dlg, 'pair-loading')!.hidden, true);
    assert.equal(byPart(dlg, 'pair-code')!.textContent, codes[0]);
    assert.equal(byPart(dlg, 'pair-uri')!.textContent, fullUrl1);
    assert.equal(byPart(dlg, 'pair-server-url')!.textContent, 'http://127.0.0.1:7700');
    assert.equal(byPart(dlg, 'pair-countdown')!.textContent, 'Expires in 5:00');
    const qrD1 = findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!.getAttribute('d')!;
    assert.equal(qrD1, expectedQrPath(fullUrl1), 'SVG QR must encode full server URL + pairing code');
    assert.notEqual(qrD1, expectedQrPath('http://127.0.0.1:7700'), 'SVG QR must never be URL-only when a code exists');
    const lbCallout = byPart(dlg, 'pair-loopback-callout')!;
    assert.equal(lbCallout.hidden, false);
    assert.match(lbCallout.textContent, /imp up --tailscale/);
    assert.match(lbCallout.textContent, /LAN access.*:7700/);

    // Silent 3s pairing poll does NOT spam 404 /api/auth/remote-access; explicit refresh still probes.
    t.mock.timers.tick(settings.PAIR_POLL_INTERVAL_MS);
    await flush();
    assert.equal(raCalls, 1);
    await mounted.refreshDevices();
    await flush();
    assert.equal(raCalls, 2);

    // Toggle Native app QR, then Regenerate on HTTPS -> fresh code/SVG, preserves native mode, hides loopback callout.
    const nativeSw = byPart(dlg, 'pair-native-switch')!;
    nativeSw.checked = true;
    nativeSw.dispatchEvent({ type: 'imp-change', detail: { checked: true } });
    offerMode = 'https';
    byAction(dlg, 'pair-regenerate')!.click();
    await flush();
    const fullNative2 = `impromptu://pair?v=1&url=${encodeURIComponent('https://studio.tail1234.ts.net')}&code=${secrets[1]}&iid=${iid}`;
    assert.equal(byPart(dlg, 'pair-code')!.textContent, codes[1]);
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairQrMode'], 'native');
    assert.equal(byPart(dlg, 'pair-uri')!.textContent, fullNative2);
    assert.equal(lbCallout.hidden, true);
    const qrD2 = findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!.getAttribute('d')!;
    assert.notEqual(qrD2, qrD1);
    assert.equal(qrD2, expectedQrPath(fullNative2));

    // Read-only toggle re-mints with scope=read_only; offline blocks re-mint and reverts switch.
    const roSw = byPart(dlg, 'pair-readonly-switch')!;
    assert.equal(roSw.checked, false);
    roSw.checked = true;
    roSw.dispatchEvent({ type: 'imp-change', detail: { checked: true } });
    await flush();
    assert.equal(startReqs[2]!.scope, 'read_only');
    assert.equal(byPart(dlg, 'pair-offer-scope')!.textContent, 'read_only');
    assert.equal(byPart(dlg, 'pair-code')!.textContent, codes[2]);
    assert.equal(roSw.checked, true);

    syncPhase.value = 'offline';
    await flush();
    assert.equal(roSw.disabled, true);
    assert.equal(byAction(dlg, 'pair-regenerate')!.disabled, true);
    roSw.checked = false;
    roSw.dispatchEvent({ type: 'imp-change', detail: { checked: false } });
    assert.equal(roSw.checked, true);
    assert.equal(startReqs.length, 3);
    syncPhase.value = 'live';
    await flush();

    // 429 during Regenerate wipes old secret and restores visible form + warning callout (no blank dialog).
    offerMode = '429';
    byAction(dlg, 'pair-regenerate')!.click();
    await flush();
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'form');
    assert.equal(byPart(dlg, 'pair-form')!.hidden, false);
    assert.equal(byPart(dlg, 'pair-loading')!.hidden, true);
    assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
    assert.equal(byPart(dlg, 'pair-qr')!.children.length, 0);
    assert.equal(byPart(dlg, 'pair-status')!.title, 'Too many active pairing codes');

    // Short TTL expires -> "Expired — Generate new QR" -> 1-click pair-new mints fresh QR.
    offerMode = 'short-ttl';
    byAction(dlg, 'pair-generate')!.click();
    await flush();
    assert.equal(byPart(dlg, 'pair-code')!.textContent, codes[3]);
    t.mock.timers.tick(2000);
    await flush();
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'expired');
    assert.equal(byPart(dlg, 'pair-status')!.title, 'Expired \u2014 Generate new QR');
    assert.equal(byAction(dlg, 'pair-new')!.textContent, 'Generate new QR');
    offerMode = 'https';
    byAction(dlg, 'pair-new')!.click();
    await flush();
    assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'active');
    assert.equal(byPart(dlg, 'pair-code')!.textContent, codes[4]);
    assert.equal(byPart(dlg, 'pair-uri')!.textContent, `https://studio.tail1234.ts.net/pair#code=${secrets[4]}`);

    ac.abort();
  });
});
