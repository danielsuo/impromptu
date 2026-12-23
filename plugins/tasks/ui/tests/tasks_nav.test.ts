// Unit tests for plugins/tasks/ui (specs/tasks.md §§5, 10.1 M2.1).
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
      state: { sync },
      view,
      settingsSnapshot,
      registerPlugin(contrib) {
        registered.push(contrib);
        return () => { unregistered = true; };
      },
    });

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

    // Back to 0 on Store update.
    payload = { count: 0, hidden: true, preset: 'active', tone: 'accent', cap: 9, aria_label: 'Tasks' };
    sync.value = { ...sync.value, lastSeq: 3 };
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(watcher.indicator.value?.count, 0);

    assert.equal(registered.length, 1);
    const slot = (registered[0] as { chrome: Array<{ id: string; order: number; icon: string }> }).chrome[0]!;
    assert.equal(slot.id, 'tasks');
    assert.equal(slot.order, 30);
    assert.equal(slot.icon, 'check-square');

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
    assert.equal(tasksMod.resolveInitialTasksTab('pipeline', 'global', blkSolo), 'global');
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
    const watcher = tasksMod.createTasksSummaryWatcher({
      client: {
        async fetch() {
          return new Response(JSON.stringify(payload), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        },
      },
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
    await new Promise((r) => setTimeout(r, 95));
    assert.equal(watcher.indicator.value?.count, 1);
    assert.deepEqual(watcher.indicator.value?.secondary, { tone: 'danger', count: 1, cap: 99 });
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks · 1 in progress, 1 task blocked');

    // SSE transition: 0 in_progress + 1 blocked, then both 0 (e.g. blocked task parked/cancelled).
    payload = { ...payload, count: 0, hidden: true, aria_label: 'Tasks', in_progress_count: 0, blocked_count: 1 };
    sync.value = { ...sync.value, lastSeq: 12 };
    await new Promise((r) => setTimeout(r, 95));
    assert.equal(watcher.indicator.value?.count, 0);
    assert.deepEqual(watcher.indicator.value?.secondary, { tone: 'danger', count: 1, cap: 99 });
    assert.equal(watcher.indicator.value?.ariaLabel, 'Tasks · 1 task blocked');

    payload = { ...payload, blocked_count: 0 };
    sync.value = { ...sync.value, lastSeq: 13 };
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
      state: { sync },
    });

    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 1);

    // Burst of same-store SSE ticks + explicit refresh while call #1 is in flight: 0 aborts, 1 queued trailing call.
    sync.value = { ...sync.value, lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 80));
    sync.value = { ...sync.value, lastSeq: 3 };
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
});
