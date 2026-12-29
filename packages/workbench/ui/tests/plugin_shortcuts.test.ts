// K3 (task-421) unit verification for first-party plugin-owned `[[ui.shortcuts]]`
// manifests, cross-preset/cross-platform conflict freedom, view-scoped rebind/unbind
// isolation, partial `when`-scoped unbind intersection, and input/IME/capture guards.

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { KeyPlatform, KeymapPresetId } from '@imp/core/key';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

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

const [keyMod, wb] = await Promise.all([
  import('@imp/core/key'),
  import('../index.ts'),
]);

interface RawManifestInfo {
  readonly omniboxEnabled: boolean;
  readonly shortcuts: ReadonlyArray<{
    readonly command: string;
    readonly chord: string;
    readonly when?: string;
    readonly args?: Readonly<Record<string, unknown>>;
    readonly title?: string;
    readonly description?: string;
    readonly platform?: 'all' | 'mac' | 'other';
    readonly presets?: readonly KeymapPresetId[];
    readonly door?: 'read' | 'two-way' | 'one-way';
  }>;
}

function loadFirstPartyManifests(): Record<string, RawManifestInfo> {
  const py = [
    'import json, pathlib, sys, tomllib',
    'root = pathlib.Path(sys.argv[1]) / "packages"',
    'out = {}',
    'for p in sorted(root.glob("*/plugin.toml")):',
    '    d = tomllib.loads(p.read_text(encoding="utf-8"))',
    '    ui = d.get("ui") or {}',
    '    if "shortcuts" in ui:',
    '        out[p.parent.name] = {',
    '            "omniboxEnabled": bool((ui.get("omnibox") or {}).get("enabled")),',
    '            "shortcuts": ui["shortcuts"],',
    '        }',
    'print(json.dumps(out))',
  ].join('\n');
  return JSON.parse(execFileSync('python3', ['-c', py, REPO_ROOT], { encoding: 'utf8' })) as Record<string, RawManifestInfo>;
}

function mkKey(
  key: string,
  opts: {
    readonly ctrl?: boolean;
    readonly meta?: boolean;
    readonly alt?: boolean;
    readonly shift?: boolean;
    readonly composing?: boolean;
    readonly keyCode?: number;
    readonly target?: Element | null;
  } = {},
): KeyboardEvent {
  let prevented = false;
  return {
    key,
    ctrlKey: Boolean(opts.ctrl),
    metaKey: Boolean(opts.meta),
    altKey: Boolean(opts.alt),
    shiftKey: Boolean(opts.shift),
    isComposing: Boolean(opts.composing),
    keyCode: opts.keyCode ?? 0,
    target: opts.target ?? null,
    get defaultPrevented() { return prevented; },
    preventDefault() { prevented = true; },
    stopPropagation() {},
    stopImmediatePropagation() {},
  } as unknown as KeyboardEvent;
}

function mkFakeEl(tag: string, attrs: Record<string, string> = {}): Element {
  const map = new Map(Object.entries(attrs));
  const el = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    disabled: false,
    type: attrs['type'] ?? '',
    isContentEditable: attrs['contenteditable'] === 'true',
    isConnected: true,
    parentElement: null,
    ownerDocument: null,
    hasAttribute: (k: string) => map.has(k),
    getAttribute: (k: string) => map.get(k) ?? null,
    closest: (sel: string) => (sel === '[data-focus-editable]' && map.has('data-focus-editable') ? el : null),
  };
  return el as unknown as Element;
}

