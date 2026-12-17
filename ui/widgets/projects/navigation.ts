import { TwoWay, propose } from '@imp/doors';
import type { ProjectItem, ProjectsHostAdapter } from './types';

async function runOptimisticSelectWindow(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  target: string,
): Promise<void> {
  const rollback = host.optimisticSelectWindow(target);
  try {
    await ctx.runCmd({ cmd: 'select-window', target });
  } catch (err) {
    rollback?.();
    throw err;
  }
}

export async function activatePresetWindow(
  host: ProjectsHostAdapter,
  id: string,
  storeId?: string,
): Promise<boolean> {
  const stageEl = host.stageEl();
  stageEl?.classList.add('is-stage-activating');
  const activateDoor = TwoWay<void, ApiResponse<{ state?: unknown; events?: unknown; error?: string }>>({
    id: 'projects.activate_window',
    label: `Activate window ${id}`,
    capabilities: ['ui.window'],
    run: () =>
      host.api<{ state?: unknown; events?: unknown; error?: string }>('/api/windows/activate', {
        body: { id, store_id: storeId },
        skipStateRefresh: true,
      }),
  });
  try {
    const outcome = await propose(activateDoor, undefined);
    if (!outcome.ok) return false;
    const r = outcome.value;
    if (r.ok) {
      host.applySnapshot(r.data, true);
      return true;
    }
    if (r.data?.error) host.toast(r.data.error, 'err');
    return false;
  } finally {
    stageEl?.classList.remove('is-stage-activating');
  }
}

function sessionWindows(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext | undefined,
): TmuxWindowRef[] {
  const live = host.tmuxState?.();
  if (live?.sessions?.length) {
    const curSess =
      live.sessions.find((s) => s.id === (ctx?.sess?.id || live.active_session)) ||
      live.sessions[0];
    if (curSess?.windows?.length) return curSess.windows;
  }
  if (ctx?.sess?.windows?.length) return ctx.sess.windows;
  const st = ctx?.state as { active_session?: string; sessions?: TmuxSessionRef[] } | undefined;
  const sess = st?.sessions?.find((s) => s.id === st.active_session) || st?.sessions?.[0];
  return sess?.windows || [];
}

function findWindowByNameOrKind(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext | undefined,
  names: string[],
  paneKinds: string[],
): { winId: string; paneId?: string } | null {
  const wins = sessionWindows(host, ctx);
  for (const name of names) {
    const w = wins.find((win) => String(win.name || '').toLowerCase() === name.toLowerCase());
    if (w) {
      const hit = host.extractPanes(w.root).find((p) => paneKinds.includes(p.kind));
      return { winId: w.id, paneId: hit?.id || w.active_pane };
    }
  }
  for (const kind of paneKinds) {
    for (const w of wins) {
      const hit = host.extractPanes(w.root).find((p) => p.kind === kind);
      if (hit) return { winId: w.id, paneId: hit.id };
    }
  }
  return null;
}

export async function jumpToWindow(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  names: string[],
  paneKinds: string[],
): Promise<void> {
  const dest = findWindowByNameOrKind(host, ctx, names, paneKinds);
  if (!dest) {
    host.toast(`Window '${names[0]}' not open in current session`, 'warn');
    return;
  }
  if (dest.paneId) {
    const rollback =
      ctx.win?.id !== dest.winId ? host.optimisticSelectWindow(dest.winId) : undefined;
    try {
      await ctx.runCmd({ cmd: 'select-pane', target: dest.paneId });
    } catch (err) {
      rollback?.();
      throw err;
    }
    return;
  }
  if (ctx.win?.id !== dest.winId) {
    await runOptimisticSelectWindow(host, ctx, dest.winId);
  }
}

export async function jumpToWorkNode(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  nodeId: string,
): Promise<void> {
  const dest = findWindowByNameOrKind(
    host,
    ctx,
    ['Project Work', 'Work', 'Impromptu'],
    ['node-detail', 'nodes'],
  );
  if (dest && ctx.win?.id !== dest.winId) {
    await runOptimisticSelectWindow(host, ctx, dest.winId);
  }
  await ctx.emit(
    'pane.select',
    { window: dest?.winId || ctx.win.id, pane: dest?.paneId || 'p4', node_id: nodeId },
    10,
  );
}

