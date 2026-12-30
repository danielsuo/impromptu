// Unit & structural tests for packages/cos/ui (5-band projection, zero cross-plugin
// imports, strict --imp-* tokens, cos.view.json, bounded direct-Store queries,
// cos/control ProofReceipt + UndoHint, and gzip bundle budgets).
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const COS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(COS_UI, '..', '..', '..');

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

const [idx, model, api] = await Promise.all([
  import('../index.ts'),
  import('../cos_model.ts'),
  import('../cos_api.ts'),
]);

import type { CosRawNode, CosRawSnapshot } from '../cos_model.ts';

const NOW = 1_700_000_000_000;
const SHA_A = 'a'.repeat(64);
const SHA_B = 'b'.repeat(64);

function sampleSnapshot(): CosRawSnapshot {
  return {
    asOfSeq: 42,
    fetchedAtMs: NOW,
    inbox: [
      {
        id: 'inbox:1',
        tags: ['inbox', 'status:pending', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW - 10,
        body: {
          scope_id: 'proj-alpha',
          attention_reason: 'decision',
          preview_summary: 'Approve reply on issue 412',
          draft_id: 'cos:draft:proj-alpha:d-1',
          approver_principal: 'human:carol',
          on_edit: 'draft_reply',
        },
      },
      {
        id: 'inbox:2',
        tags: ['inbox', 'status:pending', 'scope_id:team-core'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW - 20,
        body: {
          scope_id: 'team-core',
          attention_reason: 'triage',
          title: 'Cycle-time p90 up 2x',
          target_tool: 'flywheel.friction_and_stall_watch',
        },
      },
      {
        id: 'inbox:snoozed',
        tags: ['inbox', 'status:pending', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: { scope_id: 'proj-alpha', title: 'Hidden', snoozed_until_ms: NOW + 60_000 },
      },
      {
        id: 'inbox:resolved',
        tags: ['inbox', 'status:resolved', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 2,
        updated_at: NOW,
        body: { scope_id: 'proj-alpha', title: 'Done' },
      },
    ],
    drafts: [
      {
        id: 'cos:draft:proj-alpha:d-1',
        tags: ['cos.draft', 'scope_id:proj-alpha', 'cos:scope:proj-alpha'],
        owner: 'agent:cos',
        version: 3,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_run_id: 'cos:run:proj-alpha:1',
          target_tool: 'github_issue_comment',
          stage_policy: 'always_review',
          approver_principal: 'human:carol',
          payload_sha256: SHA_A,
          preview_summary: 'Reply to issue 412',
          payload: { body: 'Hello \u202Eevil\u0007' },
          hwm_trust_class: 'untrusted_external',
          ifc_label: { compartments: ['scope:proj-alpha', 'scope:personal'] },
          created_at_ms: NOW - 500,
        },
      },
      {
        id: 'cos:draft:proj-alpha:decided',
        tags: ['cos.draft', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 4,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          approval_decision: 'approved',
          payload_sha256: SHA_B,
          payload: {},
        },
      },
    ],
    commitments: [
      {
        id: 'cos:commit:proj-alpha:c-1',
        tags: ['cos.commitment', 'scope_id:proj-alpha'],
        owner: 'human:carol',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          title: 'Reply to design comment',
          owner_principal: 'human:carol',
          counterparty: 'human:alice',
          due_at_ms: NOW - 3_600_000,
          hwm_trust_class: 'verified_human',
        },
      },
      {
        id: 'cos:commit:team-core:c-2',
        tags: ['cos.commitment', 'scope_id:team-core'],
        owner: 'human:alice',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'team-core',
          title: 'Share release checklist',
          owner_principal: 'human:alice',
          counterparty: 'human:carol',
          due_at_ms: NOW + 86_400_000,
          hwm_trust_class: 'verified_human',
        },
      },
    ],
    loopRuns: [
      {
        id: 'cos:run:proj-alpha:1',
        tags: ['cos.loop_run', 'status:paused_human', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 10,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_def_id: 'cos:loop_def:github:issue_followup',
          current_step: 'draft_reply',
          iteration: 2,
          budget: { tokens: 36400, steps: 45 },
          subject_key: 'acme/repo#412',
          hwm_trust_class: 'untrusted_external',
          updated_at_ms: NOW,
        },
      },
      {
        id: 'cos:run:proj-alpha:done',
        tags: ['cos.loop_run', 'status:done', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 13,
        updated_at: NOW,
        body: { scope_id: 'proj-alpha', loop_def_id: 'cos:loop_def:github:issue_followup' },
      },
    ],
    triggerDefs: [
      {
        id: 'cos:trigger_def:github:issue_activity',
        tags: ['cos.trigger_def', 'status:available', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'issue_activity',
          title: 'GitHub issue activity',
          provider_pkg: 'github',
          provider_ring: 'ring1a',
          provider_sha256: SHA_A,
          listener_kind: 'signal',
          coalesce_window_ms: 120_000,
        },
      },
      {
        id: 'cos:trigger_def:flywheel:health',
        tags: ['cos.trigger_def', 'status:available', 'scope_id:team-core'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'health',
          title: 'Flywheel health',
          provider_pkg: 'flywheel',
          provider_ring: 'ring1a',
          provider_sha256: SHA_B,
          listener_kind: 'schedule',
          schedule: '0 14 * * 1-5',
        },
      },
    ],
    loopDefs: [
      {
        id: 'cos:loop_def:github:issue_followup',
        tags: ['cos.loop_def', 'status:available', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'issue_followup',
          title: 'Issue follow-up',
          provider_pkg: 'github',
          provider_ring: 'ring1a',
          provider_sha256: SHA_A,
          max_iterations: 6,
          min_cooldown_ms: 60_000,
          steps: [{ id: 'check' }, { id: 'wait_reply' }, { id: 'draft_reply' }, { id: 'send_approved' }],
        },
      },
    ],
    loopBindings: [
      {
        id: 'cos:binding:proj-alpha:1',
        tags: ['cos.loop_binding', 'scope_id:proj-alpha'],
        owner: 'human:carol',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          loop_def_id: 'cos:loop_def:github:issue_followup',
          enabled: true,
        },
      },
    ],
    proposals: [
      {
        id: 'kn-cos-pref-1',
        tags: ['artifact', 'kb:proposed', 'cos:preference_proposal', 'status:proposed', 'scope_id:proj-alpha'],
        owner: 'human:alice',
        version: 1,
        updated_at: NOW,
        body: {
          scope_id: 'proj-alpha',
          title: 'Proposed preference: Quiet repeated alerts (nudge)',
          category: 'nudge',
          origin: 'open_channel',
          evidence_count: 2,
          owner_principal: 'human:carol',
          proposal_sha256: SHA_A,
        },
      },
    ],
    policies: {
      'proj-alpha': null,
      'team-core': {
        id: 'policy:scope:team-core:cos',
        tags: ['policy', 'scope_id:team-core'],
        owner: 'human:carol',
        version: 4,
        updated_at: NOW,
        body: { paused: true, pause_reason: 'incident freeze' },
      },
    },
  };
}

describe('packages/cos/ui structural & token hygiene', () => {
  it('has zero cross-plugin imports, zero raw colors, and stays within gzip budgets', () => {
    const tsFiles = readdirSync(COS_UI).filter((f) => f.endsWith('.ts') && !f.endsWith('.d.ts'));
    for (const f of tsFiles) {
      const src = readFileSync(resolve(COS_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*packages\//, `${f} cross-plugin import`);
      assert.doesNotMatch(src, /from\s+['"]\.\.\/\.\.\//, `${f} escaping relative import`);
      assert.doesNotMatch(src, /innerHTML|setInterval\s*\(/, `${f} forbidden sink/poll`);
    }

    const css = readFileSync(resolve(COS_UI, 'cos.css'), 'utf8');
    assert.match(css, /^@layer widgets\s*\{/);
    assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(/, 'raw color forbidden');
    assert.doesNotMatch(css, /!important/, '!important forbidden');
    assert.doesNotMatch(css, /--sd-/, 'must use --imp-* tokens, not --sd-*');
    assert.match(css, /var\(--imp-/);

    const entryPath = resolve(COS_UI, 'dist/index.js');
    if (existsSync(entryPath)) {
      const entryGz = gzipSync(readFileSync(entryPath), { level: 9 }).byteLength;
      assert.ok(entryGz <= 4096, `index.js gzip ${entryGz} B exceeds 4 KiB`);
      const cssGz = gzipSync(css, { level: 9 }).byteLength;
      assert.ok(cssGz <= 4096, `cos.css gzip ${cssGz} B exceeds 4 KiB`);
    }

    const view = JSON.parse(readFileSync(resolve(COS_UI, 'cos.view.json'), 'utf8')) as {
      v: number;
      sources: Record<string, { read: { Nodes: { limit: number } } }>;
      atoms: Array<{ id: string }>;
    };
    assert.equal(view.v, 1);
    assert.deepEqual(
      view.atoms.map((a) => a.id),
      ['band_attention', 'band_drafts', 'band_commitments', 'band_loops', 'band_routines'],
    );
    for (const [name, s] of Object.entries(view.sources)) {
      assert.ok(s.read.Nodes.limit <= 200, `${name} limit must be <= 200`);
    }
  });

  it('registers cos.cockpit lazily without eager reads', () => {
    const registered: Array<{ kind: string; mode: string }> = [];
    idx.registerWidgets({
      register(manifest: { kind: string; mode: string }) {
        registered.push({ kind: manifest.kind, mode: manifest.mode });
      },
    } as never);
    assert.deepEqual(registered, [{ kind: 'cos.cockpit', mode: 'module' }]);
  });
});

describe('projectCockpit & cos/control contracts', () => {
  it('projects 5 bands, escapes BiDi payload, tracks paused scopes, and enforces N==1 zero-chrome', () => {
    const snap = sampleSnapshot();
    const view = model.projectCockpit(snap, { nowMs: NOW, viewerPrincipal: 'human:carol' });

    assert.equal(view.showScopeBar, true);
    assert.equal(view.waitingOnMe.length, 1);
    assert.equal(view.needsAttention.length, 1);
    assert.equal(view.openFlagsCount, 2);
    assert.equal(view.proposals.length, 1);
    assert.equal(view.drafts.length, 1);
    assert.equal(view.drafts[0]!.canEdit, true);
    assert.equal(view.drafts[0]!.crossesScope, true);
    assert.equal(view.drafts[0]!.payloadText.includes('\u202E'), false, 'BiDi RLO must be escaped');
    assert.equal(view.commitments.length, 2);
    assert.equal(view.commitments[0]!.direction, 'you_owe');
    assert.equal(view.commitments[0]!.overdue, true);
    assert.equal(view.commitments[1]!.direction, 'owed_to_you');
    assert.equal(view.loopRuns.length, 1);
    assert.equal(view.loopRuns[0]!.maxIterations, 6);
    assert.deepEqual(view.loopRuns[0]!.stepIds, ['check', 'wait_reply', 'draft_reply', 'send_approved']);
    assert.equal(view.listeningCount, 1);
    assert.equal(view.pausedTriggerCount, 1);
    assert.equal(view.listeningPill.state, 'listening');
    assert.equal(view.listeningPill.text, 'Listening · 1/2');
    assert.equal(view.routineGroups.length, 2);

    // Filtering to paused scope flips Listening pill to paused.
    const pausedView = model.projectCockpit(snap, { nowMs: NOW, scopeFilter: 'team-core' });
    assert.equal(pausedView.listeningPill.state, 'paused');
    assert.equal(pausedView.listeningPill.text, 'Paused · 1');
    assert.equal(pausedView.drafts.length, 0);

    // Filtering to unknown/out-of-scope returns empty (never widens back to all scopes).
    const secretView = model.projectCockpit(snap, { nowMs: NOW, scopeFilter: 'proj-secret' });
    assert.equal(secretView.hasAnyContent, false);
    assert.equal(secretView.drafts.length, 0);

    // N == 1 hides scope bar.
    const single: CosRawSnapshot = {
      ...model.emptySnapshot(NOW),
      drafts: [snap.drafts[0]!],
    };
    assert.equal(model.projectCockpit(single, { nowMs: NOW }).showScopeBar, false);

    // Conflicting scope signals fail closed to null; malformed policy fails closed to paused.
    const badNode: CosRawNode = {
      id: 'x',
      tags: ['scope_id:a'],
      owner: 'human:carol',
      body: { scope_id: 'b' },
      version: 1,
      updated_at: NOW,
    };
    assert.equal(model.resolveNodeScope(badNode), null);
    const badPol = model.parseScopePolicy('proj-alpha', {
      id: 'policy:scope:proj-alpha:cos',
      tags: ['policy'],
      owner: 'human:carol',
      body: { paused: 'yes' },
      version: 2,
      updated_at: NOW,
    });
    assert.equal(badPol.paused, true);
    assert.ok(badPol.policyError);
  });

  it('validates cos/control requests, expected_payload_sha256, ProofReceipt, and UndoHint', () => {
    assert.throws(() =>
      model.buildCosControlReq({
        action: 'approve_draft',
        caller_principal: 'agent:cos',
        draft_id: 'd-1',
        expected_payload_sha256: SHA_A,
      }),
    );
    assert.throws(() =>
      model.buildCosControlReq({
        action: 'approve_draft',
        caller_principal: 'human:carol',
        draft_id: 'd-1',
        expected_payload_sha256: 'not-a-sha',
      }),
    );
    const req = model.buildCosControlReq({
      action: 'approve_draft',
      caller_principal: 'human:carol',
      draft_id: 'cos:draft:proj-alpha:d-1',
      expected_version: 3,
      expected_payload_sha256: SHA_A,
    });
    assert.equal(req.provenance, 'directive');
    assert.equal(req.expected_payload_sha256, SHA_A);

    const parsed = model.parseCosControlResp({
      ok: true,
      action: 'approve_draft',
      changed: true,
      receipt: {
        op_id: 'cos:op-1',
        store_seq: 99,
        door: 'one_way',
        actor: 'human:carol',
        touched_ids: ['cos:draft:proj-alpha:d-1'],
        undo: {
          action: 'pause_run',
          label: 'Pause run before draft actuation',
          endpoint: 'cos/control',
          payload: { action: 'pause_run', run_id: 'cos:run:proj-alpha:1' },
        },
      },
    });
    const undoReq = model.buildUndoControlReq(parsed.receipt.undo!, 'human:carol', 'op-2');
    assert.equal(undoReq?.action, 'pause_run');
    assert.equal(undoReq?.run_id, 'cos:run:proj-alpha:1');

    // Never allow a one-way or foreign-endpoint UndoHint.
    assert.equal(
      model.buildUndoControlReq(
        { action: 'cancel_run', label: 'x', endpoint: 'cos/control', payload: { run_id: 'r1' } },
        'human:carol',
      ),
      null,
    );
    assert.equal(
      model.buildUndoControlReq(
        { action: 'pause_run', label: 'x', endpoint: 'other/control', payload: { run_id: 'r1' } },
        'human:carol',
      ),
      null,
    );
  });

  it('clamps direct-Store tagged_page queries to <= 200 and flags offline errors', async () => {
    const seenLimits: number[] = [];
    const seenReads: string[] = [];
    const snap = await api.fetchCosSnapshot(
      {
        limitPerKind: 9999,
        now: () => NOW,
        fetch: async (url, init) => {
          const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          if (url === '/api/v1/query') {
            const q = body['query'] as { tag: string; limit: number };
            seenLimits.push(q.limit);
            const items =
              q.tag === 'cos.draft'
                ? [{ node: sampleSnapshot().drafts[0] }]
                : [];
            return new Response(JSON.stringify({ head_seq: 77, result: { items, exhausted: true } }), {
              status: 200,
              headers: { 'content-type': 'application/json' },
            });
          }
          if (url === '/api/v1/read') {
            const id = ((body['read'] as { Node: { id: string } }).Node).id;
            seenReads.push(id);
            return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
          }
          throw new Error(`unexpected ${url}`);
        },
      },
      new AbortController().signal,
    );
    assert.ok(seenLimits.length === 8 && seenLimits.every((l) => l === 200));
    assert.deepEqual(seenReads, ['policy:scope:proj-alpha:cos']);
    assert.equal(snap.asOfSeq, 77);
    assert.equal(snap.drafts.length, 1);

    await assert.rejects(
      () =>
        api.fetchCosSnapshot(
          {
            fetch: async () => {
              throw new TypeError('Failed to fetch');
            },
          },
          new AbortController().signal,
        ),
      (err: unknown) => err instanceof api.CosApiError && err.offline === true,
    );

    // Default sendCosControl dispatches canonical `cos.control` agent_command over /api/v1/commit.
    let commitUrl = '';
    let commitBody: Record<string, unknown> = {};
    const ctrlResp = await api.sendCosControl(
      {
        now: () => NOW,
        fetch: async (url, init) => {
          commitUrl = url;
          commitBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          return new Response(JSON.stringify({ ok: true, head_seq: 120 }), { status: 200 });
        },
      },
      model.buildCosControlReq({
        action: 'approve_draft',
        caller_principal: 'human:carol',
        draft_id: 'cos:draft:proj-alpha:d-1',
        run_id: 'cos:run:proj-alpha:1',
        scope_id: 'proj-alpha',
        expected_payload_sha256: SHA_A,
        client_op_id: 'op-cos-120',
      }),
      new AbortController().signal,
    );
    assert.equal(commitUrl, '/api/v1/commit');
    assert.equal(commitBody['client_op_id'], 'op-cos-120');
    assert.equal(ctrlResp.receipt.store_seq, 120);
    assert.equal(ctrlResp.receipt.door, 'one_way');
    assert.equal(ctrlResp.receipt.undo?.action, 'pause_run');
    assert.equal(ctrlResp.receipt.undo?.endpoint, 'cos/control');
    assert.equal(ctrlResp.receipt.undo?.payload['scope_id'], 'proj-alpha');
    const extractTags = (body: Record<string, unknown>): string[] => {
      const ops = (body['ops'] ?? []) as Array<Record<string, unknown>>;
      const put = ops
        .map((o) => o['PutNode'] as { tags?: string[] } | undefined)
        .find((pn) => (pn?.tags ?? []).includes('agent_command'));
      return put?.tags ?? [];
    };
    assert.ok(extractTags(commitBody).includes('scope_id:proj-alpha'));
  });

  it('guards scope_id envelope tags in sendCosControl and forwards scope_id in cos_cockpit', async () => {
    for (const ok of ['default', 'proj-alpha', 'org/team_1/v2.0', 'a'.repeat(112)]) {
      assert.equal(model.isValidScopeEnvelopeId(ok), true, `expected valid: ${ok}`);
    }
    const tooManySegs = Array.from({ length: 17 }, () => 'a').join('/');
    for (const bad of [
      '',
      ' proj-alpha',
      'room:alpha',
      'ProjAlpha',
      'a//b',
      'a/../b',
      'a/./b',
      '-lead',
      'trail-',
      'a'.repeat(113),
      tooManySegs,
    ]) {
      assert.equal(model.isValidScopeEnvelopeId(bad), false, `expected invalid: ${bad}`);
    }

    const sendWithScope = async (scopeId: string): Promise<string[]> => {
      let captured: Record<string, unknown> = {};
      await api.sendCosControl(
        {
          now: () => NOW,
          fetch: async (_url, init) => {
            captured = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
            return new Response(JSON.stringify({ ok: true, head_seq: 121 }), { status: 200 });
          },
        },
        model.buildCosControlReq({
          action: 'pause_run',
          caller_principal: 'human:carol',
          run_id: 'cos:run:1',
          scope_id: scopeId,
          client_op_id: 'op-scope-check',
        }),
        new AbortController().signal,
      );
      const ops = (captured['ops'] ?? []) as Array<Record<string, unknown>>;
      const put = ops
        .map((o) => o['PutNode'] as { tags?: string[] } | undefined)
        .find((pn) => (pn?.tags ?? []).includes('agent_command'));
      return put?.tags ?? [];
    };

    assert.ok((await sendWithScope('org/team-1')).includes('scope_id:org/team-1'));
    for (const nonEnvelope of ['room:alpha', 'ProjAlpha', 'a/../b', '-bad', tooManySegs]) {
      const tags = await sendWithScope(nonEnvelope);
      assert.equal(
        tags.some((t) => t.startsWith('scope_id:')),
        false,
        `must omit scope_id tag for ${nonEnvelope}`,
      );
    }

    // All 4 draft/run runControl call sites in cos_cockpit.ts forward scope_id.
    const cockpitSrc = readFileSync(resolve(COS_UI, 'cos_cockpit.ts'), 'utf8');
    assert.equal((cockpitSrc.match(/scope_id:\s*draft\.scopeId/g) ?? []).length, 2);
    assert.equal((cockpitSrc.match(/scope_id:\s*run\.scopeId/g) ?? []).length, 2);
  });

  it('projects and formats pending CosManifestUpgradeDiff until approved', () => {
    const shaOld = '1'.repeat(64);
    const shaNew = '2'.repeat(64);
    const snap = sampleSnapshot();
    const diffPayload = {
      provider_pkg: 'acme',
      provider_ring: 'ring2',
      previous_sha256: shaOld,
      approved_sha256: shaOld,
      candidate_sha256: shaNew,
      added_loops: ['digest'],
      removed_loops: ['legacy'],
      added_triggers: ['daily'],
      removed_triggers: [],
      added_tools: ['acme_read_\u202Eextra'],
      removed_tools: ['acme_old'],
      widened_event_kinds: ['acme.alert'],
      budget_raised: true,
      tool_widened: true,
      requires_approval: true,
      reason: 'tool_widening',
    };
    const pendingNode = {
      id: 'cos:loop_def:acme:followup',
      tags: ['cos.loop_def', 'status:pending_approval', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 2,
      updated_at: NOW,
      body: {
        id: 'followup',
        title: 'Acme follow-up',
        provider_pkg: 'acme',
        provider_ring: 'ring2',
        provider_sha256: shaNew,
        approved_sha256: shaOld,
        max_iterations: 4,
        min_cooldown_ms: 60_000,
        steps: [{ id: 'check' }],
        pending_upgrade_diff: diffPayload,
      },
    };
    const view = model.projectCockpit(
      { ...snap, loopDefs: [...snap.loopDefs, pendingNode] },
      { nowMs: NOW },
    );
    assert.equal(view.pendingUpgradeDiffs.length, 1);
    const diff = view.pendingUpgradeDiffs[0]!;
    assert.equal(diff.providerPkg, 'acme');
    assert.equal(diff.providerRing, 'ring2');
    assert.equal(diff.toolWidened, true);
    assert.equal(diff.reason, 'tool_widening');
    assert.deepEqual(diff.addedLoops, ['digest']);
    assert.deepEqual(diff.removedLoops, ['legacy']);
    assert.deepEqual(diff.addedTriggers, ['daily']);
    assert.deepEqual(diff.removedTools, ['acme_old']);
    const group = view.routineGroups.find((g) => g.providerPkg === 'acme');
    assert.equal(group?.pendingUpgradeDiff?.candidateSha256, shaNew);
    const summary = model.formatUpgradeDiffSummary(diff);
    assert.ok(!summary.includes('\u202E'), 'BiDi override must be neutralized');
    assert.ok(summary.includes('+tools:') && summary.includes('+loops: digest'));
    assert.ok(summary.includes('budget raised'));

    // Once approved_sha256 matches (or status flips to available), stale diff is hidden.
    const approvedView = model.projectCockpit(
      {
        ...snap,
        loopDefs: [
          ...snap.loopDefs,
          {
            ...pendingNode,
            body: { ...pendingNode.body, approved_sha256: shaNew },
          },
        ],
      },
      { nowMs: NOW },
    );
    assert.equal(approvedView.pendingUpgradeDiffs.length, 0);
  });

  it('task-7478: stays default_enabled=false, declares presents + cos.control bindings, pins CAS & refreshes on 409, and hides resolved_at_ms', async () => {
    const pkgToml = readFileSync(resolve(COS_UI, '..', 'package.toml'), 'utf8');
    assert.match(pkgToml, /^default_enabled\s*=\s*false\b/m);
    const view = JSON.parse(readFileSync(resolve(COS_UI, 'cos.view.json'), 'utf8')) as {
      presents: { source: string; view_id: string; overlay_source: string };
      actions: Record<string, { binding: { verb: string; target_ref: string; expected_rev: string } }>;
    };
    assert.deepEqual(view.presents, { source: 'attention', view_id: 'cos-cockpit-tier1', overlay_source: 'attention_overlays' });
    assert.equal(view.actions['approve_draft']?.binding.verb, 'cos.control');
    assert.equal(view.actions['update_commitment']?.binding.verb, 'cos.commitment.update');

    // sendCosControl with expected_version pins NodeVersion CAS and refreshes on 409.
    const seen: Array<{ url: string; body: Record<string, unknown> }> = [];
    await assert.rejects(
      () => api.sendCosControl(
        {
          now: () => NOW,
          fetch: async (url, init) => {
            seen.push({ url, body: JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown> });
            if (url.endsWith('/api/v1/commit')) {
              return new Response(JSON.stringify({ error: 'stale version' }), { status: 409 });
            }
            return new Response(JSON.stringify({ result: { Node: { id: 'cos:run:proj-alpha:1', version: 4, tags: ['cos.loop_run'], body: {} } } }), { status: 200 });
          },
        },
        model.buildCosControlReq({
          action: 'pause_run',
          caller_principal: 'human:carol',
          run_id: 'cos:run:proj-alpha:1',
          scope_id: 'proj-alpha',
          expected_version: 3,
          client_op_id: 'op-cos-cas',
        }),
        new AbortController().signal,
      ),
      (err: unknown) => err instanceof api.CosApiError && err.status === 409,
    );
    assert.equal(seen[0]?.url, '/api/v1/commit');
    assert.deepEqual(seen[0]?.body['preconditions'], [
      { NodeVersion: { id: 'cos:run:proj-alpha:1', expected: 3 } },
      { NodeVersion: { id: 'cmd:op-cos-cas', expected: 0 } },
    ]);
    assert.equal(seen[1]?.url, '/api/v1/read');

    // sendCosCommitmentUpdate dispatches cos.commitment.update with NodeVersion CAS.
    let cBody: Record<string, unknown> = {};
    const cRes = await api.sendCosCommitmentUpdate(
      {
        now: () => NOW,
        fetch: async (_u, init) => {
          cBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          return new Response(JSON.stringify({ ok: true, head_seq: 130 }), { status: 200 });
        },
      },
      {
        commitment_id: 'cos:commitment:proj-alpha:c1',
        caller_principal: 'human:carol',
        provenance: 'directive',
        expected_version: 2,
        resolved_at_ms: NOW,
        scope_id: 'proj-alpha',
        client_op_id: 'op-cos-cm',
      },
      new AbortController().signal,
    );
    assert.equal(cRes.headSeq, 130);
    assert.deepEqual(cBody['preconditions'], [
      { NodeVersion: { id: 'cos:commitment:proj-alpha:c1', expected: 2 } },
      { NodeVersion: { id: 'cmd:op-cos-cm', expected: 0 } },
    ]);

    // projectCockpit hides inbox items with resolved_at_ms.
    const snap = sampleSnapshot();
    const resolvedSnap = {
      ...snap,
      inbox: snap.inbox.map((n) => ({ ...n, body: { ...n.body, resolved_at_ms: NOW - 1 } })),
    };
    const pv = model.projectCockpit(resolvedSnap, { nowMs: NOW, viewerPrincipal: 'human:carol' });
    assert.equal(pv.waitingOnMe.length, 0);
  });

  it('task-7502: sendCosDecisionRespond guards policy_grant human:* (403), forwards client_op_id, and clears linkedMessage waits', async () => {
    const grant = { task_id: 'task-9', origin_message_id: 'msg-orig', roots: ['core'], reason: 'owner approved' };
    const pgNode: CosRawNode = {
      id: 'inb-pg-1',
      owner: 'agent:lead',
      tags: ['inbox', 'status:pending', 'decision:v1'],
      version: 2,
      updated_at: NOW,
      body: {
        inbox_kind: 'decision_request',
        status: 'pending',
        decision_status: 'open',
        metadata: { policy_grant: grant, message_id: 'msg-orig' },
        decision_packet: {
          headline: 'Allow protected edit?',
          context: 'Scoped fix.',
          options: [
            { id: 'approve', label: 'Approve edit', door: 'one_way' },
            { id: 'reject', label: 'Reject edit', door: 'two_way' },
          ],
        },
      },
    };
    const linkedMsg: CosRawNode = {
      id: 'msg-orig',
      owner: 'agent:lead',
      tags: ['message', 'waiting:human:alice', 'attention:human:alice'],
      version: 4,
      updated_at: NOW,
      body: { body: 'Allow protected edit?', decision_id: 'inb-pg-1' },
    };
    for (const [badActor, expectedStatus] of [['', 403], ['   ', 403], ['alice', 403], ['agent:bot', 400]] as const) {
      const reads: string[] = [];
      await assert.rejects(
        () => api.sendCosDecisionRespond(
          {
            now: () => NOW,
            fetch: async (url, init) => {
              const b = JSON.parse(String(init?.body ?? '{}')) as { read?: { Node?: { id: string } } };
              if (String(url).endsWith('/api/v1/read')) {
                const id = b.read?.Node?.id ?? '';
                reads.push(id);
                return new Response(JSON.stringify({ result: { Node: id === 'inb-pg-1' ? pgNode : id === 'msg-orig' ? linkedMsg : null } }), { status: 200 });
              }
              throw new Error('must not commit');
            },
          },
          'inb-pg-1',
          { action: 'decide', option_id: 'approve', expected_version: 2 },
          badActor,
          'op-pg-bad',
          new AbortController().signal,
        ),
        (err: unknown) => err instanceof api.CosApiError && err.status === expectedStatus,
      );
      assert.equal(reads.includes('policy:flywheel.protected_root_approvals'), false, `actor '${badActor}' must not read policy node`);
    }

    // Explicit human:alice commits policy_grant and stamps resolution_client_op_id (leaving origin_message_id untouched); reject clears linkedMessage waits.
    let committed: { preconditions: unknown[]; ops: Array<Record<string, unknown>>; client_op_id: string } | null = null;
    const ok = await api.sendCosDecisionRespond(
      {
        now: () => NOW,
        fetch: async (url, init) => {
          const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          if (String(url).endsWith('/api/v1/read')) {
            const id = ((b['read'] as { Node: { id: string } }).Node).id;
            return new Response(JSON.stringify({ result: { Node: id === 'inb-pg-1' ? pgNode : id === 'msg-orig' ? linkedMsg : null } }), { status: 200 });
          }
          committed = b as typeof committed;
          return new Response(JSON.stringify({ ok: true, head_seq: 140 }), { status: 200 });
        },
      },
      'inb-pg-1',
      { action: 'decide', option_id: 'approve', expected_version: 2 },
      'human:alice',
      'op-pg-ok',
      new AbortController().signal,
    );
    assert.equal(ok.headSeq, 140);
    assert.equal(committed!.client_op_id, 'op-pg-ok');
    const decPut = committed!.ops
      .map((o) => o['PutNode'] as { id: string; body: Record<string, unknown> } | undefined)
      .find((p) => p?.id === 'inb-pg-1')!;
    assert.equal(decPut.body['answered_by'], 'human:alice');
    assert.equal(decPut.body['resolution_client_op_id'], 'op-pg-ok');
    // policy_grant step 1 deliberately leaves origin_message_id untouched; a normal decision (reject) clears linkedMessage waits.
    assert.equal(committed!.ops.some((o) => (o['RemoveTags'] as { id?: string } | undefined)?.id === 'msg-orig'), false);
    await api.sendCosDecisionRespond(
      {
        now: () => NOW,
        fetch: async (url, init) => {
          const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          if (String(url).endsWith('/api/v1/read')) {
            const id = ((b['read'] as { Node: { id: string } }).Node).id;
            return new Response(JSON.stringify({ result: { Node: id === 'inb-pg-1' ? pgNode : id === 'msg-orig' ? linkedMsg : null } }), { status: 200 });
          }
          committed = b as typeof committed;
          return new Response(JSON.stringify({ ok: true, head_seq: 141 }), { status: 200 });
        },
      },
      'inb-pg-1',
      { action: 'decide', option_id: 'reject', expected_version: 2 },
      'human:alice',
      'op-rej-ok',
      new AbortController().signal,
    );
    assert.ok(committed!.ops.some((o) => (o['RemoveTags'] as { id?: string } | undefined)?.id === 'msg-orig'));
    assert.ok(committed!.ops.some((o) => (o['DeleteEdge'] as { src?: string; kind?: string } | undefined)?.src === 'msg-orig' && (o['DeleteEdge'] as { kind?: string }).kind === 'awaits'));
  });
});
