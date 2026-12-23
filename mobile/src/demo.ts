// Ephemeral 100% offline `Try Demo` workspace over `createMemoryTransport`
// (specs/mobile-native.md §2.4, §3.5, §6). Touches zero Tier 1/2/3 storage or network.

import type { CommitOp, NodeRecord } from '@imp/core/idb';
import { type MemoryTransport, createMemoryTransport } from '@imp/core/transports/memory';

export const DEMO_STORE_ID = 'demo';

export type DemoTaskStatus = 'todo' | 'in_progress' | 'in_review' | 'done';
export type DemoTaskPriority = 1 | 2 | 3;

export interface DemoChannel {
  readonly id: string;
  readonly name: string;
  readonly topic: string;
}

export interface DemoMessage {
  readonly id: string;
  readonly channel: string;
  readonly threadId: string | null;
  readonly author: string;
  readonly authorKind: 'human' | 'agent';
  readonly text: string;
  readonly statusLabel: string | null;
  readonly createdAt: number;
  readonly replyCount: number;
}

export interface DemoTask {
  readonly id: string;
  readonly title: string;
  readonly summary: string;
  readonly channel: string;
  readonly status: DemoTaskStatus;
  readonly priority: DemoTaskPriority;
  readonly assignee: string;
  readonly updatedAt: number;
}

export interface DemoAgent {
  readonly id: string;
  readonly name: string;
  readonly role: string;
  readonly model: string;
  readonly status: 'active' | 'idle';
  readonly summary: string;
  readonly lastNote: string | null;
}

export interface DemoSnapshot {
  readonly channels: readonly DemoChannel[];
  readonly messages: readonly DemoMessage[];
  readonly tasks: readonly DemoTask[];
  readonly agents: readonly DemoAgent[];
  readonly headSeq: number;
  readonly nodeCount: number;
  readonly edgeCount: number;
}

export interface DemoWorkspace {
  readonly transport: MemoryTransport;
  snapshot(): Promise<DemoSnapshot>;
  postMessage(channel: string, text: string, threadId?: string | null): Promise<DemoMessage>;
  createTask(title: string, priority?: DemoTaskPriority, assignee?: string): Promise<DemoTask>;
  setTaskStatus(taskId: string, status: DemoTaskStatus): Promise<DemoTask>;
  deleteTask(taskId: string): Promise<void>;
  steerAgent(agentId: string, note: string): Promise<DemoAgent>;
  reset(): Promise<DemoSnapshot>;
  dispose(): void;
}

const VALID_TASK_STATUSES: ReadonlySet<string> = new Set<DemoTaskStatus>([
  'todo',
  'in_progress',
  'in_review',
  'done',
]);

