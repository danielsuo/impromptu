// Unit tests for plugins/tasks/ui (specs/tasks.md).
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const TASKS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(TASKS_UI, '..', '..', '..');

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

const [reactive, tasksMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('../index.ts'),
]);

describe('plugins/tasks/ui nav slot & badge watcher (M2.1)', () => {
  it('1. maintains strict plugin isolation (zero cross-plugin imports)', () => {
    const src = readFileSync(resolve(TASKS_UI, 'index.ts'), 'utf8');
    assert.equal(/\.\.\/\.\.\/(swarm|models|workbench)\b/.test(src), false, 'zero cross-plugin imports');
    assert.equal(/import\s+[^;]*\bfrom\s+['"]@plugin\//.test(src), false, 'zero @plugin/* imports');
  });

  it('2. projects all 7 [plugins.tasks.badge] presets, tone overrides, cap, and TaskBadgeSummary payloads', () => {
    const legacy = tasksMod.parseTasksSummaryPayload({ waiting_on_you: 2, active: 5, total: 9 });
    assert.ok(legacy);

    // 0) in_progress (default)
    assert.equal(tasksMod.normalizeTasksBadgePreset(undefined), 'in_progress');
    assert.equal(tasksMod.normalizeTasksBadgePreset('unknown'), 'in_progress');
    assert.equal(tasksMod.resolveTasksBadgePresetFromSettings(null), 'in_progress');

    // 1) needs_decision
    const nd = tasksMod.buildTasksBadgeIndicator(legacy, 'needs_decision');
    assert.deepEqual(nd, {
      tone: 'warn',
      count: 2,
      cap: 99,
      tooltip: 'Tasks · 2 waiting on decision',
      ariaLabel: 'Tasks · 2 waiting on decision',
    });

    // 2) attention
    const attSummary = tasksMod.parseTasksSummaryPayload({
      count: 4,
      preset: 'attention',
      tone: 'warn',
      cap: 99,
      aria_label: 'Tasks · 4 need attention',
      attention_count: 4,
      proposal_count: 1,
      needs_decision_count: 2,
      active_count: 5,
      open_count: 7,
      truncated: false,
    });
    assert.ok(attSummary);
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(attSummary, 'attention'), {
      tone: 'warn',
      count: 4,
      cap: 99,
      tooltip: 'Tasks · 4 need attention',
      ariaLabel: 'Tasks · 4 need attention',
    });

    // 3) active: counts ONLY active tasks (not waitingOnYou + active), default tone 'accent'
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(attSummary, 'active'), {
      tone: 'accent',
      count: 5,
      cap: 99,
      tooltip: 'Tasks · 5 active',
      ariaLabel: 'Tasks · 5 active',
    });

    // 4) open: neutral tone
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(attSummary, 'open'), {
      tone: 'neutral',
      count: 7,
      cap: 99,
      tooltip: 'Tasks · 7 open',
      ariaLabel: 'Tasks · 7 open',
    });

    // 5) custom: accent tone + matching aria-label
    const nestedCustom = tasksMod.parseTasksSummaryPayload({
      badge: { count: 3, preset: 'custom', custom_count: 3, cap: 9, hidden: false },
    });
    assert.ok(nestedCustom);
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(nestedCustom, 'custom'), {
      tone: 'accent',
      count: 3,
      cap: 9,
      tooltip: 'Tasks · 3 matching',
      ariaLabel: 'Tasks · 3 matching',
    });

    // 6) none: always 0, neutral, 'Tasks'
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(attSummary, 'none'), {
      tone: 'neutral',
      count: 0,
      cap: 99,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });

    // Explicit non-'auto' tone & cap override
    const overridden = tasksMod.buildTasksBadgeIndicator(attSummary, {
      preset: 'active',
      tone: 'danger',
      cap: 25,
      hasExplicitPreset: true,
      hasExplicitTone: true,
      hasExplicitCap: true,
    });
    assert.equal(overridden?.tone, 'danger');
    assert.equal(overridden?.cap, 25);
    assert.equal(overridden?.count, 5);

    // When settings have not hydrated yet (hasExplicitPreset=false), server summary.preset is preserved.
    const unhydratedCfg = tasksMod.resolveTasksBadgeConfigFromSettings(null);
    assert.equal(unhydratedCfg.hasExplicitPreset, false);
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(nestedCustom, unhydratedCfg), {
      tone: 'accent',
      count: 3,
      cap: 9,
      tooltip: 'Tasks · 3 matching',
      ariaLabel: 'Tasks · 3 matching',
    });
  });

  it('3. degrades gracefully on 404, re-fetches on [plugins.tasks.badge.*] settings changes & store_id switches', async () => {
    let status = 404;
    let payload: Record<string, unknown> = {};
    const fetchedUrls: string[] = [];

    const sync = reactive.signal({
      storeId: 'default',
      phase: 'live' as const,
      lastSeq: 1,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      uiUpdateAvailable: null,
    });
    const view = reactive.signal('chat');
    const settingsSnapshot = reactive.signal<unknown>({
      sections: [
        {
          id: 'tasks',
          fields: [
            { path: 'plugins.tasks.badge.preset', effectiveValue: 'needs_decision' },
            { path: 'plugins.tasks.badge.tone', effectiveValue: 'auto' },
            { path: 'plugins.tasks.badge.cap', effectiveValue: 99 },
            { path: 'plugins.tasks.badge.include_proposals', effectiveValue: true },
          ],
        },
      ],
    });

    const registered: unknown[] = [];
    let unregistered = false;
    let emitDelta: ((ev: import('../tasks_detail.js').TasksStoreDeltaEvent) => void) | null = null;
    const { watcher, dispose } = tasksMod.createTasksNavPlugin({
      client: {
        async fetch(url) {
          fetchedUrls.push(String(url));
          return new Response(status === 200 ? JSON.stringify(payload) : 'not found', {
            status,
            headers: { 'content-type': 'application/json' },
          });
        },
      },
      subscribeStoreDelta: (fn) => { emitDelta = fn as typeof emitDelta; return () => { emitDelta = null; }; },
      state: { sync },
      view,
      settingsSnapshot,
      registerPlugin(contrib) {
        registered.push(contrib);
        return () => { unregistered = true; };
      },
    }, { minRefreshIntervalMs: 0 });

    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(fetchedUrls, ['/api/tasks/summary']);
    assert.equal(watcher.indicator.value?.count, 0, '404 pre-M1.4 falls back cleanly to count = 0');

    // Subsequent chat Store ticks should not spam 404 once endpointMissing is marked.
    sync.value = { ...sync.value, lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(fetchedUrls.length, 1, 'no repeated 404 polling while in chat');

    // Once endpoint is live (canonical TaskBadgeSummary) and user opens Tasks, live badge flips 0 -> 2.
    status = 200;
    payload = {
      count: 2,
      display: '2',
      hidden: false,
      preset: 'needs_decision',
      tone: 'warn',
      cap: 99,
      aria_label: 'Tasks · 2 waiting on decision',
      attention_count: 3,
      proposal_count: 1,
      active_count: 4,
      truncated: false,
    };
    view.value = 'tasks';
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(watcher.indicator.value?.count, 2);
    assert.equal(watcher.indicator.value?.tone, 'warn');

    // Changing [plugins.tasks.badge.*] settings re-fetches even without lastSeq bumping.
    const callsBeforeSettings = fetchedUrls.length;
    payload = {
      count: 4,
      hidden: false,
      preset: 'active',
      tone: 'accent',
      cap: 9,
      aria_label: 'Tasks · 4 active',
      active_count: 4,
    };
    settingsSnapshot.value = {
      sections: [
        {
          id: 'tasks',
          fields: [
            { path: 'plugins.tasks.badge.preset', effectiveValue: 'active' },
            { path: 'plugins.tasks.badge.tone', effectiveValue: 'auto' },
            { path: 'plugins.tasks.badge.cap', effectiveValue: 9 },
            { path: 'plugins.tasks.badge.include_proposals', effectiveValue: false },
          ],
        },
      ],
    };
    await new Promise((r) => setTimeout(r, 90));
    assert.ok(fetchedUrls.length > callsBeforeSettings, 'settings change triggers /api/tasks/summary re-fetch');
    assert.equal(watcher.indicator.value?.count, 4);
    assert.equal(watcher.indicator.value?.tone, 'accent');
    assert.equal(watcher.indicator.value?.cap, 9);

    // Non-default storeId appends ?store_id=... and re-fetches immediately.
    payload = { count: 1, hidden: false, preset: 'active', tone: 'accent', cap: 9, aria_label: 'Tasks · 1 active' };
    sync.value = { ...sync.value, storeId: 'cos/alpha' };
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(fetchedUrls[fetchedUrls.length - 1], '/api/tasks/summary?store_id=cos%2Falpha');
    assert.equal(watcher.indicator.value?.count, 1);

    // Back to 0 on task-scoped Store delta (unrelated raw lastSeq tick does not refetch).
    payload = { count: 0, hidden: true, preset: 'active', tone: 'accent', cap: 9, aria_label: 'Tasks' };
    sync.value = { ...sync.value, lastSeq: 3 };
    emitDelta?.({ kind: 'delta', storeId: 'cos/alpha', ops: [{ kind: 'put_node', node: { id: 'task-1', tags: ['task'] } as never }] });
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(watcher.indicator.value?.count, 0);

    assert.equal(registered.length, 1);
    const regContrib = registered[0] as {
      plugin: string;
      pageHooks: Array<{
        id: string;
        indicator: unknown;
        parseSlashArgs: unknown;
        onUnwindDetail: unknown;
        detailReplyCommandId?: string;
      }>;
      slashAliases: Array<{ slash: string; commandId: string; parseArgs: unknown }>;
    };
    assert.equal(regContrib.plugin, 'tasks');
    assert.equal(regContrib.pageHooks[0]?.id, 'tasks');
    assert.equal(regContrib.pageHooks[0]?.indicator, watcher.indicator);
    assert.equal(regContrib.pageHooks[0]?.parseSlashArgs, tasksMod.parseTasksSlashArgs);
    assert.equal(regContrib.pageHooks[0]?.onUnwindDetail, tasksMod.unwindTasksPageDetail);
    assert.equal(regContrib.pageHooks[0]?.detailReplyCommandId, 'tasks.reply');
    assert.equal(regContrib.slashAliases[0]?.slash, 'task');
    assert.equal(regContrib.slashAliases[0]?.commandId, 'tasks.create');
    assert.equal(regContrib.slashAliases[0]?.parseArgs, tasksMod.parseTaskSlashArgs);

    dispose();
    assert.equal(unregistered, true);
  });

  it('4. projects default blue in_progress + red blocked badge states (none, solo, both, >99 exact aria, none preset, live SSE)', async () => {
    const defaultCfg = tasksMod.resolveTasksBadgeConfigFromSettings(null);
    assert.equal(defaultCfg.preset, 'in_progress');
    assert.equal(defaultCfg.hasExplicitPreset, false);

    // None (0 in_progress, 0 blocked)
    const empty = tasksMod.parseTasksSummaryPayload({
      count: 0,
      hidden: true,
      preset: 'in_progress',
      tone: 'accent',
      cap: 99,
      aria_label: 'Tasks',
      in_progress_count: 0,
      blocked_count: 0,
    });
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(empty, defaultCfg), {
      tone: 'accent',
      count: 0,
      cap: 99,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });

    // in_progress solo
    const ipSolo = tasksMod.parseTasksSummaryPayload({
      count: 3,
      hidden: false,
      preset: 'in_progress',
      tone: 'accent',
      cap: 99,
      aria_label: 'Tasks · 3 in progress',
      in_progress_count: 3,
      blocked_count: 0,
      attention_count: 0,
    });
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(ipSolo, defaultCfg), {
      tone: 'accent',
      count: 3,
      cap: 99,
      tooltip: 'Tasks · 3 in progress',
      ariaLabel: 'Tasks · 3 in progress',
    });
    // default_tab="auto" under in_progress opens global unless attentionCount > 0.
    assert.equal(tasksMod.resolveInitialTasksTab('', 'auto', ipSolo, 3), 'global');

    // blocked solo (primary hidden, secondary danger visible)
    const blkSolo = tasksMod.parseTasksSummaryPayload({
      count: 0,
      hidden: true,
      preset: 'in_progress',
      tone: 'accent',
      cap: 99,
      aria_label: 'Tasks',
      in_progress_count: 0,
      blocked_count: 2,
      attention_count: 1,
    });
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(blkSolo, defaultCfg), {
      tone: 'accent',
      count: 0,
      cap: 99,
      secondary: { tone: 'danger', count: 2, cap: 99 },
      tooltip: 'Tasks · 2 tasks blocked',
      ariaLabel: 'Tasks · 2 tasks blocked',
    });
    assert.equal(tasksMod.resolveInitialTasksTab('', 'auto', blkSolo), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('attention', 'global', blkSolo), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('pipeline', 'global', blkSolo), 'pipeline');
    assert.equal(tasksMod.resolveInitialTasksTab('unknown', 'global', blkSolo), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', blkSolo, 'ws-1'), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', blkSolo, 'batch:83'), 'global');

    // Typed needs_you & waiting_on_me badge presets read needs_you_counts cleanly
    const nySum = tasksMod.parseTasksSummaryPayload({
      preset: 'needs_you',
      count: 5,
      needs_you_counts: { total: 5, decision: 1, review: 1, triage: 2, stalled: 1 },
      running_count: 3,
      done_30m_count: 2,
      done_24h_count: 9,
      merge_train: { in_train_count: 4, unbatched_count: 1, batches: [{ batch_id: '83', phase: 'verifying', task_ids: ['t-1', 't-2', 't-3'], count: 3, started_at_ms: 100 }] },
    });
    assert.equal(nySum?.done30mCount, 2);
    assert.equal(nySum?.done24hCount, 9);
    assert.equal(nySum?.mergeTrain?.batches[0]?.batch_id, '83');
    assert.equal(tasksMod.buildTasksBadgeIndicator(nySum, { ...defaultCfg, preset: 'needs_you', hasExplicitPreset: true })?.count, 5);
    assert.equal(tasksMod.buildTasksBadgeIndicator(nySum, { ...defaultCfg, preset: 'waiting_on_me', hasExplicitPreset: true })?.count, 4);

    // Both simultaneously with >99 values (exact counts preserved in ariaLabel, cap=99 on both)
    const both = tasksMod.parseTasksSummaryPayload({
      in_progress_count: 120,
      blocked_count: 105,
      active_count: 140,
      needs_decision_count: 4,
    });
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(both, defaultCfg), {
      tone: 'accent',
      count: 120,
      cap: 99,
      secondary: { tone: 'danger', count: 105, cap: 99 },
      tooltip: 'Tasks · 120 in progress, 105 tasks blocked',
      ariaLabel: 'Tasks · 120 in progress, 105 tasks blocked',
    });

    // Preset 'none' suppresses both primary and secondary badges.
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(both, 'none'), {
      tone: 'neutral',
      count: 0,
      cap: 99,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });

    // Eager boot fetch on non-tasks view ('chat') + live SSE lastSeq transitions without opening Tasks.
    let payload: Record<string, unknown> = {
      count: 2,
      hidden: false,
      preset: 'in_progress',
      tone: 'accent',
      cap: 99,
      aria_label: 'Tasks · 2 in progress',
      in_progress_count: 2,
      blocked_count: 0,
    };
    const sync = reactive.signal({
      storeId: 'default',
      phase: 'live' as const,
      lastSeq: 10,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      uiUpdateAvailable: null,
    });
    const view = reactive.signal('chat');
    let emitDelta: ((ev: import('../tasks_detail.js').TasksStoreDeltaEvent) => void) | null = null;
    const fireTaskDelta = () => emitDelta?.({ kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id: 'task-1', tags: ['task'] } as never }] });
    const watcher = tasksMod.createTasksSummaryWatcher({
      client: {
        async fetch() {
          return new Response(JSON.stringify(payload), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        },
      },
      subscribeStoreDelta: (fn) => { emitDelta = fn as typeof emitDelta; return () => { emitDelta = null; }; },
      minRefreshIntervalMs: 0,
      state: { sync },
      view,
    });

    await new Promise((r) => setTimeout(r, 25));
    assert.equal(watcher.indicator.value?.count, 2);
    assert.equal(watcher.indicator.value?.tone, 'accent');
    assert.equal(watcher.indicator.value?.secondary, undefined);
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks · 2 in progress');

    // SSE transition: 2 in_progress -> 1 in_progress + 1 blocked while still on 'chat'.
    payload = {
      ...payload,
      count: 1,
      aria_label: 'Tasks · 1 in progress',
      in_progress_count: 1,
      blocked_count: 1,
    };
    sync.value = { ...sync.value, lastSeq: 11 };
    fireTaskDelta();
    await new Promise((r) => setTimeout(r, 95));
    assert.equal(watcher.indicator.value?.count, 1);
    assert.deepEqual(watcher.indicator.value?.secondary, { tone: 'danger', count: 1, cap: 99 });
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks · 1 in progress, 1 task blocked');

    // SSE transition: 0 in_progress + 1 blocked, then both 0 (e.g. blocked task parked/cancelled).
    payload = { ...payload, count: 0, hidden: true, aria_label: 'Tasks', in_progress_count: 0, blocked_count: 1 };
    sync.value = { ...sync.value, lastSeq: 12 };
    fireTaskDelta();
    await new Promise((r) => setTimeout(r, 95));
    assert.equal(watcher.indicator.value?.count, 0);
    assert.deepEqual(watcher.indicator.value?.secondary, { tone: 'danger', count: 1, cap: 99 });
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks · 1 task blocked');

    payload = { ...payload, blocked_count: 0 };
    sync.value = { ...sync.value, lastSeq: 13 };
    fireTaskDelta();
    await new Promise((r) => setTimeout(r, 95));
    assert.equal(watcher.indicator.value?.count, 0);
    assert.equal(watcher.indicator.value?.secondary, undefined);
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks');

    watcher.dispose();
  });

  it('surfaces pending_tool_access_count on nav badge without double-counting attention presets', () => {
    const snap = tasksMod.parseTasksSummaryPayload({
      preset: 'in_progress',
      count: 2,
      hidden: false,
      tone: 'accent',
      cap: 99,
      aria_label: 'Tasks · 2 in progress',
      in_progress_count: 2,
      blocked_count: 0,
      needs_decision_count: 1,
      attention_count: 1,
      pending_tool_access_count: 1,
      needs_you_counts: { decision: 1, review: 0, triage: 0, stalled: 0, total: 1 },
    });
    assert.ok(snap);
    assert.equal(snap.pendingToolAccessCount, 1);

    // Default in_progress shows pending approval in the secondary warn badge.
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(snap, 'in_progress'), {
      tone: 'accent',
      count: 2,
      cap: 99,
      secondary: { tone: 'warn', count: 1, cap: 99 },
      tooltip: 'Tasks · 2 in progress, 1 awaiting approval',
      ariaLabel: 'Tasks · 2 in progress, 1 awaiting approval',
    });

    // Solo pending approval with zero active/blocked tasks uses the `Tasks · ...` prefix.
    const approvalSolo = tasksMod.parseTasksSummaryPayload({
      preset: 'in_progress',
      count: 0,
      hidden: true,
      in_progress_count: 0,
      blocked_count: 0,
      pending_tool_access_count: 1,
    })!;
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(approvalSolo, 'in_progress'), {
      tone: 'accent',
      count: 0,
      cap: 99,
      secondary: { tone: 'warn', count: 1, cap: 99 },
      tooltip: 'Tasks · 1 awaiting approval',
      ariaLabel: 'Tasks · 1 awaiting approval',
    });

    // Combined with blocked tasks, secondary uses danger tone, sums both, and appends to the blocked label.
    const blockedOnly = tasksMod.parseTasksSummaryPayload({
      preset: 'in_progress',
      count: 0,
      hidden: true,
      in_progress_count: 0,
      blocked_count: 2,
    })!;
    const blockedOnlyLabel = tasksMod.buildTasksBadgeIndicator(blockedOnly, 'in_progress')!.ariaLabel;
    assert.ok(blockedOnlyLabel);
    const withBlocked = tasksMod.parseTasksSummaryPayload({
      preset: 'in_progress',
      count: 0,
      hidden: true,
      in_progress_count: 0,
      blocked_count: 2,
      pending_tool_access_count: 1,
    })!;
    assert.deepEqual(tasksMod.buildTasksBadgeIndicator(withBlocked, 'in_progress'), {
      tone: 'accent',
      count: 0,
      cap: 99,
      secondary: { tone: 'danger', count: 3, cap: 99 },
      tooltip: `${blockedOnlyLabel}, 1 awaiting approval`,
      ariaLabel: `${blockedOnlyLabel}, 1 awaiting approval`,
    });

    // Attention/decision presets already fold approvals into primary count (no secondary duplicate).
    for (const preset of ['needs_decision', 'attention', 'needs_you', 'waiting_on_me'] as const) {
      const ind = tasksMod.buildTasksBadgeIndicator(snap, preset);
      assert.equal(ind?.count, 1, preset);
      assert.equal(ind?.tone, 'warn', preset);
      assert.equal(ind?.secondary, undefined, preset);
    }

    // Preset 'none' still hides everything.
    assert.equal(tasksMod.buildTasksBadgeIndicator(snap, 'none')?.count, 0);
    assert.equal(tasksMod.buildTasksBadgeIndicator(snap, 'none')?.secondary, undefined);
  });

  it('6. coalesces same-store in-flight summary refreshes without abort-starvation and aborts on store switch', async () => {
    const sync = reactive.signal({
      storeId: 'default',
      phase: 'live' as const,
      lastSeq: 1,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      uiUpdateAvailable: null,
    });
    const calls: Array<{ url: string; signal?: AbortSignal; resolve: (count: number) => void }> = [];
    let emitDelta: ((ev: import('../tasks_detail.js').TasksStoreDeltaEvent) => void) | null = null;
    const watcher = tasksMod.createTasksSummaryWatcher({
      client: {
        fetch(url, init) {
          return new Promise<Response>((resolve) => {
            calls.push({
              url: String(url),
              ...(init?.signal ? { signal: init.signal } : {}),
              resolve: (count) => resolve(new Response(JSON.stringify({
                count, hidden: false, preset: 'in_progress', tone: 'accent', cap: 99, in_progress_count: count,
              }), { status: 200, headers: { 'content-type': 'application/json' } })),
            });
          });
        },
      },
      subscribeStoreDelta: (fn) => { emitDelta = fn as typeof emitDelta; return () => { emitDelta = null; }; },
      minRefreshIntervalMs: 0,
      state: { sync },
    });

    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 1);

    // Burst of same-store task SSE deltas + explicit refresh while call #1 is in flight: 0 aborts, 1 queued trailing call.
    emitDelta?.({ kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id: 'task-1', tags: ['task'] } as never }] });
    await new Promise((r) => setTimeout(r, 80));
    emitDelta?.({ kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id: 'task-2', tags: ['task'] } as never }] });
    await new Promise((r) => setTimeout(r, 80));
    const trailing = watcher.refresh(false);
    assert.equal(calls.length, 1, 'must not start overlapping same-store summary fetch');
    assert.equal(calls[0]!.signal?.aborted, false, 'must not abort in-flight same-store summary fetch');

    calls[0]!.resolve(2);
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(watcher.indicator.value?.count, 2);
    assert.equal(calls.length, 2, 'runs exactly one coalesced trailing refresh');

    calls[1]!.resolve(5);
    await trailing;
    assert.equal(watcher.indicator.value?.count, 5);
    assert.equal(calls.length, 2);

    // Store switch while a request is in flight aborts the old store immediately.
    void watcher.refresh(false);
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 3);
    sync.value = { ...sync.value, storeId: 'secondary', lastSeq: 0 };
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls[2]!.signal?.aborted, true, 'store switch aborts stale in-flight summary fetch');
    assert.equal(calls.length, 4);
    assert.equal(calls[3]!.url, '/api/tasks/summary?store_id=secondary');
    calls[3]!.resolve(7);
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(watcher.indicator.value?.count, 7);
    watcher.dispose();
  });

  it('7. exposes opt-in tasks.omnibox.go (>) slices & top-level containers prioritized on Tasks view (task-311)', async () => {
    const ac = new AbortController();
    const view = reactive.signal('chat');
    const navs: Array<Readonly<Record<string, unknown>>> = [];
    let queryStarts = 0;
    const taskNodes = reactive.signal({
      items: [
        { id: 'task-10', tags: ['task', 'task:container', 'status:in_progress'], body: { title: 'Plugin pages' }, updated_at: 200 },
        { id: 'task-11', tags: ['task', 'task:container', 'status:todo'], body: { title: 'Nested container' }, updated_at: 190 },
        { id: 'task-12', tags: ['task', 'status:todo'], body: { title: 'Leaf task' }, updated_at: 180 },
        { id: 'task-13', tags: ['task', 'task:container', 'status:done'], body: { title: 'Shipped epic' }, updated_at: 170 },
        { id: 'task-14', tags: ['task', 'task:container', 'status:archived'], body: { title: 'Archived epic' }, updated_at: 160 },
        { id: 'task-15', tags: ['task', 'status:in_progress'], body: { title: 'Edge-only parent' }, updated_at: 150 },
        { id: 'task-16', tags: ['task', 'task:container', 'status:todo'], body: { title: 'Deleted epic' }, deleted: true },
      ],
      total: 7,
      loading: false,
      completeness: 'complete',
    });
    const fakeState = {
      query: () => { queryStarts += 1; return taskNodes; },
      edges: (id: string, dir?: 'out' | 'in', kind?: string) => ({
        peek: () => {
          if (kind !== 'subtask_of') return [];
          if (id === 'task-11' && dir === 'out') return [{ src: 'node:task-11', kind: 'subtask_of', dst: 'node:task-10' }];
          if (id === 'task-15' && dir === 'in') return [{ src: 'node:task-12', kind: 'subtask_of', dst: 'node:task-15' }];
          return [];
        },
        value: [],
      }),
    };

    const disabled = tasksMod.createTasksGoProvider({ signal: ac.signal, view, omniboxConfig: { enabled: false } });
    assert.deepEqual(disabled.triggers, ['>']);
    assert.deepEqual(await disabled.query({ trigger: '>', query: 'explore', target: null, signal: ac.signal }), []);

    const prov = tasksMod.createTasksGoProvider({
      signal: ac.signal,
      omniboxConfig: { enabled: true },
      view,
      state: fakeState as never,
      navigate: (next) => navs.push(next),
    });
    assert.equal(prov.id, 'tasks.omnibox.go');
    assert.deepEqual(prov.triggers, ['>']);
    // Zero eager task query on cold Chat boot and uncluttered empty '>' outside Tasks.
    assert.equal(queryStarts, 0);
    assert.deepEqual(await prov.query({ trigger: '>', query: '', target: null, signal: ac.signal }), []);
    assert.equal(queryStarts, 0);

    // Typed '>' query from Chat surfaces slices + done (non-archived) containers at inactive boost.
    const fromChat = await prov.query({ trigger: '>', query: 'shipped', target: null, signal: ac.signal });
    assert.equal(queryStarts, 1);
    assert.ok(fromChat.some((i) => i.id === 'tasks.go:container:task-13'));
    assert.equal(fromChat.some((i) => i.id === 'tasks.go:container:task-14'), false);
    assert.ok((fromChat.find((i) => i.id === 'tasks.go:explore')?.scoreBoost ?? 999) < 200);

    // On Tasks view, empty '>' prioritizes Global/Explore/status queues + active top-level containers only.
    view.value = 'tasks';
    const onTasks = await prov.query({ trigger: '>', query: '', target: null, signal: ac.signal });
    const ids = onTasks.map((i) => i.id);
    for (const want of ['tasks.go:global', 'tasks.go:explore', 'tasks.go:needs_you', 'tasks.go:triage', 'tasks.go:blocked', 'tasks.go:in_review', 'tasks.go:in_progress', 'tasks.go:todo', 'tasks.go:done', 'tasks.go:container:task-10', 'tasks.go:container:task-15']) {
      assert.ok(ids.includes(want), `missing ${want}`);
    }
    for (const drop of ['tasks.go:container:task-11', 'tasks.go:container:task-12', 'tasks.go:container:task-13', 'tasks.go:container:task-14', 'tasks.go:container:task-16']) {
      assert.equal(ids.includes(drop), false, `unexpected ${drop}`);
    }
    assert.ok((onTasks.find((i) => i.id === 'tasks.go:global')?.scoreBoost ?? 0) >= 520);
    assert.ok((onTasks.find((i) => i.id === 'tasks.go:container:task-10')?.scoreBoost ?? 0) >= 460);
    assert.equal(onTasks.some((i) => i.label.startsWith('#')), false);

    await onTasks.find((i) => i.id === 'tasks.go:explore')?.onSelect?.();
    await onTasks.find((i) => i.id === 'tasks.go:blocked')?.onSelect?.();
    await onTasks.find((i) => i.id === 'tasks.go:container:task-10')?.onSelect?.();
    assert.deepEqual(navs, [
      { view: 'tasks', tab: 'explore', status: 'all', filter: '', focus: '', task: '', q: '' },
      { view: 'tasks', tab: 'global', status: 'blocked', filter: '', focus: '', task: '', q: '' },
      { view: 'tasks', tab: 'explore', focus: 'task-10', task: '' },
    ]);

    ac.abort();
    assert.deepEqual(await prov.query({ trigger: '>', query: '', target: null, signal: new AbortController().signal }), []);
  });

  it('registers lazy tasks.omnibox (?) provider and tasks.create / tasks.reply commands (M2.3)', async () => {
    const ac = new AbortController();
    const view = reactive.signal('chat');
    let queryStarts = 0;
    const itemsSig = reactive.signal({
      items: [
        { id: 'task-1', tags: ['task', 'status:needs_decision'], body: { title: 'Pick schema', owner: 'agent:w1' }, updated_at: 100 },
        { id: 'task-2', tags: ['task', 'status:in_progress'], body: { title: 'Wire drawer' }, updated_at: 200 },
        { id: 'task-3', tags: ['task', 'status:done'], body: { title: 'Old shipped item' }, updated_at: 300 },
        { id: 'task-4', tags: ['task', 'status:todo', 'superseded'], body: { title: 'Superseded item' }, updated_at: 400 },
      ],
      loading: false,
      error: null,
    });
    const fakeState = {
      sync: reactive.signal({ phase: 'live', lastSeq: 1, storeId: 'default' }),
      query: () => {
        queryStarts += 1;
        return itemsSig;
      },
    };
    const navs: Array<Readonly<Record<string, unknown>>> = [];
    const calls: Array<{ url: string; method: string; body: Record<string, unknown> }> = [];
    const commands = new Map<string, { run: (args: Record<string, unknown>) => Promise<unknown> }>();
    const providers: Array<{ id: string; triggers?: readonly string[]; query: (ctx: unknown) => unknown }> = [];
    const fakeRegistry = { register: () => () => {} };

    tasksMod.registerWidgets(fakeRegistry as never, {
      signal: ac.signal,
      view,
      omniboxConfig: { enabled: true },
      state: fakeState as never,
      navigate: (next) => navs.push(next),
      registerCommand: (spec) => {
        const s = spec as { id: string; run: (args: Record<string, unknown>) => Promise<unknown> };
        commands.set(s.id, s);
        return () => { commands.delete(s.id); };
      },
      registerOmniboxProvider: (p) => { providers.push(p as never); },
      client: {
        fetch: async (url: string, init?: RequestInit) => {
          const method = init?.method ?? 'GET';
          const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
          calls.push({ url, method, body });
          if (method === 'POST' && url === '/api/tasks') {
            return new Response(JSON.stringify({ ok: true, task: { id: 'task-99', title: body['title'] } }), {
              status: 200,
              headers: { 'content-type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({
            ok: true,
            reply_id: 'msg-r1',
            discussion_thread_id: 'msg-r1',
            task: { id: 'task-99', discussion_thread_id: 'msg-r1' },
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        },
      },
    });

    const qProv = providers.find((p) => p.id === 'tasks.omnibox');
    assert.ok(qProv, 'tasks.omnibox registered when omnibox.enabled === true');
    assert.deepEqual(qProv.triggers, ['?']);
    assert.equal(queryStarts, 0, 'zero eager query on cold Chat boot');
    assert.deepEqual(await qProv.query({ trigger: '?', query: '', target: null, signal: ac.signal }), []);
    assert.equal(queryStarts, 0);

    view.value = 'tasks';
    const active = (await qProv.query({ trigger: '?', query: '', target: null, signal: ac.signal })) as Array<{
      id: string;
      scoreBoost?: number;
      onSelect?: () => void;
    }>;
    assert.deepEqual(active.map((i) => i.id), ['tasks.item:task-2', 'tasks.item:task-1']);
    assert.ok((active.find((i) => i.id === 'tasks.item:task-1')?.scoreBoost ?? 0) > (active.find((i) => i.id === 'tasks.item:task-2')?.scoreBoost ?? 0));
    active.find((i) => i.id === 'tasks.item:task-1')?.onSelect?.();

    const searched = (await qProv.query({ trigger: '?', query: 'shipped', target: null, signal: ac.signal })) as Array<{ id: string }>;
    assert.equal(searched[0]?.id, 'tasks.item:task-3');
    assert.equal(searched.some((i) => i.id === 'tasks.item:task-4'), false);

    // /tasks and /task argument parsers + deterministic Back unwinding (task -> focus -> parent -> root, batch: -> root).
    assert.deepEqual(tasksMod.parseTasksSlashArgs(''), {});
    assert.deepEqual(tasksMod.parseTasksSlashArgs('global'), { tab: 'global' });
    assert.deepEqual(tasksMod.parseTasksSlashArgs('ATTENTION'), { tab: 'global' });
    assert.deepEqual(tasksMod.parseTasksSlashArgs(' explore '), { tab: 'explore' });
    assert.deepEqual(tasksMod.parseTasksSlashArgs('batch:83'), { focus: 'batch:83' });
    assert.deepEqual(tasksMod.parseTaskSlashArgs(''), {});
    assert.deepEqual(tasksMod.parseTaskSlashArgs('task-185'), { task: 'task-185' });
    assert.deepEqual(tasksMod.parseTaskSlashArgs('task-fw-abc123'), { task: 'task-fw-abc123' });
    assert.deepEqual(tasksMod.parseTaskSlashArgs('Fix flaky retry loop'), { title: 'Fix flaky retry loop' });
    assert.deepEqual(tasksMod.parseTaskSlashArgs('task-185 follow-up'), { title: 'task-185 follow-up' });

    const parents: Record<string, string> = { 'task-child': ' node:task-parent ', 'task-parent': 'node:task-parent' };
    const unwindCtx = {
      state: {
        edges: (id: string) => ({ peek: () => (parents[id] ? [{ dst: parents[id] }] : []) }),
      },
    };
    assert.deepEqual(
      tasksMod.unwindTasksPageDetail({ view: 'tasks', tab: 'explore', focus: 'task-child', task: 'task-leaf' }, unwindCtx),
      { task: '' },
    );
    assert.deepEqual(
      tasksMod.unwindTasksPageDetail({ view: 'tasks', tab: 'explore', focus: 'task-child', task: '' }, unwindCtx),
      { focus: 'task-parent' },
    );
    assert.deepEqual(
      tasksMod.unwindTasksPageDetail({ view: 'tasks', tab: 'explore', focus: 'task-parent', task: '' }, unwindCtx),
      { focus: '' },
    );
    assert.equal(tasksMod.unwindTasksPageDetail({ view: 'tasks', tab: 'explore', focus: '', task: '' }, unwindCtx), null);
    assert.deepEqual(
      tasksMod.unwindTasksPageDetail(
        { view: 'tasks', tab: 'global', focus: 'batch:83', task: '' },
        { state: { edges: () => ({ peek: () => [{ dst: 'node:should-ignore' }] }) } },
      ),
      { focus: '' },
    );

    // tasks.create navigates to /?view=tasks when empty, opens task-<id>, or creates & opens /?view=tasks&task=<id>.
    const createCmd = commands.get('tasks.create')!;
    assert.equal(await createCmd.run({}), null);
    assert.deepEqual(await createCmd.run({ task: '  task-42  ' }), { taskId: 'task-42' });
    assert.equal(calls.length, 0, 'opening existing task-<id> does not POST');
    const created = await createCmd.run({ title: '  Ship M2.3  ' }) as Record<string, unknown>;
    assert.equal(created['taskId'], 'task-99');
    assert.equal(calls[0]?.method, 'POST');
    assert.equal(calls[0]?.body['title'], 'Ship M2.3');

    // tasks.reply posts reply (plus attachment markdown) without expected_version and returns thread ID.
    const replyCmd = commands.get('tasks.reply')!;
    const replied = await replyCmd.run({
      taskId: 'task-99',
      body: 'Start here',
      attachments: [{ blobId: 'b1', name: 'shot.png', mime: 'image/png', size: 12 }],
    }) as Record<string, unknown>;
    assert.equal(replied['replyId'], 'msg-r1');
    assert.equal(replied['discussionThreadId'], 'msg-r1');
    assert.equal(calls[1]?.method, 'PATCH');
    assert.equal(calls[1]?.url, '/api/tasks/task-99');
    assert.equal(calls[1]?.body['reply'], 'Start here\n\n[![shot.png](/api/blobs/b1?w=640)](/api/blobs/b1)');
    assert.equal(calls[1]?.body['expected_version'], undefined);
    assert.equal('source_view' in (calls[1]?.body ?? {}), false);

    await replyCmd.run({ taskId: 'task-99', body: 'From tasks', sourceView: 'tasks' });
    assert.equal(calls[2]?.body['source_view'], 'tasks');
    await replyCmd.run({ taskId: 'task-99', body: 'From custom', sourceView: 'v_ops-1' });
    assert.equal(calls[3]?.body['source_view'], 'v_ops-1');
    const beforeBadReply = calls.length;
    for (const bad of ['', '   ', 'Tasks', 'class:foo', 'view:class:foo', 'tasks/1', 'tasks?token=x', 'tasks-', 'prototype', 42]) {
      await assert.rejects(() => replyCmd.run({ taskId: 'task-99', body: 'bad', sourceView: bad }));
    }
    await assert.rejects(() => replyCmd.run({ taskId: 'task-99', body: '   ', sourceView: 'class:foo' }));
    assert.equal(calls.length, beforeBadReply, 'invalid sourceView rejected before PATCH /api/tasks');

    assert.deepEqual(navs, [
      { view: 'tasks', task: 'task-1' },
      { view: 'tasks' },
      { view: 'tasks', task: 'task-42' },
      { view: 'tasks', task: 'task-99' },
    ]);

    // Disabled opt-in yields empty provider.
    const off = tasksMod.createTasksOmniboxProvider({ signal: ac.signal, omniboxConfig: { enabled: false } });
    assert.deepEqual(await off.query({ trigger: '?', query: 'pick', target: null, signal: ac.signal }), []);
    ac.abort();
  });

  it('S4b: summary watcher paints frame-0 peekPage, revalidates via ETag/304, and fires 1 GET across deep-link boot hydration', async () => {
    const pages = new Map<string, { payload: import('@imp/core/state').JsonValue; stale?: boolean }>();
    const partition = { instanceId: 'inst-a', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-a:ph-alice:default' };
    const read = (k: string) => { const h = pages.get(k); return h ? { payload: h.payload as never, ...(h.stale ? { stale: true } : {}) } : null; };
    const cache: import('../tasks_offline.js').TasksOfflineCacheLike = {
      partition,
      peekPage: (k, o) => ((o?.instanceId && o.instanceId !== partition.instanceId) || (o?.principalHash && o.principalHash !== partition.principalHash) || (o?.storeId && o.storeId !== partition.storeId)) ? null : read(k),
      getPage: async (k) => read(k),
      putPage: async (i) => { pages.set(i.key, { payload: i.payload, ...(i.stale ? { stale: true } : {}) }); return true; },
    };
    const scope = tasksMod.resolveTasksCacheScope({ cache, storeId: 'default', viewer: 'alice' });
    await tasksMod.putTasksPage(null, cache, scope, {
      key: tasksMod.tasksSummaryCacheKey('default'),
      scopeKey: 'snap',
      kind: 'snap',
      raw: { ok: true, count: 3, hidden: false, preset: 'in_progress', tone: 'accent', cap: 99, in_progress_count: 3 },
      etag: 'W/"tasks:alice:v1"',
    });

    const reqs: Array<{ url: string; inm: string | null }> = [];
    let currentEtag = 'W/"tasks:alice:v1"';
    let currentCount = 3;
    const sync0 = { storeId: 'default', lastSeq: 0, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, lastSyncedAt: null as number | null };
    const sync = reactive.signal({ ...sync0, phase: 'hydrating' as 'hydrating' | 'live' | 'reconnecting' | 'offline', authRequired: false });
    const view = reactive.signal('tasks');
    const settingsSnapshot = reactive.signal<unknown>(null);
    const client = {
      async fetch(url: string, init?: RequestInit) {
        const h = new Headers(init?.headers);
        const inm = h.get('if-none-match');
        reqs.push({ url, inm });
        if (inm === currentEtag) {
          return new Response(null, { status: 304, headers: { etag: currentEtag } });
        }
        return new Response(JSON.stringify({
          ok: true, count: currentCount, hidden: false, preset: 'in_progress', tone: 'accent', cap: 99, in_progress_count: currentCount,
        }), { status: 200, headers: { 'content-type': 'application/json', etag: currentEtag } });
      },
    };

    let emitDelta: ((ev: import('../tasks_detail.js').TasksStoreDeltaEvent) => void) | null = null;
    const watcher = tasksMod.createTasksSummaryWatcher({
      client,
      subscribeStoreDelta: (fn) => { emitDelta = fn as typeof emitDelta; return () => { emitDelta = null; }; },
      minRefreshIntervalMs: 0,
      state: { sync },
      offlineCache: cache,
      getViewerUserName: () => 'alice',
      settingsSnapshot,
      view,
    });
    // Synchronous frame-0 seed from peekPage before any microtask.
    assert.equal(watcher.summary.peek()?.count, 3);
    assert.equal(watcher.indicator.peek()?.count, 3);

    // Warm boot transitions: IDB load -> pageshow reconnecting -> SSE live -> hello -> initial settings hydration.
    sync.value = { ...sync.value, phase: 'hydrating', lastSeq: 42, lastSyncedAt: 1000 };
    sync.value = { ...sync.value, phase: 'reconnecting', lastSeq: 42, lastSyncedAt: 1000 };
    sync.value = { ...sync.value, phase: 'live', lastSeq: 42, lastSyncedAt: 1000 };
    sync.value = { ...sync.value, phase: 'live', lastSeq: 42, lastSyncedAt: 2000 };
    settingsSnapshot.value = {
      sections: [{ id: 'tasks', fields: [{ path: 'plugins.tasks.badge.preset', effectiveValue: 'in_progress' }] }],
    };
    await new Promise((r) => setTimeout(r, 110));
    assert.equal(reqs.length, 1, 'warm deep-link boot fires exactly 1 summary GET');
    assert.equal(reqs[0]?.inm, 'W/"tasks:alice:v1"', 'sends If-None-Match from cached peekPage');
    assert.equal(watcher.summary.peek()?.count, 3, '304 keeps cached summary');

    // Unrelated raw lastSeq tick does NOT refetch; task-scoped SSE delta triggers conditional revalidation.
    currentEtag = 'W/"tasks:alice:v2"';
    currentCount = 5;
    sync.value = { ...sync.value, lastSeq: 43, lastSyncedAt: 3000 };
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(reqs.length, 1, 'unrelated lastSeq bump must not refetch summary');
    emitDelta?.({ kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id: 'task-1', tags: ['task'] } as never }] });
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(reqs.length, 2);
    assert.equal(reqs[1]?.inm, 'W/"tasks:alice:v1"');
    assert.equal(watcher.summary.peek()?.count, 5);

    // Drop recovery (live -> reconnecting -> live and offline -> live) revalidates.
    sync.value = { ...sync.value, phase: 'reconnecting' };
    sync.value = { ...sync.value, phase: 'live' };
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(reqs.length, 3);
    assert.equal(reqs[2]?.inm, 'W/"tasks:alice:v2"');

    sync.value = { ...sync.value, phase: 'offline' };
    sync.value = { ...sync.value, phase: 'live' };
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(reqs.length, 4);

    // authRequired clears summary synchronously.
    sync.value = { ...sync.value, phase: 'offline', authRequired: true };
    assert.equal(watcher.summary.peek(), null);
    watcher.dispose();

    // Cold boot: hydrating(0) -> live(0, lastSyncedAt: null) -> live(42, lastSyncedAt: 2000) fires 1 GET, then 43 reloads.
    const coldReqs: string[] = [];
    const coldSync = reactive.signal({ ...sync0, phase: 'hydrating' as 'hydrating' | 'live' });
    let emitColdDelta: ((ev: import('../tasks_detail.js').TasksStoreDeltaEvent) => void) | null = null;
    const coldWatcher = tasksMod.createTasksSummaryWatcher({
      client: {
        async fetch(url: string) {
          coldReqs.push(url);
          return new Response(JSON.stringify({ ok: true, count: 1, preset: 'in_progress', in_progress_count: 1 }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        },
      },
      subscribeStoreDelta: (fn) => { emitColdDelta = fn as typeof emitColdDelta; return () => { emitColdDelta = null; }; },
      minRefreshIntervalMs: 0,
      state: { sync: coldSync },
      view: reactive.signal('tasks'),
      offlineCache: null,
    });
    await new Promise((r) => setTimeout(r, 15));
    coldSync.value = { ...coldSync.value, phase: 'live', lastSeq: 0, lastSyncedAt: null };
    coldSync.value = { ...coldSync.value, phase: 'live', lastSeq: 42, lastSyncedAt: 2000 };
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(coldReqs.length, 1, 'cold boot initial SSE hello does not duplicate summary GET');
    emitColdDelta?.({ kind: 'delta', storeId: 'default', ops: [{ kind: 'put_node', node: { id: 'task-1', tags: ['task'] } as never }] });
    await new Promise((r) => setTimeout(r, 100));
    assert.equal(coldReqs.length, 2, 'subsequent SSE delta after initial hello reloads');
    coldWatcher.dispose();
  });

  it('S4b: singleFlightTasksGet ref-counts aborts, handles 304, and enforces 8-item LRU + scoped wipes', async () => {
    const { purgeInstance } = await import('@imp/core/idb');

    const ls0 = { waitingUncached: false, skeletonReady: false, offlineUncached: false, hasError: false, hasLoadedData: false, hasItems: false };
    const ls = (o: Partial<import('../tasks_offline.js').TasksLoadStateInput>) => tasksMod.resolveTasksLoadState({ ...ls0, ...o });
    assert.equal(ls({ waitingUncached: true, isEmpty: true, hasActiveFilter: true }), 'quiet');
    assert.equal(ls({ waitingUncached: true, skeletonReady: true, isEmpty: true, hasActiveFilter: true }), 'skeleton');
    assert.equal(ls({ offlineUncached: true }), 'offline');
    assert.equal(ls({ hasError: true }), 'error');
    assert.equal(ls({ hasLoadedData: true, isEmpty: true, hasActiveFilter: false }), 'empty');
    assert.equal(ls({ hasLoadedData: true, isEmpty: true, hasActiveFilter: true }), 'empty_filtered');
    assert.equal(ls({ hasLoadedData: true, hasItems: true, isEmpty: false }), 'content');

    // Single-flight GET coalescing + ref-counted abort isolation.
    const calls: Array<{ url: string; signal?: AbortSignal; inm: string | null; resolve: (r: Response) => void }> = [];
    const client = {
      fetch(url: string, init?: RequestInit) {
        return new Promise<Response>((resolve) => {
          calls.push({
            url,
            ...(init?.signal ? { signal: init.signal } : {}),
            inm: new Headers(init?.headers).get('if-none-match'),
            resolve,
          });
        });
      },
    };
    const scopeA = tasksMod.resolveTasksCacheScope({
      client,
      scope: { instanceId: 'inst-1', principalHash: 'ph-a', storeId: 'default' },
      viewer: 'alice',
    });
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const p1 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-1', { scope: scopeA, signal: ac1.signal });
    const p2 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-1', { scope: scopeA, signal: ac2.signal });
    assert.equal(calls.length, 1, 'concurrent identical GETs coalesce into 1 fetch');
    ac1.abort();
    await assert.rejects(p1, (err: unknown) => err instanceof tasksMod.TaskApiError && err.aborted === true);
    assert.equal(calls[0]?.signal?.aborted, false, 'aborting caller 1 must not abort shared caller 2');
    calls[0]!.resolve(new Response(JSON.stringify({ ok: true, id: 't-1' }), {
      status: 200,
      headers: { 'content-type': 'application/json', etag: 'W/"uid1:77:alice:abcd0123"' },
    }));
    const r2 = await p2;
    assert.deepEqual(r2.raw, { ok: true, id: 't-1' });
    assert.equal(r2.serverSeq, 77);

    // Aborting all shared callers aborts the underlying fetch.
    const ac3 = new AbortController();
    const ac4 = new AbortController();
    const p3 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-2', { scope: scopeA, signal: ac3.signal });
    const p4 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-2', { scope: scopeA, signal: ac4.signal });
    assert.equal(calls.length, 2);
    ac3.abort();
    assert.equal(calls[1]?.signal?.aborted, false);
    ac4.abort();
    assert.equal(calls[1]?.signal?.aborted, true);
    await Promise.allSettled([p3, p4]);

    // 304 returns cachedRaw cleanly.
    const cachedRaw = { ok: true, id: 't-1', cached: true };
    const p304 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-1', {
      scope: scopeA,
      etag: 'W/"uid1:77:alice:abcd0123"',
      cachedRaw,
    });
    assert.equal(calls[2]?.inm, 'W/"uid1:77:alice:abcd0123"');
    calls[2]!.resolve(new Response(null, { status: 304, headers: { etag: 'W/"uid1:77:alice:abcd0123"' } }));
    const r304 = await p304;
    assert.equal(r304.notModified, true);
    assert.equal(r304.raw, cachedRaw);

    // Bounded 8-item LRU with promotion, version monotonicity, and host-L1 drop non-resurrection.
    const mkDetail = (id: string, version = 1, title = `Task ${id}`) => tasksMod.parseTaskDetailResponse({
      ok: true,
      store_id: 'default',
      task: { id, title, status: 'in_progress', priority: 1, version, updated_at: 1000, tags: [] },
      ancestors: [],
      children: [],
      origins: [],
      prerequisites: [],
      readiness: { ready: true, unblocks_count: 0 },
      timeline: [{ id: `ev-${id}`, kind: 'task.created', actor: 'agent:lead', ts: 1000 }],
    })!;
    const releaseBoard = tasksMod.acquireTasksCacheLease(client, 'board', { scope: scopeA });
    const releaseDetail = tasksMod.acquireTasksCacheLease(client, 'detail', { scope: scopeA });
    for (let i = 1; i <= 8; i += 1) {
      tasksMod.putTaskDetailLru(client, scopeA, mkDetail(`t-${i}`, 2));
    }
    assert.equal(tasksMod.getTasksDetailLruKeys(client, scopeA).length, tasksMod.TASKS_DETAIL_LRU_MAX);
    // Promote t-1 via resolveInitialTaskDetail; inserting t-9 evicts t-2.
    assert.equal(tasksMod.resolveInitialTaskDetail(client, scopeA, 't-1', null)?.source, 'lru');
    tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-9', 2));
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client, scopeA), ['t-3', 't-4', 't-5', 't-6', 't-7', 't-8', 't-1', 't-9']);
    // Lower version never overwrites higher version.
    assert.equal(tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-1', 1, 'Stale')), null);
    assert.equal(tasksMod.resolveInitialTaskDetail(client, scopeA, 't-1', null)?.detail.task.title, 'Task t-1');

    // Cross-tenant read returns null without bleeding; closing detail while board is mounted keeps LRU;
    // releasing last view lease wipes LRU synchronously.
    const scopeOtherPrincipal = tasksMod.resolveTasksCacheScope({
      client,
      scope: { instanceId: 'inst-1', principalHash: 'ph-b', storeId: 'default' },
      viewer: 'bob',
    });
    assert.equal(tasksMod.resolveInitialTaskDetail(client, scopeOtherPrincipal, 't-1', null), null);
    releaseDetail();
    assert.equal(tasksMod.getTasksDetailLruKeys(client, scopeA).length, 8);
    releaseBoard();
    assert.equal(tasksMod.getTasksDetailLruKeys(client).length, 0);

    // Host L1 drop (e.g. stripDeletedNode / clearMemory) is never resurrected by local LRU.
    const ocPages = new Map<string, import('@imp/core/state').JsonValue>();
    let authWipes = 0;
    const oc: import('../tasks_offline.js').TasksOfflineCacheLike = {
      partition: { instanceId: 'inst-1', principalHash: 'ph-a', storeId: 'default', dbName: 'imp-ui-v2:inst-1:ph-a:default' },
      peekPage: (k) => (ocPages.has(k) ? { payload: ocPages.get(k)! as never } : null),
      getPage: async (k) => (ocPages.has(k) ? { payload: ocPages.get(k)! as never } : null),
      putPage: async (inp) => { ocPages.set(inp.key, inp.payload); return true; },
      handleAuthRequired: async () => { authWipes += 1; ocPages.clear(); },
    };
    const rel2 = tasksMod.acquireTasksCacheLease(client, 'detail', { scope: scopeA });
    const ep = tasksMod.getTasksCacheEpoch(client);
    const dKey = tasksMod.tasksDetailCacheKey('t-del', 'default');
    const rawDel = { ok: true, store_id: 'default', task: { id: 't-del', title: 'Del', status: 'todo', priority: 2, version: 1, updated_at: 1 } };
    const wg = tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-del', 1), { raw: rawDel });
    await tasksMod.putTasksPage(client, oc, scopeA, { key: dKey, scopeKey: 'tasks:detail', kind: 'tasks', raw: rawDel, mirror: false });
    tasksMod.markTaskDetailPersisted(client, scopeA, 't-del', wg!, oc, dKey, ep);
    ocPages.delete(dKey);
    assert.equal(tasksMod.resolveInitialTaskDetail(client, scopeA, 't-del', oc), null);
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client, scopeA), []);

    // Scope switch wipes synchronously; 401 wipes synchronously; purgeInstance wipes only matching instance.
    tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-a', 1));
    assert.equal(tasksMod.syncTasksCacheScope(client, scopeOtherPrincipal), true);
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), []);

    tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-a', 1));
    const p401 = tasksMod.singleFlightTasksGet(client, '/api/tasks/t-a', { scope: scopeA, cache: oc });
    calls[3]!.resolve(new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401, headers: { 'content-type': 'application/json' } }));
    await assert.rejects(p401, (err: unknown) => err instanceof tasksMod.TaskApiError && err.status === 401);
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), []);
    assert.equal(authWipes, 1);

    const otherClient = { fetch: client.fetch };
    const scopeInst2 = tasksMod.resolveTasksCacheScope({
      client: otherClient,
      scope: { instanceId: 'inst-2', principalHash: 'ph-a', storeId: 'default' },
      viewer: 'alice',
    });
    const relOther = tasksMod.acquireTasksCacheLease(otherClient, 'detail', { scope: scopeInst2 });
    tasksMod.putTaskDetailLru(client, scopeA, mkDetail('t-a', 1));
    tasksMod.putTaskDetailLru(otherClient, scopeInst2, mkDetail('t-b', 1));
    const purgeP = purgeInstance('inst-1', { indexedDB: null, localStorage: null, sessionStorage: null });
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), [], 'purgeInstance clears matching LRU synchronously');
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(otherClient, scopeInst2), ['t-b'], 'sibling instance untouched');
    await purgeP;
    rel2();
    relOther();
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(otherClient), []);
  });

  it('M0.4: resolveTaskBlobThumb maps inline /api/blobs URLs to {320, 640} tiers and skips SVG/thumb=0/unsafe paths', async () => {
    const detailMod = await import(pathToFileURL(resolve(TASKS_UI, 'tasks_detail.ts')).href) as {
      resolveTaskBlobThumb: (rawSrc: string, viewportWidth?: number, alt?: string) => {
        thumbUrl: string;
        fullUrl: string;
        thumbWidth: 320 | 640;
      } | null;
    };
    const { resolveTaskBlobThumb } = detailMod;
    assert.deepEqual(resolveTaskBlobThumb('/api/blobs/abc123', 1440, 'shot.png'), {
      thumbUrl: '/api/blobs/abc123?w=640',
      fullUrl: '/api/blobs/abc123',
      thumbWidth: 640,
    });
    assert.deepEqual(resolveTaskBlobThumb('/imp/api/blobs/abc123?store_id=s2&w=640', 390, 'shot.png'), {
      thumbUrl: '/imp/api/blobs/abc123?store_id=s2&w=320',
      fullUrl: '/imp/api/blobs/abc123?store_id=s2',
      thumbWidth: 320,
    });
    assert.deepEqual(resolveTaskBlobThumb('/api/blobs/abc123?thumb=1', 480, 'shot.webp'), {
      thumbUrl: '/api/blobs/abc123?w=320',
      fullUrl: '/api/blobs/abc123',
      thumbWidth: 320,
    });
    assert.equal(resolveTaskBlobThumb('/api/blobs/abc123', 1440, 'diagram.svg'), null);
    assert.equal(resolveTaskBlobThumb('/api/blobs/abc123', 1440, 'icon.SVGZ'), null);
    assert.equal(resolveTaskBlobThumb('/api/blobs/abc123?thumb=0', 1440, 'shot.png'), null);
    assert.equal(resolveTaskBlobThumb('/api/blobs/abc123?thumb=false', 1440, 'shot.png'), null);
    assert.equal(resolveTaskBlobThumb('//evil.example/api/blobs/abc123', 1440, 'shot.png'), null);
    assert.equal(resolveTaskBlobThumb('https://evil.example/api/blobs/abc123', 1440, 'shot.png'), null);
    assert.equal(resolveTaskBlobThumb('/imp/../api/blobs/abc123', 1440, 'shot.png'), null);
    assert.equal(resolveTaskBlobThumb('/api/tasks/abc123', 1440, 'shot.png'), null);
  });

  it('task-393: submitTaskUpdate & submitTaskDecisionOrUnblock preserve source_view offline and reject without reply', async () => {
    const offlineMod = await import('../tasks_offline.js');
    const detailMod = await import('../tasks_detail.js');
    const queued: Array<Record<string, unknown>> = [];
    const fakeOutbox = {
      sync: { value: { phase: 'offline', storeId: 'default' }, peek: () => ({ phase: 'offline', storeId: 'default' }) },
      outbox: { value: [], peek: () => [] },
      enqueue: async (tx: Record<string, unknown>) => {
        queued.push(tx);
        return { clientOpId: tx['clientOpId'], status: 'queued', action: tx['action'], ops: tx['ops'], createdAt: 1 };
      },
    };
    const fakeClient = { fetch: async () => { throw new Error('should not fetch while offline'); } };
    const r1 = await offlineMod.submitTaskUpdate({
      client: fakeClient,
      outbox: fakeOutbox as never,
      taskId: 'task-7',
      input: { reply: 'Queued reply', source_view: 'v_triage' } as never,
    });
    assert.equal(r1.queued, true);
    const p1 = (queued[0]!['action'] as { payload: { body: Record<string, unknown> } }).payload.body;
    assert.equal(p1['reply'], 'Queued reply');
    assert.equal(p1['source_view'], 'v_triage');

    const r2 = await (detailMod.submitTaskDecisionOrUnblock as (...a: unknown[]) => Promise<{ queued: boolean }>)(
      fakeClient,
      { id: 'task-8', version: 3, status: 'needs_decision', decision: null },
      'Go ahead',
      undefined,
      undefined,
      fakeOutbox,
      'tasks',
    );
    assert.equal(r2.queued, true);
    const p2 = (queued[1]!['action'] as { payload: { body: Record<string, unknown> } }).payload.body;
    assert.equal(p2['source_view'], 'tasks');

    await assert.rejects(() => offlineMod.submitTaskUpdate({
      client: fakeClient,
      outbox: fakeOutbox as never,
      taskId: 'task-7',
      input: { title: 'No reply', source_view: 'tasks' } as never,
    }));
    await assert.rejects(() => offlineMod.submitTaskUpdate({
      client: fakeClient,
      outbox: fakeOutbox as never,
      taskId: 'task-7',
      input: { parent_id: 'task-1', source_view: 'tasks' } as never,
    }));
    await assert.rejects(() => offlineMod.submitTaskUpdate({
      client: fakeClient,
      outbox: fakeOutbox as never,
      taskId: 'task-7',
      input: { reply: 'Bad', source_view: 'view:slug:x' } as never,
    }));
    assert.equal(queued.length, 2);
  });
});
