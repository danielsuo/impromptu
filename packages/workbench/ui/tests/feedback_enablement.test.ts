// Regression tests verifying Workbench feedback enablement matches the backend
// `[ui.feedback]` contract (`script || channel || plugins.feedback.enabled`)
// and keeps `#imp-wb-feedback-btn` mounted across view switches (task-191).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { Dispatcher } from '@imp/core/dispatch';
import type {
  BreadcrumbSegment,
  SettingFieldView,
  SettingsSectionView,
  SettingsSnapshot,
  TopbarViewAction,
} from '../index';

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

const [{ signal }, wb, settingsMod, feedbackMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('../index.ts'),
  import('../settings.ts'),
  import('../feedback.ts'),
]);

function makeField(path: string, key: string, effectiveValue: unknown, control: SettingFieldView['control'] = 'string'): SettingFieldView {
  return {
    path,
    key,
    owner: { id: 'core:ui', kind: 'core' },
    title: key,
    description: '',
    control,
    schema: control === 'boolean' ? { type: 'boolean' } : { type: ['string', 'null'] },
    defaultValue: control === 'boolean' ? true : null,
    effectiveValue,
    source: effectiveValue === null ? 'default' : 'user',
    modified: effectiveValue !== null,
    locked: false,
    reload: 'hot',
    pendingRestart: false,
    door: 'two-way',
  };
}

function makeFeedbackSnapshot(opts: {
  pluginEnabled?: boolean | 'omit';
  channel?: unknown;
  script?: unknown;
}): SettingsSnapshot {
  const sections: SettingsSectionView[] = [
    {
      id: 'ui.feedback',
      title: 'Feedback Delivery',
      description: '',
      category: 'appearance',
      order: 25,
      owner: { id: 'core:ui.feedback', kind: 'core' },
      fields: [
        makeField('ui.feedback.channel', 'channel', opts.channel === undefined ? null : opts.channel),
        makeField('ui.feedback.script', 'script', opts.script === undefined ? null : opts.script),
      ],
    },
  ];
  if (opts.pluginEnabled !== 'omit') {
    sections.push({
      id: 'plugins.feedback',
      title: 'Feedback',
      description: '',
      category: 'plugins',
      order: 50,
      owner: { id: 'plugin:feedback', kind: 'plugin', plugin: 'feedback' },
      enabledField: makeField('plugins.feedback.enabled', 'enabled', opts.pluginEnabled ?? true, 'boolean'),
      fields: [],
    });
  }
  return {
    file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'hash-1', overrideCount: 0 },
    pendingRestartKeys: [],
    allowRestart: false,
    sections,
    unmodeledSections: [],
  };
}

function runLiveEffects(snap: SettingsSnapshot, initialHydrate = true, changedPaths?: readonly string[]): boolean[] {
  const seen: boolean[] = [];
  settingsMod.applyLiveSnapshotEffects(snap, {
    initialHydrate,
    ...(changedPaths ? { changedPaths } : {}),
    applyShortcuts: () => {},
    setPendingRestart: () => {},
    setFeedbackEnabled: (on) => seen.push(on),
    setFeedbackIncludeScreenshot: () => {},
    setDraftLimit: () => {},
  });
  return seen;
}

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  children: FakeEl[] = [];
  parentNode: FakeEl | null = null;
  id = '';
  className = '';
  type = '';
  title = '';
  textContent = '';
  hidden = false;
  disabled = false;
  inert = false;
  tabIndex = 0;
  name = '';
  size = '';
  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  focus(): void {}
  prepend(...nodes: FakeEl[]): void {
    for (let i = nodes.length - 1; i >= 0; i--) {
      const n = nodes[i]!;
      n.remove();
      n.parentNode = this;
      this.children.unshift(n);
    }
  }
  append(...nodes: FakeEl[]): void {
    for (const n of nodes) {
      n.remove();
      n.parentNode = this;
      this.children.push(n);
    }
  }
  appendChild(n: FakeEl): FakeEl { this.append(n); return n; }
  insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
    n.remove();
    n.parentNode = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx < 0) this.children.push(n);
    else this.children.splice(idx, 0, n);
    return n;
  }
  replaceChildren(...nodes: FakeEl[]): void {
    for (const c of this.children) c.parentNode = null;
    this.children = [];
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    this.parentNode.children = this.parentNode.children.filter((c) => c !== this);
    this.parentNode = null;
  }
  addEventListener(): void {}
}

class FakeDoc {
  readonly documentElement = { dir: 'ltr' };
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
}