function buildSeedOps(baseMs: number): readonly CommitOp[] {
  const min = 60_000;
  return [
    {
      PutNode: {
        id: 'chan-general',
        tags: ['demo:channel'],
        body: { name: 'general', topic: 'Team updates and quick coordination', order: 1 },
      },
    },
    {
      PutNode: {
        id: 'chan-release',
        tags: ['demo:channel'],
        body: { name: 'release', topic: 'Self-hosted release checklist and notes', order: 2 },
      },
    },
    {
      PutNode: {
        id: 'chan-homelab',
        tags: ['demo:channel'],
        body: { name: 'homelab', topic: 'Backups, TLS renewal, and local nodes', order: 3 },
      },
    },
    {
      PutNode: {
        id: 'agent-planner',
        tags: ['demo:agent'],
        body: {
          name: 'planner',
          role: 'lead',
          model: 'local-reasoning',
          status: 'active',
          summary: 'Breaks goals into small verifiable tasks and tracks milestones.',
          last_note: 'task-demo-3 · Prioritized the nightly backup check before tagging v1.0.',
          order: 1,
        },
      },
    },
    {
      PutNode: {
        id: 'agent-builder',
        tags: ['demo:agent'],
        body: {
          name: 'builder',
          role: 'worker',
          model: 'local-default',
          status: 'active',
          summary: 'Implements scoped changes and runs local verification suites.',
          last_note: 'Verified reverse-proxy TLS health probe on port 7700.',
          order: 2,
        },
      },
    },
    {
      PutNode: {
        id: 'agent-verifier',
        tags: ['demo:agent'],
        body: {
          name: 'verifier',
          role: 'auditor',
          model: 'local-fast',
          status: 'idle',
          summary: 'Checks diffs, edge cases, and test receipts before release.',
          last_note: null,
          order: 3,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-1',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: null,
          author: 'planner',
          author_kind: 'agent',
          text: 'Welcome to the offline Impromptu demo. Everything here runs in memory and resets cleanly when you exit.',
          status_label: null,
          created_at: baseMs - 42 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-2',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: 'msg-1',
          author: 'builder',
          author_kind: 'agent',
          text: 'Try posting a reply, adding a task, or sending a note to an agent. Zero data is saved to your device.',
          status_label: null,
          created_at: baseMs - 38 * min,
        },
      },
    },
    { PutEdge: { src: 'msg-2', kind: 'replies_to', dst: 'node:msg-1' } },
    {
      PutNode: {
        id: 'msg-3',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: 'msg-1',
          author: 'you',
          author_kind: 'human',
          text: 'Looks crisp on mobile — checking the release tasks next.',
          status_label: null,
          created_at: baseMs - 25 * min,
        },
      },
    },
    { PutEdge: { src: 'msg-3', kind: 'replies_to', dst: 'node:msg-1' } },
    {
      PutNode: {
        id: 'msg-6',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: null,
          author: 'you',
          author_kind: 'human',
          text: 'Can we double-check the nightly backup restore before tagging v1.0?',
          status_label: 'In review · Verify nightly backup restore',
          created_at: baseMs - 22 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-4',
        tags: ['demo:message', 'channel:release'],
        body: {
          channel: 'release',
          thread_id: null,
          author: 'verifier',
          author_kind: 'agent',
          text: 'Smoke checks passed for discovery, pairing, and offline fallback. One docs item remains.',
          status_label: 'Working · Draft v1.0 changelog notes',
          created_at: baseMs - 19 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-7',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: 'msg-6',
          author: 'verifier',
          author_kind: 'agent',
          text: 'Checksum matched on the latest snapshot. Read-only restore is queued for final sign-off on task-demo-2.',
          status_label: null,
          created_at: baseMs - 18 * min,
        },
      },
    },
    { PutEdge: { src: 'msg-7', kind: 'replies_to', dst: 'node:msg-6' } },
    {
      PutNode: {
        id: 'msg-8',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: null,
          author: 'builder',
          author_kind: 'agent',
          text: 'Reverse-proxy HTTPS is live on port 7700 and the discovery probe returned protocol v1.',
          status_label: 'Done · Enable HTTPS via reverse proxy',
          created_at: baseMs - 14 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-5',
        tags: ['demo:message', 'channel:homelab'],
        body: {
          channel: 'homelab',
          thread_id: null,
          author: 'builder',
          author_kind: 'agent',
          text: 'Nightly snapshot finished in 14s and certificate renewal is scheduled for next month.',
          status_label: null,
          created_at: baseMs - 9 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'msg-9',
        tags: ['demo:message', 'channel:general'],
        body: {
          channel: 'general',
          thread_id: null,
          author: 'you',
          author_kind: 'human',
          text: 'Draft the v1.0 changelog once the restore check finishes.',
          status_label: 'Working · Draft v1.0 changelog notes',
          created_at: baseMs - 6 * min,
        },
      },
    },
    {
      PutNode: {
        id: 'task-demo-1',
        tags: ['demo:task', 'status:done', 'priority:1'],
        body: {
          title: 'Enable HTTPS via reverse proxy',
          summary: 'Expose the self-hosted server with a trusted certificate.',
          channel: 'homelab',
          status: 'done',
          priority: 1,
          assignee: 'builder',
          order: 1,
        },
      },
    },
    { PutEdge: { src: 'task-demo-1', kind: 'assigned_to', dst: 'agent:builder' } },
    {
      PutNode: {
        id: 'task-demo-2',
        tags: ['demo:task', 'status:in_review', 'priority:1'],
        body: {
          title: 'Verify nightly backup restore',
          summary: 'Confirm snapshot checksum and clean read-only restore.',
          channel: 'homelab',
          status: 'in_review',
          priority: 1,
          assignee: 'verifier',
          order: 2,
        },
      },
    },
    { PutEdge: { src: 'task-demo-2', kind: 'assigned_to', dst: 'agent:verifier' } },
    {
      PutNode: {
        id: 'task-demo-3',
        tags: ['demo:task', 'status:in_progress', 'priority:2'],
        body: {
          title: 'Draft v1.0 changelog notes',
          summary: 'Summarize mobile pairing and offline queue improvements.',
          channel: 'release',
          status: 'in_progress',
          priority: 2,
          assignee: 'planner',
          order: 3,
        },
      },
    },
    { PutEdge: { src: 'task-demo-3', kind: 'assigned_to', dst: 'agent:planner' } },
    {
      PutNode: {
        id: 'task-demo-4',
        tags: ['demo:task', 'status:todo', 'priority:3'],
        body: {
          title: 'Archive old build logs',
          summary: 'Trim logs older than 30 days on the home server.',
          channel: 'homelab',
          status: 'todo',
          priority: 3,
          assignee: 'builder',
          order: 4,
        },
      },
    },
    { PutEdge: { src: 'task-demo-4', kind: 'assigned_to', dst: 'agent:builder' } },
  ];
}

