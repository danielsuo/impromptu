// Unit, Rust-parity, provider-lifecycle, CAS-commit, and hygiene tests for
// `packages/permissions/ui` (`[slots.ui]`, `permissions@1`).

import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const PERM_UI_ROOT = resolve(HERE, '..');
const PERM_ROOT = resolve(PERM_UI_ROOT, '..');
const REPO_ROOT = resolve(PERM_ROOT, '../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', `${sub}.ts`)).href, context);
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

if (typeof globalThis.HTMLElement === 'undefined') {
  Object.assign(globalThis, { HTMLElement: class {} });
}

const perm = await import('../index.ts');
const dc = await import('../../../../clients/web/components/decision_commit.ts');

const NOW = 1_798_680_000_000;

class FakeEl extends EventTarget {
  tagName: string;
  ownerDocument: FakeDoc;
  className = '';
  dataset: Record<string, string> = {};
  attrs = new Map<string, string>();
  children: FakeEl[] = [];
  parentElement: FakeEl | null = null;
  hidden = false;
  disabled = false;
  loading = false;
  type = '';
  title = '';
  size = '';
  variant = '';
  value = '';
  options: unknown[] = [];
  private _text = '';

  constructor(tag: string, doc: FakeDoc) {
    super();
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }

  get textContent(): string {
    return this._text;
  }

  set textContent(v: string) {
    this._text = v;
  }

  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
  }

  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null;
  }

  appendChild(child: FakeEl): FakeEl {
    child.remove();
    child.parentElement = this;
    this.children.push(child);
    return child;
  }

  append(...nodes: Array<FakeEl | string>): void {
    for (const n of nodes) {
      if (typeof n === 'string') this._text += n;
      else this.appendChild(n);
    }
  }

  replaceChildren(...nodes: Array<FakeEl | string>): void {
    for (const c of this.children) c.parentElement = null;
    this.children = [];
    this._text = '';
    for (const n of nodes) {
      if (typeof n === 'string') this._text += n;
      else {
        this.appendChild(n);
        this._text += n.textContent;
      }
    }
  }

  remove(): void {
    if (!this.parentElement) return;
    const i = this.parentElement.children.indexOf(this);
    if (i >= 0) this.parentElement.children.splice(i, 1);
    this.parentElement = null;
  }
}

class FakeDoc extends EventTarget {
  createElement(tag: string): FakeEl {
    return new FakeEl(tag, this);
  }
}

