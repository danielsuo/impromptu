import {
  isConstructionModeEnabled,
  setConstructionModeEnabled,
} from '@imp/motion';

import type { PaletteHostAdapter } from './types';

const PRESET_VIEWS: Array<{ title: string; subtitle: string; layout: string; kinds: string[] }> = [
  { title: 'Impromptu', subtitle: 'Ideas, Requests & Roadmap', layout: 'preset:impromptu', kinds: ['nodes', 'health', 'roadmap'] },
  { title: 'Project Work', subtitle: 'Outstanding Tasks', layout: 'preset:project-work', kinds: ['nodes'] },
  { title: 'Agents', subtitle: 'Swarm agent fleet & trajectories', layout: 'preset:agents', kinds: ['agent-manager', 'agent-detail'] },
  { title: 'Models', subtitle: 'Models, quota buckets & slots', layout: 'preset:models', kinds: ['models', 'model-agents'] },
  { title: 'Usage & Quota', subtitle: 'Usage explorer, quota pools & slot guardrails', layout: 'preset:usage', kinds: ['usage-quota'] },
  { title: 'Channels', subtitle: 'Channels, feed & threads', layout: 'preset:channels', kinds: ['channels', 'channel-feed'] },
  { title: 'Settings', subtitle: 'Configuration & shortcuts', layout: 'preset:settings', kinds: ['settings'] },
];