async function tryFocusOrActivatePreset(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  names: string[],
  preferredKinds: string[],
  presetId: string,
  savedWindowId: string,
  savedTitle: string,
): Promise<boolean> {
  const wins = sessionWindows(host, ctx);
  const direct = wins.find((w) => names.includes(String(w.name || '').toLowerCase()));
  if (direct) {
    const panes = host.extractPanes(direct.root);
    const hit =
      preferredKinds.map((k) => panes.find((pane) => pane.kind === k)).find(Boolean) || panes[0];
    if (hit) {
      const prevPane = direct.active_pane;
      direct.active_pane = hit.id;
      const rollback =
        ctx.win?.id !== direct.id ? host.optimisticSelectWindow(direct.id) : undefined;
      try {
        await ctx.runCmd({ cmd: 'select-pane', target: hit.id });
      } catch (err) {
        direct.active_pane = prevPane;
        rollback?.();
        throw err;
      }
    } else if (ctx.win?.id !== direct.id) {
      await runOptimisticSelectWindow(host, ctx, direct.id);
    }
    return true;
  }

  const cache = host.windowsCache();
  const savedWins = cache.length ? cache : host.state().windows || [];
  const saved = savedWins.find(
    (sw) =>
      (presetId && sw.id === presetId) ||
      sw.id === savedWindowId ||
      String(sw.title || '').toLowerCase() === savedTitle.toLowerCase(),
  );
  if (saved) {
    return activatePresetWindow(host, saved.id, saved.store_id);
  }
  return false;
}

export async function openProjectLayout(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  p: ProjectItem,
  preferredKinds: string[] = ['nodes', 'node-detail', 'conversation', 'health', 'roadmap'],
): Promise<void> {
  if (
    await tryFocusOrActivatePreset(
      host,
      ctx,
      [p.title.toLowerCase(), p.slug.toLowerCase()],
      preferredKinds,
      p.slug === 'impromptu' ? 'preset:impromptu' : '',
      `window-${p.slug}`,
      p.title,
    )
  ) {
    return;
  }

  if (p.slug !== 'impromptu' && p.is_active_store) {
    await ctx.runCmd({
      cmd: 'new-window',
      session: ctx.sess?.id || null,
      name: p.title,
      pane_kind: 'nodes',
      pane_title: 'Requests & Tasks',
      pane_spec: { scope: 'work', project_id: p.id },
    });
    await ctx.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'horizontal',
      ratio: 0.34,
      pane_kind: 'node-detail',
      pane_title: 'Ideas & Detail',
    });
    await ctx.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'horizontal',
      ratio: 0.5,
      pane_kind: 'health',
      pane_title: 'Code Health',
    });
    await ctx.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'vertical',
      ratio: 0.48,
      pane_kind: 'roadmap',
      pane_title: 'Features & Roadmap',
    });
    return;
  }

  await jumpToWindow(host, ctx, ['Impromptu', 'Work'], preferredKinds);
}

export async function openWorkLayout(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  p: ProjectItem,
  preferredKinds: string[] = ['nodes', 'node-detail', 'conversation'],
): Promise<void> {
  const names =
    p.slug === 'impromptu'
      ? ['project work', 'work']
      : [`${p.title.toLowerCase()} work`, 'project work', 'work'];
  if (
    await tryFocusOrActivatePreset(
      host,
      ctx,
      names,
      preferredKinds,
      p.slug === 'impromptu' ? 'preset:project-work' : '',
      `window-${p.slug}-work`,
      'project work',
    )
  ) {
    return;
  }

  if (p.slug !== 'impromptu' && p.is_active_store) {
    await ctx.runCmd({
      cmd: 'new-window',
      session: ctx.sess?.id || null,
      name: `${p.title} Work`,
      pane_kind: 'nodes',
      pane_title: 'Outstanding Tasks',
      pane_spec: { scope: 'outstanding', project_id: p.id },
    });
    await ctx.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'horizontal',
      ratio: 0.32,
      pane_kind: 'node-detail',
      pane_title: 'Task / Detail',
    });
    await ctx.runCmd({
      cmd: 'split-window',
      target: null,
      dir: 'horizontal',
      ratio: 0.5,
      pane_kind: 'conversation',
      pane_title: 'Conversations',
    });
    return;
  }

  await jumpToWindow(host, ctx, ['Project Work', 'Work', 'Impromptu'], preferredKinds);
}

export async function openChannelsLayout(
  host: ProjectsHostAdapter,
  ctx: TmuxWidgetContext,
  preferredKinds: string[] = ['channel-feed', 'channels', 'thread'],
): Promise<void> {
  if (
    await tryFocusOrActivatePreset(
      host,
      ctx,
      ['channels'],
      preferredKinds,
      'preset:channels',
      'window-channels',
      'Channels',
    )
  ) {
    return;
  }
  if (await activatePresetWindow(host, 'preset:channels')) return;
  await jumpToWindow(host, ctx, ['Channels'], preferredKinds);
}