describe('K3 first-party plugin-owned [[ui.shortcuts]] (task-421)', () => {
  it('1. declares complete, omnibox-enabled, conflict-free [[ui.shortcuts]] across all 9 UI plugins, 4 presets, and 2 platforms', () => {
    const manifests = loadFirstPartyManifests();
    const expectedMinimal: Record<string, Record<string, string>> = {
      workbench: {
        'workbench.omnibox.focus': 'Mod+Shift+p',
        'workbench.omnibox.input': 'Mod+p',
        'workbench.feedback.open': 'Mod+Shift+f',
        'workbench.view.settings': 'Mod+Comma',
        'workbench.shortcuts.help': '',
        'workbench.space.filter': '',
        'workbench.space.clear': '',
        'workbench.space.next': '',
        'workbench.space.personal': '',
      },
      views: {
        'views.switch_slot_1': 'Mod+1',
        'views.switch_slot_2': 'Mod+2',
        'views.switch_slot_3': 'Mod+3',
        'views.switch_slot_4': 'Mod+4',
        'views.switch_slot_5': 'Mod+5',
        'views.switch_slot_6': 'Mod+6',
        'views.switch_slot_7': 'Mod+7',
        'views.switch_slot_8': 'Mod+8',
        'views.switch_slot_9': 'Mod+9',
        'views.switch_slot_10': '',
      },
      tasks: {
        'tasks.tab.pipeline': '1',
        'tasks.tab.explore': '2',
        'tasks.tab.health': '3',
        'tasks.cursor.next': 'j',
        'tasks.cursor.prev': 'k',
        'tasks.search': 'Slash',
      },
      diff: {
        'diff.hunk.next': 'j',
        'diff.hunk.prev': 'k',
        'diff.comment.next': 'Shift+j',
        'diff.comment.prev': 'Shift+k',
        'diff.unresolved.next': 'u',
        'diff.unresolved.prev': 'Shift+u',
        'diff.unit.prev': 'BracketLeft',
        'diff.unit.next': 'BracketRight',
        'diff.pivot': 'm',
        'diff.mode.toggle': 's',
        'diff.wrap.toggle': 'w',
        'diff.context.expand': 'e',
        'diff.blame.toggle': 'b',
        'diff.reviewed.toggle': 'r',
        'diff.filter.focus': 'g',
        'diff.comment.open': 'c',
        'diff.multihunk.toggle': 'Shift+c',
      },
      flywheel: {
        'flywheel.cursor.next': 'j',
        'flywheel.cursor.prev': 'k',
        'flywheel.run_or_refresh': 'r',
        'flywheel.search': 'Slash',
      },
      swarm: {
        'swarm.thread.close': '',
        'swarm.chat.find': '',
        'swarm.chat.mark_read': '',
        'swarm.brief.next': 'j',
        'swarm.brief.prev': 'k',
      },
      models: {
        'models.quota.open': '',
        'models.guardrails.open': '',
        'models.refresh': '',
      },
      agents: {
        'agents.runtimes.open': '',
      },
      speech2text: {
        'speech2text.toggle': '',
      },
    };

    const allDecls: import('../index.ts').WorkbenchPluginShortcutDecl[] = [];
    for (const [plugin, want] of Object.entries(expectedMinimal)) {
      const info = manifests[plugin];
      assert.ok(info, `packages/${plugin}/plugin.toml must declare [[ui.shortcuts]]`);
      assert.equal(info.omniboxEnabled, true, `packages/${plugin}/plugin.toml must enable [ui.omnibox]`);
      const got: Record<string, string> = {};
      for (const s of info.shortcuts) {
        assert.ok(s.command.startsWith(`${plugin}.`), `${plugin}: namespace-owned ${s.command}`);
        const canon = s.chord === '' ? '' : keyMod.canonicalizeChord(s.chord);
        assert.notEqual(canon, null, `${plugin}: valid chord ${s.chord}`);
        if (!s.presets || s.presets.includes('minimal')) got[s.command] = canon!;
        if (s.command === 'tasks.tab.pipeline' || s.command === 'tasks.tab.explore') {
          assert.equal(
            s.when,
            "(view.id == 'tasks' || plugin.tasks.active) && !focus.editable && !focus.capture && !overlay.open",
            `${s.command} must stay active on Tasks (incl. embedded Health) with safety guard`,
          );
        } else if (s.command === 'tasks.tab.health') {
          assert.equal(
            s.when,
            "(view.id == 'tasks' || plugin.tasks.active) && plugin.tasks.health && !focus.editable && !focus.capture && !overlay.open",
            `${s.command} must require plugin.tasks.health + safety guard`,
          );
        } else if (plugin === 'tasks' || plugin === 'diff' || plugin === 'flywheel') {
          assert.equal(
            s.when,
            `view.id == '${plugin}' && !focus.editable && !focus.capture && !overlay.open`,
            `${s.command} must declare view + safety guard`,
          );
        } else if (s.command === 'swarm.brief.next' || s.command === 'swarm.brief.prev') {
          assert.equal(
            s.when,
            "view.id == 'brief' && !focus.editable && !focus.capture && !overlay.open",
            `${s.command} must declare brief view + safety guard`,
          );
        }
        allDecls.push({
          plugin,
          command: s.command,
          chord: canon!,
          firstParty: true,
          ...(s.when ? { when: s.when } : {}),
          ...(s.args ? { args: s.args } : {}),
          ...(s.title ? { title: s.title } : {}),
          ...(s.description ? { description: s.description } : {}),
          ...(s.platform && s.platform !== 'all' ? { platform: s.platform } : {}),
          ...(s.presets ? { presets: s.presets } : {}),
          ...(s.door ? { door: s.door } : {}),
        });
      }
      assert.deepEqual(got, want, `packages/${plugin} minimal [[ui.shortcuts]] mismatch`);
    }

    for (const platform of ['other', 'mac'] as const satisfies readonly KeyPlatform[]) {
      for (const preset of keyMod.KEYMAP_PRESET_IDS) {
        const ac = new AbortController();
        const km = wb.resolveWorkbenchKeymap({ preset, bindings: {} }, platform, allDecls);
        const engine = keyMod.createKeyEngine({
          preset,
          platform,
          target: null,
          singleKeyPrefixesEnabled: km.needsSingleKeyPrefix,
          signal: ac.signal,
          getDoor: (id) => allDecls.find((d) => d.command === id)?.door,
          onDispatch: () => {},
        });
        const conflicts = engine.register(km.registrations, { signal: ac.signal });
        assert.deepEqual(conflicts, [], `0 conflicts for ${platform}/${preset}`);
        ac.abort();
      }
    }
  });

  it('2. isolates view-scoped rebind/unbind, partial when-scoped unbind, Shift+letter, guards, and plugin disable/re-enable', () => {
    const manifests = loadFirstPartyManifests();
    const allDecls: import('../index.ts').WorkbenchPluginShortcutDecl[] = [];
    for (const [plugin, info] of Object.entries(manifests)) {
      for (const s of info.shortcuts) {
        allDecls.push({
          plugin,
          command: s.command,
          chord: s.chord === '' ? '' : keyMod.canonicalizeChord(s.chord)!,
          firstParty: true,
          ...(s.when ? { when: s.when } : {}),
          ...(s.args ? { args: s.args } : {}),
          ...(s.presets ? { presets: s.presets } : {}),
          ...(s.door ? { door: s.door } : {}),
        });
      }
    }
    assert.ok(allDecls.some((d) => d.command === 'tasks.cursor.next'), 'tasks.cursor.next declared');
    assert.ok(allDecls.some((d) => d.command === 'diff.hunk.next'), 'diff.hunk.next declared');
    assert.ok(allDecls.some((d) => d.command === 'flywheel.cursor.next'), 'flywheel.cursor.next declared');

    const ac = new AbortController();
    const fired: string[] = [];
    const engine = keyMod.createKeyEngine({
      preset: 'minimal',
      platform: 'other',
      target: null,
      signal: ac.signal,
      onDispatch: (req) => fired.push(req.command),
    });
    let bac: AbortController | null = null;
    const apply = (overrides?: import('../index.ts').ShortcutOverrides, disabled?: readonly string[]) => {
      bac?.abort();
      bac = new AbortController();
      const km = wb.resolveWorkbenchKeymap(overrides, 'other', allDecls, disabled);
      engine.setSingleKeyPrefixesEnabled(km.needsSingleKeyPrefix);
      assert.deepEqual(engine.register(km.registrations, { signal: bac.signal }), []);
      return km;
    };

    // Rebind each view's `j` -> `n` independently without affecting the other three views.
    const jViews = [
      ['tasks', 'tasks', 'tasks.cursor.next'],
      ['diff', 'diff', 'diff.hunk.next'],
      ['flywheel', 'flywheel', 'flywheel.cursor.next'],
      ['swarm', 'brief', 'swarm.brief.next'],
    ] as const;
    for (const [owner, viewId, cmd] of jViews) {
      apply({ bindings: {}, plugins: { [owner]: { [cmd]: 'n' } } });
      fired.length = 0;
      engine.setContext('view.id', viewId);
      assert.equal(engine.handleKeyDown(mkKey('j')), false, `${viewId}: old j stops firing`);
      assert.equal(engine.handleKeyDown(mkKey('n')), true, `${viewId}: new n fires`);
      for (const [, otherView, otherCmd] of jViews) {
        if (otherView === viewId) continue;
        engine.setContext('view.id', otherView);
        assert.equal(engine.handleKeyDown(mkKey('n')), false, `${otherView}: n unaffected`);
        assert.equal(engine.handleKeyDown(mkKey('j')), true, `${otherView}: j still fires`);
        assert.equal(fired.at(-1), otherCmd);
      }
      assert.equal(fired[0], cmd);
    }

    // Partial when-scoped unbind on tasks.cursor.next MUST NOT mute sibling views' `j`.
    apply({ bindings: {}, plugins: { tasks: { 'tasks.cursor.next': { chord: '', when: '!text.selected' } } } });
    engine.setContext('text.selected', false);
    engine.setContext('view.id', 'tasks');
    assert.equal(engine.handleKeyDown(mkKey('j')), false, 'tasks j muted when !text.selected');
    engine.setContext('view.id', 'diff');
    assert.equal(engine.handleKeyDown(mkKey('j')), true, 'diff j untouched by tasks partial unbind');
    engine.setContext('view.id', 'flywheel');
    assert.equal(engine.handleKeyDown(mkKey('j')), true, 'flywheel j untouched by tasks partial unbind');
    engine.setContext('view.id', 'brief');
    assert.equal(engine.handleKeyDown(mkKey('j')), true, 'brief j untouched by tasks partial unbind');
    engine.setContext('text.selected', true);
    engine.setContext('view.id', 'tasks');
    assert.equal(engine.handleKeyDown(mkKey('j')), true, 'tasks j active when text.selected');
    engine.setContext('text.selected', undefined);

    // Unbind `/` on tasks & `c` on diff; bind default-unbound speech2text & models; verify Shift+<letter> & guards.
    const ov: import('../index.ts').ShortcutOverrides = {
      bindings: {},
      plugins: {
        tasks: { 'tasks.search': '', 'tasks.cursor.next': 'n' },
        diff: { 'diff.comment.open': '' },
        speech2text: { 'speech2text.toggle': 'Alt+d' },
        models: { 'models.refresh': 'Alt+u' },
        agents: { 'agents.runtimes.open': 'Alt+r' },
        swarm: { 'swarm.chat.mark_read': 'Alt+m' },
      },
    };
    apply(ov);
    fired.length = 0;
    const rowBtn = mkFakeEl('button', { role: 'button' });
    const inputEl = mkFakeEl('input', { type: 'text' });
    const capEl = mkFakeEl('div', { 'data-focus-capture': 'true' });

    engine.setContext('view.id', 'tasks');
    assert.equal(engine.handleKeyDown(mkKey('/')), false, 'unbound tasks / inert');
    assert.equal(engine.handleKeyDown(mkKey('n', { target: rowBtn })), true, 'activatable row responds');
    assert.equal(engine.handleKeyDown(mkKey('1', { target: rowBtn })), true, 'activatable row responds to 1');
    assert.equal(engine.handleKeyDown(mkKey('3', { target: rowBtn })), false, 'unbound tasks 3 inert');
    assert.equal(engine.handleKeyDown(mkKey('n', { target: inputEl })), false, 'editable input guarded');
    assert.equal(engine.handleKeyDown(mkKey('n', { target: capEl })), false, 'data-focus-capture guarded');
    assert.equal(engine.handleKeyDown(mkKey('n', { composing: true })), false, 'IME isComposing guarded');
    assert.equal(engine.handleKeyDown(mkKey('n', { keyCode: 229 })), false, 'IME 229 guarded');
    engine.setContext('overlay.open', true);
    assert.equal(engine.handleKeyDown(mkKey('n')), false, 'overlay.open guarded');
    engine.setContext('overlay.open', undefined);

    engine.setContext('view.id', 'diff');
    assert.equal(engine.handleKeyDown(mkKey('c')), false, 'unbound diff c inert');
    assert.equal(engine.handleKeyDown(mkKey('C', { shift: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('J', { shift: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('K', { shift: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('U', { shift: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('[')), true);
    assert.equal(engine.handleKeyDown(mkKey(']')), true);

    engine.setContext('view.id', 'chat');
    assert.equal(engine.handleKeyDown(mkKey('/')), false, 'no bare / on chat');
    assert.equal(engine.handleKeyDown(mkKey('j')), false, 'no bare j on chat');
    assert.equal(engine.handleKeyDown(mkKey('d', { alt: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('u', { alt: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('r', { alt: true })), true);
    assert.equal(engine.handleKeyDown(mkKey('m', { alt: true })), true);

    assert.deepEqual(fired, [
      'tasks.cursor.next',
      'tasks.tab.pipeline',
      'diff.multihunk.toggle',
      'diff.comment.next',
      'diff.comment.prev',
      'diff.unresolved.prev',
      'diff.unit.prev',
      'diff.unit.next',
      'speech2text.toggle',
      'models.refresh',
      'agents.runtimes.open',
      'swarm.chat.mark_read',
    ]);

    // S6 (P2.4): while embedded Tasks -> Health shadows view.id='flywheel', 1/2/3 still switch
    // Tasks tabs when plugin.tasks.active is set; 3 is gated on plugin.tasks.health and stays inert
    // on editable/overlay contexts or once plugin.tasks.active clears.
    fired.length = 0;
    engine.setContext('view.id', 'flywheel');
    engine.setContext('plugin.tasks.active', true);
    engine.setContext('plugin.tasks.health', true);
    assert.equal(engine.handleKeyDown(mkKey('1')), true);
    assert.equal(engine.handleKeyDown(mkKey('2')), true);
    assert.equal(engine.handleKeyDown(mkKey('3')), true);
    engine.setContext('plugin.tasks.health', false);
    assert.equal(engine.handleKeyDown(mkKey('3')), false, '3 inert when Flywheel/Health disabled');
    assert.equal(engine.handleKeyDown(mkKey('1')), true, '1 still works when Health disabled');
    engine.setContext('plugin.tasks.active', false);
    assert.equal(engine.handleKeyDown(mkKey('1')), false, '1 inert outside Tasks');
    assert.equal(engine.handleKeyDown(mkKey('2')), false, '2 inert outside Tasks');
    assert.deepEqual(fired, ['tasks.tab.pipeline', 'tasks.tab.explore', 'tasks.tab.health', 'tasks.tab.pipeline']);

    // Disable/re-enable tasks leaves overrides inert while disabled and restores them on re-enable.
    apply(ov, ['tasks']);
    engine.setContext('view.id', 'tasks');
    assert.deepEqual(engine.chordsFor('tasks.cursor.next'), []);
    assert.equal(engine.handleKeyDown(mkKey('n')), false);
    assert.equal(engine.handleKeyDown(mkKey('1')), false);
    apply(ov, []);
    assert.deepEqual(engine.chordsFor('tasks.cursor.next'), ['n']);
    assert.deepEqual(engine.chordsFor('tasks.search'), []);
    assert.equal(engine.handleKeyDown(mkKey('n')), true);

    // Structural subtraction: zero private createKeyEngine in tasks, initial view.id sync in shell,
    // and zero hardcoded Mod+Shift+{p,f} frame-chord dispatch in swarm embeds.
    for (const rel of ['packages/tasks/ui/tasks_board.ts', 'packages/tasks/ui/index.ts']) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      assert.equal(/\bcreateKeyEngine\b/.test(src), false, `${rel} has 0 createKeyEngine`);
    }
    const shellSrc = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/shell.ts'), 'utf8');
    assert.ok(shellSrc.includes("keyEngine.setContext('view.id', params.peek().view)"), 'shell initializes view.id');
    for (const rel of ['packages/swarm/ui/embed_pool.ts', 'packages/swarm/ui/feed.ts', 'packages/swarm/ui/thread.ts']) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      assert.equal(/Mod\+Shift\+[pf]/.test(src), false, `${rel} drops hardcoded Mod+Shift+p/f`);
    }

    ac.abort();
  });
});
