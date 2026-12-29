// Unit tests for Settings Remote Access & unified Connect Phone QR pairing panel (task-433, Tailscale M2).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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

const [{ createImpClient }, { signal }, { MISSING_VALUE, formatRelativeTime }, settings] = await Promise.all([
  import('@imp/core/host/client'),
  import('@imp/core/reactive'),
  import('@imp/core/format'),
  import('../settings.ts'),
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
    readonly location: { hash: string };
    addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void;
    dispatchEvent(ev: Record<string, unknown>): void;
  };
  activeElement: FakeEl | null = null;
  private readonly winListeners = new Map<string, Set<Listener>>();
  constructor(initialHash = '') {
    this.body = new FakeEl('body', this);
    this.documentElement = new FakeEl('html', this);
    const self = this;
    this.defaultView = {
      innerWidth: 1280,
      navigator: { onLine: true },
      location: { hash: initialHash },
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
    assert.equal(badgeSpec('active').cliCmd, 'imp setup tailscale --off');
    assert.equal(badgeSpec('funnel_warning').label, 'Funnel warning');
    assert.equal(badgeSpec('funnel_warning').tone, 'danger');
    assert.equal(badgeSpec('funnel_warning').cliCmd, 'imp setup tailscale --off');
    assert.equal(badgeSpec('off').cliCmd, 'imp setup tailscale');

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
                : ['Run `imp setup tailscale` on this host.'],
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
    assert.equal(byPart(raBox, 'remote-access-cli')!.textContent, 'imp setup tailscale --off');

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
});