describe('packages/permissions/ui', () => {
  it('keeps KNOWN_SHELL_TOOL_NAMES and policy constants in exact parity with packages/permissions/src/policy.rs', () => {
    const rs = readFileSync(resolve(PERM_ROOT, 'src/policy.rs'), 'utf8');
    const constMatch = /pub const KNOWN_SHELL_TOOL_NAMES:\s*&\[&str\]\s*=\s*&\[([\s\S]*?)\];/.exec(rs);
    assert.ok(constMatch, 'expected KNOWN_SHELL_TOOL_NAMES in packages/permissions/src/policy.rs');
    const rustNames = [...constMatch[1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
    assert.ok(rustNames.length >= 16, `expected >= 16 shell tool names, got ${rustNames.length}`);
    assert.deepEqual([...perm.KNOWN_SHELL_TOOL_NAMES], rustNames);
    for (const name of rustNames) {
      assert.equal(perm.isShellToolName(name), true);
      assert.equal(perm.isShellToolName(`  ${name.toUpperCase()}  `), true);
    }
    assert.equal(perm.isShellToolName('read_file'), false);
    assert.equal(perm.isShellToolName(null), false);

    // Confirm temporary PARITY_NAMES shim is gone from agent/src/permission_policy.rs.
    const agentShim = readFileSync(resolve(REPO_ROOT, 'agent/src/permission_policy.rs'), 'utf8');
    assert.equal(agentShim.includes('PARITY_NAMES'), false);

    // Confirm PERMISSIONS_UI_REQUEST_EVENT matches workbench shell listener.
    const shellTs = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/shell.ts'), 'utf8');
    assert.ok(shellTs.includes(`'${dc.PERMISSIONS_UI_REQUEST_EVENT}'`));
  });

  it('enforces manifest [ui] parity, logical CSS hygiene, and compact dist/*.js gzip budgets', () => {
    const rootToml = readFileSync(resolve(PERM_ROOT, 'plugin.toml'), 'utf8');
    const uiToml = readFileSync(resolve(PERM_UI_ROOT, 'plugin.toml'), 'utf8');
    const rootUi = rootToml.slice(rootToml.indexOf('\n[ui]\n'));
    const slotUi = uiToml.slice(uiToml.indexOf('\n[ui]\n'));
    assert.ok(rootUi.startsWith('\n[ui]\n'));
    assert.equal(slotUi, rootUi, 'ui/plugin.toml [ui] must stay identical to plugin.toml [ui]');
    assert.equal(perm.PERMISSIONS_SCOPE_BLOCK_KIND, 'permissions.scope');
    assert.equal(perm.PERMISSIONS_SETTINGS_BLOCK_KIND, 'permissions.settings');
    assert.ok(rootUi.includes('kind = "permissions.scope"'));
    assert.ok(rootUi.includes('kind = "permissions.settings"'));

    const css = readFileSync(resolve(PERM_UI_ROOT, 'permissions.css'), 'utf8');
    assert.match(css, /^@layer widgets\s*\{/m);
    assert.equal(css.includes('!important'), false);
    assert.equal(/\b(?:margin|padding|border)-(?:left|right|top|bottom)\b/.test(css), false);
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false);

    const distDir = join(PERM_UI_ROOT, 'dist');
    const files = readdirSync(distDir).filter((f) => f.endsWith('.js')).sort();
    assert.deepEqual(files, ['decision_card.js', 'index.js', 'policy.js', 'settings_panel.js']);
    for (const f of files) {
      const gz = gzipSync(readFileSync(join(distDir, f)), { level: 9 }).byteLength;
      assert.ok(gz <= 12_288, `${f} exceeded 12 KiB gz: ${gz}`);
    }
  });

  it('prepares CAS-guarded rule commits, evicts expired rules at the 256 cap, and fails closed on invalid inputs', () => {
    const built = perm.buildPermissionRule(
      { tool: 'bash', command: 'cargo test', rawCommand: 'cargo test', workspace: '/tmp/repo', channel: 'main', threadId: 'node:th-1', sessionId: 's-1' },
      { what: 'prefix', where: 'thread', when: 'session' },
      NOW,
      'op-new',
    );
    assert.equal(built.ok, true);
    const rule = built.ok ? built.rule! : null!;
    assert.deepEqual(rule.where, [{ kind: 'thread', value: 'th-1' }]);

    // Non-human principal rejected.
    const forb = perm.preparePermissionRuleCommit({ node: null, readData: {}, rule, principal: 'agent:peer', nowMs: NOW });
    assert.equal(forb.ok, false);
    if (!forb.ok) assert.equal(forb.status, 403);

    // Deleted/missing parsed node preserves raw tombstone version.
    const fresh = perm.preparePermissionRuleCommit({
      node: null,
      readData: { result: { Node: { id: perm.PERMISSION_RULES_NODE_ID, version: 7, deleted: true } } },
      rule,
      principal: 'human:alice',
      nowMs: NOW,
    });
    assert.equal(fresh.ok, true);
    if (fresh.ok) {
      assert.deepEqual(fresh.precondition, { NodeVersion: { id: perm.PERMISSION_RULES_NODE_ID, expected: 7 } });
    }

    // 256 rules with 1 expired -> evicts expired and succeeds; 256 active -> 400 E_LIMIT.
    const mkActive = (i: number) => ({
      id: `r-${i}`,
      effect: 'allow',
      what: [{ kind: 'tool', value: `t_${i}` }],
      where: [],
      when: { kind: 'always' },
      created_at_ms: NOW - 1000,
      created_by: 'human:alice',
    });
    const active255 = Array.from({ length: 255 }, (_, i) => mkActive(i));
    const expired = { ...mkActive(999), when: { kind: 'until', value: NOW - 1 } };
    const evicted = perm.preparePermissionRuleCommit({
      node: { version: 9, body: { schema_version: 1, rules: [...active255, expired] } },
      readData: {},
      rule,
      principal: 'human:alice',
      nowMs: NOW,
    });
    assert.equal(evicted.ok, true);
    if (evicted.ok) {
      const body = (evicted.op['PutNode'] as { body: { rules: Array<{ id: string }> } }).body;
      assert.equal(body.rules.length, 256);
      assert.equal(body.rules.some((r) => r.id === 'r-999'), false);
    }

    const full = perm.preparePermissionRuleCommit({
      node: { version: 9, body: { schema_version: 1, rules: [...active255, mkActive(255)] } },
      readData: {},
      rule,
      principal: 'human:alice',
      nowMs: NOW,
    });
    assert.equal(full.ok, false);
    if (!full.ok) {
      assert.equal(full.status, 400);
      assert.equal(full.code, 'E_LIMIT');
    }

    // Malformed / truncated node fails closed in both preparePermissionRuleCommit and parsePermissionRulesNode.
    const badPolicy = perm.preparePermissionRuleCommit({
      node: { version: 2, body: { schema_version: 1, default_policy: 'bogus', rules: [] } },
      readData: {},
      rule,
      principal: 'human:alice',
      nowMs: NOW,
    });
    assert.equal(badPolicy.ok, false);
    if (!badPolicy.ok) assert.equal(badPolicy.code, 'E_INVALID_POLICY');
    assert.throws(
      () => perm.parsePermissionRulesNode({ Node: { id: perm.PERMISSION_RULES_NODE_ID, version: 1, body: { schema_version: 1, rules: [] } } }, true),
      /truncated/,
    );
    assert.throws(
      () => perm.parsePermissionRulesNode({ Node: { id: perm.PERMISSION_RULES_NODE_ID, version: 1, body: { schema_version: 1, rules: [{ id: 'x', effect: 'nope' }] } } }),
      /malformed rule/,
    );
  });

  it('registers, observes, requests on demand, and cleanly disposes the Document-scoped provider', () => {
    const doc = new FakeDoc();
    let requests = 0;
    doc.addEventListener(dc.PERMISSIONS_UI_REQUEST_EVENT, () => { requests += 1; });
    const seen: boolean[] = [];
    const ac = new AbortController();
    dc.observePermissionsUiProvider(doc, (p) => seen.push(p !== null), ac.signal);

    assert.equal(dc.getPermissionsUiProvider(doc), null);
    dc.requestPermissionsUiProvider(doc);
    assert.equal(requests, 1);

    let unregPlugin = 0;
    const dispose = perm.registerWorkbenchPlugin({
      document: doc as unknown as Document,
      registerPlugin: (c) => {
        assert.equal(c.plugin, 'permissions');
        assert.deepEqual(c.chrome, []);
        return () => { unregPlugin += 1; };
      },
    });
    assert.ok(dc.getPermissionsUiProvider(doc));
    dc.requestPermissionsUiProvider(doc);
    assert.equal(requests, 1, 'must not re-request while provider is already registered');

    dispose();
    assert.equal(dc.getPermissionsUiProvider(doc), null);
    assert.equal(unregPlugin, 1);
    assert.deepEqual(seen, [true, false]);
    ac.abort();
  });

  it('toggles scope picker axes, morphs Allow -> Allow & save, and formats rule rows', () => {
    const doc = new FakeDoc();
    const ac = new AbortController();
    let changes = 0;
    const picker = perm.createPermissionScopePicker(doc as unknown as Document, ac.signal, () => { changes += 1; });
    const prompt = {
      tool: 'bash',
      command: 'cargo test',
      rawCommand: 'cargo test',
      workspace: '/tmp/work/impromptu',
      channel: 'main',
      threadId: 'th-1',
      sessionId: 's-1',
      kind: 'approval' as const,
      actions: [
        { key: 'a', label: 'Allow', pendingLabel: 'Allowing…', variant: 'primary' as const, actionAttr: 'allow-once', optionId: 'allow_once' },
        { key: 's', label: 'Allow for session', pendingLabel: 'Allowing…', variant: 'secondary' as const, actionAttr: 'allow-session', optionId: 'allow_session' },
        { key: 'd', label: 'Deny', pendingLabel: 'Denying…', variant: 'ghost' as const, actionAttr: 'deny', optionId: 'deny' },
      ],
    };
    const root = doc.createElement('div');
    const actionsEl = doc.createElement('div');
    const host = {
      root: root as unknown as HTMLElement,
      actionsEl: actionsEl as unknown as HTMLDivElement,
      picker,
      buttons: new Map(),
      actionsSig: '',
      prompt,
    };
    const submitted: Array<unknown> = [];
    const sync = () => perm.syncPermissionCardActions(
      doc as unknown as Document,
      ac.signal,
      host,
      null,
      false,
      (_p, a, _b, scope) => submitted.push([a.actionAttr, scope ?? null]),
    );
    sync();
    assert.equal(host.buttons.has('s'), false, 'allow-session hidden when scope picker is active');
    assert.equal(picker.toggle.textContent, 'once ▾');
    assert.equal(picker.panel.hidden, true);

    picker.toggle.dispatchEvent(new Event('click'));
    assert.equal(picker.panel.hidden, false);
    assert.equal(picker.toggle.getAttribute('aria-expanded'), 'true');
    const whatRow = (picker.panel as unknown as FakeEl).children[0]!;
    const whatSeg = whatRow.children[1]!;
    const twoWayBtn = whatSeg.children.find((b) => b.dataset['value'] === 'two_way')!;
    twoWayBtn.dispatchEvent(new Event('click'));
    sync();
    assert.equal(changes, 2);
    assert.equal(picker.willSave(), true);
    assert.equal(picker.toggle.textContent, 'two-way · impromptu · session ▴');
    assert.equal(host.buttons.get('a')!.textContent, 'Allow & save');

    host.buttons.get('a')!.dispatchEvent(new Event('imp-action'));
    assert.deepEqual(submitted, [['allow-once', { what: 'two_way', where: 'workspace', when: 'session' }]]);

    assert.equal(
      perm.formatPermissionRuleRow(
        { id: 'r', effect: 'deny', what: [{ kind: 'shell_prefix', value: 'rm' }], where: [], when: { kind: 'always' }, created_at_ms: NOW, created_by: 'human:owner' },
        NOW,
      ).summary,
      'deny rm * · everywhere · always',
    );
    ac.abort();
  });
});
