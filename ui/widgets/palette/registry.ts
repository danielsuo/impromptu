import {createSourcesController} from './sources';
import type {PaletteHostAdapter} from './types';

function nonEmptyStr(v: unknown): string | undefined {
  return typeof v === 'string' && v.trim() ? v.trim() : undefined;
}

function isPromiseLike(v: unknown): v is Promise<CommandItem[]> {
  return Boolean(v && typeof (v as Promise<CommandItem[]>).then === 'function');
}

function scoreItem(
  item: CommandItem,
  trimmedLower: string,
  q: string,
  prefixed: boolean,
): number {
  if (!trimmedLower) {
    return 100 + (item.priority ?? 0);
  }
  const idLower = (item.id || '').toLowerCase();
  const titleLower = (item.title || '').toLowerCase();
  const aliasesLower = (item.aliases || []).map((a) => a.toLowerCase());
  const keywordsLower = (item.keywords || []).map((k) => k.toLowerCase()).join(' ');
  const subLower = `${item.subtitle || ''} ${item.description || ''}`.toLowerCase();

  if (prefixed) {
    const modePrefix = trimmedLower[0];
    if (modePrefix === '>' && item.kind !== 'win' && item.kind !== 'view' && !titleLower.startsWith('>')) {
      return -1;
    }
    if (
      modePrefix === '@' &&
      item.kind !== 'agent' &&
      !titleLower.startsWith('@') &&
      !aliasesLower.some((a) => a.startsWith('@'))
    ) {
      return -1;
    }
    if (
      modePrefix === '#' &&
      item.kind !== 'tag' &&
      !titleLower.startsWith('#') &&
      !aliasesLower.some((a) => a.startsWith('#'))
    ) {
      return -1;
    }
    if (
      modePrefix === '/' &&
      item.kind !== 'cmd' &&
      !titleLower.startsWith('/') &&
      !aliasesLower.some((a) => a.startsWith('/'))
    ) {
      return -1;
    }
    if (
      modePrefix === ':' &&
      !titleLower.startsWith(':') &&
      !aliasesLower.some((a) => a.startsWith(':')) &&
      !idLower.startsWith('tmux:')
    ) {
      return -1;
    }
  }

  const terms = q ? [q, trimmedLower] : [trimmedLower];
  let best = -1;
  for (const term of terms) {
    if (!term) continue;
    if (idLower === term || titleLower === term || aliasesLower.includes(term)) {
      best = Math.max(best, 1000);
    } else if (
      idLower.startsWith(term) ||
      titleLower.startsWith(term) ||
      aliasesLower.some((a) => a.startsWith(term))
    ) {
      best = Math.max(best, 600);
    } else if (
      idLower.includes(term) ||
      titleLower.includes(term) ||
      aliasesLower.some((a) => a.includes(term)) ||
      keywordsLower.includes(term)
    ) {
      best = Math.max(best, 300);
    } else if (subLower.includes(term)) {
      best = Math.max(best, 150);
    }
  }
  if (!q && prefixed) {
    best = Math.max(best, 200);
  }
  return best >= 0 ? best + (item.priority ?? 0) : -1;
}