function str(v: unknown, fallback = ''): string {
  return typeof v === 'string' ? v : fallback;
}

function num(v: unknown, fallback = 0): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function toChannel(n: NodeRecord): DemoChannel {
  return Object.freeze({
    id: n.id,
    name: str(n.body['name'], n.id),
    topic: str(n.body['topic']),
  });
}

function toTask(n: NodeRecord): DemoTask {
  const rawStatus = str(n.body['status'], 'todo');
  const status: DemoTaskStatus = VALID_TASK_STATUSES.has(rawStatus)
    ? (rawStatus as DemoTaskStatus)
    : 'todo';
  const rawPrio = num(n.body['priority'], 2);
  const priority: DemoTaskPriority = rawPrio === 1 || rawPrio === 3 ? rawPrio : 2;
  return Object.freeze({
    id: n.id,
    title: str(n.body['title'], n.id),
    summary: str(n.body['summary']),
    channel: str(n.body['channel'], 'general'),
    status,
    priority,
    assignee: str(n.body['assignee'], 'planner'),
    updatedAt: n.updated_at,
  });
}

function toAgent(n: NodeRecord): DemoAgent {
  const rawNote = n.body['last_note'];
  return Object.freeze({
    id: n.id,
    name: str(n.body['name'], n.id),
    role: str(n.body['role'], 'worker'),
    model: str(n.body['model'], 'local-default'),
    status: n.body['status'] === 'active' ? 'active' : 'idle',
    summary: str(n.body['summary']),
    lastNote: typeof rawNote === 'string' && rawNote ? rawNote : null,
  });
}