describe('workbench feedback enablement parity (task-191)', () => {
  it('enables feedback for channel-only, script-only, or active plugin and disables when unconfigured', () => {
    // Exact regression: plugins.feedback disabled, script removed, channel configured.
    const channelOnly = makeFeedbackSnapshot({ pluginEnabled: false, channel: 'imp::flywheel', script: null });
    assert.deepEqual(runLiveEffects(channelOnly), [true]);
    assert.equal(settingsMod.hasConfiguredFeedbackDestination(channelOnly), true);
    assert.equal(settingsMod.resolveFeedbackEnabled(channelOnly, { pluginEnabled: false, configEnabled: false }), true);

    const paddedChannel = makeFeedbackSnapshot({ pluginEnabled: false, channel: '  main  ', script: '   ' });
    assert.deepEqual(runLiveEffects(paddedChannel), [true]);
    assert.equal(settingsMod.hasConfiguredFeedbackDestination(paddedChannel), true);
    assert.equal(settingsMod.resolveFeedbackEnabled(paddedChannel, { pluginEnabled: false }), true);

    const scriptOnly = makeFeedbackSnapshot({ pluginEnabled: false, channel: null, script: '/usr/local/bin/hook' });
    assert.deepEqual(runLiveEffects(scriptOnly), [true]);
    assert.equal(settingsMod.hasConfiguredFeedbackDestination(scriptOnly), true);
    assert.equal(settingsMod.resolveFeedbackEnabled(scriptOnly, { pluginEnabled: false }), true);

    for (const empty of [null, '', '   ', '\t\n', 42, true, []]) {
      const off = makeFeedbackSnapshot({ pluginEnabled: false, channel: empty, script: empty });
      assert.deepEqual(runLiveEffects(off), [false], `expected disabled for ${JSON.stringify(empty)}`);
      assert.equal(settingsMod.hasConfiguredFeedbackDestination(off), false);
      assert.equal(settingsMod.resolveFeedbackEnabled(off, { pluginEnabled: false, cachedDestination: true }), false);
      assert.equal(settingsMod.resolveFeedbackEnabled(off, { pluginEnabled: true }), false);
    }

    const pluginOnly = makeFeedbackSnapshot({ pluginEnabled: true, channel: null, script: null });
    assert.deepEqual(runLiveEffects(pluginOnly), [true]);
    assert.equal(settingsMod.hasConfiguredFeedbackDestination(pluginOnly), false);
    assert.equal(settingsMod.resolveFeedbackEnabled(pluginOnly, { pluginEnabled: true }), true);
    assert.equal(settingsMod.resolveFeedbackEnabled(pluginOnly, { pluginEnabled: false }), false);

    // Omitted plugins.feedback.enabled field: standalone hook stays quiet when unconfigured,
    // while resolveFeedbackEnabled honors runtime plugin state and ignores stale cached hints.
    const omittedOff = makeFeedbackSnapshot({ pluginEnabled: 'omit', channel: null, script: null });
    assert.deepEqual(runLiveEffects(omittedOff), []);
    assert.equal(settingsMod.resolveFeedbackEnabled(omittedOff, { pluginEnabled: false, cachedDestination: true }), false);
    assert.equal(settingsMod.resolveFeedbackEnabled(omittedOff, { pluginEnabled: true }), true);

    const omittedChannel = makeFeedbackSnapshot({ pluginEnabled: 'omit', channel: 'imp::flywheel', script: null });
    assert.deepEqual(runLiveEffects(omittedChannel), [true]);
    assert.equal(settingsMod.resolveFeedbackEnabled(omittedChannel, { pluginEnabled: false }), true);

    // Pre-hydration (snapshot === null) uses cached destination hint or runtime plugin state.
    assert.equal(settingsMod.resolveFeedbackEnabled(null, { pluginEnabled: false, cachedDestination: true }), true);
    assert.equal(settingsMod.resolveFeedbackEnabled(null, { pluginEnabled: false, cachedDestination: false }), false);
    assert.equal(settingsMod.resolveFeedbackEnabled(null, { pluginEnabled: true, cachedDestination: false }), true);

    // Shell must reuse the shared settings helper instead of duplicating a script-only lookup.
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.equal(shellSrc.includes("findSettingField(snap, 'ui.feedback.script')"), false);
    assert.equal(shellSrc.includes('hasConfiguredFeedbackDestination'), true);
    assert.equal(shellSrc.includes('resolveFeedbackEnabled'), true);
  });

  it('keeps #imp-wb-feedback-btn mounted across view switches for channel-only config and detaches on clear', () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const view = signal('chat');
    const breadcrumbs = signal<readonly BreadcrumbSegment[]>([]);
    const viewActions = signal<readonly TopbarViewAction[]>([]);
    let pluginEnabled = false;
    let cachedDestination = false;
    let currentSnap: SettingsSnapshot | null = null;
    const enabled = signal(settingsMod.resolveFeedbackEnabled(null, { pluginEnabled, cachedDestination }));
    const ac = new AbortController();

    const sync = (snap: SettingsSnapshot | null, configEnabled?: boolean): void => {
      if (snap) cachedDestination = settingsMod.hasConfiguredFeedbackDestination(snap);
      enabled.value = settingsMod.resolveFeedbackEnabled(snap, {
        pluginEnabled,
        cachedDestination,
        ...(configEnabled !== undefined ? { configEnabled } : {}),
      });
    };
    const applySnap = (snap: SettingsSnapshot, initialHydrate: boolean, changedPaths?: readonly string[]): void => {
      currentSnap = snap;
      const emitted = runLiveEffects(snap, initialHydrate, changedPaths);
      if (emitted.length > 0) sync(snap, emitted[emitted.length - 1]);
      else sync(snap);
    };

    wb.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view,
      breadcrumbs,
      viewActions,
      slots: signal([]),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as Dispatcher,
      signal: ac.signal,
      feedback: { enabled, open: signal(false) },
    });

    const bar = root.children[0]!;
    assert.equal(bar.children[0]!.id, 'imp-wb-btn-back');
    assert.equal(bar.children[1]!.dataset['part'], 'context-title');
    const right = bar.children.find((c) => c.className === 'imp-wb-topbar-right')!;
    const findFb = (): FakeEl | undefined => right.children.find((c) => c.id === feedbackMod.FEEDBACK_BUTTON_ID);

    // Cold boot before /api/settings with feedback plugin disabled and empty cache.
    assert.equal(findFb(), undefined);

    // /api/settings arrives with channel-only config -> mounted and cached.
    applySnap(makeFeedbackSnapshot({ pluginEnabled: false, channel: 'imp::flywheel', script: null }), true);
    assert.equal(cachedDestination, true);
    assert.ok(findFb());

    // /api/mvp/plugins arriving after /api/settings with feedback disabled keeps it mounted.
    pluginEnabled = false;
    sync(currentSnap);
    assert.ok(findFb());

    // Remains visible and rightmost after reload-ui across every top-level and detail view.
    for (const v of ['chat', 'tasks', 'agents', 'flywheel', 'quota', 'settings']) {
      view.value = v;
      breadcrumbs.value = v === 'tasks'
        ? [{ label: 'Tasks' }, { label: 'task-1' }]
        : v === 'agents'
          ? [{ label: 'Agents' }, { label: 'lead' }]
          : v === 'chat'
            ? [{ label: 'Chat' }, { label: 'main' }, { label: 'Thread' }]
            : [];
      viewActions.value = v === 'tasks'
        ? [{ id: 'new-task', icon: 'plus', ariaLabel: 'New task', onActivate: () => {} }]
        : [];
      const fb = findFb();
      assert.ok(fb, `missing #imp-wb-feedback-btn on view=${v}`);
      assert.equal(fb.hidden, false);
      assert.equal(right.hidden, false);
      assert.equal(right.children[right.children.length - 1], fb, `feedback must stay rightmost on view=${v}`);
      assert.equal(right.children[right.children.length - 2]?.dataset['action'], 'reload-ui');
      assert.equal(fb.getAttribute('aria-label'), 'Send feedback');
      assert.equal(fb.children[0]?.tagName, 'SVG');
    }

    // Subsequent cold reload before /api/settings starts mounted from cached destination hint.
    sync(null);
    assert.ok(findFb());

    // Snapshot clearing channel (even without plugins.feedback.enabled) clears cache and detaches.
    applySnap(makeFeedbackSnapshot({ pluginEnabled: 'omit', channel: null, script: null }), false, ['ui.feedback.channel']);
    assert.equal(cachedDestination, false);
    assert.equal(findFb(), undefined);
    ac.abort();
  });

  it('round-trips manifest feedback_destination and guards capture CSP and popstate dismiss', () => {
    const withDest = wb.parseWorkbenchPluginManifest({ enabled: [], disabled: ['feedback'], feedback_destination: true });
    assert.equal(withDest.feedbackDestination, true);
    const cachedTrue = wb.serializePluginManifestForCache(withDest);
    assert.equal(wb.parseWorkbenchPluginManifest(cachedTrue).feedbackDestination, true);

    const withoutDest = wb.parseWorkbenchPluginManifest({ enabled: [], disabled: ['feedback'], feedback_destination: false });
    assert.equal(withoutDest.feedbackDestination, false);
    assert.equal(wb.parseWorkbenchPluginManifest(wb.serializePluginManifestForCache(withoutDest)).feedbackDestination, false);

    const omitted = wb.parseWorkbenchPluginManifest({ enabled: [], disabled: ['feedback'] });
    assert.equal(omitted.feedbackDestination, undefined);

    const fbSrc = readFileSync(resolve(WB_UI, 'feedback.ts'), 'utf8');
    const detachIdx = fbSrc.indexOf('cloneDoc.removeChild(clone)');
    const styleIdx = fbSrc.indexOf("cloneDoc.createElement('style')");
    assert.ok(detachIdx > 0 && styleIdx > detachIdx, 'clone must detach from cloneDoc before appending <style> (zero CSP violations)');
    assert.ok(fbSrc.includes("addEventListener('popstate'"), 'feedback modal must dismiss cleanly on mobile/browser Back popstate');
  });
});