function rankCommands(
  candidates: Array<{ item: CommandItem; defaultPriority: number }>,
  trimmed: string,
): CommandItem[] {
  const prefixed = /^[:/>@#]/.test(trimmed);
  const q = (prefixed ? trimmed.slice(1) : trimmed).trim().toLowerCase();
  const trimmedLower = trimmed.toLowerCase();

  const collected: Array<{ item: CommandItem; score: number; order: number }> = [];
  const seenIds = new Set<string>();
  let order = 0;

  for (const { item, defaultPriority } of candidates) {
    const id = nonEmptyStr(item.id);
    if (id && seenIds.has(id)) continue;
    const withPrio = item.priority === undefined ? { ...item, priority: defaultPriority } : item;
    const sc = scoreItem(withPrio, trimmedLower, q, prefixed);
    if (sc < 0) continue;
    if (id) seenIds.add(id);
    collected.push({ item: withPrio, score: sc, order: order++ });
  }

  collected.sort((a, b) => (b.score !== a.score ? b.score - a.score : a.order - b.order));
  return collected.map((entry) => entry.item);
}

/** Creates the Command Palette registry, ranking engine, and context builder. */
export function createCommandRegistry(
  host: PaletteHostAdapter,
  getShortcuts: () => ImpShortcutsApi | null,
): ImpCommandPaletteCore {
  const commandsMap = new Map<string, CommandItem>();
  const providersMap = new Map<string, CommandProvider>();
  const fallbackHandlers: CommandFallbackHandler[] = [];
  let defaultFallback: CommandFallbackHandler | null = null;
  let latestCtx: TmuxWidgetContext | null = null;
  let nextAnonId = 1;
  const sources = createSourcesController(() => Array.from(providersMap.values()));

  function findPaneByKinds(
    wins: TmuxWindowRef[],
    kinds: string[],
  ): { win: TmuxWindowRef; pane: TmuxPane } | null {
    for (const k of kinds) {
      for (const w of wins) {
        const hit = host.extractPanes(w.root).find((p) => p.kind === k);
        if (hit) return { win: w, pane: hit };
      }
    }
    return null;
  }

  function buildContext(rawQuery: string, tmuxCtx?: TmuxWidgetContext | null): CommandContext {
    const activeCtx = tmuxCtx || latestCtx;
    const st = host.getState();
    const win = activeCtx?.win || null;
    const winPanes = win ? host.extractPanes(win.root) : [];
    const activePane = winPanes.find((p) => p.id === win?.active_pane) || winPanes[0] || null;

    let selectedAgent = nonEmptyStr(activePane?.spec?.agent_id) || nonEmptyStr(activePane?.spec?.agent);
    if (!selectedAgent) {
      for (const p of winPanes) {
        const cand = nonEmptyStr(p.spec?.agent_id) || nonEmptyStr(p.spec?.agent);
        if (cand) {
          selectedAgent = cand;
          break;
        }
      }
    }

    let selectedModel = nonEmptyStr(activePane?.spec?.model);
    if (!selectedModel && selectedAgent && Array.isArray(st.agents)) {
      const ag = st.agents.find((a) => a.id === selectedAgent);
      selectedModel = nonEmptyStr(ag?.model);
    }
    if (!selectedModel) {
      selectedModel = nonEmptyStr(st.default_model);
    }

    let selectedNodeId =
      nonEmptyStr(activePane?.spec?.selected_node_id) || nonEmptyStr(activePane?.spec?.node_id);
    if (!selectedNodeId) {
      for (const p of winPanes) {
        const cand = nonEmptyStr(p.spec?.selected_node_id) || nonEmptyStr(p.spec?.node_id);
        if (cand) {
          selectedNodeId = cand;
          break;
        }
      }
    }

    let selectedProjectId = nonEmptyStr(activePane?.spec?.project_id);
    if (!selectedProjectId) {
      for (const p of winPanes) {
        const cand = nonEmptyStr(p.spec?.project_id);
        if (cand) {
          selectedProjectId = cand;
          break;
        }
      }
    }

    return {
      query: rawQuery,
      trimmed: rawQuery.trim(),
      rawQuery,
      tmuxCtx: activeCtx || null,
      state: st,
      windowId: nonEmptyStr(win?.id),
      windowTitle: nonEmptyStr(win?.name),
      paneId: nonEmptyStr(activePane?.id),
      paneKind: nonEmptyStr(activePane?.kind),
      selectedAgent,
      selectedModel,
      selectedNodeId,
      selectedProjectId,
    };
  }

  function registerCommand(cmd: CommandItem): () => void {
    const id = nonEmptyStr(cmd.id) || `cmd-${nextAnonId++}`;
    const normalized: CommandItem = { ...cmd, id };
    commandsMap.set(id, normalized);
    return () => {
      if (commandsMap.get(id) === normalized) {
        commandsMap.delete(id);
      }
    };
  }

  function unregisterCommand(id: string): boolean {
    return commandsMap.delete(id);
  }

  function registerProvider(provider: CommandProvider): () => void {
    const id = nonEmptyStr(provider.id) || `provider-${nextAnonId++}`;
    const normalized: CommandProvider = { ...provider, id };
    providersMap.set(id, normalized);
    return () => {
      if (providersMap.get(id) === normalized) {
        providersMap.delete(id);
      }
    };
  }

  function unregisterProvider(id: string): boolean {
    return providersMap.delete(id);
  }

  function collectCommands(
    query = '',
    tmuxCtx?: TmuxWidgetContext | null,
  ): { syncItems: CommandItem[]; asyncBatch: Promise<CommandItem[]> | null } {
    const ctx = buildContext(query, tmuxCtx);
    const trimmed = ctx.trimmed;
    const syncCandidates: Array<{ item: CommandItem; defaultPriority: number }> = [];
    const asyncTasks: Array<Promise<Array<{ item: CommandItem; defaultPriority: number }>>> = [];

    for (const cmd of commandsMap.values()) {
      if (!sources.isItemEnabled(cmd)) continue;
      syncCandidates.push({ item: cmd, defaultPriority: 50 });
    }

    const providers = Array.from(providersMap.values()).sort(
      (a, b) => (b.priority ?? 0) - (a.priority ?? 0),
    );
    for (const p of providers) {
      if (!sources.isProviderEnabled(p, trimmed)) continue;
      const prio = p.priority ?? 0;
      const decorate = (item: CommandItem): CommandItem => ({
        ...item,
        sourceId: item.sourceId || p.id,
        plugin: item.plugin || p.plugin,
        category: item.category || p.category,
      });
      try {
        const res = p.provide(trimmed, ctx);
        if (isPromiseLike(res)) {
          asyncTasks.push(
            res
              .then((arr) =>
                (Array.isArray(arr) ? arr : []).map((item) => ({
                  item: decorate(item),
                  defaultPriority: prio,
                })),
              )
              .catch(() => []),
          );
        } else if (Array.isArray(res)) {
          for (const item of res) {
            syncCandidates.push({ item: decorate(item), defaultPriority: prio });
          }
        }
      } catch {
        // Ignore failing provider so remaining palette commands still render in 0ms.
      }
    }

    const syncItems = rankCommands(syncCandidates, trimmed);
    if (!asyncTasks.length) {
      return { syncItems, asyncBatch: null };
    }
    const asyncBatch = Promise.all(asyncTasks).then((batches) => {
      const merged = [...syncCandidates];
      for (const batch of batches) {
        merged.push(...batch);
      }
      return rankCommands(merged, trimmed);
    });
    return { syncItems, asyncBatch };
  }

  async function listCommands(
    query = '',
    tmuxCtx?: TmuxWidgetContext | null,
  ): Promise<CommandItem[]> {
    const { syncItems, asyncBatch } = collectCommands(query, tmuxCtx);
    if (!asyncBatch) return syncItems;
    return asyncBatch;
  }

  async function runCommand(
    idOrQuery: string,
    tmuxCtx?: TmuxWidgetContext | null,
  ): Promise<boolean> {
    const raw = String(idOrQuery || '').trim();
    if (!raw) return false;
    const ctx = buildContext(raw, tmuxCtx);
    const direct = commandsMap.get(raw);
    if (direct) {
      const res = await direct.run(ctx);
      return res !== false;
    }
    const candidates = await listCommands(raw, tmuxCtx);
    if (!candidates.length) return false;
    const rawLower = raw.toLowerCase();
    const exact = candidates.find(
      (c) =>
        (c.id || '').toLowerCase() === rawLower ||
        c.title.toLowerCase() === rawLower ||
        (c.aliases || []).some((a) => a.toLowerCase() === rawLower),
    );
    const pick = exact || (/^[:/>@#]/.test(raw) ? candidates[0] : undefined);
    if (!pick) return false;
    const res = await pick.run(ctx);
    return res !== false;
  }

  function onFallback(handler: CommandFallbackHandler): () => void {
    fallbackHandlers.push(handler);
    return () => {
      const idx = fallbackHandlers.indexOf(handler);
      if (idx >= 0) fallbackHandlers.splice(idx, 1);
    };
  }

  function resolveFallbackTarget(ctx: CommandContext): string {
    if (ctx.selectedAgent) return `agent:${ctx.selectedAgent}`;
    const agents = Array.isArray(ctx.state.agents) ? ctx.state.agents : [];
    const onlineLead = agents.find(
      (a) => a.status === 'online' && host.agentRole(a) === 'lead',
    );
    if (onlineLead?.id) return `agent:${onlineLead.id}`;
    const anyLead = agents.find((a) => host.agentRole(a) === 'lead');
    if (anyLead?.id) return `agent:${anyLead.id}`;
    return 'role:lead';
  }

  function buildFallbackContext(prompt: string, ctx: CommandContext): CommandFallbackContext {
    return {
      prompt,
      target: resolveFallbackTarget(ctx),
      uiContext: {
        windowId: ctx.windowId,
        windowTitle: ctx.windowTitle,
        paneId: ctx.paneId,
        paneKind: ctx.paneKind,
        selectedAgent: ctx.selectedAgent,
        selectedModel: ctx.selectedModel,
        selectedNodeId: ctx.selectedNodeId,
        selectedProjectId: ctx.selectedProjectId,
        storePath: ctx.state.store_path,
      },
      commandCtx: ctx,
    };
  }

  async function runFallback(
    prompt: string,
    tmuxCtx?: TmuxWidgetContext | null,
  ): Promise<boolean> {
    const trimmed = String(prompt || '').trim();
    if (!trimmed) return false;
    const cmdCtx = buildContext(trimmed, tmuxCtx);
    const fbCtx = buildFallbackContext(trimmed, cmdCtx);
    for (let i = fallbackHandlers.length - 1; i >= 0; i -= 1) {
      const out = await fallbackHandlers[i](fbCtx);
      if (out === true) return true;
      if (out && typeof out === 'object' && out.ok) return true;
    }
    if (defaultFallback) {
      const out = await defaultFallback(fbCtx);
      if (typeof out === 'boolean') return out;
      if (out && typeof out === 'object') return Boolean(out.ok);
    }
    return false;
  }

  function buildFallbackItem(prompt: string, ctx: CommandContext): CommandItem {
    const target = resolveFallbackTarget(ctx);
    const ctxBits: string[] = [];
    if (ctx.selectedModel) ctxBits.push(ctx.selectedModel);
    if (ctx.windowTitle) ctxBits.push(ctx.windowTitle);
    else if (ctx.windowId) ctxBits.push(ctx.windowId);
    return {
      id: 'llm:fallback',
      kind: 'llm',
      title: `Ask ${target}: "${prompt.length > 48 ? `${prompt.slice(0, 46)}…` : prompt}"`,
      subtitle: ctxBits.length ? `LLM fallback · ${ctxBits.join(' · ')}` : 'LLM fallback',
      keywords: [prompt, target],
      priority: -100,
      run: async () => runFallback(prompt, ctx.tmuxCtx),
    };
  }

  async function open(): Promise<void> {
    await getShortcuts()?.openOmni();
  }

  async function close(): Promise<void> {
    await getShortcuts()?.closeOmni();
  }

  async function toggle(): Promise<void> {
    await getShortcuts()?.toggleOmni();
  }

  async function saveActiveWindowToStore(
    ctx: TmuxWidgetContext,
    customTitle?: string,
  ): Promise<boolean> {
    const win = ctx.win;
    if (!win) return false;
    const title = (customTitle || win.name || win.id || 'Saved Window').trim();
    const panes = host.extractPanes(win.root).map((p) => ({
      kind: p.kind,
      title: p.title || p.kind,
      spec: p.spec || undefined,
    }));
    if (!panes.length) {
      host.toast('Active window has no panes to save', 'warn');
      return false;
    }
    const res = await host.api<{ window?: StoreWindowDesc; error?: string }>('/api/windows', {
      body: { title, panes, layout: win.layout || undefined },
    });
    if (!res.ok) {
      host.toast(res.data?.error || 'Save window failed', 'err');
      return false;
    }
    await host.refreshWindows?.();
    host.toast(`Saved window: ${title}`, 'ok');
    return true;
  }

  const api: CommandPaletteApi = {
    registerCommand,
    unregisterCommand,
    registerProvider,
    unregisterProvider,
    listCommands,
    runCommand,
    onFallback,
    runFallback,
    buildContext,
    open,
    close,
    toggle,
    sources: sources.api,
  };

  return {
    api,
    collectCommands,
    setLatestCtx: (ctx: TmuxWidgetContext | null) => {
      latestCtx = ctx;
    },
    getLatestCtx: () => latestCtx,
    resolveFallbackTarget,
    buildFallbackContext,
    buildFallbackItem,
    setDefaultFallback: (handler: CommandFallbackHandler) => {
      defaultFallback = handler;
    },
    findPaneByKinds,
    saveActiveWindowToStore,
  };
}
