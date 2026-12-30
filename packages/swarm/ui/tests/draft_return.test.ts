// Behavioral tests for durable queued_input draft return (specs/multiplayer-and-durable-turns.md):
// per-sender queued_input draft return, two-device NodeVersion CAS claim, dead-agent
// self-withdrawal, partial-output trace deduplication, and non-destructive Omnibox restore.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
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

import type { NodeRecord } from '../../../../clients/web/core/state.ts';
const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
const outboxMod = await import('../draft_return.ts');
const omniboxMod = await import('../../../workbench/ui/omnibox.ts');
const draftsMod = await import('../../../workbench/ui/drafts.ts');
const pagesMod = await import('../../../workbench/ui/pages.ts');

function makeNode(
  id: string,
  version: number,
  owner: string,
  tags: readonly string[],
  body: NodeRecord['body'],
  updatedAt = 1798218000000,
): NodeRecord {
  return { id, version, owner, tags: [...tags], body, updated_at: updatedAt };
}

describe('durable queued_input draft return: per-sender CAS claim and partial-output dedup', () => {
  it('two_devices_one_claim: concurrent NodeVersion CAS across two sender devices yields 1 winner + 1 silent conflict and merges non-destructively', async () => {
    const transport = createMemoryTransport({ storeId: 'default' });
    const ac = new AbortController();

    const seedRes = await transport.commit(
      {
        storeId: 'default',
        clientOpId: 'seed-1',
        preconditions: [{ NodeVersion: { id: 'qinput:race-1', expected: 0 } }],
        ops: [{
          PutNode: {
            id: 'qinput:race-1',
            tags: ['queued_input', 'status:returned', 'visibility:private'],
            body: {
              scope_id: 'thread:msg-01',
              target_agent: 'agent:lead',
              sender_principal: 'human:alice',
              sender_device_id: 'dev_desktop',
              client_op_id: 'op_race_1',
              audience: 'agent',
              on_abort: 'return',
              text: 'Also check SQLite migration.',
              attachments: [{
                sha256: 'a'.repeat(64),
                name: 'trace.txt',
                mime: 'text/plain',
                size: 128,
              }],
              claim_state: 'pending',
              claimed_by_device: null,
              returned_from_turn_id: 'turn-abort-1',
              created_at_ms: 1798218000000,
            },
          },
        }],
      },
      ac.signal,
    );
    assert.equal(seedRes.ok, true);

    const readRes = await transport.read('default', { kind: 'node', id: 'qinput:race-1' }, ac.signal);
    assert.equal(readRes.kind, 'node');
    assert.ok(readRes.node);
    // Memory transport sets owner='local' on PutNode unless backend stamps caller; mirror Alice ownership for read-parse check.
    const returnedNode: NodeRecord = { ...readRes.node, owner: 'human:alice' };
    const rec = outboxMod.parseQueuedInputNode(returnedNode);
    assert.ok(rec);
    assert.equal(rec.status, 'returned');
    assert.equal(rec.isPrivate, true);
    assert.equal(rec.claimState, 'pending');

    const restoredDesktop: string[] = [];
    const restoredIos: string[] = [];
    let currentDraft = omniboxMod.normalizeDraft({
      text: 'Unsent typing',
      attachments: [],
      selectionStart: 13,
      selectionEnd: 13,
      updatedMs: 1798218000100,
    })!;

    const [desktopOutcome, iosOutcome] = await Promise.all([
      outboxMod.claimReturnedQueuedInput({
        transport,
        rec,
        callerPrincipal: 'human:alice',
        deviceId: 'dev_desktop',
        activeScopeId: 'thread:msg-01',
        onRestore: (d) => {
          restoredDesktop.push(d.text);
          currentDraft = omniboxMod.mergeRestoredDraft(
            currentDraft,
            d.text,
            d.attachments,
            1798218000200,
            undefined,
            undefined,
            {
              audience: d.audience,
              sourceQueuedInputId: d.queuedInputId,
              ...(d.returnedFromTurnId ? { returnedFromTurnId: d.returnedFromTurnId } : {}),
            },
          );
        },
        signal: ac.signal,
      }),
      outboxMod.claimReturnedQueuedInput({
        transport,
        rec,
        callerPrincipal: 'human:alice',
        deviceId: 'dev_ios',
        activeScopeId: 'thread:msg-01',
        onRestore: (d) => {
          restoredIos.push(d.text);
        },
        signal: ac.signal,
      }),
    ]);

    const wins = [desktopOutcome, iosOutcome].filter((r) => r.claimed);
    const losses = [desktopOutcome, iosOutcome].filter((r) => !r.claimed);
    assert.equal(wins.length, 1, 'exactly one device may win NodeVersion CAS');
    assert.equal(losses.length, 1);
    assert.equal(losses[0]!.ok, false);
    if (!losses[0]!.ok) {
      assert.equal(losses[0]!.conflict, true, 'losing device sees CAS conflict');
    }
    assert.equal(restoredDesktop.length + restoredIos.length, 1, 'no duplicate text restoration');

    const afterRead = await transport.read('default', { kind: 'node', id: 'qinput:race-1' }, ac.signal);
    assert.equal(afterRead.kind, 'node');
    assert.ok(afterRead.node);
    assert.equal(afterRead.node.tags.includes('status:claimed'), true);
    assert.equal(afterRead.node.tags.includes('status:returned'), false);
    assert.equal(afterRead.node.body['claim_state'], 'claimed');

    if (desktopOutcome.claimed) {
      assert.equal(afterRead.node.body['claimed_by_device'], 'dev_desktop');
      assert.equal(currentDraft.text, 'Unsent typing\nAlso check SQLite migration.');
      assert.equal(currentDraft.attachments.length, 1);
      assert.equal(currentDraft.audience, 'agent');
      assert.equal(currentDraft.sourceQueuedInputId, 'qinput:race-1');
      assert.equal(currentDraft.returnedFromTurnId, 'turn-abort-1');
    } else {
      assert.equal(afterRead.node.body['claimed_by_device'], 'dev_ios');
    }
  });

  it('no_cross_user_draft_leak & active-scope gating: foreign callers and inactive-scope devices never claim Alice drafts', async () => {
    const transport = createMemoryTransport({ storeId: 'default' });
    const ac = new AbortController();
    await transport.commit(
      {
        storeId: 'default',
        clientOpId: 'seed-priv',
        preconditions: [{ NodeVersion: { id: 'qinput:alice-priv', expected: 0 } }],
        ops: [{
          PutNode: {
            id: 'qinput:alice-priv',
            tags: ['queued_input', 'status:returned', 'visibility:private'],
            body: {
              scope_id: 'thread:msg-01',
              target_agent: 'agent:lead',
              sender_principal: 'human:alice',
              sender_device_id: 'dev_1',
              client_op_id: 'op_priv_1',
              audience: 'people',
              on_abort: 'return',
              text: 'Private draft for Alice only',
              attachments: [],
              claim_state: 'pending',
              claimed_by_device: null,
              returned_from_turn_id: 'turn-1',
              created_at_ms: 1798218000000,
            },
          },
        }],
      },
      ac.signal,
    );
    const readRes = await transport.read('default', { kind: 'node', id: 'qinput:alice-priv' }, ac.signal);
    assert.equal(readRes.kind, 'node');
    const aliceNode: NodeRecord = { ...readRes.node!, owner: 'human:alice' };

    const restored: string[] = [];
    // Bob (even if he is an Owner) never claims or sees Alice's returned draft.
    const bobRes = await outboxMod.reconcileScopeReturnedDrafts({
      nodes: [aliceNode],
      activeScopeId: 'thread:msg-01',
      callerPrincipal: 'human:bob',
      deviceId: 'dev_bob',
      transport,
      attemptedKeys: new Set(),
      onRestore: (d) => { restored.push(d.text); },
      signal: ac.signal,
    });
    assert.equal(bobRes.length, 0);
    assert.equal(restored.length, 0);

    // Alice viewing a DIFFERENT scope does not claim thread:msg-01's returned draft.
    const otherScopeRes = await outboxMod.reconcileScopeReturnedDrafts({
      nodes: [aliceNode],
      activeScopeId: 'thread:msg-99',
      callerPrincipal: 'human:alice',
      deviceId: 'dev_alice',
      transport,
      attemptedKeys: new Set(),
      onRestore: (d) => { restored.push(d.text); },
      signal: ac.signal,
    });
    assert.equal(otherScopeRes.length, 0);
    assert.equal(restored.length, 0);
  });

  it('on_abort_keep_preserved & dead_agent_self_withdraw: agent callers force keep, and aborted turn_checkpoint only self-withdraws caller own returnable inputs', async () => {
    const agentTx = outboxMod.buildEnqueueQueuedInputTx({
      id: 'qinput:agent-keep',
      scopeId: 'thread:msg-01',
      targetAgent: 'agent:lead',
      senderPrincipal: 'agent:bridge',
      senderDeviceId: '',
      audience: 'agent',
      onAbort: 'return', // Must be forced to 'keep' for agent:* callers.
      text: 'Bridge event',
      clientOpId: 'op_bridge_1',
      createdAtMs: 100,
    });
    const putOp = agentTx.ops[0]!;
    assert.ok('PutNode' in putOp);
    assert.equal(putOp.PutNode.body['on_abort'], 'keep');

    const transport = createMemoryTransport({ storeId: 'default' });
    const ac = new AbortController();
    await transport.commit(
      {
        storeId: 'default',
        clientOpId: 'seed-dead-1',
        preconditions: [{ NodeVersion: { id: 'qinput:dead-alice', expected: 0 } }],
        ops: [{
          PutNode: {
            id: 'qinput:dead-alice',
            tags: ['queued_input', 'status:queued'],
            body: {
              scope_id: 'thread:msg-01',
              target_agent: 'agent:lead',
              sender_principal: 'human:alice',
              sender_device_id: 'dev_1',
              client_op_id: 'op_dead_a',
              audience: 'agent',
              on_abort: 'return',
              text: 'Dead-agent self-withdraw',
              attachments: [],
              claim_state: 'none',
              claimed_by_device: null,
              returned_from_turn_id: null,
              created_at_ms: 200,
            },
          },
        }],
      },
      ac.signal,
    );
    await transport.commit(
      {
        storeId: 'default',
        clientOpId: 'seed-dead-keep',
        preconditions: [{ NodeVersion: { id: 'qinput:dead-keep', expected: 0 } }],
        ops: [{
          PutNode: {
            id: 'qinput:dead-keep',
            tags: ['queued_input', 'status:queued'],
            body: {
              scope_id: 'thread:msg-01',
              target_agent: 'agent:lead',
              sender_principal: 'human:alice',
              sender_device_id: 'dev_1',
              client_op_id: 'op_dead_k',
              audience: 'agent',
              on_abort: 'keep',
              text: 'Keep across abort',
              attachments: [],
              claim_state: 'none',
              claimed_by_device: null,
              returned_from_turn_id: null,
              created_at_ms: 201,
            },
          },
        }],
      },
      ac.signal,
    );

    const cpNode = makeNode(
      'turn_checkpoint:turn-dead-1',
      2,
      'human:bob',
      ['turn_checkpoint', 'status:aborted'],
      { scope_id: 'thread:msg-01', phase: 'aborted', clean_shutdown: true },
    );
    const qAlice = makeNode(
      'qinput:dead-alice',
      1,
      'human:alice',
      ['queued_input', 'status:queued'],
      {
        scope_id: 'thread:msg-01',
        target_agent: 'agent:lead',
        sender_principal: 'human:alice',
        sender_device_id: 'dev_1',
        client_op_id: 'op_dead_a',
        audience: 'agent',
        on_abort: 'return',
        text: 'Dead-agent self-withdraw',
        attachments: [],
        claim_state: 'none',
        claimed_by_device: null,
        returned_from_turn_id: null,
        created_at_ms: 200,
      },
    );
    const qKeep = makeNode(
      'qinput:dead-keep',
      1,
      'human:alice',
      ['queued_input', 'status:queued'],
      {
        scope_id: 'thread:msg-01',
        target_agent: 'agent:lead',
        sender_principal: 'human:alice',
        sender_device_id: 'dev_1',
        client_op_id: 'op_dead_k',
        audience: 'agent',
        on_abort: 'keep',
        text: 'Keep across abort',
        attachments: [],
        claim_state: 'none',
        claimed_by_device: null,
        returned_from_turn_id: null,
        created_at_ms: 201,
      },
    );

    await outboxMod.reconcileScopeReturnedDrafts({
      nodes: [cpNode, qAlice, qKeep],
      activeScopeId: 'thread:msg-01',
      callerPrincipal: 'human:alice',
      deviceId: 'dev_1',
      transport,
      attemptedKeys: new Set(),
      onRestore: () => {},
      signal: ac.signal,
    });

    const afterAlice = await transport.read('default', { kind: 'node', id: 'qinput:dead-alice' }, ac.signal);
    assert.equal(afterAlice.kind, 'node');
    assert.equal(afterAlice.node!.tags.includes('status:returned'), true);
    assert.equal(afterAlice.node!.tags.includes('visibility:private'), true);

    const afterKeep = await transport.read('default', { kind: 'node', id: 'qinput:dead-keep' }, ac.signal);
    assert.equal(afterKeep.kind, 'node');
    assert.equal(afterKeep.node!.tags.includes('status:queued'), true);
    assert.equal(afterKeep.node!.tags.includes('status:returned'), false);
  });

  it('partial_output_atomic_with_stop & drafts.ts metadata: deduplicates aborted trace preview and projects returned draft row', () => {
    const abortedMsg = makeNode(
      'msg:aborted-1',
      1,
      'agent:lead',
      ['message', 'status:aborted'],
      {
        text: 'Partial streamed answer',
        partial: true,
        abort_reason: 'user_requested',
        aborted_by: 'human:alice',
        turn_id: 'turn-live-9',
        last_trace_seq: 9,
        thread_id: 'msg-01',
      },
    );
    const extracted = outboxMod.extractAbortedPartialMessages([abortedMsg]);
    assert.equal(extracted.length, 1);
    assert.equal(
      outboxMod.shouldSuppressTracePartial(
        { turnId: 'turn-live-9', seq: 9, text: 'Partial streamed answer' },
        extracted,
      ),
      true,
    );
    assert.equal(
      outboxMod.shouldSuppressTracePartial(
        { turnId: 'turn-live-10', seq: 12, text: 'Fresh turn output' },
        extracted,
      ),
      false,
    );

    const restored = omniboxMod.mergeRestoredDraft(
      { text: '', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 0 },
      'Returned follow-up',
      [],
      1798218000500,
      { view: 'chat', params: { thread: 'msg-01' } },
      undefined,
      {
        audience: 'people',
        sourceQueuedInputId: 'qinput:ret-1',
        returnedFromTurnId: 'turn-live-9',
      },
    );
    const reg = pagesMod.buildWorkbenchPageRegistry([
      pagesMod.SETTINGS_PAGE_DESCRIPTOR,
      pagesMod.DRAFTS_PAGE_DESCRIPTOR,
    ]);
    const rows = draftsMod.buildDraftRows({ 'thread:msg-01': restored }, reg, { now: 1798218000600 });
    assert.equal(rows.length, 1);
    assert.equal(rows[0]!.audience, 'people');
    assert.equal(rows[0]!.returnedFromTurnId, 'turn-live-9');
    assert.match(rows[0]!.originLabel, /\(returned\)/);
  });
});
