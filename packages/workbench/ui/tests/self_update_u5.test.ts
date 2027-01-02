// Behavioral unit tests for Self-Update U5 (specs/self-update-and-hot-reload.md).
// Covers T-UPD-08 (unified prompt & sticky dismissal), T-UPD-09 UI (rollback alert & LKG),
// T-UPD-10 UI (3-step onboarding policy/env detection), INV-UPD-01 (owner-only/approval), and INV-UPD-07 (redaction).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const ver = await import('../versions.ts');
const ob = await import('../provider_onboarding.ts');
const ds = await import('../direct_store.ts');
const { createImpClient } = await import('@imp/core/host/client');
const { sha256HexCanonicalJson } = await import('@imp/core/commands');

function memStorage() {
  const m = new Map<string, string>();
  return {
    map: m,
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => { m.set(k, v); },
    removeItem: (k: string) => { m.delete(k); },
  };
}

function makeCatalog(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    schema_version: 1,
    checked_at_ms: 1_798_386_720_000,
    mode: 'source_checkout',
    read_only: false,
    build_info: {
      version: '0.4.2',
      git_sha: 'abc1234567890def',
      schema_version: 3,
      ui_bundle_digest: '1111222233334444',
    },
    highest_tier: null,
    active_run: null,
    ui: {
      status: 'up_to_date',
      loaded_build_id: '1111222233334444',
      available_build_id: '1111222233334444',
      css_only: false,
      staged: false,
      can_apply: false,
      invasiveness: 'seamless_ui_reload',
    },
    server: {
      configured: true,
      status: 'up_to_date',
      current_version: '0.4.2',
      current_rev: 'abc1234',
      available_version: null,
      available_rev: null,
      source_kind: null,
      channel: 'git',
      summary: null,
      release_url: null,
      invasiveness: 'invasive_server_restart',
      active_turns: 0,
      can_check: true,
      can_apply: false,
      disabled_reason: null,
    },
    packages: [],
    ...overrides,
  };
}