/** Create and seed an ephemeral in-memory demo workspace (zero persistence). */
export async function createDemoWorkspace(
  opts: { readonly now?: () => number } = {},
): Promise<DemoWorkspace> {
  const now = opts.now ?? Date.now;
  const ac = new AbortController();
  const transport = createMemoryTransport({
    storeId: DEMO_STORE_ID,
    storeUid: 'uid-demo-00000001',
    schemaVersion: 1,
    bootId: 'demo-boot-1',
    uiVersion: 'demo-local',
    now,
  });
  let opSeq = 0;
  let itemSeq = 100;

  async function commit(ops: readonly CommitOp[]): Promise<void> {
    opSeq += 1;
    const res = await transport.commit(
      {
        storeId: DEMO_STORE_ID,
        clientOpId: `demo-op-${opSeq}`,
        preconditions: [],
        ops,
      },
      ac.signal,
    );
    if (!res.ok) {
      throw new Error(`Demo commit failed: ${res.message}`);
    }
  }

  async function seed(): Promise<void> {
    itemSeq = 100;
    await commit(buildSeedOps(now()));
  }

  async function snapshot(): Promise<DemoSnapshot> {
    const [chRes, msgRes, taskRes, agentRes] = await Promise.all([
      transport.read(
        DEMO_STORE_ID,
        { kind: 'nodes', tags: ['demo:channel'], orderBy: { field: 'body.order', dir: 'asc' } },
        ac.signal,
      ),
      transport.read(
        DEMO_STORE_ID,
        { kind: 'nodes', tags: ['demo:message'], orderBy: { field: 'body.created_at', dir: 'asc' } },
        ac.signal,
      ),
      transport.read(
        DEMO_STORE_ID,
        { kind: 'nodes', tags: ['demo:task'], orderBy: { field: 'body.order', dir: 'asc' } },
        ac.signal,
      ),
      transport.read(
        DEMO_STORE_ID,
        { kind: 'nodes', tags: ['demo:agent'], orderBy: { field: 'body.order', dir: 'asc' } },
        ac.signal,
      ),
    ]);

    const replyCounts = new Map<string, number>();
    for (const n of msgRes.items) {
      const tid = n.body['thread_id'];
      if (typeof tid === 'string' && tid) {
        replyCounts.set(tid, (replyCounts.get(tid) ?? 0) + 1);
      }
    }
    const messages = msgRes.items.map((n) => {
      const tid = n.body['thread_id'];
      const author = str(n.body['author'], 'you');
      const rawStatus = n.body['status_label'];
      return Object.freeze<DemoMessage>({
        id: n.id,
        channel: str(n.body['channel'], 'general'),
        threadId: typeof tid === 'string' && tid ? tid : null,
        author,
        authorKind: n.body['author_kind'] === 'agent' || (n.body['author_kind'] === undefined && author !== 'you')
          ? 'agent'
          : 'human',
        text: str(n.body['text']),
        statusLabel: typeof rawStatus === 'string' && rawStatus ? rawStatus : null,
        createdAt: num(n.body['created_at'], n.updated_at),
        replyCount: replyCounts.get(n.id) ?? 0,
      });
    });

    const stats = transport.inspect(DEMO_STORE_ID);
    return Object.freeze({
      channels: Object.freeze(chRes.items.map(toChannel)),
      messages: Object.freeze(messages),
      tasks: Object.freeze(taskRes.items.map(toTask)),
      agents: Object.freeze(agentRes.items.map(toAgent)),
      headSeq: stats.headSeq,
      nodeCount: stats.nodeCount,
      edgeCount: stats.edgeCount,
    });
  }

  await seed();

  return Object.freeze<DemoWorkspace>({
    transport,
    snapshot,
    async postMessage(channel, text, threadId = null) {
      const clean = text.trim();
      if (!clean) throw new Error('Message text cannot be empty.');
      itemSeq += 1;
      const id = `msg-${itemSeq}`;
      const createdAt = now();
      const ops: CommitOp[] = [
        {
          PutNode: {
            id,
            tags: ['demo:message', `channel:${channel}`],
            body: {
              channel,
              thread_id: threadId,
              author: 'you',
              author_kind: 'human',
              text: clean,
              status_label: null,
              created_at: createdAt,
            },
          },
        },
      ];
      if (threadId) {
        ops.push({ PutEdge: { src: id, kind: 'replies_to', dst: `node:${threadId}` } });
      }
      await commit(ops);
      return Object.freeze<DemoMessage>({
        id,
        channel,
        threadId,
        author: 'you',
        authorKind: 'human',
        text: clean,
        statusLabel: null,
        createdAt,
        replyCount: 0,
      });
    },
    async createTask(title, priority = 2, assignee = 'builder') {
      const clean = title.trim();
      if (!clean) throw new Error('Task title cannot be empty.');
      itemSeq += 1;
      const id = `task-demo-${itemSeq}`;
      await commit([
        {
          PutNode: {
            id,
            tags: ['demo:task', 'status:todo', `priority:${priority}`],
            body: {
              title: clean,
              summary: 'Created in the local offline demo.',
              channel: 'general',
              status: 'todo',
              priority,
              assignee,
              order: itemSeq,
            },
          },
        },
        { PutEdge: { src: id, kind: 'assigned_to', dst: `agent:${assignee}` } },
      ]);
      const read = await transport.read(DEMO_STORE_ID, { kind: 'node', id }, ac.signal);
      if (!read.node) throw new Error('Created demo task missing from memory store.');
      return toTask(read.node);
    },
    async setTaskStatus(taskId, status) {
      if (!VALID_TASK_STATUSES.has(status)) throw new Error(`Invalid task status: ${status}`);
      const existing = await transport.read(DEMO_STORE_ID, { kind: 'node', id: taskId }, ac.signal);
      if (!existing.node) throw new Error(`Unknown demo task: ${taskId}`);
      const oldStatusTags = existing.node.tags.filter((t) => t.startsWith('status:'));
      await commit([
        { PatchNode: { id: taskId, patch: { status } } },
        ...(oldStatusTags.length ? [{ RemoveTags: { id: taskId, tags: oldStatusTags } }] : []),
        { AddTags: { id: taskId, tags: [`status:${status}`] } },
      ]);
      const updated = await transport.read(DEMO_STORE_ID, { kind: 'node', id: taskId }, ac.signal);
      if (!updated.node) throw new Error(`Updated demo task missing: ${taskId}`);
      return toTask(updated.node);
    },
    async deleteTask(taskId) {
      await commit([{ DeleteNode: { id: taskId } }]);
    },
    async steerAgent(agentId, note) {
      const clean = note.trim();
      if (!clean) throw new Error('Note cannot be empty.');
      const existing = await transport.read(DEMO_STORE_ID, { kind: 'node', id: agentId }, ac.signal);
      if (!existing.node) throw new Error(`Unknown demo agent: ${agentId}`);
      await commit([
        { PatchNode: { id: agentId, patch: { status: 'active', last_note: clean } } },
      ]);
      const updated = await transport.read(DEMO_STORE_ID, { kind: 'node', id: agentId }, ac.signal);
      if (!updated.node) throw new Error(`Updated demo agent missing: ${agentId}`);
      return toAgent(updated.node);
    },
    async reset() {
      transport.rotateStore(undefined, DEMO_STORE_ID);
      await seed();
      return snapshot();
    },
    dispose() {
      ac.abort();
    },
  });
}