/** Registers built-in config, tmux, slash, view, agent, tag, and node palette providers. */
export function registerBuiltinProviders(
  host: PaletteHostAdapter,
  core: ImpCommandPaletteCore,
): void {
  async function runDeclarativeCommand(
    id: string,
    spec: UiCommandConfig,
    ctx: CommandContext,
  ): Promise<boolean> {
    const kind = (spec.kind || 'tmux_cmd').trim().toLowerCase();
    const target = (spec.target || '').trim();
    const tmuxCtx = ctx.tmuxCtx;

    if (kind === 'open_window') {
      const wins = tmuxCtx?.sess?.windows || [];
      const live = wins.find(
        (w) => w.id === target || (w.name || '').toLowerCase() === target.toLowerCase(),
      );
      if (live && tmuxCtx) {
        await tmuxCtx.runCmd({ cmd: 'select-window', target: live.id });
        return true;
      }
      if (target.startsWith('preset:') && tmuxCtx) {
        await tmuxCtx.runCmd({ cmd: 'apply-layout', target });
        return true;
      }
      if (target) {
        const res = await host.api<{ snapshot?: unknown; error?: string }>(
          '/api/windows/activate',
          { body: { id: target } },
        );
        if (res.ok && res.data?.snapshot && host.applySnapshot) {
          host.applySnapshot(res.data.snapshot, true);
          return true;
        }
      }
      host.toast(`Window not found: ${target || id}`, 'warn');
      return false;
    }

    if (kind === 'split_pane') {
      if (!tmuxCtx) return false;
      await tmuxCtx.runCmd({
        cmd: 'split-window',
        target: null,
        dir: 'horizontal',
        ratio: 0.48,
        pane_kind: target || 'nodes',
        pane_title: spec.title || target || id,
      });
      return true;
    }

    if (kind === 'tmux_cmd') {
      if (!tmuxCtx) return false;
      const payload =
        spec.payload && typeof spec.payload === 'object' && !Array.isArray(spec.payload)
          ? { cmd: target, ...(spec.payload as Record<string, unknown>) }
          : target;
      await tmuxCtx.runCmd(payload);
      return true;
    }

    if (kind === 'api_call') {
      const path = target || '/api/state';
      if (!path.startsWith('/api/')) {
        host.toast(`Blocked non-/api/ command target: ${path}`, 'err');
        return false;
      }
      const method = (spec.method || (spec.payload !== undefined ? 'POST' : 'GET')).toUpperCase();
      const res = await host.api<{ error?: string }>(path, {
        method,
        body: spec.payload !== undefined ? spec.payload : undefined,
      });
      host.toast(
        res.ok ? `Ran ${spec.title || id}` : res.data?.error || `Command failed: ${id}`,
        res.ok ? 'ok' : 'err',
      );
      if (res.ok) await host.refresh();
      return res.ok;
    }

    if (kind === 'store_commit' || kind === 'node') {
      const body =
        spec.payload && typeof spec.payload === 'object' && !Array.isArray(spec.payload)
          ? spec.payload
          : { tags: ['task'], body: { title: spec.title || id, status: 'open' } };
      const res = await host.api<{ error?: string }>('/api/node', { body });
      host.toast(
        res.ok ? `Committed ${spec.title || id}` : res.data?.error || `Commit failed: ${id}`,
        res.ok ? 'ok' : 'err',
      );
      if (res.ok) await host.refresh();
      return res.ok;
    }

    if (kind === 'message') {
      const extra =
        spec.payload && typeof spec.payload === 'object' && !Array.isArray(spec.payload)
          ? (spec.payload as Record<string, unknown>)
          : {};
      const msgBody =
        typeof extra.body === 'string' && extra.body.trim()
          ? extra.body
          : target || spec.title || id;
      const to = Array.isArray(extra.to) ? extra.to : [core.resolveFallbackTarget(ctx)];
      const res = await host.api<{ error?: string }>('/api/reply', {
        body: { ...extra, body: msgBody, to },
      });
      host.toast(
        res.ok ? `Sent ${spec.title || id}` : res.data?.error || `Message failed: ${id}`,
        res.ok ? 'ok' : 'err',
      );
      if (res.ok) await host.refresh();
      return res.ok;
    }

    if (kind === 'focus_pane') {
      if (!tmuxCtx) return false;
      const wins = tmuxCtx.sess?.windows || [];
      const payloadRec =
        spec.payload && typeof spec.payload === 'object' && !Array.isArray(spec.payload)
          ? (spec.payload as Record<string, unknown>)
          : null;
      const hit = target ? core.findPaneByKinds(wins, [target]) : null;
      if (hit) {
        await tmuxCtx.runCmd({ cmd: 'select-window', target: hit.win.id });
        await tmuxCtx.runCmd({ cmd: 'select-pane', target: hit.pane.id });
        if (payloadRec) {
          await tmuxCtx.runCmd({
            cmd: 'set-pane-spec',
            target: hit.pane.id,
            spec: { ...(hit.pane.spec || {}), ...payloadRec },
          });
        }
        host.pushNav?.({ label: spec.title || target, windowId: hit.win.id });
        return true;
      }
      if (target) {
        await tmuxCtx.runCmd({
          cmd: 'split-window',
          target: null,
          dir: 'horizontal',
          ratio: 0.48,
          pane_kind: target,
          pane_title: spec.title || target,
        });
        return true;
      }
      return false;
    }

    if (kind === 'focus_node') {
      const nodeId =
        target ||
        (spec.payload && typeof spec.payload === 'object'
          ? String((spec.payload as Record<string, unknown>).node_id || '')
          : '');
      if (!nodeId) return false;
      const wins = tmuxCtx?.sess?.windows || [];
      const dest = core.findPaneByKinds(wins, ['node-detail', 'nodes']);
      if (dest && tmuxCtx) {
        await tmuxCtx.runCmd({ cmd: 'select-window', target: dest.win.id });
        await tmuxCtx.runCmd({ cmd: 'select-pane', target: dest.pane.id });
        await tmuxCtx.runCmd({
          cmd: 'set-pane-spec',
          target: dest.pane.id,
          spec: { ...(dest.pane.spec || {}), selected_node_id: nodeId },
        });
      }
      host.pushNav?.({
        label: spec.title || nodeId,
        windowId: dest?.win.id || ctx.windowId || '',
        focusNodeId: nodeId,
      });
      return true;
    }

    if (kind === 'insert_mention') {
      const mention = (
        target ||
        (spec.payload && typeof spec.payload === 'object'
          ? String((spec.payload as Record<string, unknown>).mention || '')
          : '') ||
        spec.title ||
        id
      ).trim();
      if (!mention) return false;
      const ev = new CustomEvent('imp:composer-insert-mention', {
        cancelable: true,
        detail: { mention, id, plugin: spec.plugin ?? null, payload: spec.payload ?? null },
      });
      window.dispatchEvent(ev);
      if (ev.defaultPrevented) {
        host.toast(`Inserted ${mention}`, 'ok');
        return true;
      }
      const composers = Array.from(
        document.querySelectorAll<
          HTMLElement & { value?: string; insertText?: (text: string) => void }
        >('#stage imp-composer, .imp-drawer-host imp-composer'),
      );
      const activeCmp = composers.find((c) => c.offsetParent !== null) || composers[0];
      if (activeCmp && typeof activeCmp.insertText === 'function') {
        const cur = typeof activeCmp.value === 'string' ? activeCmp.value : '';
        const prefix = cur && !/\s$/.test(cur) ? ' ' : '';
        activeCmp.insertText(`${prefix}${mention} `);
        host.toast(`Inserted ${mention}`, 'ok');
        return true;
      }
      const targets = Array.from(
        document.querySelectorAll<HTMLTextAreaElement>(
          '#stage imp-composer textarea, .imp-drawer-host imp-composer textarea',
        ),
      );
      const active = targets.find((t) => t.offsetParent !== null) || targets[0];
      if (active) {
        const prefix = active.value && !/\s$/.test(active.value) ? ' ' : '';
        active.value = `${active.value}${prefix}${mention} `;
        active.dispatchEvent(new Event('input', { bubbles: true }));
        active.focus();
      } else if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(mention).catch(() => {});
      }
      host.toast(`Inserted ${mention}`, 'ok');
      return true;
    }

    if (kind === 'widget_action') {
      const ev = new CustomEvent('imp:widget-action', {
        cancelable: true,
        detail: {
          id,
          kind,
          plugin: spec.plugin ?? null,
          target,
          method: spec.method ?? null,
          payload: spec.payload ?? null,
        },
      });
      window.dispatchEvent(ev);
      if (ev.defaultPrevented) return true;
      const pluginName = (spec.plugin || (target.includes(':') ? target.split(':', 1)[0] : '')).trim();
      const widgetKind = (target.includes(':') ? target.slice(target.indexOf(':') + 1) : target).trim();
      const actionName = (spec.method || '').trim();
      if (pluginName && widgetKind && actionName) {
        const res = await host.api<{ error?: string }>(
          `/api/plugins/widgets/${encodeURIComponent(pluginName)}/${encodeURIComponent(widgetKind)}/action`,
          {
            body: {
              action: actionName,
              payload: spec.payload ?? {},
            },
          },
        );
        host.toast(
          res.ok ? `Ran ${spec.title || id}` : res.data?.error || `Action failed: ${id}`,
          res.ok ? 'ok' : 'err',
        );
        if (res.ok) await host.refresh();
        return res.ok;
      }
      host.toast(`Action: ${spec.title || id}`, 'ok');
      return true;
    }

    await host.emit('command.run', { id, kind, target, payload: spec.payload ?? null });
    host.toast(`Executed: ${spec.title || id}`, 'ok');
    return true;
  }

  const api = core.api;

  function pluginTitle(name: string): string {
    return name
      .replace(/[:_-]+/g, ' ')
      .trim()
      .replace(/\b[a-z]/g, (c) => c.toUpperCase());
  }

  const dynamicUnregisters = new Map<string, () => void>();
  let lastDynamicSig = '';

  function syncDynamicPluginProviders(state: StoreState | null | undefined): void {
    if (!state || typeof state !== 'object') return;
    const cmds = state.commands && typeof state.commands === 'object' ? state.commands : {};
    const objs = Array.isArray(state.plugin_objects) ? state.plugin_objects : [];

    const pluginCmdBuckets = new Map<string, { hasDefaultOn: boolean; hasDefaultOff: boolean }>();
    for (const spec of Object.values(cmds)) {
      if (!spec || typeof spec !== 'object' || typeof spec.plugin !== 'string' || !spec.plugin.trim()) {
        continue;
      }
      const pname = spec.plugin.trim();
      const b = pluginCmdBuckets.get(pname) || { hasDefaultOn: false, hasDefaultOff: false };
      if (spec.default_enabled === false) b.hasDefaultOff = true;
      else b.hasDefaultOn = true;
      pluginCmdBuckets.set(pname, b);
    }

    const objGroups = new Map<string, PluginOmniboxObjectView[]>();
    for (const o of objs) {
      if (!o || typeof o !== 'object' || !o.plugin || !o.source_id) continue;
      const gkey = `${o.plugin}:${o.source_id}`;
      const list = objGroups.get(gkey) || [];
      list.push(o);
      objGroups.set(gkey, list);
    }

    const wantedIds = new Set<string>();
    const defs: Array<() => void> = [];
    const sigParts: string[] = [];

    const registerPluginCmdBucket = (
      p: string,
      pid: string,
      label: string,
      defaultEnabled: boolean,
      wantDefaultOffOnly: boolean | null,
    ): void => {
      wantedIds.add(pid);
      sigParts.push(`${pid}:${defaultEnabled}`);
      defs.push(() => {
        const unreg = api.registerProvider({
          id: pid,
          label,
          category: 'commands',
          plugin: p,
          defaultEnabled,
          priority: defaultEnabled ? 58 : 42,
          provide: (_query, ctx) => {
            const curCmds = ctx.state.commands;
            if (!curCmds || typeof curCmds !== 'object') return [];
            const items: CommandItem[] = [];
            for (const [id, spec] of Object.entries(curCmds)) {
              if (!spec || typeof spec !== 'object' || (spec.plugin || '').trim() !== p) continue;
              const isOff = spec.default_enabled === false;
              if (wantDefaultOffOnly === true && !isOff) continue;
              if (wantDefaultOffOnly === false && isOff) continue;
              const title = (spec.title || id).trim();
              const aliases = [id, `/${id}`, ...(Array.isArray(spec.aliases) ? spec.aliases : [])];
              items.push({
                id: `plugin-cmd:${id}`,
                kind: 'cmd',
                title,
                subtitle: spec.subtitle || spec.description || `${pluginTitle(p)} · /${id}`,
                description: spec.description,
                badge: p,
                plugin: p,
                category: 'commands',
                sourceId: pid,
                shortcut: spec.shortcut,
                aliases,
                keywords: [id, p, spec.kind || '', spec.target || ''].filter(Boolean),
                priority: 55,
                run: async (runCtx) => runDeclarativeCommand(id, spec, runCtx),
              });
            }
            return items;
          },
        });
        dynamicUnregisters.set(pid, unreg);
      });
    };

    for (const [p, b] of Array.from(pluginCmdBuckets.entries()).sort(([a], [c]) => a.localeCompare(c))) {
      if (b.hasDefaultOn && b.hasDefaultOff) {
        registerPluginCmdBucket(p, `plugin:${p}:commands`, `${pluginTitle(p)} Commands`, true, false);
        registerPluginCmdBucket(
          p,
          `plugin:${p}:commands:extra`,
          `${pluginTitle(p)} More Commands`,
          false,
          true,
        );
      } else {
        registerPluginCmdBucket(
          p,
          `plugin:${p}:commands`,
          `${pluginTitle(p)} Commands`,
          b.hasDefaultOn,
          null,
        );
      }
    }

    for (const [_gkey, group] of objGroups.entries()) {
      const sample = group[0];
      const sourceId = sample.source_id;
      const pid = sourceId.startsWith('plugin:') ? sourceId : `plugin:${sample.plugin}:objects:${sourceId}`;
      const explicitPrefix = (sample.prefix || '').trim() || undefined;
      wantedIds.add(pid);
      sigParts.push(`${pid}:${sample.source_title || ''}:${sample.default_enabled !== false}:${explicitPrefix || ''}`);
      defs.push(() => {
        const unreg = api.registerProvider({
          id: pid,
          label: (sample.source_title || '').trim() || `${pluginTitle(sample.plugin)} Objects`,
          category: 'objects',
          plugin: sample.plugin,
          defaultEnabled: sample.default_enabled !== false,
          explicitPrefix,
          priority: 22,
          provide: (query, ctx) => {
            const trimmed = query.trim();
            const isPrefixed = /^[:/>@#]/.test(trimmed);
            const curObjs = Array.isArray(ctx.state.plugin_objects) ? ctx.state.plugin_objects : [];
            const items: CommandItem[] = [];
            for (const o of curObjs) {
              if (!o || o.plugin !== sample.plugin || o.source_id !== sourceId) continue;
              const prefix = (o.prefix || '').trim();
              const matchesPrefix = Boolean(prefix && trimmed.startsWith(prefix));
              if (isPrefixed && !matchesPrefix) continue;
              if (!trimmed && !prefix) continue;
              const aliases = [
                ...(Array.isArray(o.aliases) ? o.aliases : []),
                ...(o.mention ? [o.mention] : []),
                ...(prefix ? [`${prefix}${o.title}`] : []),
              ];
              items.push({
                id: o.id.startsWith(`${o.plugin}:`) ? `plugin-obj:${o.id}` : `plugin-obj:${o.plugin}:${o.id}`,
                kind: o.kind || 'object',
                title: o.title,
                subtitle: o.subtitle || o.description || `${pluginTitle(o.plugin)}`,
                description: o.description,
                badge: o.plugin,
                plugin: o.plugin,
                category: 'objects',
                sourceId: pid,
                aliases,
                keywords: [
                  o.id,
                  o.plugin,
                  o.mention || '',
                  ...(Array.isArray(o.keywords) ? o.keywords : []),
                ].filter(Boolean),
                priority: 20,
                run: async (runCtx) =>
                  runDeclarativeCommand(
                    o.id,
                    {
                      title: o.title,
                      subtitle: o.subtitle,
                      description: o.description,
                      plugin: o.plugin,
                      kind: o.action_kind || (o.mention ? 'insert_mention' : 'widget_action'),
                      target: o.target || o.mention || o.id,
                      method: o.method,
                      payload: o.payload,
                    },
                    runCtx,
                  ),
              });
            }
            return items;
          },
        });
        dynamicUnregisters.set(pid, unreg);
      });
    }

    const sig = sigParts.sort().join('|');
    if (sig === lastDynamicSig) return;
    lastDynamicSig = sig;
    for (const [id, unreg] of Array.from(dynamicUnregisters.entries())) {
      if (!wantedIds.has(id)) {
        unreg();
        dynamicUnregisters.delete(id);
      }
    }
    for (const register of defs) {
      register();
    }
  }

  // 1. Declarative [ui.commands] provider (user config commands without plugin ownership)
  api.registerProvider({
    id: 'builtin:config-commands',
    label: 'Config Commands',
    category: 'commands',
    defaultEnabled: true,
    priority: 60,
    provide: (_query, ctx) => {
      const cmds = ctx.state.commands;
      if (!cmds || typeof cmds !== 'object') return [];
      const items: CommandItem[] = [];
      for (const [id, spec] of Object.entries(cmds)) {
        if (!spec || typeof spec !== 'object') continue;
        if (typeof spec.plugin === 'string' && spec.plugin.trim()) continue;
        const title = (spec.title || id).trim();
        const aliases = [id, `/${id}`, ...(Array.isArray(spec.aliases) ? spec.aliases : [])];
        items.push({
          id: `cfg:${id}`,
          kind: 'cmd',
          title,
          subtitle: spec.subtitle || spec.description || `Config · /${id}`,
          description: spec.description,
          shortcut: spec.shortcut,
          aliases,
          keywords: [id, spec.kind || '', spec.target || ''].filter(Boolean),
          priority: 55,
          run: async (runCtx) => runDeclarativeCommand(id, spec, runCtx),
        });
      }
      return items;
    },
  });

  // 2. Built-in tmux commands (strictly `:` prefix so unprefixed search stays clean)
  api.registerProvider({
    id: 'builtin:tmux-commands',
    label: 'Tmux Commands (:)',
    category: 'commands',
    defaultEnabled: true,
    priority: 55,
    provide: (query) => {
      const trimmed = query.trim();
      if (!trimmed.startsWith(':')) return [];
      const raw = trimmed.slice(1).trim();
      const rawLower = raw.toLowerCase();

      const runTmux = async (
        runCtx: CommandContext,
        payload: TmuxCmdPayload | string,
      ): Promise<boolean> => {
        if (runCtx.tmuxCtx) {
          await runCtx.tmuxCtx.runCmd(payload);
          return true;
        }
        if (host.runCmd) {
          await host.runCmd(payload);
          return true;
        }
        return false;
      };

      const presets: Array<{
        id: string;
        cmdText: string;
        subtitle: string;
        aliases: string[];
        keywords: string[];
        build: (runCtx: CommandContext) => TmuxCmdPayload | string;
      }> = [
        {
          id: 'tmux:split-h',
          cmdText: 'split-window -h',
          subtitle: 'Split active pane horizontally (side-by-side)',
          aliases: ['split horizontal', 'split right', 'split-window -h'],
          keywords: ['tmux', 'split', 'pane', 'horizontal', 'side'],
          build: () => ({ cmd: 'split-window', target: null, dir: 'horizontal', ratio: 0.5 }),
        },
        {
          id: 'tmux:split-v',
          cmdText: 'split-window -v',
          subtitle: 'Split active pane vertically (top / bottom)',
          aliases: ['split vertical', 'split down', 'split-window -v'],
          keywords: ['tmux', 'split', 'pane', 'vertical', 'stack'],
          build: () => ({ cmd: 'split-window', target: null, dir: 'vertical', ratio: 0.5 }),
        },
        {
          id: 'tmux:new-window',
          cmdText: 'new-window',
          subtitle: 'Open a new tmux window in active session',
          aliases: ['new window', 'new-window'],
          keywords: ['tmux', 'window', 'new', 'tab'],
          build: (runCtx) => ({
            cmd: 'new-window',
            session: runCtx.tmuxCtx?.sess?.id || null,
          }),
        },
        {
          id: 'tmux:kill-pane',
          cmdText: 'kill-pane',
          subtitle: 'Close the currently active pane',
          aliases: ['close pane', 'kill-pane'],
          keywords: ['tmux', 'kill', 'close', 'pane'],
          build: (runCtx) => ({
            cmd: 'kill-pane',
            target: runCtx.paneId || runCtx.tmuxCtx?.win?.active_pane || null,
          }),
        },
        {
          id: 'tmux:kill-window',
          cmdText: 'kill-window',
          subtitle: 'Close the active window',
          aliases: ['close window', 'kill-window'],
          keywords: ['tmux', 'kill', 'close', 'window'],
          build: (runCtx) => ({
            cmd: 'kill-window',
            target: runCtx.windowId || runCtx.tmuxCtx?.win?.id || null,
          }),
        },
        {
          id: 'tmux:toggle-zoom',
          cmdText: 'resize-pane -Z',
          subtitle: 'Zoom / unzoom the active pane',
          aliases: ['zoom pane', 'toggle zoom', 'resize-pane -Z'],
          keywords: ['tmux', 'zoom', 'fullscreen', 'pane'],
          build: (runCtx) => ({
            cmd: 'resize-pane',
            target: runCtx.paneId || runCtx.tmuxCtx?.win?.active_pane || null,
            zoom: true,
          }),
        },
        {
          id: 'tmux:layout-tiled',
          cmdText: 'select-layout tiled',
          subtitle: 'Arrange window panes in a tiled grid',
          aliases: ['layout tiled', 'select-layout tiled'],
          keywords: ['tmux', 'layout', 'tiled'],
          build: (runCtx) => ({
            cmd: 'select-layout',
            target: runCtx.windowId || runCtx.tmuxCtx?.win?.id || null,
            layout: 'tiled',
          }),
        },
        {
          id: 'tmux:layout-even-h',
          cmdText: 'select-layout even-horizontal',
          subtitle: 'Arrange window panes side-by-side evenly',
          aliases: ['layout even-horizontal', 'select-layout even-horizontal'],
          keywords: ['tmux', 'layout', 'horizontal'],
          build: (runCtx) => ({
            cmd: 'select-layout',
            target: runCtx.windowId || runCtx.tmuxCtx?.win?.id || null,
            layout: 'even-horizontal',
          }),
        },
        {
          id: 'tmux:layout-even-v',
          cmdText: 'select-layout even-vertical',
          subtitle: 'Stack window panes vertically evenly',
          aliases: ['layout even-vertical', 'select-layout even-vertical'],
          keywords: ['tmux', 'layout', 'vertical'],
          build: (runCtx) => ({
            cmd: 'select-layout',
            target: runCtx.windowId || runCtx.tmuxCtx?.win?.id || null,
            layout: 'even-vertical',
          }),
        },
      ];

      const out: CommandItem[] = presets.map((p) => ({
        id: p.id,
        kind: 'cmd',
        badge: 'tmux',
        title: `: ${p.cmdText}`,
        subtitle: `tmux · ${p.subtitle}`,
        aliases: [p.cmdText, `:${p.cmdText}`, ...p.aliases],
        keywords: p.keywords,
        autocomplete: `: ${p.cmdText}`,
        priority: 52,
        run: (runCtx) => runTmux(runCtx, p.build(runCtx)),
      }));

      if (
        trimmed.startsWith(':') &&
        raw.length > 0 &&
        !presets.some((p) => p.cmdText.toLowerCase() === rawLower)
      ) {
        out.unshift({
          id: 'tmux:raw-exec',
          kind: 'cmd',
          badge: 'tmux',
          title: `: ${raw}`,
          subtitle: 'Run tmux command',
          aliases: [`:${raw}`, raw],
          keywords: ['tmux', raw],
          priority: 95,
          run: (runCtx) => runTmux(runCtx, raw),
        });
      }

      return out;
    },
  });

  // 2b. Built-in slash commands
  api.registerProvider({
    id: 'builtin:slash-commands',
    label: 'Slash Commands (/)',
    category: 'commands',
    defaultEnabled: true,
    priority: 50,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      const isPrefixed = /^[:/>@#]/.test(trimmed);
      if (isPrefixed && !trimmed.startsWith('/')) return [];
      const q = (trimmed.startsWith('/') ? trimmed.slice(1) : trimmed).trim();
      const qLower = q.toLowerCase();
      const out: CommandItem[] = [];
      const splitKinds = host.getSplitKinds?.() || [];
      const splitArg = qLower.startsWith('split ') ? qLower.slice(6).trim() : '';

      for (const opt of splitKinds) {
        const cmdText = `/split ${opt.kind}`;
        if (
          !qLower ||
          cmdText.toLowerCase().includes(qLower) ||
          (splitArg && opt.kind.toLowerCase().includes(splitArg)) ||
          opt.title.toLowerCase().includes(qLower)
        ) {
          out.push({
            id: `cmd:split:${opt.kind}`,
            kind: 'cmd',
            title: cmdText,
            subtitle: `Split pane (${opt.title})`,
            aliases: [`split ${opt.kind}`],
            keywords: [cmdText, opt.title, opt.kind],
            autocomplete: cmdText,
            priority: 35,
            run: async (runCtx) => {
              if (!runCtx.tmuxCtx) return false;
              await runCtx.tmuxCtx.runCmd({
                cmd: 'split-window',
                target: null,
                dir: 'horizontal',
                ratio: 0.48,
                pane_kind: opt.kind,
                pane_title: opt.title,
              });
              return true;
            },
          });
        }
      }

      if (!qLower || 'split'.startsWith(qLower)) {
        out.push({
          id: 'cmd:split-prefix',
          kind: 'cmd',
          title: '/split <kind>',
          subtitle: 'Split active pane horizontally',
          autocomplete: '/split ',
          priority: 30,
          run: async () => false,
        });
      }

      out.push({
        id: 'cmd:refresh',
        kind: 'cmd',
        title: '/refresh',
        subtitle: 'Refresh store & tmux',
        aliases: ['refresh'],
        keywords: ['/refresh', 'reload'],
        priority: 45,
        run: async () => {
          await host.refresh();
          host.toast('Refreshed', 'ok');
          return true;
        },
      });

      out.push({
        id: 'cmd:onboarding',
        kind: 'cmd',
        title: '/onboarding',
        subtitle: 'Getting Started Tour & Interactive Checklist',
        aliases: [
          'onboarding',
          'getting started',
          'tour',
          'quickstart',
          'help',
          '/getting-started',
          '/onboarding',
        ],
        keywords: ['/onboarding', 'getting started', 'onboarding', 'tour', 'quickstart', 'help', 'welcome'],
        priority: 44,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: { toggle: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:onboarding-reset',
        kind: 'cmd',
        title: '/onboarding-reset',
        subtitle: 'Reset Getting Started Onboarding Checklist',
        aliases: ['reset onboarding', '/onboarding-reset'],
        keywords: ['/onboarding-reset', 'onboarding', 'reset', 'getting started'],
        priority: 43,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: { reset: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:dev-rebuild',
        kind: 'cmd',
        title: '/dev-rebuild',
        subtitle: 'Trigger [dev] rebuild and stream live build logs',
        aliases: ['dev rebuild', '/dev-rebuild', 'rebuild'],
        keywords: ['/dev-rebuild', 'dev', 'rebuild', 'build', 'logs', 'hot reload'],
        priority: 42,
        run: async () => {
          window.dispatchEvent(
            new CustomEvent('imp:dev-rebuild-open', { detail: { trigger: true } }),
          );
          return true;
        },
      });

      out.push({
        id: 'cmd:friction-insights',
        kind: 'cmd',
        title: '/friction',
        subtitle: 'Toggle Learning & Friction Diagnosis Insights',
        aliases: ['friction', 'insights', '/insights', '/friction'],
        keywords: ['/friction', '/insights', 'friction', 'learning', 'tips', 'diagnosis'],
        priority: 45,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:friction-open', { detail: { toggle: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:thread-fork',
        kind: 'cmd',
        title: '/fork',
        subtitle: 'Fork active thread into a lightweight branch',
        aliases: ['fork', 'fork thread', '/fork'],
        keywords: ['/fork', 'fork', 'branch', 'thread', 'lineage'],
        priority: 46,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:branch-open', { detail: { mode: 'fork' } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:thread-branches',
        kind: 'cmd',
        title: '/branches',
        subtitle: 'Toggle Thread Branches & Lineage Drawer',
        aliases: ['branches', 'lineage', '/branches'],
        keywords: ['/branches', 'branches', 'lineage', 'fork', 'tree'],
        priority: 46,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:branch-open', { detail: { toggle: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:inbox-prompts',
        kind: 'cmd',
        title: '/inbox',
        subtitle: 'Toggle Input Prompts Inbox Drawer',
        aliases: ['inbox', 'prompts', 'input prompts', '/inbox'],
        keywords: ['/inbox', 'inbox', 'prompts', 'get_input', 'respond'],
        priority: 47,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:inbox-open', { detail: { toggle: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:aux-pane',
        kind: 'cmd',
        title: '/aux',
        subtitle: 'Toggle Collapsible Aux Artifacts Pane',
        aliases: ['aux', 'artifacts', 'aux pane', '/aux'],
        keywords: ['/aux', 'aux', 'artifacts', 'blobs', 'pane', 'drawer'],
        priority: 46,
        run: async () => {
          window.dispatchEvent(new CustomEvent('imp:aux-open', { detail: { toggle: true } }));
          return true;
        },
      });

      out.push({
        id: 'cmd:popout-pane',
        kind: 'cmd',
        title: '/popout',
        subtitle: 'Pop out active pane into focused floating overlay',
        aliases: ['popout', 'pop out pane', 'popout pane', 'float pane', '/popout'],
        keywords: ['/popout', 'popout', 'float', 'pane', 'overlay', 'modal'],
        priority: 46,
        run: async (runCtx) => {
          const pid = runCtx.paneId || runCtx.tmuxCtx?.win?.active_pane || null;
          window.dispatchEvent(
            new CustomEvent('imp:pane-popout', {
              detail: { paneId: pid, mode: 'popout' },
            }),
          );
          return true;
        },
      });

      out.push({
        id: 'cmd:drawer-pane',
        kind: 'cmd',
        title: '/drawer',
        subtitle: 'Open active pane in slide-over drawer (bottom sheet on mobile)',
        aliases: ['drawer', 'drawer pane', 'open in drawer', '/drawer'],
        keywords: ['/drawer', 'drawer', 'sheet', 'slide', 'pane', 'overlay'],
        priority: 45,
        run: async (runCtx) => {
          const pid = runCtx.paneId || runCtx.tmuxCtx?.win?.active_pane || null;
          window.dispatchEvent(
            new CustomEvent('imp:pane-popout', {
              detail: { paneId: pid, mode: 'drawer' },
            }),
          );
          return true;
        },
      });

      const cmOn = isConstructionModeEnabled();
      out.push({
        id: 'cmd:construction-mode',
        kind: 'cmd',
        title: '/construction',
        subtitle: `Toggle Construction Mode (currently ${cmOn ? 'on' : 'off'})`,
        aliases: ['construction', 'construction mode', '/construction'],
        keywords: ['construction', 'motion', 'animation', 'skeleton', 'toggle'],
        priority: 44,
        run: async () => {
          const next = !isConstructionModeEnabled();
          setConstructionModeEnabled(next);
          host.toast(`Construction Mode ${next ? 'enabled' : 'disabled'}`, 'info');
          return true;
        },
      });

      const saveArg = qLower.startsWith('save-window') ? q.slice('save-window'.length).trim() : '';
      out.push({
        id: 'cmd:save-window',
        kind: 'cmd',
        title: saveArg ? `/save-window ${saveArg}` : '/save-window',
        subtitle: 'Save active window layout to Store',
        aliases: ['save-window'],
        keywords: ['/save-window', 'save', 'layout', 'window'],
        priority: 45,
        run: async (runCtx) => {
          if (!runCtx.tmuxCtx) return false;
          return core.saveActiveWindowToStore(runCtx.tmuxCtx, saveArg || undefined);
        },
      });

      const openInspectorTarget = async (spec: string): Promise<boolean> => {
        if (host.openSettingsSection) return host.openSettingsSection(spec);
        if (host.openSettings) return host.openSettings();
        return false;
      };

      out.push({
        id: 'cmd:collapse-pane',
        kind: 'cmd',
        title: 'Toggle pane collapse',
        subtitle: 'Collapse or expand the active pane rail',
        aliases: ['collapse pane', 'expand pane', 'collapse-pane'],
        keywords: ['tmux', 'pane', 'collapse', 'expand', 'rail', 'chrome'],
        priority: 48,
        run: (runCtx) => {
          const pid = runCtx.paneId || runCtx.tmuxCtx?.win?.active_pane || '';
          if (!pid) return false;
          const btn = document.querySelector<HTMLButtonElement>(
            `#stage .pane[data-pane-id="${CSS.escape(pid)}"] > .pane-hdr > [data-action="pane-collapse"]`,
          );
          if (!btn) return false;
          btn.click();
          return true;
        },
      });

      const inspectRest = qLower.startsWith('inspect') ? q.slice('inspect'.length).trim() : '';
      const inspectParts = inspectRest ? inspectRest.split(/\s+/) : [];
      const inspectFacetRaw = (inspectParts[0] || '').toLowerCase();
      const inspectSubQuery = inspectParts.slice(1).join(' ').trim();
      const knownFacets = new Set([
        'plugins', 'plugin', 'hooks', 'hook', 'tools', 'tool', 'methods', 'method',
        'rpc', 'config', 'cfg', 'tables', 'table', 'trace', 'events', 'scratch', '*scratch*',
      ]);
      out.push({
        id: 'cmd:inspect',
        kind: 'cmd',
        title: inspectRest ? `/inspect ${inspectRest}` : '/inspect',
        subtitle: inspectFacetRaw && knownFacets.has(inspectFacetRaw)
          ? `Open Runtime Inspector → ${inspectFacetRaw}${inspectSubQuery ? ` (${inspectSubQuery})` : ''}`
          : 'Open Live Runtime Inspector (plugins, hooks, tools, MethodSpecs, config, trace, *scratch*)',
        aliases: ['inspect', '/inspect'],
        keywords: [
          'inspect', 'inspector', 'runtime', 'settings', 'plugins', 'hooks',
          'tools', 'methods', 'rpc', 'schema', 'config', 'provenance', 'tables', 'trace', 'scratch',
        ],
        priority: inspectRest ? 78 : 48,
        run: async (runCtx) => {
          if (!inspectFacetRaw) return openInspectorTarget('inspector');
          if (inspectFacetRaw === 'settings') {
            return host.openSettings ? host.openSettings() : false;
          }
          if (knownFacets.has(inspectFacetRaw)) {
            const spec = inspectSubQuery
              ? `inspector:${inspectFacetRaw}:${inspectSubQuery}`
              : `inspector:${inspectFacetRaw}`;
            return openInspectorTarget(spec);
          }
          const wins = runCtx.tmuxCtx?.sess?.windows || [];
          const match = wins.find(
            (w) =>
              (w.name || '').toLowerCase() === inspectFacetRaw ||
              w.id.toLowerCase() === inspectFacetRaw,
          );
          if (match && runCtx.tmuxCtx) {
            await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: match.id });
            return true;
          }
          return openInspectorTarget(`inspector:tools:${inspectRest}`);
        },
      });

      const describeSpecs: ReadonlyArray<{
        key: string;
        facet: string;
        noun: string;
        subtitle: string;
        keywords: string[];
      }> = [
        {
          key: 'f',
          facet: 'tools',
          noun: 'tools',
          subtitle: 'Describe registered tools, door classes & JSON Schemas (C-h f)',
          keywords: ['c-h f', 'describe-function', 'describe tool', 'inspect tools', 'schema', 'door'],
        },
        {
          key: 'm',
          facet: 'methods',
          noun: 'methods',
          subtitle: 'Describe JSON-RPC 2.0 MethodSpecs & input/output schemas (C-h m)',
          keywords: ['c-h m', 'describe-method', 'inspect methods', 'methodspec', 'rpc'],
        },
        {
          key: 'h',
          facet: 'hooks',
          noun: 'hooks',
          subtitle: 'Describe registered event hooks & priority firing order (C-h h)',
          keywords: ['c-h h', 'describe-hooks', 'inspect hooks', 'callbacks', 'events'],
        },
        {
          key: 'c',
          facet: 'config',
          noun: 'config',
          subtitle: 'Describe effective config & layered provenance stack (C-h c)',
          keywords: ['c-h c', 'describe-config', 'inspect config', 'provenance', 'overrides'],
        },
        {
          key: 'p',
          facet: 'plugins',
          noun: 'plugins',
          subtitle: 'Describe active out-of-process plugins & capabilities (C-h p)',
          keywords: ['c-h p', 'describe-plugins', 'inspect plugins', 'capabilities'],
        },
        {
          key: 't',
          facet: 'trace',
          noun: 'trace',
          subtitle: 'Open live turn & Store event trace correlated to hooks (C-h t)',
          keywords: ['c-h t', 'describe-trace', 'inspect trace', 'live events'],
        },
        {
          key: 's',
          facet: 'scratch',
          noun: 'scratch',
          subtitle: 'Open *scratch* dry-run RPC, tool & rolled-back Store explorer (C-h s)',
          keywords: ['c-h s', 'scratch', '*scratch*', 'dry-run', 'inspect scratch', 'simulate'],
        },
      ];
      for (const ds of describeSpecs) {
        const chPrefix = `c-h ${ds.key}`;
        const chQuery = qLower.startsWith(`${chPrefix} `) ? q.slice(chPrefix.length + 1).trim() : '';
        out.push({
          id: `cmd:inspect-${ds.facet}`,
          kind: 'cmd',
          title: chQuery ? `/inspect ${ds.noun} ${chQuery}` : `/inspect ${ds.noun}`,
          subtitle: ds.subtitle,
          shortcut: `C-h ${ds.key}`,
          aliases: [
            `inspect ${ds.noun}`,
            chPrefix,
            `ctrl+h ${ds.key}`,
            ...(ds.facet === 'scratch' ? ['scratch', '/scratch', '*scratch*'] : []),
          ],
          keywords: ['inspect', 'describe', 'c-h', ds.noun, ...ds.keywords],
          priority: chQuery ? 85 : qLower.startsWith('c-h') || qLower.startsWith('inspect') ? 60 : 38,
          run: () =>
            openInspectorTarget(
              chQuery ? `inspector:${ds.facet}:${chQuery}` : `inspector:${ds.facet}`,
            ),
        });
      }

      const taskArg = qLower.startsWith('task ') ? q.slice(5).trim() : '';
      if (taskArg || !qLower || 'task'.startsWith(qLower)) {
        out.push({
          id: 'cmd:task',
          kind: 'cmd',
          title: taskArg ? `/task ${taskArg}` : '/task <title>',
          subtitle: taskArg ? `Create task: ${taskArg}` : 'Create a Store task node',
          autocomplete: taskArg ? `/task ${taskArg}` : '/task ',
          aliases: ['task'],
          keywords: ['task', 'create', 'todo'],
          priority: taskArg ? 80 : 35,
          run: async () => {
            if (!taskArg) {
              host.toast('Provide a task title after /task', 'warn');
              return false;
            }
            const res = await host.api<{ error?: string }>('/api/node', {
              body: { tags: ['task'], body: { title: taskArg, status: 'open' } },
            });
            host.toast(
              res.ok ? `Created task: ${taskArg}` : res.data?.error || 'Create failed',
              res.ok ? 'ok' : 'err',
            );
            if (res.ok) await host.refresh();
            return res.ok;
          },
        });
      }

      const winArg = qLower.startsWith('window ') ? qLower.slice(7).trim() : '';
      if (winArg) {
        const wins = ctx.tmuxCtx?.sess?.windows || [];
        for (const w of wins) {
          const label = (w.name || w.id || '').trim();
          if (label.toLowerCase().includes(winArg) || w.id.toLowerCase().includes(winArg)) {
            out.push({
              id: `cmd:window:${w.id}`,
              kind: 'cmd',
              title: `/window ${label}`,
              subtitle: `Switch to window ${w.id}`,
              priority: 65,
              run: async (runCtx) => {
                if (!runCtx.tmuxCtx) return false;
                await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: w.id });
                return true;
              },
            });
          }
        }
      }

      return out;
    },
  });

  // 3. Windows & Views (> prefix or general match)
  api.registerProvider({
    id: 'builtin:windows-and-views',
    label: 'Windows & Views (>)',
    category: 'views',
    defaultEnabled: true,
    priority: 40,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      const isPrefixed = /^[:/>@#]/.test(trimmed);
      if (isPrefixed && !trimmed.startsWith('>')) return [];
      const wins = ctx.tmuxCtx?.sess?.windows || [];
      const cache = host.getWindowsCache?.();
      const savedWins = cache?.length ? cache : ctx.state.windows || [];
      const out: CommandItem[] = [];

      for (const w of wins) {
        const panesSummary = host
          .extractPanes(w.root)
          .slice(0, 3)
          .map((p) => p.title || p.kind)
          .join(', ');
        const name = w.name || w.id;
        out.push({
          id: `win:${w.id}`,
          kind: 'win',
          title: name,
          subtitle: `Window · ${panesSummary || w.id}`,
          aliases: [`>${name}`, w.id],
          keywords: [w.id, name, panesSummary],
          windowId: w.id,
          priority: 62,
          run: async (runCtx) => {
            if (!runCtx.tmuxCtx) return false;
            await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: w.id });
            host.pushNav?.({ label: name, windowId: w.id });
            return true;
          },
        });
      }

      for (const sw of savedWins) {
        if (!sw || !sw.id || wins.some((w) => w.id === sw.id || w.name === sw.title)) continue;
        const title = sw.title || sw.id;
        out.push({
          id: `saved-win:${sw.id}`,
          kind: 'win',
          title,
          subtitle: `Saved window · ${(sw.panes || []).length} pane(s)`,
          aliases: [`>${title}`, sw.id],
          keywords: [title, sw.id, 'saved'],
          priority: 52,
          run: async () => {
            const res = await host.api<{ snapshot?: unknown; error?: string }>(
              '/api/windows/activate',
              { body: { id: sw.id } },
            );
            if (res.ok && res.data?.snapshot && host.applySnapshot) {
              host.applySnapshot(res.data.snapshot, true);
              host.pushNav?.({ label: title, windowId: sw.id });
              return true;
            }
            host.toast(res.data?.error || 'Could not open saved window', 'err');
            return false;
          },
        });
      }

      for (const vk of PRESET_VIEWS) {
        out.push({
          id: `view:${vk.layout}`,
          kind: 'view',
          title: vk.title,
          subtitle: vk.subtitle,
          aliases: [`>${vk.title}`, vk.layout],
          keywords: [vk.title, vk.subtitle, ...vk.kinds],
          priority: 56,
          run: async (runCtx) => {
            const curWins = runCtx.tmuxCtx?.sess?.windows || [];
            const liveWin = curWins.find((w) => (w.name || '').toLowerCase() === vk.title.toLowerCase());
            if (liveWin && runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: liveWin.id });
              return true;
            }
            const existing = core.findPaneByKinds(curWins, vk.kinds);
            if (existing && runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: existing.win.id });
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-pane', target: existing.pane.id });
              return true;
            }
            if (vk.layout === 'preset:settings' && host.openSettings) {
              return host.openSettings();
            }
            if (runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'apply-layout', target: vk.layout });
              return true;
            }
            return false;
          },
        });
      }

      return out;
    },
  });

  // 3b. Open Panes (opt-in so view switching stays concise by default)
  api.registerProvider({
    id: 'builtin:panes',
    label: 'Open Panes',
    category: 'views',
    defaultEnabled: false,
    explicitPrefix: '>',
    priority: 35,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      const isPrefixed = /^[:/>@#]/.test(trimmed);
      if (isPrefixed && !trimmed.startsWith('>')) return [];
      const wins = ctx.tmuxCtx?.sess?.windows || [];
      const out: CommandItem[] = [];
      const seenPaneKinds = new Set<string>();
      for (const w of wins) {
        const wName = (w.name || w.id || '').trim();
        for (const p of host.extractPanes(w.root)) {
          const kind = (p.kind || '').trim();
          const title = (p.title || kind || p.id).trim();
          if (!title || seenPaneKinds.has(`${w.id}:${title.toLowerCase()}`)) continue;
          seenPaneKinds.add(`${w.id}:${title.toLowerCase()}`);
          out.push({
            id: `pane:${p.id}`,
            kind: 'view',
            badge: 'pane',
            title,
            subtitle: `Pane in ${wName} · ${kind}`,
            aliases: [`>${title}`, kind].filter(Boolean),
            keywords: [title, kind, wName, p.id],
            windowId: w.id,
            priority: 58,
            run: async (runCtx) => {
              if (!runCtx.tmuxCtx) return false;
              if (runCtx.tmuxCtx.win?.id !== w.id) {
                await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: w.id });
              }
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-pane', target: p.id });
              host.pushNav?.({ label: title, windowId: w.id });
              return true;
            },
          });
        }
      }
      return out;
    },
  });

  // 4. Agents (@ prefix)
  api.registerProvider({
    id: 'builtin:agents',
    label: 'Agents (@)',
    category: 'objects',
    defaultEnabled: true,
    priority: 30,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      const isPrefixed = /^[:/>@#]/.test(trimmed);
      if (isPrefixed && !trimmed.startsWith('@')) return [];
      const agents = Array.isArray(ctx.state.agents) ? ctx.state.agents : [];
      return agents.map((a) => {
        const aid = String(a.id || '');
        const role = host.agentRole(a) || 'agent';
        const status = String(a.status || 'unknown');
        return {
          id: `agent:${aid}`,
          kind: 'agent',
          title: `@${aid}`,
          subtitle: `${role} · ${status}`,
          aliases: [aid, `@${aid}`],
          keywords: [aid, role, status],
          priority: 25,
          run: async (runCtx) => {
            const wins = runCtx.tmuxCtx?.sess?.windows || [];
            const dest = core.findPaneByKinds(wins, ['agent-manager', 'agent-detail', 'agents']);
            if (dest && runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: dest.win.id });
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-pane', target: dest.pane.id });
              await runCtx.tmuxCtx.runCmd({
                cmd: 'set-pane-spec',
                target: dest.pane.id,
                spec: { ...(dest.pane.spec || {}), agent_id: aid },
              });
            }
            host.pushNav?.({
              label: `@${aid}`,
              windowId: dest?.win.id || runCtx.windowId || '',
              focusAgentId: aid,
            });
            return true;
          },
        };
      });
    },
  });

  // 5. Tags (# prefix, opt-in so high-cardinality tags stay quiet unless enabled; '#' wakes it)
  api.registerProvider({
    id: 'builtin:tags',
    label: 'Tags (#)',
    category: 'objects',
    defaultEnabled: false,
    explicitPrefix: '#',
    priority: 25,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      const isPrefixed = /^[:/>@#]/.test(trimmed);
      if (isPrefixed && !trimmed.startsWith('#')) return [];
      const tags = Array.isArray(ctx.state.tags) ? ctx.state.tags : [];
      return tags.map((t) => {
        const tname = String(t.name || '');
        return {
          id: `tag:${tname}`,
          kind: 'tag',
          title: `#${tname}`,
          subtitle: `${t.count} item(s)`,
          aliases: [tname, `#${tname}`],
          keywords: [tname].filter(Boolean),
          priority: 20,
          run: async (runCtx) => {
            const wins = runCtx.tmuxCtx?.sess?.windows || [];
            const dest = core.findPaneByKinds(wins, ['nodes']);
            if (dest && runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: dest.win.id });
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-pane', target: dest.pane.id });
              await runCtx.tmuxCtx.runCmd({
                cmd: 'set-pane-spec',
                target: dest.pane.id,
                spec: { ...(dest.pane.spec || {}), filter_tag: tname },
              });
            }
            host.pushNav?.({
              label: `#${tname}`,
              windowId: dest?.win.id || runCtx.windowId || '',
              focusTag: tname,
            });
            return true;
          },
        };
      });
    },
  });

  // 6. Store nodes quick-jump
  api.registerProvider({
    id: 'builtin:nodes',
    label: 'Store Nodes',
    category: 'objects',
    defaultEnabled: true,
    priority: -10,
    provide: (query, ctx) => {
      const trimmed = query.trim();
      if (!trimmed || /^[:/>@#]/.test(trimmed)) return [];
      const nodes = Array.isArray(ctx.state.nodes) ? ctx.state.nodes : [];
      const out: CommandItem[] = [];
      for (const n of nodes) {
        const ntags = Array.isArray(n.tags) ? n.tags : [];
        if (
          n.deleted ||
          ntags.some((t) => t === 'message' || t === 'actor' || t === 'agent' || t === 'human')
        ) {
          continue;
        }
        const b = n.body || {};
        const title = String(b.title || b.summary || n.id || '').trim();
        const isProject = ntags.includes('project');
        const primaryTag = isProject ? 'project' : ntags[0] || 'node';
        out.push({
          id: `node:${n.id}`,
          kind: primaryTag,
          title: title || n.id,
          subtitle: `${n.id} · ${String(b.status || 'open')}`,
          keywords: [n.id, ...ntags, title, String(b.status || '')],
          focusNodeId: n.id,
          priority: -10,
          run: async (runCtx) => {
            const wins = runCtx.tmuxCtx?.sess?.windows || [];
            const dest = isProject
              ? core.findPaneByKinds(wins, ['project-detail', 'projects'])
              : core.findPaneByKinds(wins, ['node-detail', 'nodes']);
            if (dest && runCtx.tmuxCtx) {
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-window', target: dest.win.id });
              await runCtx.tmuxCtx.runCmd({ cmd: 'select-pane', target: dest.pane.id });
              await runCtx.tmuxCtx.runCmd({
                cmd: 'set-pane-spec',
                target: dest.pane.id,
                spec: isProject
                  ? { ...(dest.pane.spec || {}), project_id: n.id }
                  : { ...(dest.pane.spec || {}), selected_node_id: n.id },
              });
            }
            host.pushNav?.({
              label: title.length > 26 ? `${title.slice(0, 24)}…` : title,
              windowId: dest?.win.id || runCtx.windowId || '',
              focusNodeId: isProject ? undefined : n.id,
              focusProjectId: isProject ? n.id : undefined,
            });
            return true;
          },
        });
      }
      return out;
    },
  });

  // 6b. Live .tmux bind-key layout bindings
  api.registerProvider({
    id: 'builtin:tmux-bindings',
    label: 'Layout Bindings',
    category: 'commands',
    defaultEnabled: true,
    priority: 58,
    provide: () => {
      const tb = host.tmuxState?.()?.state?.bindings;
      if (!tb || typeof tb !== 'object') return [];
      const out = [];
      for (const b of Object.values(tb)) {
        const cmd = String(b?.command || '').trim();
        const chord = String(b?.chord || '').trim();
        if (!cmd || !chord) continue;
        const title = String(b?.title || '').trim() || cmd;
        out.push({
          id: `tmux-bind:${chord}`,
          kind: 'command',
          title,
          subtitle: `Layout binding · ${cmd}`,
          shortcut: chord,
          keywords: [title, cmd, chord, 'tmux', 'bind-key'],
          run: async () => {
            if (!host.runCmd) return false;
            await host.runCmd(cmd);
            return true;
          },
        });
      }
      return out;
    },
  });

  // Sync dynamic plugin command/object providers from initial and live store snapshots.
  syncDynamicPluginProviders(host.getState());
  if (typeof window !== 'undefined') {
    window.addEventListener('imp-store-state', () => {
      syncDynamicPluginProviders(host.getState());
    });
  }
}