function jsonRes(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

describe('Self-Update U5 behavioral contracts', () => {
  it('1. parses U2 UpdateCatalogSnapshot fail-closed, enforces read_only, and scrubs secrets (INV-UPD-07)', () => {
    assert.equal(ver.parseUpdateCatalogSnapshot(null), null);
    assert.equal(ver.parseUpdateCatalogSnapshot(makeCatalog({ schema_version: 2 })), null);
    assert.equal(ver.parseUpdateCatalogSnapshot(makeCatalog({ checked_at_ms: -1 })), null);
    assert.equal(ver.parseUpdateCatalogSnapshot(makeCatalog({ mode: 'bogus' })), null);
    assert.equal(ver.parseUpdateCatalogSnapshot(makeCatalog({ build_info: { version: '0.4.2', schema_version: 0 } })), null);
    assert.equal(ver.parseUpdateCatalogSnapshot(makeCatalog({ packages: new Array(257).fill({}) })), null);

    const parsed = ver.parseUpdateCatalogSnapshot(makeCatalog({
      read_only: true,
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.4.2',
        current_rev: 'abc1234',
        available_version: '0.4.2',
        available_rev: 'abc1234',
        source_kind: 'local_dirty',
        channel: 'git',
        summary: 'fix auth Bearer secretToken999 https://alice:pw123@example.com/r?token=xyz99 sk-test123456789',
        release_url: 'http://example.com/insecure',
        invasiveness: 'invasive_server_restart',
        active_turns: 2,
        can_check: true,
        can_apply: true,
      },
      packages: [
        { name: 'swarm', enabled: true, version: '1.2.0', available_version: '1.3.0', status: 'update_available', reload_tier: 'package_slot_reload', summary: 'api_key=leakme123' },
        { name: 'offpkg', enabled: false, version: '0.1.0', available_version: '0.2.0', status: 'update_available', reload_tier: 'package_slot_reload' },
        { name: '../bad', enabled: true, version: '1.0.0', available_version: '2.0.0', status: 'update_available', reload_tier: 'package_slot_reload' },
      ],
    }));
    assert.ok(parsed);
    // local_dirty stays update_available even when version & rev match.
    assert.equal(parsed.server.status, 'update_available');
    // read_only forces canCheck/canApply false.
    assert.equal(parsed.server.canCheck, false);
    assert.equal(parsed.server.canApply, false);
    assert.equal(parsed.server.releaseUrl, null);
    assert.equal(parsed.highestTier, 'invasive_server_restart');
    assert.ok(parsed.server.summary?.includes('<redacted>'));
    for (const leak of ['secretToken999', 'pw123', 'xyz99', 'sk-test123456789']) {
      assert.equal(parsed.server.summary?.includes(leak), false, `leaked ${leak}`);
    }
    assert.equal(parsed.packages.length, 2);
    assert.equal(parsed.packages[0]?.summary?.includes('leakme123'), false);
    assert.equal(parsed.packages[1]?.status, 'unconfigured');

    // Same version & rev without local_dirty downgrades to up_to_date.
    const same = ver.parseUpdateCatalogSnapshot(makeCatalog({
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.4.2',
        current_rev: 'abc1234',
        available_version: '0.4.2',
        available_rev: 'abc1234',
        source_kind: 'local_ahead',
        channel: 'git',
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: true,
      },
    }));
    assert.equal(same?.server.status, 'up_to_date');
    assert.equal(same?.highestTier, null);
  });

  it('2. [T-UPD-08] coalesces CSS-only, UI, package, and server prompts with explicit invasiveness copy & sticky dismissal', () => {
    const sess = memStorage();
    const local = memStorage();
    const prompts: Array<string> = [];
    const cssSwaps: string[] = [];
    const dismissedUi: string[] = [];
    let clears = 0;

    const ctrl = ver.createUnifiedUpdateController({
      loadedUiBuildId: '1111222233334444',
      storage: sess,
      persistentStorage: local,
      onPrompt: (p) => prompts.push(`${p.tier}:${p.title}:${p.revisionKey}`),
      onClearPrompt: () => { clears++; },
      onCssOnlyUpdate: (id) => cssSwaps.push(id),
      onDismissUiBuild: (id) => dismissedUi.push(id),
    });

    // CSS-only: silent swap, 0 toast.
    ctrl.applyCatalog(makeCatalog({
      ui: {
        status: 'update_available',
        loaded_build_id: '1111222233334444',
        available_build_id: '1111222299990000',
        css_only: true,
        staged: true,
        can_apply: true,
        invasiveness: 'seamless_ui_reload',
      },
    }));
    assert.deepEqual(cssSwaps, ['1111222299990000']);
    assert.equal(ctrl.state.peek().prompt, null);
    assert.equal(prompts.length, 0);

    // Tier 1 non-CSS UI update.
    ctrl.setUiUpdate('5555666677778888');
    const uiP = ctrl.state.peek().prompt;
    assert.ok(uiP);
    assert.equal(uiP.title, 'UI update available');
    assert.equal(uiP.description, '11112222 -> 55556666 (instant refresh, chats stay live)');
    assert.equal(uiP.actionLabel, 'Refresh UI');
    assert.equal(uiP.tone, 'info');

    // Tier 2 package update overrides Tier 1 prompt when both pending.
    ctrl.applyCatalog(makeCatalog({
      packages: [
        { name: 'swarm', enabled: true, version: '1.2.0', available_version: '1.3.0', status: 'update_available', reload_tier: 'package_slot_reload' },
      ],
    }));
    const pkgP = ctrl.state.peek().prompt;
    assert.ok(pkgP);
    assert.equal(pkgP.title, 'Package update available (swarm)');
    assert.match(pkgP.description, /1\.2\.0 -> 1\.3\.0 \(hot-reloads swarm plugin slot\)/);
    assert.equal(pkgP.actionLabel, 'Update Package');
    assert.equal(pkgP.totalUpdates, 2);

    // Tier 3 server update (source mode) overrides UI + package with warn tone & invasiveness copy.
    const srvCat = makeCatalog({
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.4.2',
        current_rev: 'abc1234',
        available_version: '0.4.3',
        available_rev: 'def5678',
        source_kind: 'remote_behind',
        channel: 'git',
        summary: 'checkpoint flush',
        release_url: 'https://example.com/releases/v0.4.3',
        invasiveness: 'invasive_server_restart',
        active_turns: 1,
        can_check: true,
        can_apply: true,
      },
      packages: [
        { name: 'swarm', enabled: true, version: '1.2.0', available_version: '1.3.0', status: 'update_available', reload_tier: 'package_slot_reload' },
      ],
    });
    ctrl.applyCatalog(srvCat);
    const srvP = ctrl.state.peek().prompt;
    assert.ok(srvP);
    assert.equal(srvP.title, 'Server update available');
    assert.equal(srvP.tone, 'warn');
    assert.match(srvP.description, /abc1234 -> def5678 \(invasive: rebuilds, drains & pauses active turns, restarts server\)/);
    assert.equal(srvP.actionLabel, 'Review & Update');
    assert.equal(srvP.revisionKey, '5555666677778888|def5678|swarm@1.3.0');
    assert.equal(srvP.totalUpdates, 3);

    // "Later" dismissal persists to sessionStorage, keeps totalUpdates=3, suppresses re-poll & subset.
    ctrl.dismissPrompt();
    assert.equal(ctrl.state.peek().prompt, null);
    assert.equal(ctrl.state.peek().totalUpdates, 3);
    assert.equal(ctrl.state.peek().hasNonUiUpdate, true);
    assert.equal(sess.getItem(ver.DISMISSED_UPDATE_REVISION_KEY), '5555666677778888|def5678|swarm@1.3.0');
    assert.deepEqual(dismissedUi, ['5555666677778888']);
    assert.ok(clears >= 1);

    const beforeRepoll = prompts.length;
    ctrl.applyCatalog(srvCat);
    assert.equal(prompts.length, beforeRepoll);
    assert.equal(ctrl.state.peek().prompt, null);

    // Applying UI alone leaves subset |def5678|swarm@1.3.0 -> still suppressed (no re-nag!).
    ctrl.setUiUpdate(null);
    assert.equal(ctrl.state.peek().prompt, null);

    // Simulated reload (fresh controller sharing sessionStorage) suppresses same rev.
    const reloadedPrompts: string[] = [];
    const ctrl2 = ver.createUnifiedUpdateController({
      loadedUiBuildId: '5555666677778888',
      storage: sess,
      persistentStorage: local,
      onPrompt: (p) => reloadedPrompts.push(p.revisionKey),
    });
    ctrl2.applyCatalog(srvCat);
    assert.deepEqual(reloadedPrompts, []);
    assert.equal(ctrl2.state.peek().totalUpdates, 2);

    // Newer server rev re-prompts once!
    const newerCat = makeCatalog({
      mode: 'release_artifact',
      server: {
        ...(srvCat['server'] as Record<string, unknown>),
        available_rev: '999aaaa',
        available_version: '0.4.4',
        source_kind: 'release_manifest',
      },
    });
    ctrl2.applyCatalog(newerCat);
    assert.deepEqual(reloadedPrompts, ['|999aaaa|']);
    assert.equal(ver.serverUpdateActionLabel('release_artifact'), 'Update & Restart Server');
    assert.equal(ver.serverUpdateActionLabel('source_checkout'), 'Rebuild & Restart Server');

    // "Skip this revision" persists across a brand-new sessionStorage via persistentStorage.
    ctrl2.dismissPrompt({ skip: true });
    assert.equal(local.getItem(ver.SKIPPED_UPDATE_REVISION_KEY), '|999aaaa|');
    const ctrl3 = ver.createUnifiedUpdateController({
      loadedUiBuildId: '5555666677778888',
      storage: memStorage(),
      persistentStorage: local,
    });
    ctrl3.applyCatalog(newerCat);
    assert.equal(ctrl3.state.peek().prompt, null);
    assert.equal(ctrl3.state.peek().totalUpdates, 1);
  });

  it('3. [INV-UPD-01] suppresses destructive prompts for non-Owner/read-only and shows staged notice when running', () => {
    const ctrl = ver.createUnifiedUpdateController({
      loadedUiBuildId: '1111222233334444',
      isOwner: () => false,
    });
    ctrl.applyCatalog(makeCatalog({
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.4.2',
        available_version: '0.4.3',
        available_rev: 'def5678',
        channel: 'git',
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: true,
      },
    }));
    assert.equal(ctrl.state.peek().prompt, null, 'non-owner does not get server apply toast');

    // Package update shows read-only "View in Settings".
    ctrl.applyCatalog(makeCatalog({
      packages: [{ name: 'swarm', enabled: true, version: '1.0.0', available_version: '1.1.0', status: 'update_available', reload_tier: 'package_slot_reload' }],
    }));
    assert.equal(ctrl.state.peek().prompt?.actionKind, 'open_settings');
    assert.equal(ctrl.state.peek().prompt?.actionLabel, 'View in Settings');

    // Active run displays read-only staged notice.
    ctrl.applyCatalog(makeCatalog({
      active_run: { run_id: 'run-42', stage: 'building', started_at_ms: 1000 },
    }));
    assert.equal(ctrl.state.peek().prompt?.title, 'Server update staged by owner');
    assert.equal(ctrl.state.peek().prompt?.readOnlyNotice, true);
    assert.equal(ctrl.state.peek().prompt?.actionKind, 'open_settings');
  });

  it('4. [T-UPD-09] tracks UpdateStageEvent, system:maintenance, server_restarting, reconnect hello, and attention:update_rolled_back', () => {
    const ctrl = ver.createUnifiedUpdateController({ loadedUiBuildId: '1111222233334444', now: () => 5000 });

    ctrl.handleEvent('update_stage', {
      run_id: 'r1',
      stage: 'building',
      message: 'compiling with Authorization: Bearer supersecret999\nline2',
      timestamp_ms: 5100,
    });
    assert.equal(ctrl.state.peek().phase, 'staging');
    assert.equal(ctrl.state.peek().running, true);
    assert.equal(ctrl.state.peek().reconnecting, false);
    assert.equal(ctrl.state.peek().logs[0]?.message.includes('supersecret999'), false);
    assert.equal(ctrl.state.peek().logs[0]?.message.includes('<redacted>'), true);

    // U4 system:maintenance draining -> reconnecting pill on.
    ctrl.handleNode({
      id: 'system:maintenance',
      tags: ['state', 'maintenance'],
      body: { mode: 'draining', run_id: 'r1', target_slot: 'slot-v2', started_at_ms: 5200 },
    });
    assert.equal(ctrl.state.peek().phase, 'draining');
    assert.equal(ctrl.state.peek().reconnecting, true);

    ctrl.handleEvent('server_restarting', { reason: 'self_update', target_rev: 'def5678901234', retry_after_ms: 2000 });
    assert.equal(ctrl.state.peek().phase, 'restarting');
    assert.equal(ctrl.state.peek().reconnecting, true);

    // Reconnect hello clears reconnecting pill and surfaces new UI build as opt-in prompt.
    ctrl.handleReconnectHello('9999888877776666');
    assert.equal(ctrl.state.peek().reconnecting, false);
    assert.equal(ctrl.state.peek().stage, 'complete');
    assert.equal(ctrl.state.peek().prompt?.title, 'UI update available');

    // U3 rollback InboxNode (`attention:update_rolled_back`) renders scrubbed alert & clears on resolve/delete.
    ctrl.handleNode({
      id: 'inbox_update_rollback_1',
      tags: ['inbox', 'status:pending', 'attention:stalled', 'update_rolled_back', 'attention:update_rolled_back'],
      body: {
        inbox_kind: 'digest',
        status: 'pending',
        blocked_kind: 'update_rolled_back',
        payload: {
          attention: 'attention:update_rolled_back',
          title: 'Self-update rolled back to slot-v1',
          run_id: 'r2',
          failed_slot: 'slot-v2',
          restored_slot: 'slot-v1',
          reason: '/readyz timed out token=topsecret42',
          quarantined: true,
          created_at: 6000,
        },
      },
    });
    const rb = ctrl.state.peek().rollbackAlert;
    assert.ok(rb);
    assert.equal(rb.attention, 'attention:update_rolled_back');
    assert.equal(rb.failedSlot, 'slot-v2');
    assert.equal(rb.restoredSlot, 'slot-v1');
    assert.equal(rb.quarantined, true);
    assert.equal(rb.reason.includes('topsecret42'), false);
    assert.equal(rb.reason.includes('<redacted>'), true);

    // Resolved node clears banner.
    ctrl.handleNode({
      id: 'inbox_update_rollback_1',
      tags: ['inbox', 'status:resolved', 'attention:update_rolled_back'],
      body: { status: 'resolved', blocked_kind: 'update_rolled_back' },
    });
    assert.equal(ctrl.state.peek().rollbackAlert, null);

    // Log cap stays bounded at 200.
    for (let i = 0; i < 220; i++) ctrl.appendLog(`line ${i}`);
    assert.equal(ctrl.state.peek().logs.length, 200);
    assert.equal(ctrl.state.peek().logs[199]?.message, 'line 219');
  });

  it('5. dispatches strict Direct-Store & HTTP update commands with OneWay approval_ref + params_sha256', async () => {
    const commits: Array<Record<string, unknown>> = [];
    const client = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
        if (u.endsWith('/api/v1/commit')) {
          commits.push(body);
          return jsonRes({ head_seq: commits.length, nodes: [] });
        }
        if (u.endsWith('/api/v1/read')) {
          const id = ((body['read'] as Record<string, Record<string, string>>)['Node']!)['id']!;
          return jsonRes({
            result: {
              Node: {
                id,
                tags: ['agent_command', 'status:succeeded'],
                owner: 'human:alice',
                body: { result: { ok: true, restarting: true } },
                version: 2,
                updated_at: 1000,
              },
            },
          });
        }
        return jsonRes({}, 404);
      },
    });
    const binding = ds.bindDirectStoreConfig(client, { stores: [{ id: 'main', url: 'http://127.0.0.1:7710' }] });
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = binding.config;
    try {
      interface CommitOpWire {
        PutNode?: { id: string; tags: string[]; body: Record<string, unknown> };
        PutEdge?: { src: string; dst: string; kind: string };
      }
      const api = ver.createHttpVersionsApi(client);
      await api.checkUpdates!();
      const checkOps = commits[0]!['ops'] as CommitOpWire[];
      assert.equal(checkOps.length, 2, 'upgrade.status emits agent_command + assigned_to edge');
      assert.equal(checkOps[0]!.PutNode!.body['op'], 'upgrade.status');
      assert.equal(checkOps[0]!.PutNode!.body['door'], 'read');
      assert.deepEqual(checkOps[0]!.PutNode!.body['params'], { probe: true });
      assert.deepEqual(checkOps[1]!.PutEdge, { src: checkOps[0]!.PutNode!.id, dst: 'agent:lead', kind: 'assigned_to' });

      // Fail closed when approvedBy is missing or an agent principal.
      await assert.rejects(() => api.applyServerUpdate!({ targetRev: 'def5678' }), /approval/i);
      await assert.rejects(() => api.applyServerUpdate!({ targetRev: 'def5678', approvedBy: 'agent:worker1' }), /approval/i);

      await api.applyServerUpdate!({ targetRev: 'def5678', force: false, approvedBy: 'human:alice' });
      const applyOps = commits[1]!['ops'] as CommitOpWire[];
      assert.equal(applyOps.length, 3, 'co-commits approval node + agent_command + assigned_to edge');
      const approvalNode = applyOps[0]!.PutNode!;
      const cmdNode = applyOps[1]!.PutNode!;
      assert.deepEqual(approvalNode.tags, ['approval', 'status:approved']);
      assert.equal(approvalNode.body['approved_by'], 'human:alice');
      assert.equal(approvalNode.body['params_sha256'], await sha256HexCanonicalJson({ target_rev: 'def5678', force: false }));
      assert.equal(cmdNode.body['op'], 'upgrade.apply');
      assert.equal(cmdNode.body['door'], 'one_way');
      assert.equal(cmdNode.body['timeout_ms'], 300_000, 'upgrade.apply overrides 60s default handler timeout');
      // Strictly matches UpgradeApplyParams (deny_unknown_fields).
      assert.deepEqual(cmdNode.body['params'], { target_rev: 'def5678', force: false });
      assert.deepEqual(applyOps[2]!.PutEdge, { src: cmdNode.id, dst: 'agent:lead', kind: 'assigned_to' });

      await api.applyPackageUpdate!({ name: 'swarm' });
      const pkgOps = commits[2]!['ops'] as CommitOpWire[];
      assert.equal(pkgOps[0]!.PutNode!.body['op'], 'plugin.restart');
      assert.deepEqual(pkgOps[0]!.PutNode!.body['params'], { name: 'swarm' });
      assert.deepEqual(pkgOps[1]!.PutEdge, { src: pkgOps[0]!.PutNode!.id, dst: 'agent:lead', kind: 'assigned_to' });
      await assert.rejects(() => api.applyPackageUpdate!({ name: '../evil' }), /Invalid package/i);

      await api.rollbackToLkg!({ targetSlot: 'slot-v1', approvedBy: 'alice' });
      const rbOps = commits[3]!['ops'] as CommitOpWire[];
      assert.equal(rbOps[1]!.PutNode!.body['op'], 'upgrade.rollback');
      assert.deepEqual(rbOps[1]!.PutNode!.body['params'], { target_slot: 'slot-v1' });
      assert.deepEqual(rbOps[2]!.PutEdge, { src: rbOps[1]!.PutNode!.id, dst: 'agent:lead', kind: 'assigned_to' });

      assert.equal(typeof api.getUpdateLogs, 'function');
      await api.getUpdateLogs!();
      const logOps = commits[4]!['ops'] as CommitOpWire[];
      assert.equal(logOps[0]!.PutNode!.body['op'], 'upgrade.status');
      assert.deepEqual(logOps[0]!.PutNode!.body['params'], { probe: false });
      assert.deepEqual(logOps[1]!.PutEdge, { src: logOps[0]!.PutNode!.id, dst: 'agent:lead', kind: 'assigned_to' });
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }

    // Zero-config Direct-Store resolves the server-authenticated human:* principal from
    // /api/auth/status (even when approvedBy is omitted or differs from ui.user_name),
    // while still rejecting explicit agent:* principals fail-closed.
    const authCommits: Array<Record<string, unknown>> = [];
    const authClient = createImpClient({
      fetch: async (input, init) => {
        const u = String(input);
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
        if (u.endsWith('/api/auth/status')) {
          return jsonRes({ authenticated: true, principal: 'human:owner', read_only: false });
        }
        if (u.endsWith('/api/v1/commit')) {
          authCommits.push(body);
          return jsonRes({ head_seq: authCommits.length, nodes: [] });
        }
        if (u.endsWith('/api/v1/read')) {
          const id = ((body['read'] as Record<string, Record<string, string>>)['Node']!)['id']!;
          return jsonRes({
            result: {
              Node: {
                id,
                tags: ['agent_command', 'status:succeeded'],
                owner: 'human:owner',
                body: { result: { ok: true, restarting: true } },
                version: 2,
                updated_at: 1000,
              },
            },
          });
        }
        return jsonRes({}, 404);
      },
    });
    const authBinding = ds.bindDirectStoreConfig(authClient, { stores: [{ id: 'primary', url: 'http://127.0.0.1:7710' }] });
    (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = authBinding.config;
    try {
      const authApi = ver.createHttpVersionsApi(authClient);
      await assert.rejects(() => authApi.applyServerUpdate!({ targetRev: '0.0.2707', approvedBy: 'agent:worker1' }), /approval/i);
      assert.equal(authCommits.length, 0);

      await authApi.applyServerUpdate!({ targetRev: '0.0.2707', force: false, approvedBy: null });
      const zeroCfgOps = authCommits[0]!['ops'] as Array<{ PutNode: { body: Record<string, unknown> } }>;
      assert.equal(zeroCfgOps[0]!.PutNode.body['approved_by'], 'human:owner');
      assert.equal(zeroCfgOps[1]!.PutNode.body['op'], 'upgrade.apply');

      await authApi.applyServerUpdate!({ targetRev: '0.0.2707', force: false, approvedBy: 'display-name' });
      const aliasOps = authCommits[1]!['ops'] as Array<{ PutNode: { body: Record<string, unknown> } }>;
      assert.equal(aliasOps[0]!.PutNode.body['approved_by'], 'human:owner');
    } finally {
      delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    }

    // HTTP mode calls only registered routes and fails closed cleanly on rollback (no fake route).
    const httpCalls: string[] = [];
    const httpClient = createImpClient({
      fetch: async (input, init) => {
        httpCalls.push(`${init?.method ?? 'GET'} ${String(input)}`);
        return jsonRes({ ok: true, restarting: false });
      },
    });
    const httpApi = ver.createHttpVersionsApi(httpClient);
    await httpApi.applyServerUpdate!({ targetRev: 'def5678' });
    await httpApi.applyPackageUpdate!({ name: 'swarm' });
    await assert.rejects(() => httpApi.rollbackToLkg!({ targetSlot: 'slot-v1' }), /imp upgrade rollback/);
    assert.deepEqual(httpCalls, ['POST /api/upgrade', 'POST /api/plugins/swarm/restart']);
  });

  it('6. handles cancel, 409 conflict, 403, and 401 in runConfirmedServerUpdate without losing state', async () => {
    const updates = ver.createUnifiedUpdateController();
    let calls = 0;
    const cancelled = await ver.runConfirmedServerUpdate({
      api: { applyServerUpdate: async () => { calls++; return { ok: true }; } },
      updates,
      mode: 'source_checkout',
      server: { currentRev: 'abc', availableRev: 'def', activeTurns: 1, releaseUrl: 'https://example.com/r' },
      confirm: async (req) => {
        assert.equal(req.confirmLabel, 'Rebuild & Restart Server');
        assert.match(req.description, /1 active agent turn will be safely paused, checkpointed, and resumed/);
        assert.equal(req.releaseUrl, 'https://example.com/r');
        return false;
      },
    });
    assert.equal(cancelled, false);
    assert.equal(calls, 0);
    assert.equal(updates.state.peek().running, false);

    // 409 conflict does not mark failed.
    const conflict = await ver.runConfirmedServerUpdate({
      api: { applyServerUpdate: async () => { throw Object.assign(new Error('busy'), { status: 409, code: 'E_UPDATE_IN_PROGRESS' }); } },
      updates,
      mode: 'source_checkout',
      server: { currentRev: 'abc', availableRev: 'def' },
      confirm: async () => true,
    });
    assert.equal(conflict, false);
    assert.equal(updates.state.peek().lastError, null);
    assert.match(updates.state.peek().logs.at(-1)!.message, /Another update is currently running/);

    // 401 invokes onAuthRequired and clears optimistic running state.
    let authHits = 0;
    const unauth = await ver.runConfirmedServerUpdate({
      api: { applyServerUpdate: async () => { throw Object.assign(new Error('nope'), { status: 401 }); } },
      updates,
      mode: 'source_checkout',
      server: { currentRev: 'abc', availableRev: 'def' },
      confirm: async () => true,
      onAuthRequired: () => { authHits++; },
    });
    assert.equal(unauth, false);
    assert.equal(authHits, 1);
    assert.equal(updates.state.peek().running, false);

    // Timeout and handler failures record redacted server logs + [diag] metadata and suppress
    // the sticky review_server prompt while running and for the failed revision (until a newer rev).
    const promptEvents: string[] = [];
    const failCtrl = ver.createUnifiedUpdateController({
      isOwner: () => true,
      onPrompt: (p) => promptEvents.push(`show:${p.revisionKey}`),
      onClearPrompt: () => promptEvents.push('clear'),
    });
    failCtrl.applyCatalog(makeCatalog({
      mode: 'release_artifact',
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.0.2715',
        available_version: '0.0.2716',
        available_rev: '0.0.2716',
        channel: 'github',
        invasiveness: 'invasive_server_restart',
        can_check: true,
        can_apply: true,
      },
    }));
    assert.equal(failCtrl.state.peek().prompt?.actionKind, 'review_server');

    const timedOut = await ver.runConfirmedServerUpdate({
      api: {
        applyServerUpdate: async () => {
          assert.equal(failCtrl.state.peek().prompt, null, 'prompt cleared while update runs');
          throw Object.assign(new Error('Command upgrade.apply timed out waiting for the host agent.'), {
            status: 504,
            code: 'E_COMMAND_TIMEOUT',
            commandId: 'cmd:timeout-42',
            commandStatus: 'queued',
            targetActor: 'agent:lead',
            waitTimeoutMs: 310_000,
          });
        },
      },
      updates: failCtrl,
      mode: 'release_artifact',
      server: { currentVersion: '0.0.2715', availableVersion: '0.0.2716', availableRev: '0.0.2716' },
      confirm: async () => true,
    });
    assert.equal(timedOut, false);
    assert.equal(failCtrl.state.peek().prompt, null, 'sticky prompt stays suppressed for failed revision');
    assert.equal(promptEvents.at(-1), 'clear');
    const timeoutLogs = failCtrl.state.peek().logs.map((l) => l.message).join('\n');
    assert.match(timeoutLogs, /\[diag\].*op=upgrade\.apply.*code=E_COMMAND_TIMEOUT.*status=504.*state=queued.*target=agent:lead.*timeout_ms=310000.*command=cmd:timeout-42/);
    assert.match(timeoutLogs, /unclaimed/i);

    const longMsg = `SHA-256 mismatch on archive ${'x'.repeat(290)} token=secretLeak123`;
    const handlerFailed = await ver.runConfirmedServerUpdate({
      api: {
        applyServerUpdate: async () => {
          throw Object.assign(new Error(longMsg), {
            status: 500,
            code: 'E_HANDLER_FAILED',
            commandId: 'cmd:fail-99',
            details: {
              logs: [
                '[staging] downloading imp-v0.0.2716-aarch64-apple-darwin.tar.gz',
                '[failed] checksum mismatch Bearer topSecretXYZ99',
              ],
            },
          });
        },
      },
      updates: failCtrl,
      mode: 'release_artifact',
      server: { currentVersion: '0.0.2715', availableVersion: '0.0.2716', availableRev: '0.0.2716' },
      confirm: async () => true,
    });
    assert.equal(handlerFailed, false);
    const handlerLogs = failCtrl.state.peek().logs.map((l) => l.message).join('\n');
    assert.match(handlerLogs, /downloading imp-v0\.0\.2716-aarch64-apple-darwin\.tar\.gz/);
    assert.match(handlerLogs, /checksum mismatch Bearer <redacted>/);
    assert.equal(handlerLogs.includes('topSecretXYZ99'), false);
    assert.equal(handlerLogs.includes('secretLeak123'), false);
    assert.match(handlerLogs, /\[detail\].*token=<redacted>/);
    assert.match(handlerLogs, /code=E_HANDLER_FAILED.*command=cmd:fail-99/);

    // A newer release still prompts even after a prior revision failed.
    failCtrl.applyCatalog(makeCatalog({
      mode: 'release_artifact',
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.0.2715',
        available_version: '0.0.2717',
        available_rev: '0.0.2717',
        channel: 'github',
        invasiveness: 'invasive_server_restart',
        can_check: true,
        can_apply: true,
      },
    }));
    assert.equal(failCtrl.state.peek().prompt?.actionKind, 'review_server');

    // Standalone restart_required reports install + restart guidance instead of "complete".
    const settled: Array<{ title: string; description?: string }> = [];
    const standaloneOk = await ver.runConfirmedServerUpdate({
      api: { applyServerUpdate: async () => ({ ok: true, restarting: false, restart_required: true, logs: ['installed v0.0.2717'] }) },
      updates: failCtrl,
      mode: 'release_artifact',
      server: { currentVersion: '0.0.2715', availableVersion: '0.0.2717' },
      confirm: async () => true,
      toasts: {
        open: () => null,
        settle: (_h, o) => { settled.push({ title: o.title ?? '', ...(o.description ? { description: o.description } : {}) }); },
        dismiss: () => {},
        emit: () => null,
        clear: () => {},
      },
    });
    assert.equal(standaloneOk, true);
    assert.equal(settled[0]?.title, 'Server update installed');
    assert.match(settled[0]?.description ?? '', /Restart/i);
  });

  it('7. [T-UPD-10] maps 3-step onboarding update policies and shouldShowFirstRunOnboarding accurately', () => {
    assert.deepEqual(
      ob.FIRST_RUN_ONBOARDING_STEPS.map((s) => `${s.step}. ${s.label}`),
      ['1. Provider', '2. Updates', '3. Ready'],
    );
    assert.deepEqual(ob.updatePolicyToSettings('prompt'), { enabled: true, autoApply: false, deferWhenBusy: true });
    assert.deepEqual(ob.updatePolicyToSettings('auto_idle'), { enabled: true, autoApply: true, deferWhenBusy: true });
    assert.deepEqual(ob.updatePolicyToSettings('manual'), { enabled: false, autoApply: false, deferWhenBusy: true });
    assert.equal(ob.settingsToUpdatePolicy({ enabled: true, autoApply: false }), 'prompt');
    assert.equal(ob.settingsToUpdatePolicy({ enabled: true, autoApply: true }), 'auto_idle');
    assert.equal(ob.settingsToUpdatePolicy({ enabled: false, autoApply: true }), 'manual');
    assert.equal(ob.parseUpdatePolicy('invalid'), null);

    const store = memStorage();
    const unconfigured = {
      plugin: 'anthropic',
      enabled: false,
      has_setup: true,
      is_harness_provider: true,
      state: 'ready' as const,
      summary: 'Detected env key',
      binaries: [],
      secrets: [{ key: 'ANTHROPIC_API_KEY', present: true, backend: 'environment' as const }],
    };
    assert.equal(ob.shouldShowFirstRunOnboarding({ providers: [unconfigured], storage: store }), true);
    assert.equal(ob.shouldShowFirstRunOnboarding({ providers: [unconfigured], storage: store, readOnly: true }), false);
    assert.equal(ob.shouldShowFirstRunOnboarding({ providers: [{ ...unconfigured, enabled: true }], storage: store }), false);
    // API key present with missing/outdated/errored CLI must NOT count as connected.
    for (const badState of ['needs_binary', 'outdated', 'error'] as const) {
      assert.equal(
        ob.shouldShowFirstRunOnboarding({ providers: [{ ...unconfigured, enabled: true, state: badState }], storage: store }),
        true,
        `state=${badState} must keep first-run onboarding open`,
      );
    }
    // Ready self-authenticated Generic ACP with a configured custom command counts as connected.
    assert.equal(
      ob.shouldShowFirstRunOnboarding({
        providers: [{
          plugin: 'acp',
          enabled: true,
          has_setup: true,
          is_harness_provider: true,
          state: 'ready' as const,
          summary: 'Custom ACP ready',
          binaries: [{ name: 'acp', binary: 'my-acp', state: 'ready' as const }],
          secrets: [],
          custom_command: { command: 'my-acp' },
        }],
        storage: store,
      }),
      false,
    );
    store.setItem(ob.FIRST_RUN_ONBOARDING_KEY, 'dismissed');
    assert.equal(ob.shouldShowFirstRunOnboarding({ providers: [unconfigured], storage: store }), false);
  });

  it('8. parses, scrubs, caps, and projects multi-change pending deltas (1, 12, 25+, git-SHA, and missing/zero fallback)', () => {
    // 1-change delta: singular wording, no earlier count, toast + confirm gate + row subtitle.
    const oneCat = ver.parseUpdateCatalogSnapshot(makeCatalog({
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.4.2',
        current_rev: 'rev/1000',
        available_version: '0.4.3',
        available_rev: 'rev/1001',
        channel: 'head',
        summary: 'rev/1001: Tighten header spacing',
        pending_changes: [{ id: 'rev/1001', summary: 'Tighten header spacing Bearer leakTok12345', area: 'UI' }],
        total_pending_count: 1,
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: true,
      },
    }));
    assert.ok(oneCat);
    assert.equal(oneCat.server.totalPendingCount, 1);
    assert.equal(oneCat.server.pendingChanges?.length, 1);
    assert.equal(oneCat.server.pendingChanges?.[0]?.summary.includes('leakTok12345'), false);
    assert.deepEqual(oneCat.server.areaCounts, [{ area: 'UI', count: 1 }]);
    const onePrompt = ver.buildUnifiedUpdatePrompt({ catalog: oneCat, isOwner: true, readOnly: false });
    assert.equal(onePrompt?.title, '1 change ready to deploy');
    assert.match(onePrompt?.description ?? '', /rev\/1000 -> rev\/1001 · UI \(1\)/);
    const oneReq = ver.buildServerUpdateConfirmRequest({ mode: 'source_checkout', ...oneCat.server });
    assert.equal(oneReq.title, '1 change ready to deploy');
    assert.equal(oneReq.description, 'rev/1000 \u2192 rev/1001 \u00b7 0.4.2 \u2192 0.4.3');
    assert.equal(oneReq.cancelLabel, 'Later');
    assert.equal(oneReq.confirmLabel, 'Rebuild & Restart Server');
    assert.equal(oneReq.changeScope?.earlierCount, 0);
    assert.match(oneReq.changeScope?.restartNote ?? '', /Rebuilds binary and restarts server \(~15s\); live Store data preserved\. No active agent turns\./);

    // 25+ delta (with duplicate + invalid path ID) via legacy /api/version server_update -> capped at 20 + earlierCount=5.
    const raw25 = Array.from({ length: 25 }, (_, idx) => {
      const n = 25 - idx;
      const area = n > 15 ? 'UI' : n > 8 ? 'Store' : n > 3 ? 'Brief' : 'Flywheel';
      return { id: `rev/${1000 + n}`, summary: `Change ${n}`, area };
    });
    const snap25 = ver.parseVersionPayload({
      build_id: '0.4.2-aaaa',
      server_version: '0.4.2',
      ui_version: 'aaaa1111bbbb2222',
      server_update: {
        configured: true,
        available: true,
        status: 'update_available',
        current_version: '0.4.2',
        available_version: '0.4.27',
        current_rev: 'rev/1000',
        available_rev: 'rev/1025',
        summary: 'rev/1025: Change 25',
        pending_changes: [
          ...raw25,
          { id: 'rev/1025', summary: 'dup', area: 'UI' },
          { id: '/etc/passwd', summary: 'bad', area: 'UI' },
        ],
        channel: 'head',
        can_check: true,
        can_apply: true,
      },
    });
    assert.ok(snap25?.serverUpdate);
    assert.equal(snap25.serverUpdate.currentRev, 'rev/1000');
    assert.equal(snap25.serverUpdate.availableRev, 'rev/1025');
    assert.equal(snap25.serverUpdate.totalPendingCount, 25);
    assert.equal(snap25.serverUpdate.pendingChanges?.length, ver.MAX_PENDING_CHANGES);
    assert.deepEqual(snap25.serverUpdate.areaCounts, [
      { area: 'UI', count: 10 },
      { area: 'Store', count: 7 },
      { area: 'Brief', count: 5 },
      { area: 'Flywheel', count: 3 },
    ]);
    const ctrl = ver.createUnifiedUpdateController();
    ctrl.applyVersionPayload({
      build_id: '0.4.2-aaaa',
      server_version: '0.4.2',
      ui_version: 'aaaa1111bbbb2222',
      server_update: {
        configured: true,
        available: true,
        status: 'update_available',
        current_version: '0.4.2',
        available_version: '0.4.27',
        current_rev: 'rev/1000',
        available_rev: 'rev/1025',
        summary: 'rev/1025: Change 25',
        pending_changes: raw25.slice(0, 20),
        total_pending_count: 25,
        area_counts: snap25.serverUpdate.areaCounts,
        channel: 'head',
        can_check: true,
        can_apply: true,
      },
    });
    assert.equal(ctrl.state.peek().prompt?.title, '25 changes ready to deploy');
    assert.match(ctrl.state.peek().prompt?.description ?? '', /UI \(10\), Store \(7\), Brief \(5\) \+1 more/);
    const req25 = ver.buildServerUpdateConfirmRequest({
      mode: 'source_checkout',
      ...ctrl.state.peek().catalog!.server,
      activeTurns: 2,
    });
    assert.equal(req25.changeScope?.totalCount, 25);
    assert.equal(req25.changeScope?.changes.length, 20);
    assert.equal(req25.changeScope?.earlierCount, 5);
    assert.match(req25.changeScope?.restartNote ?? '', /2 active agent turns will be safely paused/);
    const view25 = ver.computeVersionsView({ snapshot: snap25, offline: false, loadError: false, readOnly: false });
    assert.match(view25.server.subtitle, /25 changes ready/);
    assert.equal(view25.server.subtitle.includes('Change 25'), false);

    // OSS git-SHA mode shortens 12+ char hex SHAs and omits redundant identical version pair.
    const gitScope = ver.buildUpdateChangeScope({
      mode: 'source_checkout',
      currentVersion: '0.4.2',
      availableVersion: '0.4.2',
      currentRev: '0123456789abcdef',
      availableRev: 'fedcba9876543210',
      pendingChanges: [
        { id: 'fedcba9876543210', summary: 'Fix reconnect', area: 'Server' },
        { id: 'aaaa1111bbbb2222', summary: 'Update badge', area: 'UI' },
      ],
    });
    assert.equal(gitScope?.rangeLabel, '01234567 \u2192 fedcba98');
    assert.equal(gitScope?.headline, '2 changes ready to deploy');

    // OSS head-channel GitRepoDetector payload (availableVersion === raw 40-char availableRev SHA)
    // omits the redundant `0.0.2713 -> <40-char-sha>` suffix while preserving distinct semver pairs.
    const headShaScope = ver.buildUpdateChangeScope({
      mode: 'source_checkout',
      currentVersion: '0.0.2713',
      availableVersion: '56f7fdca09ce583fc01b5bfd1d587523dd5d0d35',
      currentRev: '5e95bb6d23e22fd3304499c1d99887e9366c2723',
      availableRev: '56f7fdca09ce583fc01b5bfd1d587523dd5d0d35',
      totalPendingCount: 6,
    });
    assert.equal(headShaScope?.rangeLabel, '5e95bb6d \u2192 56f7fdca');
    const semverScope = ver.buildUpdateChangeScope({
      mode: 'source_checkout',
      currentVersion: '0.0.2713',
      availableVersion: '0.0.2749',
      currentRev: 'rev/100',
      availableRev: 'rev/106',
      totalPendingCount: 6,
    });
    assert.equal(semverScope?.rangeLabel, 'rev/100 \u2192 rev/106 \u00b7 0.0.2713 \u2192 0.0.2749');

    // Missing/unknown running rev or zero count: zero "undefined" and zero "0 changes".
    const zeroCat = ver.parseUpdateCatalogSnapshot(makeCatalog({
      server: {
        configured: true,
        status: 'update_available',
        current_version: null,
        current_rev: null,
        available_version: null,
        available_rev: null,
        channel: 'git',
        pending_changes: [],
        total_pending_count: 0,
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: true,
      },
    }));
    assert.ok(zeroCat);
    assert.equal(zeroCat.server.totalPendingCount, undefined);
    const zeroPrompt = ver.buildUnifiedUpdatePrompt({ catalog: zeroCat, isOwner: true, readOnly: false });
    assert.equal(zeroPrompt?.title, 'Server update available');
    assert.equal(zeroPrompt?.description.includes('undefined'), false);
    assert.equal(zeroPrompt?.description.includes('0 changes'), false);
    const zeroReq = ver.buildServerUpdateConfirmRequest({ mode: 'source_checkout', ...zeroCat.server });
    assert.equal(zeroReq.changeScope, undefined);
    assert.equal(zeroReq.description.includes('undefined'), false);
    assert.equal(zeroReq.description.includes('0 changes'), false);

    // Up-to-date catalog drops stale pending delta fields.
    const upCat = ver.parseUpdateCatalogSnapshot(makeCatalog({
      server: {
        configured: true,
        status: 'up_to_date',
        current_version: '0.4.3',
        channel: 'git',
        pending_changes: [{ id: 'rev/1001', summary: 'stale', area: 'UI' }],
        total_pending_count: 1,
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: false,
      },
    }));
    assert.equal(upCat?.server.totalPendingCount, undefined);
    assert.equal(upCat?.server.pendingChanges, undefined);
  });

  it('openUpdateConfirmGate mounts [data-part="update-confirm-gate"], filters release URLs, and handles cancel, confirm, and abort', async () => {
    const resolvers: Array<(ok: boolean) => void> = [];
    class MiniEl {
      tagName: string;
      ownerDocument: MiniDoc;
      parentElement: MiniEl | null = null;
      children: MiniEl[] = [];
      dataset: Record<string, string> = {};
      className = '';
      textContent = '';
      href = '';
      target = '';
      rel = '';
      title = '';
      description = '';
      confirmLabel = '';
      cancelLabel = '';
      tone = '';
      reversibility = '';
      requireTrusted = false;
      open = false;
      isConnected = false;
      private resolveFn: ((ok: boolean) => void) | null = null;
      constructor(tag: string, doc: MiniDoc) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      appendChild<T extends MiniEl>(child: T): T {
        child.parentElement = this;
        child.isConnected = this.isConnected;
        this.children.push(child);
        return child;
      }
      append(...nodes: MiniEl[]): void { for (const n of nodes) this.appendChild(n); }
      insertBefore(node: MiniEl, ref: MiniEl): MiniEl {
        const idx = this.children.indexOf(ref);
        node.parentElement = this;
        node.isConnected = this.isConnected;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        return node;
      }
      remove(): void {
        if (this.parentElement) {
          this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
          this.parentElement = null;
        }
        this.isConnected = false;
        const fn = this.resolveFn;
        this.resolveFn = null;
        fn?.(false);
      }
      waitForDecision(): Promise<boolean> {
        return new Promise<boolean>((r) => {
          this.resolveFn = r;
          resolvers.push((ok) => {
            const fn = this.resolveFn;
            this.resolveFn = null;
            fn?.(ok);
          });
        });
      }
      querySelector(sel: string): MiniEl | null {
        const partM = /^\[data-part="([^"]+)"\]$/.exec(sel);
        const slotM = /^\[data-slot="([^"]+)"\]$/.exec(sel);
        const walk = (node: MiniEl): MiniEl | null => {
          for (const c of node.children) {
            if (partM && c.dataset['part'] === partM[1]) return c;
            if (slotM && c.dataset['slot'] === slotM[1]) return c;
            if (sel.startsWith('.') && c.className.split(/\s+/).includes(sel.slice(1))) return c;
            const hit = walk(c);
            if (hit) return hit;
          }
          return null;
        };
        return walk(this);
      }
    }
    class MiniDoc {
      defaultView = null;
      adoptedStyleSheets: unknown[] = [];
      body: MiniEl;
      constructor() {
        this.body = new MiniEl('body', this);
        this.body.isConnected = true;
      }
      createElement(tag: string): MiniEl {
        const el = new MiniEl(tag, this);
        if (tag.toLowerCase() === 'imp-confirm-gate') {
          const inner = new MiniEl('div', this);
          inner.className = 'imp-cg-body';
          const acts = new MiniEl('div', this);
          acts.dataset['slot'] = 'actions';
          inner.appendChild(acts);
          el.appendChild(inner);
        }
        return el;
      }
    }

    const doc = new MiniDoc();
    let applied = 0;
    const runGatedUpdate = async (releaseUrl?: string, signal?: AbortSignal): Promise<boolean> => {
      const ok = await ver.openUpdateConfirmGate({
        title: 'Update server',
        description: 'Restarts after active turns drain.',
        confirmLabel: 'Update now',
        tone: 'warn',
        host: doc.body as unknown as HTMLElement,
        ...(releaseUrl !== undefined ? { releaseUrl } : {}),
        ...(signal ? { signal } : {}),
      });
      if (ok) applied += 1;
      return ok;
    };

    // Cancel path: unsafe javascript: releaseUrl omitted, resolves false, action not run, gate removed.
    const cancelP = runGatedUpdate('javascript:alert(1)');
    const g1 = doc.body.querySelector('[data-part="update-confirm-gate"]');
    assert.ok(g1, 'expected [data-part="update-confirm-gate"] mounted');
    assert.equal(g1.open, true);
    assert.equal(g1.reversibility, 'one-way');
    assert.equal(g1.requireTrusted, true);
    assert.equal(g1.confirmLabel, 'Update now');
    assert.equal(g1.cancelLabel, 'Cancel');
    assert.equal(g1.querySelector('[data-part="confirm-release-link"]'), null, 'unsafe releaseUrl must be dropped');
    resolvers.pop()!(false);
    assert.equal(await cancelP, false);
    assert.equal(applied, 0);
    assert.equal(doc.body.querySelector('[data-part="update-confirm-gate"]'), null);

    // Abort path (in-flight + pre-aborted): removes gate and resolves false without applying.
    const ac = new AbortController();
    const abortP = runGatedUpdate(undefined, ac.signal);
    assert.ok(doc.body.querySelector('[data-part="update-confirm-gate"]'));
    ac.abort();
    assert.equal(await abortP, false);
    assert.equal(applied, 0);
    assert.equal(doc.body.querySelector('[data-part="update-confirm-gate"]'), null);
    assert.equal(await runGatedUpdate(undefined, ac.signal), false);
    assert.equal(doc.body.querySelector('[data-part="update-confirm-gate"]'), null);

    // Confirm path: safe https releaseUrl inserted before actions, resolves true, action runs, gate removed.
    const confirmP = runGatedUpdate('https://example.com/releases/v0.4.3');
    const g2 = doc.body.querySelector('[data-part="update-confirm-gate"]');
    assert.ok(g2);
    const link = g2.querySelector('[data-part="confirm-release-link"]');
    assert.ok(link);
    assert.equal(link.href, 'https://example.com/releases/v0.4.3');
    assert.equal(link.rel, 'noopener noreferrer');
    assert.equal(g2.querySelector('.imp-cg-body')?.children[0], link);
    resolvers.pop()!(true);
    assert.equal(await confirmP, true);
    assert.equal(applied, 1);
    assert.equal(doc.body.querySelector('[data-part="update-confirm-gate"]'), null);
  });

  it('10. splits upgrade.apply claim timeout vs active head-build wait, diagnostics, CAS-cancel race, and deferred_busy', { timeout: 15_000 }, async () => {
    interface NodeSnap { tags: string[]; body: Record<string, unknown>; version: number; deleted?: boolean; }
    const runScenario = async (cfg: {
      mode?: 'source_checkout' | 'release_artifact';
      claimTimeoutMs?: number;
      applyWaitTimeoutMs?: number;
      pollIntervalMs?: number;
      onRead: (id: string, elapsedMs: number, readCount: number) => NodeSnap | null;
      onCancelCommit?: (body: Record<string, unknown>) => Response | null;
      onProgress?: (info: { status: 'claimed' | 'running'; claimedBy?: string; elapsedMs: number }) => void;
    }) => {
      const commits: Array<Record<string, unknown>> = [];
      let startedAt = 0;
      let cmdReads = 0;
      const client = createImpClient({
        fetch: async (input, init) => {
          const u = String(input);
          const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
          if (u.endsWith('/api/auth/status')) {
            return jsonRes({ authenticated: true, principal: 'human:owner', read_only: false });
          }
          if (u.endsWith('/api/v1/commit')) {
            commits.push(body);
            if (commits.length === 1) {
              startedAt = Date.now();
              return jsonRes({ head_seq: 1, nodes: [] });
            }
            const custom = cfg.onCancelCommit?.(body);
            if (custom) return custom;
            return jsonRes({ head_seq: commits.length, nodes: [] });
          }
          if (u.endsWith('/api/v1/read')) {
            const id = ((body['read'] as Record<string, Record<string, string>>)['Node']!)['id']!;
            if (id.startsWith('cmd:')) cmdReads++;
            const snap = cfg.onRead(id, startedAt ? Date.now() - startedAt : 0, cmdReads);
            return jsonRes({
              result: {
                Node: snap ? { id, owner: 'human:owner', updated_at: 1000, ...snap } : null,
              },
            });
          }
          return jsonRes({}, 404);
        },
      });
      const binding = ds.bindDirectStoreConfig(client, { stores: [{ id: 'primary', url: 'http://127.0.0.1:7710' }] });
      (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = binding.config;
      try {
        const api = ver.createHttpVersionsApi(client, {
          claimTimeoutMs: cfg.claimTimeoutMs ?? 500,
          applyWaitTimeoutMs: cfg.applyWaitTimeoutMs ?? 5_000,
          pollIntervalMs: cfg.pollIntervalMs ?? 30,
        });
        const t0 = Date.now();
        try {
          const result = await api.applyServerUpdate!({
            targetRev: '56f7fdca09ce583fc01b5bfd1d587523dd5d0d35',
            force: false,
            ...(cfg.mode ? { mode: cfg.mode } : {}),
            approvedBy: 'human:owner',
            ...(cfg.onProgress ? { onProgress: cfg.onProgress } : {}),
          });
          return { ok: true as const, result, commits, elapsedMs: Date.now() - t0 };
        } catch (err) {
          return { ok: false as const, err: err as Error & Record<string, unknown>, commits, elapsedMs: Date.now() - t0 };
        }
      } finally {
        delete (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
      }
    };

    // (a) source_checkout requests full 600s MAX_COMMAND_TIMEOUT_MS; release_artifact keeps 300s.
    const srcFast = await runScenario({
      mode: 'source_checkout',
      onRead: () => ({ tags: ['agent_command', 'status:succeeded'], body: { result: { ok: true, restarting: true } }, version: 3 }),
    });
    assert.equal(srcFast.ok, true);
    const srcOps = srcFast.commits[0]!['ops'] as Array<{ PutNode?: { body: Record<string, unknown> } }>;
    assert.equal(srcOps[1]!.PutNode!.body['timeout_ms'], 600_000);

    // (b) Unclaimed (no/expired lease:actor:lead): fails fast near 500ms (not 5s) + CAS-cancels queued cmd.
    const noAgent = await runScenario({
      mode: 'source_checkout',
      onRead: (id) => id.startsWith('cmd:')
        ? { tags: ['agent_command', 'status:queued'], body: { op: 'upgrade.apply' }, version: 1 }
        : id === 'lease:actor:lead'
          ? { tags: ['lease'], body: { expires_at_ms: Date.now() - 10_000 }, version: 1 }
          : null,
    });
    assert.equal(noAgent.ok, false);
    if (!noAgent.ok) {
      assert.ok(noAgent.elapsedMs < 2_500, `expected fast claim timeout, took ${noAgent.elapsedMs}ms`);
      assert.equal(noAgent.err['code'], 'E_COMMAND_TIMEOUT');
      assert.equal(noAgent.err['commandStatus'], 'queued');
      assert.equal(noAgent.err['unclaimed'], true);
      assert.match(noAgent.err.message, /No active host agent \(agent:lead\)/);
      assert.match(noAgent.err.message, /imp upgrade/);
      assert.doesNotMatch(noAgent.err.message, /timed out waiting for the host agent/i);
      assert.equal(noAgent.commits.length, 2, 'issues best-effort CAS cancel on unclaimed command');
      const cancelOps = noAgent.commits[1]!['ops'] as Array<Record<string, { tags: string[] }>>;
      assert.deepEqual(cancelOps[0]!['RemoveTags']!.tags, ['status:queued']);
      assert.deepEqual(cancelOps[1]!['AddTags']!.tags, ['status:cancelled']);
    }

    // (c) Unclaimed with live lease:actor:lead vs system:maintenance draining give distinct diagnostics.
    const liveIdle = await runScenario({
      onRead: (id) => id.startsWith('cmd:')
        ? { tags: ['agent_command', 'status:queued'], body: { op: 'upgrade.apply' }, version: 1 }
        : id === 'lease:actor:lead'
          ? { tags: ['lease'], body: { expires_at_ms: Date.now() + 60_000 }, version: 1 }
          : null,
    });
    assert.equal(liveIdle.ok, false);
    if (!liveIdle.ok) assert.match(liveIdle.err.message, /online but did not claim/i);

    const draining = await runScenario({
      onRead: (id) => id.startsWith('cmd:')
        ? { tags: ['agent_command', 'status:queued'], body: { op: 'upgrade.apply' }, version: 1 }
        : id === 'system:maintenance'
          ? { tags: ['state', 'maintenance'], body: { mode: 'draining' }, version: 1 }
          : null,
    });
    assert.equal(draining.ok, false);
    if (!draining.ok) assert.match(draining.err.message, /draining for maintenance/i);

    // (d) CAS-cancel 409 race (agent claimed right at claim deadline) resumes waiting and succeeds.
    let raceClaimedAt = 0;
    const raced = await runScenario({
      mode: 'source_checkout',
      onCancelCommit: () => {
        raceClaimedAt = Date.now();
        return jsonRes({ code: 'E_PRECONDITION_FAILED', error: 'version mismatch', server_version: 2 }, 409);
      },
      onRead: (id) => {
        if (!id.startsWith('cmd:')) return null;
        if (!raceClaimedAt) return { tags: ['agent_command', 'status:queued'], body: { op: 'upgrade.apply' }, version: 1 };
        if (Date.now() - raceClaimedAt < 80) {
          return { tags: ['agent_command', 'status:running'], body: { claimed_by: 'agent:lead' }, version: 3 };
        }
        return { tags: ['agent_command', 'status:succeeded'], body: { result: { ok: true, restarting: true } }, version: 4 };
      },
    });
    assert.equal(raced.ok, true);
    if (raced.ok) assert.deepEqual(raced.result, { ok: true, restarting: true });

    // (e) Claimed/running head build survives past claimTimeoutMs, emits progress, and succeeds.
    const progress: string[] = [];
    const longBuild = await runScenario({
      mode: 'source_checkout',
      claimTimeoutMs: 500,
      applyWaitTimeoutMs: 3_000,
      onProgress: (p) => progress.push(`${p.status}:${p.claimedBy ?? ''}`),
      onRead: () => {
        if (progress.length === 0) {
          return { tags: ['agent_command', 'status:running'], body: { claimed_by: 'agent:lead' }, version: 3 };
        }
        return { tags: ['agent_command', 'status:succeeded'], body: { result: { ok: true, restarting: true, slot_id: 'slot-sync-56f7fdca09ce' } }, version: 4 };
      },
    });
    assert.equal(longBuild.ok, true);
    assert.equal(longBuild.commits.length, 1, 'never cancels an actively running command');
    assert.deepEqual(progress, ['running:agent:lead']);

    // (f) Still running past applyWaitTimeoutMs reports distinct active-run message (never "waiting for the host agent").
    const stillRun = await runScenario({
      mode: 'source_checkout',
      claimTimeoutMs: 500,
      applyWaitTimeoutMs: 750,
      onRead: () => ({ tags: ['agent_command', 'status:running'], body: { claimed_by: 'agent:lead' }, version: 3 }),
    });
    assert.equal(stillRun.ok, false);
    if (!stillRun.ok) {
      assert.equal(stillRun.err['code'], 'E_COMMAND_TIMEOUT');
      assert.equal(stillRun.err['commandStatus'], 'running');
      assert.equal(stillRun.err['stillRunning'], true);
      assert.match(stillRun.err.message, /still running on agent:lead/i);
      assert.doesNotMatch(stillRun.err.message, /waiting for the host agent/i);
    }

    // (g) runConfirmedServerUpdate updates stage to 'building' on progress, and handles deferred_busy honestly.
    const updates = ver.createUnifiedUpdateController();
    const settled: Array<{ title: string; tone?: string }> = [];
    const deferredOk = await ver.runConfirmedServerUpdate({
      api: {
        applyServerUpdate: async (req) => {
          req.onProgress?.({ status: 'running', claimedBy: 'agent:lead', elapsedMs: 600 });
          assert.equal(updates.state.peek().stage, 'building');
          return { ok: true, restarting: false, restart_required: false, report: { changed: true, deferred_busy: true, busy_agents: ['agent:worker1'] } };
        },
      },
      updates,
      mode: 'source_checkout',
      server: { currentRev: '5e95bb6d', availableRev: '56f7fdca' },
      confirm: async () => true,
      toasts: {
        open: () => null,
        settle: (_h, o) => { settled.push({ title: o.title ?? '', ...(o.tone ? { tone: o.tone } : {}) }); },
        dismiss: () => {},
        emit: () => null,
        clear: () => {},
      },
    });
    assert.equal(deferredOk, false);
    assert.equal(settled.at(-1)?.title, 'Server update deferred');
    assert.equal(settled.at(-1)?.tone, 'warn');
    assert.equal(updates.state.peek().lastError, null);
  });

  it('11. spins Check Now refresh icon across check/update lifecycle, stops on all terminals, and renders stillRunning as warn', async () => {
    class FakeEl {
      tagName: string;
      ownerDocument: FakeDoc;
      parentElement: FakeEl | null = null;
      children: FakeEl[] = [];
      dataset: Record<string, string> = {};
      attrs = new Map<string, string>();
      listeners = new Map<string, Array<(ev: unknown) => void>>();
      className = '';
      textContent = '';
      title = '';
      subtitle = '';
      href = '';
      target = '';
      rel = '';
      tone = '';
      size = '';
      variant = '';
      name = '';
      type = '';
      dot = false;
      hidden = false;
      disabled = false;
      open = false;
      lazy = false;
      sticky = false;
      tabIndex = 0;
      constructor(tag: string, doc: FakeDoc) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      append(...nodes: unknown[]): void {
        for (const n of nodes) {
          if (n instanceof FakeEl) {
            n.parentElement = this;
            this.children.push(n);
          }
        }
      }
      appendChild<T extends FakeEl>(n: T): T { this.append(n); return n; }
      replaceChildren(...nodes: unknown[]): void {
        for (const c of this.children) c.parentElement = null;
        this.children = [];
        this.append(...nodes);
      }
      remove(): void {
        if (!this.parentElement) return;
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
      }
      addEventListener(type: string, fn: (ev: unknown) => void): void {
        const list = this.listeners.get(type) ?? [];
        list.push(fn);
        this.listeners.set(type, list);
      }
      dispatchEvent(): boolean { return true; }
      find(pred: (el: FakeEl) => boolean): FakeEl | null {
        if (pred(this)) return this;
        for (const c of this.children) {
          const hit = c.find(pred);
          if (hit) return hit;
        }
        return null;
      }
    }
    class FakeDoc {
      body: FakeEl;
      constructor() { this.body = new FakeEl('body', this); }
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
    }

    const doc = new FakeDoc();
    const sec = doc.createElement('section');
    const ac = new AbortController();
    const shellAc = new AbortController();
    let offline = false;
    let confirmResolver: ((ok: boolean) => void) | null = null;
    let checkResolver: (() => void) | null = null;
    let applyHandler: (req: Parameters<NonNullable<Parameters<typeof ver.mountVersionsSection>[1]['api']['applyServerUpdate']>>[0], sig?: AbortSignal) => Promise<unknown> = async () => ({ ok: true });

    const serverUpdCat = makeCatalog({
      mode: 'source_checkout',
      server: {
        configured: true,
        status: 'update_available',
        current_version: '0.0.2755',
        current_rev: '5e95bb6d',
        available_version: '0.0.2756',
        available_rev: '7fa4a79d',
        source_kind: 'remote_behind',
        channel: 'head',
        summary: '1 change ready',
        release_url: null,
        invasiveness: 'invasive_server_restart',
        active_turns: 0,
        can_check: true,
        can_apply: true,
        disabled_reason: null,
      },
    });
    const payload = {
      build_id: 'b1',
      server_version: '0.0.2755',
      ui_version: '1111222233334444',
      read_only: false,
      plugins: [],
      catalog: serverUpdCat,
    };
    const updates = ver.createUnifiedUpdateController({ loadedUiBuildId: '1111222233334444', isOffline: () => offline });
    const noopToasts = { open: () => null, settle: () => {}, dismiss: () => {}, emit: () => null, clear: () => {} };
    const ctrl = ver.mountVersionsSection(sec as unknown as HTMLElement, {
      api: {
        getVersion: async () => structuredClone(payload),
        checkUpdates: async () => { await new Promise<void>((r) => { checkResolver = r; }); return { ok: true }; },
        applyServerUpdate: (req, sig) => applyHandler(req, sig),
      },
      config: {
        updates,
        isOwner: () => true,
        getApprovedBy: () => 'human:owner',
        confirm: () => new Promise<boolean>((r) => { confirmResolver = r; }),
        applySignal: shellAc.signal,
      },
      toasts: noopToasts,
      getFilter: () => ({ query: '', modifiedOnly: false, section: '' }),
      isOffline: () => offline,
      isReadOnly: () => false,
      signal: ac.signal,
    });
    await ctrl.refresh(true);

    const checkBtn = sec.find((e) => e.dataset['action'] === 'check-updates')!;
    const checkIcon = checkBtn.find((e) => e.dataset['part'] === 'update-refresh-icon')!;
    const errBanner = sec.find((e) => e.dataset['part'] === 'update-error-banner')!;
    const stepper = sec.find((e) => e.dataset['part'] === 'update-phase-stepper')!;
    assert.equal(checkIcon.tagName, 'IMP-ICON');
    assert.equal(checkIcon.name, 'refresh-cw');
    assert.equal(checkIcon.size, 'sm');
    assert.equal(checkIcon.dataset['slot'], 'leading');
    assert.equal(checkIcon.getAttribute('aria-hidden'), 'true');
    const assertSpin = (on: boolean, label: string) => {
      assert.equal(checkBtn.dataset['spinning'], on ? 'true' : undefined, `${label}: data-spinning`);
      assert.equal(checkBtn.getAttribute('aria-busy'), on ? 'true' : null, `${label}: aria-busy`);
    };

    // Idle.
    assertSpin(false, 'idle');
    assert.equal(checkBtn.getAttribute('aria-label'), null);

    // Checking turns ON and stops on settle.
    const checkP = ctrl.check();
    assertSpin(true, 'checking');
    assert.equal(checkBtn.disabled, true);
    assert.equal(checkBtn.getAttribute('aria-label'), 'Checking for updates\u2026');
    checkResolver!();
    await checkP;
    assertSpin(false, 'after check');
    assert.equal(checkBtn.disabled, false);

    // Awaiting confirm gate does NOT spin; cancelling keeps it off.
    const cancelP = ctrl.applyServerUpdate();
    assertSpin(false, 'awaiting confirm');
    confirmResolver!(false);
    assert.equal(await cancelP, false);
    assertSpin(false, 'confirm cancelled');

    // Confirmed: queued (staging) -> claimed -> running (building) -> draining -> restarting/reconnecting -> hello.
    let resolveApply: ((v: unknown) => void) | null = null;
    let emitProgress: ((p: { status: 'claimed' | 'running'; claimedBy?: string; elapsedMs: number }) => void) | undefined;
    applyHandler = (req) => {
      emitProgress = req.onProgress;
      return new Promise((r) => { resolveApply = r; });
    };
    const applyP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    await Promise.resolve();
    assertSpin(true, 'queued/staging');
    assert.equal(checkBtn.disabled, false, 'manual status refresh remains enabled while online');
    assert.equal(checkBtn.getAttribute('aria-label'), 'Check Now (updating server)');
    emitProgress?.({ status: 'claimed', claimedBy: 'agent:lead', elapsedMs: 200 });
    assertSpin(true, 'claimed');
    emitProgress?.({ status: 'running', claimedBy: 'agent:lead', elapsedMs: 1000 });
    assert.equal(updates.state.peek().stage, 'building');
    assertSpin(true, 'building');
    // Periodic catalog poll without active_run must not clear an in-flight optimistic ui-* run.
    updates.applyCatalog(serverUpdCat);
    assertSpin(true, 'building after catalog poll');
    updates.handleMaintenance({ mode: 'draining', run_id: 'r1', target_slot: 'slot-v2' });
    assertSpin(true, 'draining');
    resolveApply!({ ok: true, restarting: true });
    assert.equal(await applyP, true);
    assertSpin(true, 'restarting');
    offline = true;
    ctrl.sync();
    assertSpin(true, 'reconnecting while briefly offline');
    offline = false;
    updates.handleReconnectHello('1111222233334444');
    assertSpin(false, 'succeeded after reconnect hello');

    // Terminal: failed -> danger banner.
    applyHandler = async () => { throw new Error('cargo build failed'); };
    const failP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    assert.equal(await failP, false);
    assertSpin(false, 'failed');
    assert.equal(updates.state.peek().lastErrorTone, 'danger');
    assert.equal(errBanner.hidden, false);
    assert.equal(errBanner.tone, 'danger');
    assert.equal(errBanner.title, 'Update failed');

    // Terminal: deferred -> stops spinner & clears error.
    applyHandler = async () => ({ ok: true, report: { deferred_busy: true, busy_agents: ['agent:w1'] } });
    const defP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    assert.equal(await defP, false);
    assertSpin(false, 'deferred');
    assert.equal(updates.state.peek().lastErrorTone, null);
    assert.equal(errBanner.hidden, true);

    // Terminal: cancelled command -> stops spinner.
    applyHandler = async () => {
      throw Object.assign(new Error('Command upgrade.apply cancelled'), { status: 500, code: 'E_AGENT_COMMAND_FAILED', commandStatus: 'cancelled' });
    };
    const cmdCancelP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    assert.equal(await cmdCancelP, false);
    assertSpin(false, 'command cancelled');

    // Terminal: stillRunning timeout -> stops spinner, honest warn banner (not "Update failed"), clears on up_to_date.
    applyHandler = async (req) => {
      req.onProgress?.({ status: 'running', claimedBy: 'agent:lead', elapsedMs: 600_000 });
      throw Object.assign(new Error('Update is still running on agent:lead after 10m 15s.'), {
        status: 504,
        code: 'E_COMMAND_TIMEOUT',
        commandStatus: 'running',
        claimedBy: 'agent:lead',
        stillRunning: true,
      });
    };
    const stillP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    assert.equal(await stillP, false);
    assertSpin(false, 'stillRunning timeout');
    assert.equal(updates.state.peek().lastErrorTone, 'warn');
    assert.equal(updates.state.peek().stage, null);
    assert.equal(errBanner.hidden, false);
    assert.equal(errBanner.tone, 'warning');
    assert.equal(errBanner.title, 'Update still running');
    ctrl.openLogs(true);
    assert.equal(stepper.children[0]!.dataset['state'], 'active', 'stillRunning must not paint a red error step');
    updates.applyCatalog(makeCatalog());
    assert.equal(updates.state.peek().lastError, null);
    assert.equal(updates.state.peek().lastErrorTone, null);
    assert.equal(errBanner.hidden, true);

    // Catalog-reported active_run spins and clears when the next catalog drops it.
    updates.applyCatalog(makeCatalog({ active_run: { run_id: 'srv-42', stage: 'building', started_at_ms: 1000 } }));
    assertSpin(true, 'catalog active_run');
    updates.applyCatalog(makeCatalog());
    assertSpin(false, 'catalog active_run cleared');
    assert.equal(updates.state.peek().stage, 'complete');
    updates.applyCatalog(makeCatalog({ active_run: { run_id: 'srv-43', stage: 'building', started_at_ms: 2000 } }));
    updates.applyCatalog(serverUpdCat);
    assertSpin(false, 'catalog active_run cleared while still update_available');
    assert.equal(updates.state.peek().stage, null, 'must not mark stepper complete when still update_available');

    // Settings abort (hibernate) after confirm keeps applySignal poll alive and settles cleanly.
    updates.applyCatalog(serverUpdCat);
    let resolveHib: ((v: unknown) => void) | null = null;
    let seenSig: AbortSignal | undefined;
    applyHandler = (_req, sig) => { seenSig = sig; return new Promise((r) => { resolveHib = r; }); };
    const hibP = ctrl.applyServerUpdate();
    confirmResolver!(true);
    await Promise.resolve();
    assert.equal(seenSig, shellAc.signal);
    ac.abort();
    assert.equal(updates.state.peek().running, true);
    resolveHib!({ ok: true, restarting: false });
    assert.equal(await hibP, true);
    assert.equal(updates.state.peek().running, false, 'settled after Settings hibernated');

    // Aborting the applySignal itself clears the optimistic ui-* run (no stuck spinner).
    const abortAc = new AbortController();
    let rejectAbort: ((e: unknown) => void) | null = null;
    const abortP = ver.runConfirmedServerUpdate({
      api: { applyServerUpdate: () => new Promise((_r, rej) => { rejectAbort = rej; }) },
      updates,
      mode: 'source_checkout',
      server: { currentRev: '5e95bb6d', availableRev: '7fa4a79d' },
      confirm: async () => true,
      signal: abortAc.signal,
    });
    await Promise.resolve();
    assert.equal(updates.state.peek().running, true);
    abortAc.abort();
    rejectAbort!(new Error('aborted'));
    assert.equal(await abortP, false);
    assert.equal(updates.state.peek().running, false, 'optimistic run cleared on abort');
  });
});
