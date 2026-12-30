---
title: Work Calculus over the Pure 6-Primitive Store
status: review
summary: Formal agentic version control, causal work memory, and concurrency protocol over Option B Store primitives.
updated: 2026-12-30
---

# Work Calculus over the Pure 6-Primitive Store

This specification defines the **Work Calculus**, a formal data model, invariant
set, and 10-operation protocol for agentic version control, causal work memory,
and concurrent multi-actor coordination. It executes strictly on top of
Impromptu's Option B pure 6-primitive `Store` (`Node`, `Edge`, `Event`, `Table`,
`Lease`, `Blob`) and its data-driven `policy:*` engine defined in
[`service-topology.md`](./service-topology.md) and [`store.md`](./store.md),
without adding domain plugins, `--dialect` flags, or version-control endpoints
to `imp state`.

**Status:** Review (proposed specification; no runtime code or configuration
keys ship with this document). \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119.
`[HEAD]` marks types, constants, routes, and behaviors verified in the current
repository; `[planned]` marks additions proposed by this specification. Existing
code is cited by file path and symbol name rather than volatile line numbers.
All timestamps are UTC Unix epoch milliseconds (`i64`) unless a cited `[HEAD]`
symbol specifies seconds.

Pair with [`store.md`](./store.md),
[`service-topology.md`](./service-topology.md),
[`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md),
[`flywheel-publish.md`](./flywheel-publish.md),
[`multi-user.md`](./multi-user.md), [`tasks.md`](./tasks.md), and
[`tool-access.md`](./tool-access.md).

### Core Terminology (Defined on First Use)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Term | Definition | Disambiguation / Avoid |
|---|---|---|
| **Actor** | An authenticated human (`human:<id>`) or agent (`agent:<id>`) principal bound by `Store` authorization. | Distinct from the internal `store` principal (`STORE_PRINCIPAL`). |
| **Content-addressed storage (CAS object store)** | A storage system that identifies each immutable byte sequence by a cryptographic hash of its contents, so identical bytes share one identifier. | Always written "content-addressed store" or "object store" below to distinguish it from compare-and-swap. |
| **Compare-and-swap (CAS)** | An atomic conditional write that succeeds only if the target record's current version equals the caller's expected version, and otherwise fails with no partial mutation. | In `Store`, expressed via `Precondition::NodeVersion` and `Precondition::TableVersion`. |
| **Directed acyclic graph (DAG)** | A graph of nodes connected by one-way directed edges containing no path that starts and ends at the same node. | Allows both branching (multiple children) and merging (multiple parents). |
| **Merkle tree** | A tree of immutable objects in which each internal node's identifier is the cryptographic hash of its sorted children's names, metadata, and identifiers. | Enables structural sharing and diffing proportional to changed subtrees. |
| **ArtifactState** (`StateId`) | An immutable, content-addressed **POSIX** (standard Unix-compatible operating-system interface for files, directories, executable bits, and symbolic links) file-tree snapshot, either resolved (one `TreeId`) or holding an explicit algebraic conflict over multiple `TreeId`s. | Pure value; excludes timestamps, authors, prompts, and trace references. |
| **Entry** (`EntryId`) | An immutable, append-only record of one unit of work, reasoning, compaction, merge, or rollback, identified by a UUIDv7 (RFC 9562 time-ordered 128-bit universally unique identifier) and pointing to one `StateId`. | Impure transition; two identical retries receive distinct `EntryId`s. |
| **Work Calculus `Tag`** (`TagRecord`) | An immutable, post-hoc typed annotation node (`NodeKind = "wc.tag"`) attached to either a `StateId` or an `EntryId` without modifying the target. | Distinct from a **Store index tag** (a lowercase `1..=128`-byte string in `Node.tags` indexed by `node_tag_index`). |
| **Strand** | A per-actor mutable cursor pointing to a current `EntryId`, paired with an isolated working directory and a coordination mode. | Replaces shared mutable branches and shared operation logs during work. |
| **Label** | A named, mutable, CAS-updated reference (`NodeKind = "wc.label"`) pointing to an `EntryId` and guarded by a declarative advancement predicate (a boolean rule evaluated over `StateId` and `Tag` records). | Example: `main`, `upstream`, `canary`. |
| **Lease** | A time-bounded mutual-exclusion record (`lease:<namespace>:<key>`) governed by a server-clock **time-to-live (TTL)** (maximum duration before expiry) and a strictly increasing **fencing token** (integer used to reject delayed writes from a superseded holder). | Reuses `LeaseGraphNode` `[HEAD]`; never deleted by peers. |
| **Copy-on-write (CoW)** | A filesystem or storage duplication mechanism that shares underlying data blocks between copies and allocates new blocks only when a copy is modified. | Examples: Btrfs/XFS reflinks, APFS `clonefile`, OverlayFS. |
| **Linearizable** | A consistency guarantee in which every operation on a shared record appears to take effect atomically at a single point between its invocation and its response. | Required for `Label` advancement and `Lease` acquisition; not required for independent local `Strand` steps. |
| **Idempotent** | A property of an operation whereby executing it multiple times with the same request identifier and payload produces the same state and outcome as executing it once. | Enforced via `client_op_id` and `Store`'s `op_dedupe` table. |
| **Access control list (ACL) / RBAC** | An ACL specifies which principals may read or write a specific resource or scope; **role-based access control (RBAC)** assigns permissions through ordered roles (`Guest`, `Agent`, `Member`, `Admin`, `Owner`). | Enforced by `DeclarativePolicyEngine` and `SessionReadPolicy` `[HEAD]`. |
| **CQRS (Command Query Responsibility Segregation)** | An architecture that separates an authoritative append-only write model from disposable, rebuildable read-index tables optimized for queries. | Plane 2 is the write model; Plane 3 index tables are rebuildable read views. |
| **SSE / OOP / RPC** | **SSE** (Server-Sent Events) is a one-way HTTP stream pushing server events to clients; **OOP** (out-of-process) denotes a plugin running in a separate OS process; **RPC** (remote procedure call) is a typed request/response call across a process or network boundary. | `imp state` exposes HTTP/SSE and `core::rpc` v1. |
| **Tombstone / Existence oracle** | A **tombstone** is a stored marker recording that a node was deleted. An **existence oracle** is a response difference (such as HTTP `403` vs. `404`) that reveals to an unauthorized caller whether a hidden record exists. | Plane 2 forbids deletion; Plane 1b returns uniform opaque denials. |
| **Fast-forward / Criss-cross merge** | A **fast-forward** update moves a `Label` only to an `Entry` whose `parent_ancestors` contain the previous head. A **criss-cross merge** is a DAG merge in which two branches share two or more incomparable deepest common ancestors (because each previously merged the other). | Handled in `LabelPredicate` (§4.6) and `join` (§5.3). |
| **GC / Taint (silo-tainted)** | **GC** (garbage collection) reclaims unreferenced or expired objects. A **taint label** (including **silo-tainted** data derived from an isolated, restricted-access data source) marks a trace blob as bound to a strict ACL scope and non-extendable TTL. | Defined in `RetentionClass` (§4.8). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 1. Problem Statement, Goals, and Strict Non-Goals

### 1.1 Problem Statement: Relaxing Both Versioning and Control

Today, Impromptu stores coordination messages, tasks, and leases in `Store`
(`packages/store/`), records agent turn transcripts separately in `Tape`
(`packages/tape/`), provisions checkouts separately in `packages/workspace/`,
and
batches, verifies, and lands changes in `packages/flywheel/` (with proof
receipts
cached on local disk in `ProofReceiptStore`). Those subsystems communicate
through loose prose conventions in `packages/swarm/` and disconnected string
identifiers (branch names, revision strings, task IDs, and local file paths).
Because the rules linking file state, reasoning history, verification proofs,
and concurrency are not encoded in one typed schema, agents spend tokens
performing manual version-control and status chores, lose negative results when
discarding failed edits, and discover integration conflicts late.

Human-oriented **version control systems (VCS)** (tools that track, branch,
diff, and merge file-tree snapshots, such as Git) enforce strictness at the
wrong points for autonomous, concurrent agents. They require upfront manual
curation (a **staging index**, an intermediate buffer between working files and
a commit; blocking conflict resolution mid-merge; single-branch working trees)
while discarding intermediate attempts, reasoning, and verification receipts.

The Work Calculus resolves this mismatch by **relaxing both versioning and
control** inside one formal protocol:

-   **Relaxed versioning:** Replace manually staged milestone commits with
    automatic, append-only snapshots bound to every work transition, and expose
    three deterministic resolution levels over the same DAG: (1) full raw
    entries and out-of-band trace blobs, (2) compacted summaries plus indexed
    failed-attempt records, and (3) net file-tree diffs between two `StateId`s.
-   **Relaxed control:** Replace synchronous mid-loop locking and blocking
    conflict errors with isolated per-actor `Strand` cursors, non-blocking
    **first-class conflicts** (unresolved merge conflicts stored as structured
    values inside an `ArtifactState` rather than halting a command), lightweight
    mid-flight overlap notifications, exclusive leases restricted to declared
    high-contention paths, and strict deterministic proof verification only when
    advancing a guarded `Label`.

### 1.2 Mapping of the Seven Target Problems

All seven motivating problems divide into two projections over one shared causal
DAG: **shared memory of work** (`P1`, `P2`, `P5`, `P6`) and **parallel artifact
convergence** (`P3`, `P4`, `P7`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Problem | Projection | Failure Mode Today | Work Calculus Mechanism | Primary Invariants |
|---|---|---|---|---|---|
| `P1` | **Agent's own context limits** | Shared memory | Long sessions overflow finite model context windows; destructive compaction erases raw history or invalidates **KV-cache** prefixes (cached per-token attention tensors reused across turns). | Dual-pointer `Entry`: `Summarize` moves `context_parent` to an earlier anchor while keeping `parents` intact and `state_id` unchanged; `context(e)` yields a compact active sequence; `Fresh` forks isolate sub-agent prompts. | `INV-WC-07`, `INV-WC-22` |
| `P2` | **Seeing what was tried before (self or peers)** | Shared memory | Reverted edits and discarded speculative branches vanish with ephemeral workers; dumping raw transcripts into prompts degrades answer quality. | Non-destructive `Revert` appends a compensating `Entry` preserving failed branches; `Outcome` and `ProofReceipt` (`Fail`) `Tag`s index dead ends by path/symbol; `query_prior_attempts` returns bounded, ACL-filtered summaries. | `INV-WC-05`, `INV-WC-06`, `INV-WC-22` |
| `P3` | **Multi-actor coordination** | Parallel convergence | Concurrent agents either collide silently in isolated checkouts, corrupt shared operation logs, or stall behind coarse task-wide locks and verbose chat. | Per-actor `Strand` rows; `CoordinationMode` lattice (`Speculative`, `Advisory`, `Exclusive`) combining per-strand mode, per-path rules, and `SpeculativeGroup`; continuous merge-base-aware drift checks; fenced TTL `Lease`s. | `INV-WC-14`, `INV-WC-16`, `INV-WC-17` |
| `P4` | **Slow merging and late integration failure** | Parallel convergence | Sequential per-change verification queues, repeated test runs on identical trees, and manual conflict/culprit triage bottleneck landing throughput. | Deterministic 3-way and **AST** (abstract syntax tree, a parsed structural representation of source code) `join`; shared `(StateId, SuiteHash, EnvHash)` proof reuse; `converge` speculative batching, baseline-red probe, and binary-search bisection with interaction isolation. | `INV-WC-08`, `INV-WC-10`, `INV-WC-12`, `INV-WC-13` |
| `P5` | **Trajectory analysis, planning, and training/eval examples** | Shared memory | Branching, compacted, multi-agent runs are hard to reconstruct into clean linear traces or reproducible evaluation bundles once workspaces are deleted. | Deterministic 0-LLM `extract_trajectory` projection yielding `(base_state, failed_attempts, winning_entries, winning_diff, proof_tags, context_epochs, trace_blob_refs)` and per-epoch linear `context(e)` windows; `EvalLabel` `Tag`s; `local_lineage` segment blobs. | `INV-WC-04`, `INV-WC-07`, `INV-WC-18`, `INV-WC-20` |
| `P6` | **Causal provenance** | Shared memory | Once an ephemeral worker exits, links from a landed line of code to the exact prior entries, sub-agents, summarizer, external effects, and proofs are broken or manual. | Explicit `inputs(e)` closure (`parents`, `context_parent`, `reverts_to`, `constructed_from`), server-stamped `Node.owner`, `ExternalEffectRef` records, and `Entry-Id:` / `State-Id:` trailers emitted by `export`. | `INV-WC-02`, `INV-WC-04`, `INV-WC-11`, `INV-WC-19` |
| `P7` | **Next-generation VCS** | Parallel convergence | File-only VCS omits reasoning/proofs and forces staging/interactive CLIs; thought-only logs omit file trees, rollback, and 3-way merge. | Unified state-indexed causal DAG pairing content-addressed `ArtifactState` (with first-class `TreeMerge` conflicts and wide-directory sharding) with UUIDv7 `Entry`, plus thin `export`/`import` edge adapters for Git and external VCS hosts. | `INV-WC-02`, `INV-WC-03`, `INV-WC-08`, `INV-WC-21` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.3 Empirical Grounding (Public Primary Sources)

Every quantitative design choice below traces to a published, open-source or
academic measurement with its exact sample and scope:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Source | Sample / Scope | Verified Finding | Design Consequence |
|---|---|---|---|
| Xu, Subramanian & Karthik (2026), `arXiv:2607.04697` | 33,596 AI-agent PRs across 2,807 GitHub repos; 3-way merge replay on 747 pairs | 79.4% overlap temporally (95.0% within 7 days); **41.7%** cross-agent vs. **19.8%** intra-agent textual conflict rate; 84.4% in source code; ~42% structural (`modify/delete` or `add/add`). | Treat conflicts as steady state; model `ModifyDelete` and `AddAdd` explicitly in `ConflictKind`; provide `Advisory` overlap alerts and `Exclusive` hot-path leases. |
| Subramanian, Xu & Karthik (2026), MERGEGYM, `arXiv:2610.04779` | 715-pair lineage benchmark | **47.3% (79/167)** of textual conflicts occurred between PRs with zero overlap in authored file sets due to **base-vs-merge-base drift** (diffs computed against diverged bases rather than their common ancestor; lineage-union reached 0.877 AUROC, area under the receiver operating characteristic curve). Scope-collision scheduling removed 91.7% of collisions at **65.0% makespan inflation** (total elapsed completion time). Exact local `git merge-tree` replay took **0.02 s median**. | Never rely on static authored-file lists alone (they also miss all clean-merge cross-file semantic conflicts, such as changed function contracts). Compute overlap against the common merge base, run fast merge-tree replay, and avoid blanket exclusive serialization. |
| Khatua et al. (2026), CooperBench, `arXiv:2601.13295` | 600+ paired-feature tasks, 12 libraries, 4 languages | Two cooperating agents averaged **30% lower** task success than one agent implementing both features, driven by vague/ill-timed messages, silent deviation from commitments, and wrong assumptions about peer plans. | Replace free-text coordination conventions with structured, deterministic `Footprint`, `wc_claims`, and `query_prior_attempts` records. |
| Sang (2026), `git-harness`, `arXiv:2611.40368` | 89/89 Terminal-Bench v2.1 runs | Unified immutable turn + snapshot + compaction DAG achieved **0.55% median** Git overhead and **16% lower** mean API cost (79/89 accuracy) while preserving KV-cache prefixes. | Auto-snapshot at turn/operation boundaries rather than requiring manual staging or per-syscall commits. |
| Guo (2026), `rekal`, `arXiv:2607.14390` | 8 evaluation corpora | Single-shot raw episode retrieval reached **0.07–0.20** answer sufficiency (ungated injection degraded answers); commit-anchored structural routing with decision synthesis reached **0.83** at **382–980 tokens/query**. | `query_prior_attempts` returns compact, path/symbol-anchored summaries under a strict token budget and never injects raw transcripts automatically. |
| Gas Town / Beads (`gastownhall/beads`) & Dolt | Multi-agent Dolt-backed workflow store; TPC-C (standard online transaction-processing) benchmark | Beads moved off Git-committed JSONL to Dolt SQL; Gas Town reduced materialized ephemeral workflow step rows from **~6,000+/day to ~400/day** to curb write churn; Dolt delivers **~40%** of MySQL TPC-C throughput (~40 vs. ~100 TPS). | Keep ephemeral cursors, heartbeats, and claims in `silent: true` `Table` rows and `Lease`s, never in the immutable DAG; replicate micro-steps in two tiers. |
| Jujutsu (`jj-vcs/jj#10123`, `#10299`, `#10427`) | Multi-workspace `jj` operation log | Shared mutable **operation logs** (DAGs recording updates to visible heads and working-copy pointers) caused cross-workspace undo and rewrite collisions, motivating per-workspace operation heads. | Give every `Strand` an independent cursor row and workspace; forbid cross-strand cursor mutation without stealing an expired `lease:wc_strand:<id>`. |
| Hellerstein & Alvaro (2019), `arXiv:1901.01930`; Bailis et al. (2014), `arXiv:1402.2237`; Shapiro et al. (2011) | CALM theorem, $\mathcal{I}$-confluence, CRDT theory | A **CRDT** (conflict-free replicated data type whose concurrent updates merge without central coordination) guarantees replica convergence, but only **monotonic** invariants (facts that stay true as more data arrives) and **$\mathcal{I}$-confluent** invariants (merging two valid states always yields a valid state) are coordination-free. Parsing, static typing, tests, and ACLs are neither. | Use coordination-free append-only writes for Plane 2 (`Entry`/`Tag`), and require isolated snapshots plus a rejecting verification gate for `Label` advancement. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.4 Goals and User Stories

**Goals:**

-   **`GOAL-1` (Option B purity):** Express 100% of Work Calculus persistence
    over `Store`'s 6 existing primitives and declarative `policy:*` documents,
    adding zero domain logic to `core/`, `packages/store/`,
    `packages/store_http/`, or `imp state`.
-   **`GOAL-2` (Minimal agentic surface):** Move all deterministic mechanics
    (snapshotting, isolation, overlap detection, merging, proof caching,
    bisection, indexing, export, trajectory extraction) into zero-LLM code,
    reducing the actor's cognitive interface to three moves: **Work**,
    **Summarize / Judge**, and **Resolve**.
-   **`GOAL-3` (Physical plane isolation):** Separate immutable artifact blobs,
    independently expiring/ACL-scoped trace blobs, the append-only causal DAG,
    the high-churn mutable control plane, and the external workspace/verifier
    engine so none degrades the throughput, retention, or security of another.
-   **`GOAL-4` (Exact proof-gated convergence):** Reuse verification results
    across strands strictly on identical `(StateId, SuiteHash, EnvHash)` triples
    from
    authorized attestors, and never advance a guarded `Label` onto a conflicted,
    unverified, or stale state.
-   **`GOAL-5` (Backend parity):** Operate identically across `MemoryBackend`,
    `SqliteBackend`, `PostgresBackend`, and remote `store_http` / OOP
    `[contracts] store = 1` backends (single-host embedded or multi-host
    distributed).
-   **`GOAL-6` (Zero-disruption adoption):** Migrate incrementally from
    `packages/{workspace,tape,swarm,flywheel,git}` with additive namespaces,
    shadow mode, canary labels, and single-flag rollback while a live `imp ui`
    instance (default port `7700`) continues serving.

**User Stories:**

1.  As a **worker agent**, I want my workspace snapshotted automatically and
    prior failed attempts on my target paths surfaced in a bounded summary, so
    that I never run staging commands or repeat a known failed approach.
2.  As a **concurrent agent or coordinator**, I want to fork $k$ speculative
    `Strand`s without blocking peers and receive immediate alerts on overlapping
    edits or locked singleton paths, so that parallel exploration stays fast
    without corrupting sibling workspaces.
3.  As a **human or agent reviewer**, I want one compressed `Summarize` entry
    paired with an exact net diff, verified `ProofReceipt` tags, and optional
    drill-down into full causal lineage, so that I review intent and evidence
    without reading hundreds of trial steps.
4.  As a **promoter loop**, I want to batch-merge ready `Strand`s, reuse cached
    proofs, bisect only failing checks (including pairwise cross-file
    interactions), and export clean linear commits to upstream VCS, so that
    landing throughput scales without advancing `main` on broken code.
5.  As an **evaluation/training consumer**, I want to extract reproducible
    `(base_state, failed_attempts, winning_entries, winning_diff, proof_tags,
    context_epochs, trace_blob_refs)`
    records and linear active-context sequences directly from the DAG while
    respecting taint and TTL boundaries, so that nonlinear runs become clean
    examples without leaking restricted data.
6.  As an **operator**, I want restricted trace blobs to expire on a strict TTL
    and untrusted agents to be blocked from rewriting history or forging proofs
    at the `Store` boundary, so that compliance and auditability hold without
    breaking permanent code history.

### 1.5 Strict Non-Goals

-   **`NG1` — No domain logic in `imp state`:** No Work Calculus `NodeKind`
    names, `--dialect` flags, `/api/v1/work/*` HTTP routes, server-side
    projections, merge drivers, or filesystem/VCS/subprocess calls inside
    `packages/store/`, `packages/store_http/`, or `imp state`. Any missing
    capability in `Store` MUST be a generic, domain-free primitive (§3.4).
-   **`NG2` — No `core/` or `imp/` policy edits:** Zero changes to
    `impromptu_core` (`core/`) and zero baked-in Work Calculus policy in `imp/`.
-   **`NG3` — Not a live-keystroke CRDT editor:** Concurrent actors do not
    stream uncommitted character edits into one shared buffer; compilation,
    typing, and tests require snapshot isolation.
-   **`NG4` — Not an upstream forge replacement:** GitHub, Git remotes, and
    downstream changelist-based VCS/review hosts remain authoritative external
    endpoints bridged strictly through `export` and `import` edge adapters.
-   **`NG5` — No custom kernel filesystem or FUSE (Filesystem in Userspace)
    daemon in v1:** Workspace
    materialization delegates to a `Materializer` trait backed by
    `WorkspaceBackend`, OS CoW primitives, or downstream virtual filesystems.
-   **`NG6` — No versioned relational SQL engine in v1:** `ArtifactState` v1
    stores POSIX file trees only, not branchable cell-merged SQL tables
    (evaluated in §6, Tension 4).
-   **`NG7` — No rollback of irreversible external effects:** `revert` restores
    POSIX artifact state only. Outbound `DoorClass::OneWay` actions (defined in
    `packages/turn/src/turn/model.rs`: network writes, emails, remote pushes,
    deployments) are recorded with `op_dedupe` and surfaced as
    `unreversed_effects`, never silently undone or replayed.
-   **`NG8` — No inline model invocation in `Store` or `join`:** Neither
    `imp state` nor the `join` operation invokes an LLM.

### 1.6 Boundaries with Sibling Specifications

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Sibling Spec | Owns | Work Calculus Consumes / Extends (No Duplication) |
|---|---|---|
| [`store.md`](./store.md) | `StoreBackend`, `Node`/`Edge`/`StoreEvent`/`Table`, `GraphSchemaRegistry`, `op_dedupe`, `table_revs`, conformance. | Persists all records via `Store`; proposes 6 generic, opt-in enhancements (`GAP-01`..`GAP-06`). |
| [`service-topology.md`](./service-topology.md) | `imp {state, agent, ui}` triad, Option B purity, `store_http` HTTP/SSE, `lease:*` pattern, Capability Servers. | Runs Plane 4 inside `imp agent` / client libraries; uses Capability Server pointers for blobs `> 16 MiB`. |
| [`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md) | `turn_checkpoint` / `lease:turn:*` intra-turn crash safety, `CompactionCheckpointRecord`, `ContextEditRecord`, upward-cap RBAC, quorum approvals. | Binds `step` boundaries to completed/interrupted turns; indexes `Tape` compaction into `Summarize`; reuses quorum/RBAC for `OneWay` `export` and protected-path reviews. |
| [`flywheel-publish.md`](./flywheel-publish.md) | User-stack prototype slots, scrub gate, `PatchBundle`, `[flywheel.publish]` adapters. | `export` emits `PatchBundle`-compatible payloads and reuses the fail-closed scrub and `DoorClass::OneWay` review contract. |
| [`tasks.md`](./tasks.md) | Recursive task planning DAG, status lifecycle, assignment. | Tasks stay planning/dispatch records; a task MAY reference a `StrandId`, `EntryId`, or target `LabelName` without duplicating artifact history. |
| [`multi-user.md`](./multi-user.md) | `store_members`, tenancy modes, personal vs. shared Stores, scope ACLs. | Inherits `PolicyRole`, `scope_id` ACLs, and controller-conflict rules for `Entry`, `Tag`, and `TraceBlobRef`. |
| [`tool-access.md`](./tool-access.md) | `DoorClass` risk tiers and default agent toolsets. | Classifies `export` and external-effect `step` calls under `DoorClass::OneWay`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. Formal Five Laws and Testable Invariants

### 2.1 Notation

Let $\mathcal{S}$ be the set of committed `ArtifactState` records,
$\mathcal{E}$ the set of committed `Entry` records, $\mathcal{T}$ the set of
committed Work Calculus `Tag` records, and $\mathcal{L}$ the set of `Label`
records. For any $e \in \mathcal{E}$:

-   $\text{state}(e) \in \mathcal{S}$ is `e.state_id`.
-   $\text{parents}(e) = [p_0, \dots, p_{m-1}]$ is the ordered list of distinct
    direct causal parent `EntryId`s ($m = 0$ only for a genesis root `Step`).
-   $\text{ctx}(e) \in \mathcal{E} \cup \{\bot\}$ is `e.context_parent`
    ($\bot$ denotes `None`).
-   $\text{inputs}(e) = \text{set}(\text{parents}(e)) \cup (\{\text{ctx}(e)\} \setminus \{\bot\}) \cup \text{aux}(e)$,
    where $\text{aux}(e)$ contains `reverts_to` (for `Revert`) and
    `constructed_from` (for `Summarize`, when present).
-   $\text{history}(e)$ is the sequence obtained by following `parents[0]`
    repeatedly from $e$ to a root, reversed into root-to-$e$ order.
-   $\text{context}(e)$ is the sequence obtained by following
    $\text{ctx}(\cdot)$
    repeatedly from $e$ to $\bot$, reversed into oldest-to-$e$ order.
-   $\text{parent\_ancestors}(e)$ is the strict transitive closure of
    $\text{parents}(\cdot)$ starting from $e$ (excluding `constructed_from`,
    `reverts_to`, and `context_parent`), used for artifact-lineage checks
    (`Revert`, fast-forward, and already-landed detection).
-   $\text{span}(r, h) = (\{h\} \cup \text{parent\_ancestors}(h)) \setminus (\{r\} \cup \text{parent\_ancestors}(r))$
    is the set of entries introduced after $r$ up to and including $h$.
-   $\text{ancestors}(e)$ is the strict transitive closure of
    $\text{inputs}(\cdot)$ starting from $e$ (all entries reachable from $e$ in
    $\ge 1$ edge, used for full causal provenance).

### 2.2 The Five Laws

<!-- disableFinding(LINE_OVER_80) -->

1.  **Law 1 — No Unrecorded State.**
    Every committed `Entry` binds a unique, immutable `EntryId` to a
    pre-existing (or same-commit) immutable, content-addressed `StateId` whose
    referenced tree manifest and file blobs are already durable in its storage
    tier. Formally:
    $$\forall e \in \mathcal{E}:\; \text{state}(e) \in \mathcal{S} \;\land\; \text{id}(\text{state}(e)) = H(\text{canonical}(\text{tree\_mode}, \text{tree}))$$
    Every `Strand` boundary operation (`step`, `revert`, `summarize`, `join`)
    automatically snapshots dirty workspace files before recording its
    transition; no staging index exists. Pure reasoning, research, or decision
    entries have $\text{state}(e) = \text{state}(p_0)$ (empty artifact diff).
    Pure `ArtifactState` values are hash-addressed; impure `Entry` transitions
    are UUIDv7-addressed so two identical executions retain distinct identities.

2.  **Law 2 — Artifact State Rolls Back; Knowledge Moves Forward.**
    $\mathcal{S}$, $\mathcal{E}$, $\mathcal{T}$, and all causal edges grow
    strictly monotonically over time: for any two Store snapshots $t_1 \le t_2$,
    $\mathcal{S}_{t_1} \subseteq \mathcal{S}_{t_2}$,
    $\mathcal{E}_{t_1} \subseteq \mathcal{E}_{t_2}$, and
    $\mathcal{T}_{t_1} \subseteq \mathcal{T}_{t_2}$ (no overwrite, patch, tag
    mutation, or deletion of Plane 2 nodes/edges). Rolling back from head $h$ to
    $r \in \text{parent\_ancestors}(h)$ appends a new `Revert` entry $e'$
    satisfying:
    $$\text{parents}(e') = [h], \quad \text{ctx}(e') = h, \quad \text{state}(e') = \text{state}(r), \quad r \in \text{inputs}(e')$$
    The failed entries between $r$ and $h$ and their `Tag`s remain permanently
    reachable and indexed. (To remove failed-attempt turns from the active
    prompt window as well, the caller composes `revert` with `summarize`
    anchored at $r$; the two operations stay strictly orthogonal.)

3.  **Law 3 — Compression Never Breaks Lineage.**
    Every entry's `inputs(e)` targets exist strictly before $e$ in commit order
    (or strictly earlier in the same atomic commit), so $(\mathcal{E},
    \text{inputs})$ is acyclic and every committed prefix is a valid, closed
    DAG. For a `Summarize` entry $e'$ over head $h$ with anchor $a$:
    $$\text{parents}(e') = [h], \quad \text{state}(e') = \text{state}(h), \quad a \in \text{context}(h) \cup \{\bot\}, \quad \text{ctx}(e') = a, \quad \text{ancestors}(h) \subset \text{ancestors}(e')$$
    For a `Join` entry $e'$ over receiver head $p_0$ and joined tips
    $p_1, \dots, p_k$ ($k \ge 1$):
    $$\text{parents}(e') = [p_0, p_1, \dots, p_k], \quad \text{ctx}(e') = p_0, \quad \bigcup_{i=0}^{k} (\{p_i\} \cup \text{ancestors}(p_i)) \subseteq \text{ancestors}(e')$$
    Thus `context(e')` stays bounded while `history(e')` and `ancestors(e')`
    retain complete causal provenance. (When a local sub-DAG is replicated in
    two-tier mode without inlining every local micro-step header into the shared
    `Store`, its `local_lineage` field binds the exact compressed sub-DAG by
    SHA-256 digest and tip `EntryId`; see §4.3 and §6 Tension 3.)

4.  **Law 4 — No Proof, No Promotion.**
    Advancing a guarded `Label` $L$ from $(e_{\text{old}}, v)$ to
    $(e_{\text{new}}, v + 1)$ at server time $t_{\text{now}}$ is permitted if
    and only if a single atomic CAS at version $v$ (fenced by
    `lease:wc_label:<repo>:<name>`) holds and:
    $$\text{conflicts}(\text{state}(e_{\text{new}})) = 0 \;\land\; \text{ProofsOK}(L.\text{predicate}, \text{state}(e_{\text{new}}), \mathcal{T}, t_{\text{now}}) \;\land\; \text{ReviewsOK}(L.\text{predicate}, e_{\text{new}}, \mathcal{T}) \;\land\; \text{FFOK}(L, e_{\text{old}}, e_{\text{new}})$$
    Every required proof matches the exact triple
    $(\text{state}(e_{\text{new}}), \text{suite\_hash}, \text{env\_hash})$, is
    authored by an allowed attestor, has `verdict == Pass`, is unrevoked,
    satisfies `checks_skipped == 0 || allow_skipped_checks`,
    $t_{\text{now}} - \text{verified\_at\_ms} \le \text{max\_age\_ms}$, and
    $t_{\text{now}} < \text{expires\_at\_ms}$. Passing proofs on
    parents $p_0, p_1$ NEVER satisfy a `Join` state $s$ unless $s =
    \text{state}(p_i)$.

5.  **Law 5 — Ephemeral Control Stays Off the Permanent Log.**
    Heartbeats, `Strand` cursor moves, advisory scope claims, queue transitions,
    and derived read-index updates NEVER insert or mutate records in
    $\mathcal{S}$, $\mathcal{E}$, or $\mathcal{T}$. They reside strictly in
    `silent: true` `Table` rows, in-place-updated `Lease` records, and the
    ephemeral `/api/v1/traces` ring buffer. For every derived index table $I$,
    there exists a pure deterministic function $\text{rebuild}_I$ such that
    $I \equiv \text{rebuild}_I(\mathcal{S}, \mathcal{E}, \mathcal{T}, \mathcal{B}_{\text{fp}})$
    (ignoring `updated_at_ms`), where $\mathcal{B}_{\text{fp}}$ denotes Plane 1a
    `ArtifactPermanent` `footprint_blob_ref` objects referenced when
    `touched_count > 64`.

<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Numbered Invariant Matrix (`INV-WC-01`–`INV-WC-22`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Law / Scope | Invariant Statement | Enforcement Layer | Test Oracle |
|---|---|---|---|---|
| `INV-WC-01` | `GOAL-1` / Option B | `core/`, `packages/store/`, `packages/store_http/`, and `imp state` contain zero Work Calculus crate imports, `wc.*` constants, `--dialect` flags, domain HTTP routes, or server-side projections. | Build graph + `tools/verify/doctor.sh` | `T-WC-20` |
| `INV-WC-02` | Law 1 | `StateId` is a deterministic SHA-256 of canonical `(tree_mode, tree)` (excluding author, time, `repo_id`, and `trace_blob_ref`). `EntryId` is a canonical lowercase RFC 9562 UUIDv7; two retries with identical inputs produce distinct `EntryId`s and identical `StateId`s. | `packages/work` `model` + `policy:graph_schema` `id_regex` | `T-WC-08`, `T-WC-18` |
| `INV-WC-03` | Law 1 | Every `wc.entry` references an existing `wc.state` whose manifest and file blobs are durably written before the `wc.entry` commit. Boundary ops (`step`, `revert`, `summarize`, `join`) auto-snapshot dirty workspace bytes before committing; no dirty byte is silently dropped. | `packages/work` engine + `EdgePolicyRule::require_dst_exists` `[HEAD]` | `T-WC-01`, `T-WC-11` |
| `INV-WC-04` | Law 3 | Every `inputs(e)` target exists prior to the commit or at a strictly earlier `PutNode` index in the same atomic commit. The DAG is acyclic at unbounded depth (including depth `> 64`), and every committed prefix is closed. | `GAP-02` (`require_src_new`, `require_dst_prior_or_earlier`) + client check | `T-WC-01`, `T-WC-10` |
| `INV-WC-05` | Law 2 | `wc.state`, `wc.entry`, and `wc.tag` nodes and their causal/tag edges reject `PutNode` overwrite, `PatchNode`, `AddTags`, `RemoveTags`, `DeleteNode`, and `DeleteEdge` for all callers (preventing tombstone reset of `NodeVersion` to `0`). | `GAP-01` (`create_only`, `forbid_delete`, `immutable_tags`); v0 partial via `immutable_fields_for_non_human` `[HEAD]` | `T-WC-09` |
| `INV-WC-06` | Law 2 | `Revert` requires `reverts_to ∈ parent_ancestors(head)`, sets `parents = [head]`, `context_parent = Some(head)`, `state_id = state(reverts_to)`, records all `OneWay` `effects` in `span(reverts_to, head)` inside `unreversed_effects` (spilling to Plane 1a `ArtifactPermanent` `unreversed_effects_blob_ref` when `> 32`), and leaves failed entries and `Tag`s queryable. | `packages/work` engine + `GAP-01`/`GAP-02` | `T-WC-11` |
| `INV-WC-07` | Law 3 | `Summarize` satisfies `state_id == state(parents[0])` and `anchor ∈ context(parents[0]) ∪ {None}`, sets `context_parent = anchor`, and emits `wc.constructed_from` whenever `constructed_from` is `Some`. | `packages/work` engine + `GAP-03` (`field_eq_self` on `state_id`) | `T-WC-12`, `T-WC-14` |
| `INV-WC-08` | Law 3 / `P7` | `join` is deterministic, total (never fails on overlapping edits), and makes zero LLM, network, or verifier calls. Every `TreeMerge` satisfies `adds.len() == removes.len() + 1`, `adds.len() >= 1`, and `conflict_count == 0` iff `adds.len() == 1 && removes.is_empty()`. | `packages/work` `algebra` + `policy:graph_schema` | `T-WC-02`, `T-WC-13` |
| `INV-WC-09` | Law 2 / Law 3 | State-bound `Tag`s link only to `wc.state` (`wc.tags_state`); entry-bound `Tag`s link only to `wc.entry` (`wc.tags_entry`, plus `wc.reviews_entry` for `ReviewVerdict`). No `Entry` edge targets `wc.tag`, so late-arriving tags never alter `Entry` causality. Revocation/supersession appends a new `wc.tag` with `wc.supersedes_tag`. | `EdgeSchema` `from_kinds`/`to_kinds` `[HEAD]` + `GAP-01` | `T-WC-08`, `T-WC-09` |
| `INV-WC-10` | Law 4 | A `ProofReceipt` authorizes promotion only when `(state_id, suite_hash, env_hash)` matches exactly, `verdict == Pass`, `checks_skipped == 0` (or `allow_skipped_checks == true`), pre-run and post-run workspace `StateId`s match, `verified_at_ms <= server_now_ms + max_clock_skew_ms`, `server_now_ms - verified_at_ms <= max_age_ms`, `server_now_ms < expires_at_ms`, and no `ProofRevocation` supersedes it (checked atomically via `Precondition::NoIncomingEdge`). Raw environment variable values are never serialized. | `packages/work` engine + `GAP-03` | `T-WC-08` |
| `INV-WC-11` | Law 4 | `Tag` attestor identity equals server-stamped `Node.owner`. Only configured attestor principals may emit promotion-eligible `ProofReceipt`s; only a tag's owner or `Admin`+ may emit `wc.supersedes_tag` onto it. `ReviewVerdict::Approved` forbids self-approval and shared-controller approval (bidirectional), binds `bound_state_id`, and is invalidated whenever a `Step(Resolve)` adds edits after a `Join`. Under `MechanicalJoinOfApproved`, every externally submitted candidate requires `DirectOnHead` approval and only a `Join` authored by `allowed_promoters` (constructed/recomputed by `converge`) inherits constituent approvals. | `ProtectedWrites` `[HEAD]` + `EdgePolicyRule` `[HEAD]` + `GAP-03` | `T-WC-09`, `T-WC-13` |
| `INV-WC-12` | Law 4 | Advancing a guarded `wc.label` requires `conflict_count == 0`, all `LabelPredicate` proof/review/protected-path clauses, fast-forward ancestry (`prev_entry_id ∈ parent_ancestors(head_entry_id)`, unless `non_ff_override_role` is held), atomic `Precondition::NodeVersion`, and a policy-mandated active `lease:wc_label:<repo>:<name>` fence. Non-`Admin` callers cannot modify `wc.label.predicate` or add/remove `wc_guarded`. | `NodePolicyRule::{role_gated_fields, role_gated_tags}` `[HEAD]` + `GAP-03` + `GAP-04` | `T-WC-03`, `T-WC-09`, `T-WC-19` |
| `INV-WC-13` | Law 4 / `P4` | When a combined `converge` batch fails check $c$, `converge` probes `base.state` on $c$ before peeling any candidate. If `base.state` fails $c$, it halts with `BaselineRed` and peels zero candidates. Otherwise it isolates single culprits and pairwise/multi-way interactions and runs the full required suite on the winning `StateId` before advancing `Label`. | `packages/work` `converge` state machine | `T-WC-03`, `T-WC-04` |
| `INV-WC-14` | Law 5 | `Strand` cursor moves, heartbeats, advisory claims, queue updates, and derived index writes create zero `wc.entry`/`wc.state`/`wc.tag` nodes and emit zero `StoreEvent`s (`silent: true`). Sub-second live progress uses `/api/v1/traces` (isolated from `events.seq`). | `TablePolicyRule::require_silent` `[HEAD]` + `GAP-04` (`TableDelete` & silent lease renew) | `T-WC-15` |
| `INV-WC-15` | Law 5 | Dropping and rebuilding `wc_touch_index`, `wc_attempt_index`, `wc_proof_index`, and `wc_external_refs` from Plane 2 (plus Plane 1a `ArtifactPermanent` `footprint_blob_ref` when `touched_count > 64`) produces the exact same logical row sets (excluding `updated_at_ms`). | `packages/work` indexer | `T-WC-15` |
| `INV-WC-16` | Law 5 / `P3` | Any `fork`, `step`, `revert`, `summarize`, `join`, or crash on `Strand A` leaves `Strand B`'s `wc_strands` row, workspace directory, `context()`, and `history()` unchanged. Mutating `Strand A` requires a policy-mandated active `lease:wc_strand:<A>` held by `caller`. | `wc_strands` per-strand PK + `Precondition::TableVersion` + `GAP-04` (`require_lease_prefix`) | `T-WC-06` |
| `INV-WC-17` | Law 5 / `P3` | Every `lease:wc_*:<key>` clamps TTL to `[5_000, 300_000]` ms on the server clock, increments `fencing_token` strictly on acquire/steal, releases in place (`expires_at_ms = 0`, `holder_boot_id = ""`), and rejects peer `DeleteNode`. Stale and expired-but-unstolen holders fail fenced commits. Multi-scope claims acquire in ascending `scope_hash` order and release all on partial failure. | `LeaseNormalizer`/`LeaseValidator` `[HEAD]` + `GAP-04` + client sort | `T-WC-07`, `T-WC-19` |
| `INV-WC-18` | `GOAL-3` / Security | `trace_blob_ref` is excluded from `StateId` and stored as a non-edge JSON handle. Expiring or redacting a trace blob never invalidates `StateId`, `wc.entry`, `history()`, `context()` summaries, or `ProofReceipt`s. `TraceRestricted` blobs use scope-partitioned keys (zero cross-ACL deduplication), reject `304 Not Modified` after expiry, return uniform opaque denial to unauthorized callers, and cannot be promoted directly to `TracePinned`. | `packages/work` + `GAP-05` | `T-WC-05` |
| `INV-WC-19` | `NG7` / Safety | Every `DoorClass::OneWay` external effect executes under 2-phase `op_dedupe` (`reserve_op` -> `renew_op` -> `complete_op` / `fail_op_unknown`). On crash or lease expiry (`OpStatusKind::Unknown`), recovery MUST NOT auto-replay the effect; `revert` never removes or reverses `ExternalEffectRef` records. Overflow `effects` spill strictly to Plane 1a `ArtifactPermanent` blobs (never expiring Plane 1b traces) and are lifted onto two-tier shared milestones. | `StoreBackend` `op_dedupe` `[HEAD]` + `packages/work` | `T-WC-01`, `T-WC-11`, `T-WC-14`, `T-WC-17` |
| `INV-WC-20` | Law 3 / `GOAL-3` | Publishing a local `Entry` to the shared `Store` uploads all referenced `StateId` blobs/manifests and ensures every `inputs(e)` target exists in the shared `Store`, or fails with `MissingAncestor`. When `local_lineage` is attached, its `segment_sha256` matches the compressed local sub-DAG bytes; if that blob later expires, hydration returns `LineageExpired` without breaking shared `history()`. | `packages/work` replicator + `EdgePolicyRule::require_dst_exists` `[HEAD]` | `T-WC-14` |
| `INV-WC-21` | `P7` / Safety | Retrying any mutating operation with the same `client_op_id` and identical payload returns the original outcome (`deduped: true`); a differing payload returns `CommitError::IdempotencyConflict`. `import` deduplicates on `(repo_id, adapter, external_rev)` under `Precondition::TableVersion { expected: 0 }`; `export` holds `lease:wc_export:<key>` and `op_dedupe` to prevent duplicate external submissions. | `Store` `client_op_id` / `op_dedupe` `[HEAD]` + `wc_external_refs` | `T-WC-17` |
| `INV-WC-22` | `P1` / `P2` | Every `StoreRead::Edges` specifies a non-empty `src` or `dst`; `StoreRead::Snapshot` contains `<= 64` reads (`MAX_SNAPSHOT_READS`); `query_prior_attempts` enforces `limit <= 100`, `max_tokens_budget`, deterministic ordering, `ReadAuthorizer` hydration, and returns zero raw transcript bytes. | `StoreRead::validate_bounded_edges` `[HEAD]` + `packages/work` | `T-WC-02`, `T-WC-16` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Mapping the Four Physical Planes onto `Store`'s Six Primitives

### 3.1 Plane-to-Primitive Matrix

The Work Calculus presents one logical model while separating storage and
execution across four physical planes with distinct mutability, retention,
latency, and consistency properties. Planes 1–3 map directly onto `Store`'s six
primitives; Plane 4 executes strictly outside `imp state`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Plane | Responsibility | `Store` Primitive(s) | Concrete Records / Wire Surface | Mutability & Retention | Consistency |
|---|---|---|---|---|---|
| **Plane 1a — Artifact Object Store** | Deduplicated POSIX file bytes, Merkle directory objects (`DirObject`), and `ArtifactState` / conflict / footprint manifests. | `Blob` (+ `blob_ref` `Node` for inline; external Capability Server for `> 16 MiB`) | `StoreBackend::file_action` (`StoreFileAction::{Write, Read, Delete, Exists}`), `POST /api/v1/blobs`, `GET/HEAD/PUT /api/v1/blobs/{sha256}`, local host object cache. | Immutable bytes. `ArtifactPermanent` (retained while reachable) or `ArtifactEphemeral` (default 7-day TTL). | Content-addressed; write-before-reference. |
| **Plane 1b — Cold Trace & Segment Store** | Raw `TapeRecord` transcripts, tool outputs, full verifier logs, and compressed `local_lineage` entry segments. | `Blob` (partitioned `blob_ref` or external Capability Server) | Same `Blob` surface with `BlobLocator::{StoreInline, ExternalObject, LocalOnly}` and `BlobRefAclRule`; independent `acl_scope` and `expires_at_ms`. | Immutable until TTL expiry or explicit redaction delete. `TraceStandard` (30 d), `TraceRestricted` (14 d hard cap), `TracePinned` (scrubbed). | Content-addressed within ACL partition; read-time ACL + TTL check. |
| **Plane 2 — Causal Entry & Tag DAG** | Compact immutable headers for `ArtifactState`, `Entry`, and post-hoc `Tag`, plus typed causal and annotation links. | `Node` + `Edge` | Nodes: `wc.state`, `wc.entry`, `wc.tag` (each body `<= 16 KiB`, `MAX_NODE_PUT_INLINE_BODY_BYTES`). Edges: `wc.parent`, `wc.context_parent`, `wc.reverts_to`, `wc.constructed_from`, `wc.has_state`, `wc.tags_state`, `wc.tags_entry`, `wc.reviews_entry`, `wc.supersedes_tag`. | Strictly append-only, write-once, non-deletable (Law 2). | Atomic per-commit prefix-closed DAG; monotonic (no global lock across independent `Strand`s). |
| **Plane 3 — Control Plane & Read Indexes** | Guarded `Label` refs, coordination policy, per-actor `Strand` cursors, scope claims, convergence queue, rebuildable CQRS indexes, fenced locks, wakeups, and 2-phase idempotency. | `Table` + `Lease` + `Event` (+ low-churn `Node` for `wc.label`, `wc.coord_policy`) | Tables (`silent: true`, `table_revs`): `wc_strands`, `wc_claims`, `wc_converge_queue`, `wc_touch_index`, `wc_attempt_index`, `wc_proof_index`, `wc_external_refs`. Leases: `lease:wc_{scope,label,strand,export}:<key>`. Nodes: `wc.label`, `wc.coord_policy` (+ `wc.label_head` edge). Events: `CommitOp::EmitEvent` + `GET /api/v1/events` SSE. Ephemeral progress: `/api/v1/traces`. Dedupe: `op_dedupe`. | Mutable, in-place CAS. Derived indexes disposable/rebuildable. Leases expire in place (never deleted). Events prunable via `prune_events_through`. | Linearizable CAS per `Node`/`Table` row and per `Lease` via `Store` transaction and server clock. |
| **Plane 4 — Materializer, Merge/Verify Engine & Edge Sync** | Mounts `StateId` as a POSIX directory, snapshots dirty files, runs merge-tree drift checks and 3-way/AST merge, runs `converge` batch-and-bisect, and executes `export`/`import`. | **None inside `imp state`** (client of `/api/v1/*` or `core::rpc`) | `packages/work` `[planned]` running inside `imp agent` or CLI, invoking `Materializer`, `MergeDriver`, `Verifier`, and `EdgeAdapter` traits. | Local ephemeral working directories and warm build caches; TTL-reclaimed on `Strand` retirement. | Stateless with respect to authority; all durable transitions commit through Planes 1–3. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Why `wc.label` and `wc.coord_policy` are `Node`s rather than `Table` rows:**
Both change at low frequency (promotions and policy edits, not heartbeats).
Storing them as `Node`s lets `DeclarativePolicyEngine` enforce
`policy:graph_schema`, `policy:node_rules` (`role_gated_fields` protecting
`predicate`), `policy:rbac` (`node_id_prefix_rules`), `policy:state_machine`,
and `node.put` SSE wakeups directly without duplicating node-policy semantics
onto `Table`s.

**Why `wc.entry`, `wc.state`, and `wc.tag` bodies stay `<= 16 KiB`:**
`packages/store/src/backend.rs` defines `MAX_NODE_PUT_INLINE_BODY_BYTES = 16 *
1024`. Keeping every Plane 2 node body at or below 16 KiB ensures `node.put`
`StoreEvent` payloads inline the full body (never setting `body_omitted: true`),
so SSE subscribers update local caches and indexes with zero follow-up
`StoreRead::Node` round trips. Oversized summaries, footprints, conflict lists,
and full `CheckRunRecord` logs spill to Plane 1 `Blob`s.

### 3.2 Structural Proofs of Physical Separation

#### Proof A: Ephemeral Churn Never Amplifies Plane 2

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Workload Event (Count) | Plane 2 `Node`/`Edge` Writes (Shared `Store`) | Plane 3 `Table` Writes (Shared `Store`) | Shared `events.seq` Increments (`[HEAD]`) | Shared `events.seq` Increments (with `GAP-04`) |
|---|---|---|---|---|
| 1,000 local file `write(2)` calls inside 1 turn | `0` | `0` | `0` | `0` |
| 200 local `step` calls (`PublishTier::Local`) | `0` (written to local sidecar only) | `<= 200` (coalesced `wc_strands` / `wc_claims` heartbeat, `silent: true`) | `0` | `0` |
| 100 `Strand` cursor / advisory claim / index updates | `0` | `100` (`silent: true`, bumps `table_rev:<table>` in `O(1)`) | `0` (note: client sets `silent: true` on `TableDelete`) | `0` (server-enforced on `TableDelete` too) |
| 1,000 live progress / heartbeat frames | `0` | `0` (sent to `/api/v1/traces`) | `0` | `0` |
| 100 `Lease` renewals (`PatchNode` at `TTL / 3`) | `0` (`lease:*` is outside `wc.entry`/`wc.state`/`wc.tag`) | `0` (1 in-place `lease:*` node update each) | `100` (`node.put`; prunable via `prune_events_through`) | `0` (silent renew) |
| 1 milestone `summarize` (`PublishTier::Shared`) | `<= 2` nodes (`wc.state` if new + `wc.entry`) + `2..4` edges | `1` `wc_strands` + `touched_count` `wc_touch_index` (`silent: true`) | `1` per emitted node/edge op | Same |
| 1 `Label` promotion (`converge`) | `0..2` nodes (`Join` + `wc.state` if batched) + `1` `ProofReceipt` `wc.tag` | `1` `wc_proof_index` + `k` `wc_converge_queue` (`silent: true`) | `wc.label` `node.put` + `wc.label_head` + `wc.label.advanced` | Same |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Because `TablePut`/`TablePatch`/`TableDelete` with `silent: true` never append
to `events` or `nodes`, and `PostgresBackend` bumps `store_meta.head_seq` only
on event-emitting commits, high-frequency cursor and index writes neither bloat
the immutable DAG nor serialize on `head_seq`. At `[HEAD]`, the single remaining
event-log write from ephemeral control is `CommitOp::PatchNode` on `lease:*`
renewals, which emits `node.put` (bounded to at most `1` event per active lease
per `TTL / 3`, i.e., `<= 3/min` at `DEFAULT_LEASE_TTL_MS = 60_000`, and
reclaimed by `StoreBackend::prune_events_through`); `GAP-04` eliminates even
that write.

#### Proof B: Trace-Blob Expiry and Taint Isolation Never Break Code History

1.  **Hash independence:** `StateId` hashes only `(tree_mode, tree)` (§4.2).
    `TreeId` hashes only POSIX entry names, kinds, executable bits, symlink
    targets, sizes, and file-content SHA-256 digests. Neither includes
    `trace_blob_ref`, `local_lineage`, `EntryId`, `summary`, or any `Tag`.
    Deleting a Plane 1b blob changes zero `StateId` or `TreeId` values.
2.  **Graph-integrity independence:** `wc.entry` stores `trace_blob_ref` and
    `local_lineage` as JSON handle fields, NOT as `Store` `Edge`s to
    `blob_ref`. Therefore, deleting or expiring a `blob_ref` node and its
    underlying bytes via `StoreFileAction::Delete` never violates
    `EdgePolicyRule::require_dst_exists` or `GraphSchemaRegistry` endpoint
    checks, and never leaves a broken causal edge in `history(e)`,
    `context(e)`, or `ancestors(e)`.
3.  **Partition independence:** Suppose a `TraceRestricted` blob and a public
    `ArtifactPermanent` file happen to contain identical bytes (for example, a
    trace that copied a source file verbatim). Under a single global
    `blob:<sha256>` key, expiring the restricted blob would delete the public
    file's bytes, or uploading the restricted blob first would block a public
    uploader with `403`. Under `GAP-05`, Plane 1a and Plane 1b use disjoint
    partition prefixes so even identical `repo_scope` and `acl_scope` values
    never collide: Plane 1a uses `pub` (or `a_<sha256(repo_scope)>`), Plane 1b
    `TraceStandard`/`TracePinned` uses `t_pub` or `t_<sha256(acl_scope)>`, and
    Plane 1b `TraceRestricted` uses `tr_<sha256(acl_scope)>` (with
    `blobs/<partition>/<sha256>`, which already satisfies
    `validate_store_relative_path`'s `2..=16` component, `<= 512`-byte,
    no-colon rule in `packages/store/src/backend.rs`). Deleting a trace
    partition's object never touches a `pub` or `a_*` artifact object.
4.  **Summary hygiene:** `Entry.summary` and `Footprint` MUST be scrubbed before
    writing when a step reads restricted data; if a summary itself is
    restricted, the `wc.entry` MUST carry the matching `scope_id` ACL and
    `visibility` marker so `ReadAuthorizer` hides it from unauthorized readers.

#### Proof C: Proof Receipts Cannot Authorize Stale or Drifted States

A `ProofReceipt` `Tag` binds `(state_id, suite_hash, env_hash)` plus
`verified_at_ms`, `expires_at_ms`, and server-stamped `Node.owner`. Before
running a suite, the verifier snapshots `s_before`; after the suite exits, it
re-snapshots `s_after` and discards the run if `s_before != s_after` (preventing
mid-run workspace mutation from tainting a receipt, matching
`packages/flywheel/src/proof_receipt.rs`). Any 1-bit change to a file's bytes,
path, executable bit, symlink target, or untracked-file set changes `state_id`;
any change to check commands, arguments, or ordering changes `suite_hash`; any
change to toolchain fingerprint or tracked environment variable (distinguishing
unset from `""`, matching `DEFAULT_TOOL_ENV_KEYS` and `ToolEnvSpec`) changes
`env_hash`. Because `Label` promotion checks exact equality on all three digests
plus `server_now_ms < expires_at_ms`,
`server_now_ms - verified_at_ms <= max_age_ms`,
`verified_at_ms <= server_now_ms + max_clock_skew_ms`,
`checks_skipped == 0 || allow_skipped_checks`, absence of a superseding
`ProofRevocation` (checked atomically inside `commit_with_meta` via
`Precondition::NoIncomingEdge` under `GAP-03`), and
`Node.owner ∈ allowed_attestors`, a stale, drifted, forged, or revoked proof
cannot satisfy Law 4.

### 3.3 What Works Today at `[HEAD]` with Zero `Store` Changes

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Capability | Verified `[HEAD]` Symbol / Surface | File |
|---|---|---|
| Typed `Node` and `Edge` kinds (`wc.*`) | `NodeKind`, `EdgeKind`, `GRAPH_KIND_PATTERN` (`^[a-z]([a-z0-9_.:-]*[a-z0-9_.])?$`), `MAX_GRAPH_KIND_LEN = 64`, `TypedNode`, `TypedEdge`, `GraphSchemaRegistry` | `packages/store/src/orm.rs` |
| Node IDs & Store index tags | `validate_id` (`1..=256` bytes, no `://`, no whitespace), `normalize_tag`, `MAX_TAG_LEN = 128` | `packages/store/src/backend.rs` |
| Atomic multi-primitive CAS commits | `StoreBackend::commit_with_meta`, `CommitOp` (11 variants), `Precondition::{NodeVersion, EdgeExists, TableVersion}`, `CommitError` | `packages/store/src/backend.rs` |
| Bounded reads & repeatable-read batches | `StoreRead` (13 variants), `StoreRead::validate_bounded_edges`, `MAX_SNAPSHOT_READS = 64`, `query_tagged_page`, `query_incoming_tree`, `query_events_page` | `packages/store/src/backend.rs` |
| Silent high-churn tables & `O(1)` revisions | `TableSpec`, `ColType::{Text, Int, Real, Bool, Blob, Json}`, `FilterOp` (prefix scan via `Gte` + `Lt`), `CommitOp::{TablePut, TablePatch, TableDelete}` with `silent: true`, `StoreBackend::table_revs` | `packages/store/src/{orm,backend}.rs` |
| Data-driven declarative `policy:*` engine | `DeclarativePolicyEngine`, `CompiledPolicyBundle`, `ALL_POLICY_NODE_IDS` (8 docs: `policy:protected_writes`, `policy:rbac`, `policy:graph_schema`, `policy:table_rules`, `policy:tag_rules`, `policy:node_rules`, `policy:edge_rules`, `policy:state_machine`) | `packages/store/src/policy/{model,engine,engine_rules}.rs` |
| Server-clock fenced TTL leases | `LeaseGraphNode`, `LeaseNormalizer`, `LeaseValidator`, `MIN_LEASE_TTL_MS = 5_000`, `MAX_LEASE_TTL_MS = 300_000`, `DEFAULT_LEASE_TTL_MS = 60_000`, `parse_lease_node_id`, `verify_lease_fence`, `POST /api/v1/leases/{acquire,renew,release}` | `packages/store/src/policy/lease.rs`, `packages/store/src/backend.rs`, `packages/store_http/src/leases_blobs.rs` |
| 2-phase leased external-effect idempotency | `reserve_op`, `renew_op`, `complete_op`, `fail_op_unknown`, `op_status`, `OP_DEDUPE_LEASE_TTL_MS = 60_000`, `OP_DEDUPE_TTL_MS` (7 d), `POST /api/v1/ops/{reserve,renew,complete,fail-unknown}`, `GET /api/v1/ops/{client_op_id}` | `packages/store/src/backend.rs`, `packages/store_http/src/server.rs` |
| Small content-addressed blobs (`<= 16 MiB`) | `StoreBackend::file_action`, `StoreFileAction::{Write, Read, Delete, Exists}`, `MAX_STORE_FILE_ACTION_BYTES` (16 MiB), `validate_store_relative_path`, `POST /api/v1/blobs`, `GET/HEAD/PUT /api/v1/blobs/{sha256}`, `BlobRefAclRule` | `packages/store/src/backend.rs`, `packages/store_http/src/leases_blobs.rs`, `packages/store/src/policy/model.rs` |
| Ephemeral progress ring & event pruning | `POST/GET /api/v1/traces`, `GET /api/v1/traces/stream` (isolated from `events.seq`), `StoreBackend::prune_events_through` | `packages/store_http/src/traces.rs`, `packages/store/src/backend.rs` |
| Protecting `wc.label.predicate` & self-approval | `NodePolicyRule::{role_gated_fields, role_gated_tags, immutable_fields_for_non_human, unique_active_lock}`, `EdgePolicyRule::{require_src_exists, require_dst_exists, forbid_self_target_owner, check_controller_conflict}`, `RbacNodeRule::{min_write_role, allowed_elevation}` | `packages/store/src/policy/model.rs` |
| Multi-backend conformance suite | `run_conformance`, `run_conformance_with_clock`, `BackendCapabilities`, `packages/store/verifiers/contract_matrix.toml` | `packages/store/src/conformance.rs` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.4 Generic `Store` Primitive Gaps (`GAP-01`–`GAP-06`) `[planned]`

Every gap below is a small, strictly **domain-free**, backward-compatible
(default-off) addition to `packages/store/` or `packages/store_http/`. None
mentions Work Calculus concepts. Each includes the exact `[HEAD]` limitation and
the zero-change interim workaround used before the gap lands.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Gap ID | Priority | Exact `[HEAD]` Limitation | Proposed Generic Enhancement `[planned]` | Zero-Change Interim Workaround (v0 / Shadow) |
|---|---|---|---|---|
| `GAP-01` | `[P0]` | `NodePolicyRule::immutable_fields_for_non_human` allows human edits, ignores `AddTags`/`RemoveTags`, and `validate_node_rules` skips `DeleteNode` (when staged node is `None`). `validate_edge_rules` inspects only `added_edges`, ignoring `DeleteEdge`. Deleting a node resets `Precondition::NodeVersion` to `0`, permitting ID reuse. `RbacTableRule::append_only` rejects `Patch`/`Delete` but not `Put` overwriting an existing primary key. | Add `create_only: bool`, `forbid_delete: bool`, and `immutable_tags: bool` (all default `false`) to `NodePolicyRule`; add `forbid_delete: bool` to `EdgePolicyRule`; add `reject_overwrite: bool` (or require `expected: 0`) on `RbacTableRule::append_only`. Enforced for all non-`store` callers (including humans) and `DeleteNode` checked against `prior_nodes`. | Client sends `Precondition::NodeVersion { expected: 0 }` on create and sets `immutable_fields_for_non_human` on all fields. Blocks accidental agent edits, NOT owner `DeleteNode`, `DeleteEdge`, or human edits. |
| `GAP-02` | `[P0]` | `AcyclicEdgeRule` defaults to `max_depth = 64`, `max_visited = 2048`, and `check_edge_acyclic` performs a breadth-first search (BFS) that fails closed once a chain reaches depth 64. Raising the cap still costs $O(\text{DAG})$ reads per commit. | Add `require_src_new: bool` and `require_dst_prior_or_earlier: bool` (default `false`) to `EdgePolicyRule`. Reject `PutEdge` unless `src` is absent from `prior_nodes` (created in this commit) and `dst` is either active in `prior_nodes` or created at a strictly earlier `PutNode` index in the same commit. | Omit `AcyclicEdgeRule` on `wc.parent` in shadow mode; validate `require_src_exists` + `require_dst_exists` server-side and check creation order client-side. |
| `GAP-03` | `[P0]` | (a) `RbacNodeRule` gates writes by `PolicyRole` or `allowed_elevation`, not a named principal allowlist, so distinguishing `agent:verifier` or `agent:promoter` from `agent:worker-*` requires `Admin` or an elevation row; `PolicyRole` also does not derive `JsonSchema` at `[HEAD]`. (b) `RequireLinkedNodeOrFieldRule::linked_match_field` checks only `json_field_non_empty`, not cross-node field equality, literal equality, owner allowlist, cardinality, or server-clock expiry. (c) Raw `PutNode` commits can omit optional Store index tags or companion edges, and `EdgePolicyRule` cannot restrict who may target another actor's node with a superseding edge. (d) `check_controller_conflict` checks `caller.controller == dst.owner` (one direction) and omits `dst.controller == caller` and `caller.controller == dst.controller`. (e) **TOCTOU** (time-of-check to time-of-use race): `DeclarativePolicyEngine` validates before `commit_with_meta` (`packages/store/src/hooks.rs`), and `PutEdge` does not bump `dst`'s `NodeVersion` while `Precondition::EdgeExists` requires an exact `(src, dst, kind)`, so a concurrent revocation edge could slip past `NodeVersion` alone. | (a) Add `allowed_write_principals: Option<BTreeSet<String>>` to `RbacNodeRule`, `field_equals_caller: Vec<String>` to `NodePolicyRule`, and `#[derive(JsonSchema)]` to `PolicyRole`. (b) Add `body_field_bindings` on `NodePolicyRule` (when an RFC 6901 JSON Pointer equals a value, require matching Store index tag(s) and/or a same-commit outgoing edge `(kind, dst_id_prefix + dst_ptr)`), and add `require_caller_owns_dst_or_role: Option<PolicyRole>` on `EdgePolicyRule` (allowing only `dst.owner` or `role >= min_role` to attach an edge such as `wc.supersedes_tag`). (c) Add `RequireReferencedNodeRule` on `NodePolicyRule` (RFC 6901 JSON Pointers, bounded total `<= 64` referenced nodes per commit matching `MAX_SNAPSHOT_READS`): `id_prefix: Option<String>`, `distinct: bool`, `min_count` / `min_count_from_self_ptr`, `cover_self_array` (every item in a self array is matched by at least one distinct witness node), `required_kind`, `required_tags`, `require_outgoing_edge_kind`, `field_eq_self`, `field_eq_const`, `owner_in` / `owner_in_self_ptr`, `owner_ne_ptr` (with bidirectional controller check), `not_expired_ms_ptr` (`> server_now_ms`), `max_age_ms_ptr`, `max_future_skew_ms_ptr`, and `forbid_incoming_edge_kind`. (d) Add generic `Precondition::NoIncomingEdge { dst: Handle, kind: String }` (evaluated atomically inside `commit_with_meta`, propagated via `contract_matrix.toml`, auto-recorded alongside `Precondition::NodeVersion` whenever `forbid_incoming_edge_kind` is checked). (e) Make `check_controller_conflict` bidirectional. | Gate `wc_label:*` and attested `wc_tag:*` writes via `RbacNodeRule` (`min_write_role: Admin` or `allowed_elevation`) to the trusted promoter/verifier; promoter evaluates `LabelPredicate` client-side before CAS commit. |
| `GAP-04` | `[P1]` | (a) `Precondition` has only `NodeVersion`, `EdgeExists`, and `TableVersion`. `NodeVersion` on a lease misses an *expired-but-unstolen* lease and spuriously fails when the *same* holder renews mid-operation; moreover, a caller-supplied precondition alone can be omitted on a raw `/api/v1/commit`. (b) `CommitOp::PatchNode` unconditionally emits `node.put` on lease renewal. (c) `normalize_table_ops` applies `TablePolicyRule::require_silent` to `TablePut` and `TablePatch`, omitting `TableDelete`. (d) `TablePolicyRule::monotonic_max_cols` clamps rather than rejects stale integers. | (a) Add `Precondition::LeaseHeld { id, holder_principal, fencing_token }` reusing `verify_lease_fence` plus `holder_principal` equality across all `StoreBackend`s (propagated via `contract_matrix.toml`), **plus** declarative `require_lease_prefix` (`{ lease_prefix, strip_id_prefix?, token_field }`) on `TablePolicyRule` and `NodePolicyRule` rejecting any write that omits `Precondition::LeaseHeld` for `holder_principal == caller` matching `token_field` (or, on initial creation, a same-commit `PutNode` lease acquire validated by `LeaseValidator`). (b) Add optional `silent_renew: bool` on `LeaseRenewRequest` / `silent: bool` on `PatchNode` (permitted only when policy allows, e.g., `lease:*` renew). (c) Apply `require_silent` to `TableDelete`. (d) Add `reject_stale_monotonic_cols: Vec<String>` (rejects `< cur` instead of clamping). | Include a same-commit `PatchNode` lease renew (`fencing_token` + `holder_boot_id`) alongside `Precondition::NodeVersion`: `LeaseValidator` `[HEAD]` rejects `now_ms >= prev.expires_at_ms` and holder/token mismatch (protects honest clients; raw-commit omission is closed by `require_lease_prefix`). Pass `silent: true` explicitly on `TableDelete`; prune lease `node.put` events via `prune_events_through`. |
| `GAP-05` | `[P0]` | (a) `MAX_STORE_FILE_ACTION_BYTES` is 16 MiB (base64-encoded over `core::rpc`). (b) `store_http` has no `DELETE /api/v1/blobs/*`, no `expires_at_ms` check or TTL sweeper, and no `service_id`/`object_key` signed-URL redirect (already `[planned]` in `service-topology.md` §2.4). (c) `handle_blob_post`/`handle_blob_put` create `blob:<sha256>` with no `visibility`/scope tags at creation time (brief unrestricted window before patching) and key globally by raw SHA-256 (cross-ACL deduplication collision). (d) `read_visible_node` returns `403` for invisible vs. `404` for absent (existence oracle), and `If-None-Match` returns `304` before checking blob existence/expiry. | (a) Support atomic `visibility`, `scope`, `partition`, and `expires_at_ms` on blob upload; store under `blobs/<partition>/<sha256>` with pointer `blob:<partition>:<sha256>` (updating `validate_blob_rel_path` and `BlobRefAclRule` while keeping legacy `blob:<sha256>` for `pub`). (b) Enforce `server_now_ms < expires_at_ms` and `Exists` *before* `If-None-Match` `304`. (c) Return uniform opaque status (`403` or `404`, matching `multiplayer-and-durable-turns.md`) on invisible/missing restricted blobs. (d) Add admin/retention-gated `DELETE` + background TTL sweeper calling `StoreFileAction::Delete`. (e) Implement `service_id`/`object_key` short-TTL signed-URL redirect for `> 16 MiB` payloads. | Store `TraceRestricted` and `> 16 MiB` blobs strictly as `BlobLocator::LocalOnly` or in an external ACL/TTL-enforcing object-storage Capability Server (`ExternalObject`), never in unpartitioned `store_http` `blob:<sha256>`. |
| `GAP-06` | `[P2]` | (a) `ReadAuthorizer` gates `Table` reads at whole-table granularity (`is_table_readable`), not per row. (b) No batch blob-existence HTTP endpoint for replicating trees with hundreds of blobs. | (a) Add optional `row_scope_col: Option<String>` on `RbacTableRule` to filter `TableGet`/`TableQuery` rows by caller scope ACL. (b) Add `POST /api/v1/blobs/missing` accepting `<= 1_024` `(partition, sha256)` pairs and returning missing digests (scoped by caller read ACL). | Store zero summary text or restricted paths in shared index tables for private scopes (keep private-scope index rows in `wc_entry` tags queried via `query_tagged_page`, or store only `(scope_id, entry_id)` and hydrate via `ReadAuthorizer`); batch up to `64` `blob_ref` reads via `StoreRead::Snapshot`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**$O(1)$ acyclicity proof for `GAP-02`:** Assign every node created under
`create_only + forbid_delete` the pair $\tau(n) = (\text{commit\_seq}(n),
\text{op\_index}(n))$, ordered lexicographically. Because `forbid_delete` and
`create_only` prevent changing $\tau(n)$ or reusing an ID, and
`require_src_new` + `require_dst_prior_or_earlier` guarantee $\tau(\text{dst}) <
\tau(\text{src})$ for every edge $(\text{src}, \text{dst})$, any directed path
strictly decreases $\tau$. Therefore no cycle can exist at any depth, checked in
$O(1)$ time and zero ancestor reads per edge.

--------------------------------------------------------------------------------

## 4. Typed Data Model and Schema

All Rust structs below use `#[serde(deny_unknown_fields)]` and derive
`Serialize, Deserialize, JsonSchema` so `NodeSchema::for_type` and
`policy:graph_schema` validate payloads at the `Store` boundary (note:
`PolicyRole` in `packages/store/src/policy/model.rs` does not derive
`JsonSchema`
at `[HEAD]`, unlike `DoorClass`; `M1` adds it under `GAP-03`, and if `M0` runs
ahead of `M1` it uses a `#[schemars(with = ...)]` wrapper removed once `M1`
lands). All proposed
`NodeKind`s and `EdgeKind`s satisfy `GRAPH_KIND_PATTERN`
(`^[a-z]([a-z0-9_.:-]*[a-z0-9_.])?$`, `1..=64` bytes), all node IDs satisfy
`validate_id` (`1..=256` bytes, no `://`, no whitespace), and all Store index
tags satisfy `normalize_tag` (`1..=128` bytes, lowercase `[a-z0-9:._/-]`, no
`:::` or `://`).

### 4.1 Identifiers, Canonical Hashing, and Namespace Budget

**Hash algorithm choice (SHA-256 in v1):** Every digest is algorithm-tagged as
`sha256:<64-lower-hex>` (71 bytes). v1 standardizes on SHA-256 rather than
BLAKE3 because Impromptu's `Cargo.toml` already ships `sha2 = "0.10"`, and
`store_http` (`blob:<sha256>`), `packages/services/src/blobs.rs`, `TreeDigest`,
and `VerifyProofReceipt` all use SHA-256. Using SHA-256 avoids a new dependency
and avoids hashing every file twice on upload. The explicit `sha256:` prefix
keeps the wire format forward-compatible if profiling later justifies adding
`blake3:` (see `OD-WC-01`).

**UUIDv7 ordering and dependency caveat:** `EntryId` uses canonical lowercase
RFC 9562 UUIDv7 (36 bytes) for coordination-free uniqueness and B-tree insert
locality. Because actor wall clocks can skew, `EntryId` order MUST NEVER be used
to infer causality; only `inputs(e)` defines causal order. Root `Cargo.toml`
does not yet include `uuid` at `[HEAD]`; `M0` adds `uuid` (with the `v7`
feature) or a workspace-approved RFC 9562 UUIDv7 generator.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Identifier / Record | Format / Grammar | Max Bytes | `Store` Limit |
|---|---|---|---|
| `RepoId` | `^[a-z0-9][a-z0-9._-]{0,63}$` | 64 | — |
| `Digest` (`StateId`, `TreeId`, `BlobId`, `SuiteHash`, `EnvHash`, `TagId`) | `^sha256:[0-9a-f]{64}$` | 71 | — |
| `EntryId` | Canonical lowercase RFC 9562 UUIDv7 (`8-4-4-4-12`) | 36 | — |
| `StrandId` | `^[a-z0-9][a-z0-9._-]{0,63}$` (globally unique per `Store` across repos) | 64 | — |
| `LabelName` | `^[a-z0-9]([a-z0-9._/-]{0,62}[a-z0-9._-])?$` (no `..`, no `//`) | 64 | — |
| `wc.state` node ID | `wc_state:<StateId>` | 80 | `<= 256` |
| `wc.entry` node ID | `wc_entry:<EntryId>` | 45 | `<= 256` |
| `wc.tag` node ID | `wc_tag:<TagId>` | 78 | `<= 256` |
| `wc.label` node ID | `wc_label:<RepoId>:<LabelName>` | 138 | `<= 256` |
| `wc.coord_policy` node ID | `wc_coord:<RepoId>` | 73 | `<= 256` |
| `lease` node IDs | `lease:wc_scope:<64-hex>` (79), `lease:wc_label:<RepoId>:<LabelName>` (144), `lease:wc_strand:<StrandId>` (80), `lease:wc_export:<64-hex>` (80) | 144 | `<= 256` |
| Partitioned `blob_ref` ID `[GAP-05]` | `blob:<partition>:<64-hex>` (`partition` = `pub`, `t_pub`, `a_<64-hex>`, `t_<64-hex>`, or `tr_<64-hex>`) | 137 | `<= 256` |
| Store index tags | `wc_repo:<RepoId>` (72), `wc_state:<64-hex>` (73), `wc_kind:<k>` (17), `wc_tag_kind:<k>` (28), `wc_verdict:<v>` (28), `wc_guarded` (10) | 73 | `<= 128` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.2 `ArtifactState`, `DirObject`, `TreeMerge`, and `StateId`

Directory objects are stored in Plane 1a as canonical, length-prefixed binary
blobs (domain separator `b"wc-tree-v1\0"`). To prevent write amplification on
wide directories while staying strictly history-independent, directories with
`<= 1_024` entries (`MAX_FLAT_DIR_ENTRIES`) encode as `DirObject::Flat` sorted
by raw byte `name`; directories with `> 1_024` entries encode as
`DirObject::Sharded`, a canonical 16-way **hash array mapped trie (HAMT)** (a
tree indexed by successive 4-bit hexadecimal nibbles of `sha256(name)`) where a
bucket splits into a child shard if and only if it holds `> 1_024` entries.
Because the split rule depends solely on the set of entry names and never on
insertion order, any permutation of inserts yields the exact same `TreeId`, and
editing one file in a 100,000-entry directory rewrites only $O(\log_{16} N)$
shard objects.

```rust
pub const MAX_FLAT_DIR_ENTRIES: usize = 1_024;
pub const MAX_CONFLICT_PATHS_SAMPLE: usize = 32;

pub enum TreeEntryKind {
    File { blob_sha256: Digest, size_bytes: u64, executable: bool },
    Symlink { target: Vec<u8> }, // raw POSIX target bytes; no NUL; never followed during hash
    Dir { tree_id: TreeId, entry_count: u64, total_bytes: u64 },
    /// Explicit deletion relative to `TreeMode::Overlay::base_external_rev`.
    /// Valid strictly in `TreeMode::Overlay` (rejected in `TreeMode::Full`);
    /// distinguishes "deleted by this term" from "absent / unchanged from base"
    /// so per-side `ModifyDelete` conflicts and `TreeMerge` cancellation work per term.
    Tombstone,
}

pub struct TreeEntry {
    pub name: Vec<u8>, // 1..=255 bytes; no '/', no '\0', not "." or ".."
    pub kind: TreeEntryKind,
}

pub enum DirObject {
    Flat { entries: Vec<TreeEntry> }, // strictly ascending by `name`, len <= 1_024
    Sharded {
        depth: u8,                    // nibble index in sha256(name), 0..64
        bitmap: u16,                  // bit i set iff nibble bucket i is non-empty
        buckets: Vec<TreeId>,         // len == bitmap.count_ones(), ascending nibble order
        entry_count: u64,             // strictly > 1_024
        total_bytes: u64,
    },
}

/// Distinguishes self-contained trees from sparse overlays anchored to an
/// immutable external repository revision (for very large repositories).
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TreeMode {
    Full,
    Overlay {
        adapter: String,
        base_external_rev: String,
        base_digest: Option<Digest>,
    },
}

/// Algebraic first-class conflict tree: `adds[0] - removes[0] + adds[1] - ... + adds[k-1]`.
/// Invariant: `adds.len() >= 1 && adds.len() == removes.len() + 1`.
/// Canonicalized by multiset cancellation of equal `(add, remove)` pairs,
/// identical-side collapse (if all `adds` equal `X` and all `removes` equal `Y`,
/// collapse to `adds = [X], removes = []`), then lexicographic sort of `adds` and `removes`.
pub struct TreeMerge {
    pub adds: Vec<TreeId>,
    pub removes: Vec<TreeId>,
}

#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    Content,
    ModifyDelete,
    AddAdd,
    FileDir,
    Mode,
    Symlink,
    Binary,
}

pub struct ConflictSummary {
    pub path: String,
    pub kind: ConflictKind,
    pub side_count: u16,
}

/// Plane 2 node (`NodeKind = "wc.state"`, `id = "wc_state:<state_id>"`, body <= 16 KiB).
/// `state_id = sha256("wc-state-v1\0" || canonical_bytes(tree_mode, tree))`.
pub struct ArtifactStateNode {
    pub schema_version: u32, // 1
    pub state_id: StateId,
    pub tree_mode: TreeMode,
    pub tree: TreeMerge,
    pub conflict_count: u32, // 0 iff tree.adds.len() == 1 && tree.removes.is_empty()
    pub conflict_paths_sample: Vec<ConflictSummary>, // len <= 32, sorted by path
    pub conflicts_blob_ref: Option<BlobRef>,         // required when conflict_count > 32
    pub file_count: u64,
    pub total_bytes: u64,
    pub manifest_blob_ref: BlobRef,
    pub created_at_ms: i64, // provenance only; excluded from `state_id`
}
```

**Canonicalization note on `TreeMerge`:** During `join`, the engine first
resolves every path that merges cleanly (identical change, single-side change,
clean line-level 3-way merge, or clean deterministic AST 3-way merge) into a
common resolved tree. If zero paths remain conflicted, `TreeMerge` is
`adds = [resolved_tree], removes = []` and `conflict_count = 0`. If one or more
paths remain conflicted, each side's `TreeId` holds the resolved entries on all
clean paths and its own unresolved entry on conflicted paths, so the conflict is
localized strictly to the irreducible paths. Sorting `adds` and `removes` makes
`StateId` commutative; per-side attribution (`EntryId -> TreeId`) is preserved
in `EntryKind::Join::sides`. In `TreeMode::Overlay`, each `TreeId` term stores
its own deletions via `TreeEntryKind::Tombstone` (so in a `ModifyDelete`
conflict, side A's term carries `Tombstone` while side B's term carries `File`,
and absence always means unchanged from `base_external_rev`). Joining `Full`
with `Overlay`, or two `Overlay` states with different `adapter`s, returns
`WcError::Validation`. Joining two `Overlay` states with different
`base_external_rev`s requires the caller (such as `converge` or `import`) to
first pre-materialize/rebase the touched delta onto a common
`base_external_rev` via `Materializer` before calling `join` (preserving
`INV-WC-08`'s zero-network-call guarantee); otherwise `join` returns
`WcError::Validation`.

### 4.3 `Entry` (`wc.entry`) and Dual-Pointer `EntryKind`

```rust
pub const MAX_ENTRY_SUMMARY_BYTES: usize = 4_096;
pub const MAX_FOOTPRINT_SAMPLE: usize = 64;
pub const MAX_ENTRY_EFFECTS: usize = 32;
pub const MAX_JOIN_OTHERS: usize = 16; // caps `parents.len() <= 17` and aligns with `max_batch_size`

#[serde(tag = "origin", rename_all = "snake_case")]
pub enum StepOrigin {
    Work,
    Resolve {
        resolved_entry_id: EntryId,
        /// Conflicted `EntryId` or bisect-failure `TagId` being repaired.
        trigger_ref: String,
    },
    ExternalImport {
        adapter: String,
        external_rev: String,
        external_parent_revs: Vec<String>,
    },
    CrashRecovery {
        interrupted_strand_id: StrandId,
        interrupted_op_id: Option<String>,
    },
}

#[serde(rename_all = "snake_case")]
pub enum RevertReason {
    TestFailure,
    BuildFailure,
    ConflictAbort,
    DeadEnd,
    SpeculativeLoss,
    CrashRollback,
    OperatorRequest,
}

#[serde(rename_all = "snake_case")]
pub enum SummaryStatus {
    /// Deterministically generated by `join` (lists parent IDs and diffstat; 0 LLM tokens).
    Mechanical,
    /// Authored by a human or agent explaining intent and rationale.
    ActorAuthored,
}

pub struct JoinSide {
    pub entry_id: EntryId,
    pub input_state_id: StateId,
    pub tree_term: Option<TreeId>, // populated when `conflict_count > 0`
}

#[serde(tag = "type", rename_all = "snake_case")]
pub enum EntryKind {
    Step {
        origin: StepOrigin,
        /// When `true`, `context_parent` MUST be `None` while `parents` keeps
        /// the causal fork parent (fresh-context sub-strand root).
        fresh_context: bool,
    },
    Summarize {
        /// Must equal `EntryNode.context_parent`; `None` compacts from root.
        anchor: Option<EntryId>,
        /// Optional tip of the separate sub-strand that produced the summary.
        constructed_from: Option<EntryId>,
        compacted_count: u32,
        strategy: String,
    },
    Join {
        merge_base_states: Vec<StateId>, // len <= 16 inline; excess spilled to `sides_blob_ref`
        merge_driver: String, // e.g. "wc-3way-v1" or "mergiraf-0.x+wc-3way-v1"
        sides: Vec<JoinSide>, // matches `parents` order, len <= 17 (1 + MAX_JOIN_OTHERS)
        sides_blob_ref: Option<BlobRef>, // Plane 1a `ArtifactPermanent` spill if bases > 16 or > 16 KiB budget
        conflict_count: u32,  // equals target `ArtifactStateNode.conflict_count`
        summary_status: SummaryStatus,
    },
    Revert {
        reverts_to: EntryId,
        failed_tip: EntryId, // must equal `parents[0]`
        reason_code: RevertReason,
        /// Inline `client_op_id`s of `DoorClass::OneWay` effects in `span(reverts_to, failed_tip)` (len <= 32).
        unreversed_effects: Vec<String>,
        unreversed_effects_count: u32,
        /// Plane 1a `ArtifactPermanent` spill (never Plane 1b); required when `unreversed_effects_count > 32` or truncated for 16 KiB budget.
        unreversed_effects_blob_ref: Option<BlobRef>,
    },
}

pub struct DiffStat {
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    pub insertions: u64,
    pub deletions: u64,
}

pub struct Footprint {
    pub touched_paths_sample: Vec<String>,   // len <= 64, sorted repo-relative POSIX paths
    pub touched_symbols_sample: Vec<String>, // len <= 64, "sym:<lang>:<path>#<name>"
    pub touched_count: u32,
    pub footprint_blob_ref: Option<BlobRef>, // Plane 1a `ArtifactPermanent`; required when touched_count > 64 or truncated for 16 KiB budget
    pub diff_stat: DiffStat,
}

#[serde(rename_all = "snake_case")]
pub enum EffectOutcome {
    Completed,
    Unknown,
    Failed,
}

pub struct ExternalEffectRef {
    pub client_op_id: String, // matches `Store` `op_dedupe` key (1..=128 bytes)
    pub door_class: DoorClass,
    pub effect_kind: String,  // e.g. "http.post", "vcs.export"
    pub outcome: EffectOutcome,
    pub compensation_hint: Option<String>,
}

/// Verifiable pointer to a compressed local micro-step sub-DAG omitted from
/// inline shared Plane 2 nodes during two-tier replication (§6 Tension 3).
pub struct LocalLineageRef {
    pub base_shared_entry_id: EntryId,
    pub local_tip_entry_id: EntryId,
    pub entry_count: u32,
    pub segment_sha256: Digest,
    pub segment_blob: TraceBlobRef,
}

/// Plane 2 node (`NodeKind = "wc.entry"`, `id = "wc_entry:<entry_id>"`, body <= 16 KiB).
/// Before committing, the engine enforces the 16 KiB total serialized JSON cap
/// by dynamically shrinking inline samples (`touched_symbols_sample`,
/// `touched_paths_sample`, `effects`, `unreversed_effects`, `sides`, `summary`)
/// into their respective Plane 1a `ArtifactPermanent` `*_blob_ref` fields
/// (never into expiring Plane 1b `trace_blob_ref`), returning `PayloadTooLarge`
/// only if irreducible required fields exceed `MAX_NODE_PUT_INLINE_BODY_BYTES`.
pub struct EntryNode {
    pub schema_version: u32, // 1
    pub entry_id: EntryId,
    pub repo_id: RepoId,
    pub scope_id: Option<String>, // optional ACL scope for `policy:rbac`
    pub author: String,           // MUST equal server-stamped `Node.owner`
    pub parents: Vec<EntryId>,    // distinct; `parents[0]` is primary causal parent; len <= 17
    pub context_parent: Option<EntryId>,
    pub state_id: StateId,
    pub parent_state_id: Option<StateId>, // `None` iff `parents.is_empty()`
    pub kind: EntryKind,
    pub summary: String, // <= 4_096 UTF-8 bytes; scrubbed of restricted secrets
    pub summary_blob_ref: Option<BlobRef>,
    pub footprint: Footprint,
    pub effects: Vec<ExternalEffectRef>, // len <= 32 inline
    pub effects_count: u32,
    /// Plane 1a `ArtifactPermanent` spill (never expiring `trace_blob_ref`);
    /// required when `effects_count > 32` or truncated for the 16 KiB budget.
    pub effects_blob_ref: Option<BlobRef>,
    pub trace_blob_ref: Option<TraceBlobRef>,
    pub local_lineage: Option<LocalLineageRef>,
    pub created_at_ms: i64,
}
```

**Variant-level pointer and edge rules (all four `EntryKind`s):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `EntryKind` | `parents` | `context_parent` | `state_id` Constraint | Required Outgoing `Edge`s (from `wc_entry:<id>`) |
|---|---|---|---|---|
| `Step` (genesis) | `[]` | `None` | Any existing `StateId` | `wc.has_state` |
| `Step` (`fresh_context = false`) | `[p]` | `Some(p)` | Any existing `StateId` (`== state(p)` for pure thought) | `wc.parent -> p`, `wc.context_parent -> p`, `wc.has_state` |
| `Step` (`fresh_context = true`) | `[p]` | `None` | Any existing `StateId` | `wc.parent -> p`, `wc.has_state` |
| `Summarize` | `[p]` | `anchor ∈ context(p) ∪ {None}` | `== state(p)` (strictly state-preserving; when publishing a two-tier local delta, the engine emits a milestone `Step` carrying `local_lineage` and `state_id = local_tip.state_id`, followed by or folded into `Summarize` only when `state_id == state(p)`) | `wc.parent -> p`, `wc.context_parent -> anchor` (if `Some`), `wc.constructed_from -> c` (if `Some`), `wc.has_state` |
| `Join` | `[p_0, p_1, ..., p_k]` ($1 \le k \le 16$, distinct) | `Some(p_0)` | Deterministic `merge(p_0, p_1, ..., p_k)` | `wc.parent -> p_i` (for all $i$), `wc.context_parent -> p_0`, `wc.has_state` |
| `Revert` | `[p]` (`== failed_tip`) | `Some(p)` | `== state(reverts_to)`, where `reverts_to ∈ parent_ancestors(p)` | `wc.parent -> p`, `wc.context_parent -> p`, `wc.reverts_to -> reverts_to`, `wc.has_state` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Note how the two-tier rule in the `Summarize` row preserves `INV-WC-07` with
zero exceptions: if a local strand moved from shared entry `S0` (`state A`) to
local tip `L200` (`state B != A`), publishing in two-tier mode commits one
shared milestone `Step` `M` (`parents = [S0]`, `state_id = B`, `local_lineage =
Some(S0..L200)`, `summary = <compressed milestone summary>`, lifting all
`DoorClass::OneWay` `effects` from `span(S0, L200)` into `M.effects` /
`M.effects_blob_ref`), adding 1 entry over `context(S0)` (or length 1 if
`fresh_context = true`) without violating `Summarize`'s strict `state_id ==
state(p)` law. If the caller also specifies an `anchor` strictly older than
`S0` (or `None`) or `constructed_from = Some(c)`, the same atomic commit appends
a `Summarize` entry `Z` over `M` (`parents = [M]`, `state_id = B`,
`context_parent = anchor`, `constructed_from = req.constructed_from`). When
compacting already-shared entries `S0..S50` at `state B`, `Summarize` commits
`parents = [S50]`, `context_parent = Some(S0)`, `state_id = B`.

### 4.4 Work Calculus `Tag` (`wc.tag`): State-Bound vs. Entry-Bound

`TagRecord` splits its target and payload into a discriminated union so
attaching a pure file-tree fact (such as `ProofReceipt`) to an `EntryId` or an
impure execution fact (such as `Cost`) to a `StateId` is unrepresentable in
Rust and rejected by `policy:graph_schema` + `EdgeSchema`.

`tag_id = sha256("wc-tag-v1\0" || canonical_json(repo_id, attestor, binding))`,
where `canonical_json` uses **RFC 8785 (JCS, JSON Canonicalization Scheme)**
with finite-only `f64` values (`NaN` and `±Inf` are rejected with
`WcError::Validation`, and `-0.0` normalizes to `0`, covering
`Benchmark.metrics` and `EvalLabel.score`). Because `tag_id` is
content-addressed, submitting the exact same annotation twice is naturally
idempotent; two distinct verification runs at different `verified_at_ms`
produce distinct `TagId`s.

```rust
#[serde(rename_all = "snake_case")]
pub enum ProofVerdict {
    Pass,
    Fail,
    Timeout,
    InfraError,
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StateTagPayload {
    /// Aligns with `VerifyProofReceipt` (`packages/flywheel/src/proof_receipt.rs`).
    /// Also records `Fail` so negative proof results are shared across strands.
    /// `Timeout` and `InfraError` never authorize promotion and never mark a
    /// state as permanently failed.
    ProofReceipt {
        suite_name: String,
        suite_hash: SuiteHash,
        env_hash: EnvHash,
        verdict: ProofVerdict,
        checks_passed: u32,
        checks_failed: u32,
        checks_skipped: u32,
        failing_checks: Vec<String>, // len <= 32
        verified_at_ms: i64,
        expires_at_ms: i64,          // <= verified_at_ms + 7 days (MAX_PROOF_RECEIPT_MAX_AGE_SECS)
        door_class: DoorClass,
        env_keys: Vec<String>,       // sorted key names only; raw values NEVER stored
        receipt_sha256: Digest,      // self-integrity digest over full receipt
        detail_blob_ref: Option<BlobRef>, // full `CheckRunRecord`s & logs in Plane 1
    },
    Benchmark {
        suite_hash: SuiteHash,
        env_hash: EnvHash,
        metrics: BTreeMap<String, f64>,
        sample_count: u32,
        measured_at_ms: i64,
        detail_blob_ref: Option<BlobRef>,
    },
    StaticAnalysis {
        tool_name: String,
        tool_hash: Digest,
        env_hash: EnvHash,
        passed: bool,
        finding_count: u32,
        detail_blob_ref: Option<BlobRef>,
    },
    /// Append-only invalidation of a prior state-bound tag (e.g. flaky test or
    /// compromised verifier). Emits `wc.supersedes_tag -> revoked_tag_id`.
    ProofRevocation {
        revoked_tag_id: TagId,
        reason: String,
        revoked_at_ms: i64,
    },
}

#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    Comment,
}

#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    Failed,
    Abandoned,
    Superseded,
    Peeled,
}

#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    TextualConflict,
    SingleCulpritTest,
    InteractionConflict,
    BuildError,
    PolicyRejected,
    DeadEnd,
    Timeout,
    InfraError,
}

#[serde(rename_all = "snake_case")]
pub enum SyncDirection {
    Exported,
    Imported,
}

#[serde(rename_all = "snake_case")]
pub enum ExternalSyncStatus {
    Draft,
    Mailed,
    Landed,
    Abandoned,
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryTagPayload {
    ReviewVerdict {
        verdict: ReviewDecision,
        bound_state_id: StateId, // MUST equal target `EntryNode.state_id`
        summary: String,         // <= 2_048 UTF-8 bytes
        supersedes: Option<TagId>,
        reviewed_at_ms: i64,
    },
    Cost {
        model_id: String,
        input_tokens: u64,
        cached_input_tokens: u64,
        output_tokens: u64,
        wall_ms: u64,
        currency_micros: Option<u64>,
    },
    Outcome {
        status: AttemptOutcome,
        failure_class: Option<FailureClass>,
        interacting_entries: Vec<EntryId>, // populated for `InteractionConflict`
        diagnostic_summary: String,        // <= 2_048 UTF-8 bytes
        proof_tag_id: Option<TagId>,
        recorded_at_ms: i64,
    },
    ExternalRef {
        adapter: String,
        external_id: String,
        external_url: Option<String>,
        direction: SyncDirection,
        status: ExternalSyncStatus,
        bound_state_id: StateId,
        supersedes: Option<TagId>,
        recorded_at_ms: i64,
    },
    EvalLabel {
        dataset: String,
        split: String,
        score: Option<f64>,
        notes: String,
        recorded_at_ms: i64,
    },
    Extension {
        namespace: String,
        schema_version: u32,
        data: serde_json::Value, // bounded so total node body <= 16 KiB
    },
}

#[serde(tag = "target_kind", rename_all = "snake_case")]
pub enum TagBinding {
    State { state_id: StateId, payload: StateTagPayload }, // edge: `wc.tags_state`
    Entry { entry_id: EntryId, payload: EntryTagPayload }, // edge: `wc.tags_entry` (+ `wc.reviews_entry` for `ReviewVerdict`)
}

/// Plane 2 node (`NodeKind = "wc.tag"`, `id = "wc_tag:<tag_id>"`, body <= 16 KiB).
pub struct TagRecord {
    pub schema_version: u32, // 1
    pub tag_id: TagId,
    pub repo_id: RepoId,
    pub scope_id: Option<String>,
    pub attestor: String, // MUST equal server-stamped `Node.owner`
    pub binding: TagBinding,
    pub created_at_ms: i64,
}
```

### 4.5 `Strand`, `Coordination` Modes, Per-Path Rules, and Plane 3 Tables

`CoordinationMode` forms a totally ordered three-element lattice:
`Speculative < Advisory < Exclusive`.

```rust
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum CoordinationMode {
    Speculative = 0, // zero lock; overlaps recorded silently
    Advisory = 1,    // non-blocking; emits `wc.overlap.detected` on collision
    Exclusive = 2,   // requires fenced `lease:wc_scope:<scope_hash>`
}

#[serde(rename_all = "snake_case")]
pub enum SelectionPolicy {
    PickOne,        // promote 1 winner; tag k-1 losers `Outcome::Superseded`
    JoinCompatible, // compose compatible winners via `join` / `converge`
}

pub struct SpeculativeGroup {
    pub group_id: String, // 1..=64 ASCII [a-z0-9._-]
    pub max_strands: u32,
    pub selection: SelectionPolicy,
}

#[serde(rename_all = "snake_case")]
pub enum LeaseEnforcementPoint {
    /// Acquire `lease:wc_scope:<hash>` before the first mutation to a matching path.
    OnFirstMutation,
    /// Allow free local exploration; acquire `lease:wc_scope:<hash>` only at `converge`.
    OnConverge,
}

pub struct PathCoordRule {
    pub pattern: String, // validated glob (e.g. "Cargo.lock", "migrations/**")
    pub mode: CoordinationMode,
    pub lease_ttl_ms: Option<i64>, // clamped to [5_000, 300_000]
    pub require_lease_at: LeaseEnforcementPoint,
    pub reason: String,
}

pub struct MergeDriverRule {
    pub pattern: String,   // e.g. "*.rs", "*.toml"
    pub driver_id: String, // deterministic driver registered in Plane 4
}

/// Plane 3 node (`NodeKind = "wc.coord_policy"`, `id = "wc_coord:<repo_id>"`).
/// Writable only by `Admin`/`Owner` via `policy:rbac`.
pub struct CoordPolicyNode {
    pub schema_version: u32, // 1
    pub repo_id: RepoId,
    pub default_mode: CoordinationMode, // default: `Advisory`
    pub rules: Vec<PathCoordRule>,
    pub merge_drivers: Vec<MergeDriverRule>,
}
```

**Effective coordination rule:** Given `strand`, normalized repo-relative
`path`, and `peer` (another active `Strand`):

1.  If `strand.speculative_group_id.is_some()` and equals
    `peer.speculative_group_id`, then `effective_mode = Speculative` (siblings
    in the same $k$-way group never block one another; against any strand
    *outside* the group, step 2 applies).
2.  Otherwise, let `path_mode` be the maximum `r.mode` across all
    `r ∈ policy.rules` matching `path` (or `policy.default_mode` if none match).
    Then `effective_mode = max(strand.mode, peer.mode, path_mode)` (symmetric
    between `strand` and `peer`, so an ad-hoc `Exclusive` peer is honored by an
    `Advisory` or `Speculative` strand; when evaluating a single strand's
    `claim` with no specific peer, use `max(strand.mode, path_mode)`).
3.  When `effective_mode == Exclusive`, if multiple matching `Exclusive` rules
    exist, `OnFirstMutation` takes precedence over `OnConverge`. Note that an
    `Exclusive` rule with `OnConverge` lets a `Speculative` strand edit the file
    locally without blocking and serializes only when entering `converge`.

**Plane 3 `TableSpec` definitions** (all use `ColType` from
`packages/store/src/orm.rs` and `require_silent: true` in `policy:table_rules`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Table Name | PK | `versioned` | Rebuildable? | Columns (`name: ColType`) | Secondary Indexes |
|---|---|---|---|---|---|
| `wc_strands` | `strand_id: Text` (Store-unique across repos) | `true` | No (live cursor) | `strand_id: Text`, `repo_id: Text`, `scope_id: Text?`, `owner_principal: Text`, `holder_principal: Text`, `last_fencing_token: Int`, `base_entry_id: Text` (`wc_entry:<EntryId>`), `head_entry_id: Text` (`wc_entry:<EntryId>`), `state_id: Text`, `local_head_entry_id: Text?`, `local_unpushed_count: Int`, `pending_fresh_context: Bool`, `workspace_uri: Text?`, `host_id: Text?`, `mode: Text`, `speculative_group_id: Text?`, `publish_tier: Text`, `status: Text` (`active\|parked\|converged\|abandoned`), `updated_at_ms: Int` | `(repo_id, status)`, `(speculative_group_id)`, `(holder_principal)` |
| `wc_claims` | `claim_id: Text` (`<repo>:<strand>:<scope_hash>`) | `true` | No (ephemeral TTL) | `claim_id: Text`, `repo_id: Text`, `scope_id: Text?`, `strand_id: Text`, `holder_principal: Text`, `speculative_group_id: Text?`, `scope_key: Text`, `scope_hash: Text`, `mode: Text`, `base_entry_id: Text`, `lease_id: Text?`, `fencing_token: Int`, `expires_at_ms: Int`, `updated_at_ms: Int` | `(repo_id, scope_key)`, `(repo_id, scope_hash)`, `(strand_id)`, `(expires_at_ms)` |
| `wc_converge_queue` | `queue_id: Text` (`<label_id>:<entry_id>`) | `true` | No (ephemeral queue) | `queue_id: Text`, `label_id: Text`, `strand_id: Text`, `entry_id: Text`, `state_id: Text`, `priority: Int`, `status: Text` (`queued\|running\|landed\|peeled\|deferred`), `attempt: Int`, `enqueued_at_ms: Int`, `updated_at_ms: Int` | `(label_id, status, priority, enqueued_at_ms)` |
| `wc_touch_index` | `pk: Text` (`<repo>:<entry_id>:<key_hash>`) | `false` | **Yes** (from `wc.entry` + Plane 1a `footprint_blob_ref`) | `pk: Text`, `repo_id: Text`, `scope_id: Text?`, `key_kind: Text` (`path\|symbol`), `key_value: Text`, `entry_id: Text`, `state_id: Text`, `entry_kind: Text`, `created_at_ms: Int`, `updated_at_ms: Int` | `(repo_id, key_kind, key_value, created_at_ms)`, `(entry_id)` |
| `wc_attempt_index` | `pk: Text` (`<entry_id>:<tag_id>`) | `false` | **Yes** (from `wc.entry` + `wc.tag`) | `pk: Text`, `repo_id: Text`, `scope_id: Text?`, `entry_id: Text`, `state_id: Text`, `tag_id: Text`, `outcome: Text`, `failure_class: Text?`, `created_at_ms: Int`, `updated_at_ms: Int` | `(repo_id, outcome, created_at_ms)`, `(entry_id)` |
| `wc_proof_index` | `pk: Text` (`<tag_id>`) | `true` | **Yes** (from `wc.tag`) | `pk: Text`, `repo_id: Text`, `state_id: Text`, `suite_hash: Text`, `env_hash: Text`, `verdict: Text`, `attestor: Text`, `verified_at_ms: Int`, `expires_at_ms: Int`, `revoked: Bool`, `updated_at_ms: Int` | `(state_id, suite_hash, env_hash, verdict)` |
| `wc_external_refs` | `pk: Text` (`<repo_id>:<adapter>:<direction>:<external_id>`) | `true` | **Yes** (from `wc.tag`) | `pk: Text`, `repo_id: Text`, `adapter: Text`, `direction: Text`, `external_id: Text`, `entry_id: Text`, `state_id: Text`, `status: Text`, `tag_id: Text`, `updated_at_ms: Int` | `(repo_id, entry_id)`, `(repo_id, adapter, external_id)` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*Privacy note on `wc_touch_index`, `wc_attempt_index`, and `wc_claims`:*
Neither index table stores `summary` or `diagnostic_summary` text. Before
`GAP-06` (`row_scope_col`) lands, entries with a non-public `scope_id` MUST omit
`wc_touch_index` and `wc_attempt_index` rows from the shared table (querying
instead via `StoreBackend::query_tagged_page`, which runs through
`ReadAuthorizer`), and `wc_claims` rows with a non-public `scope_id` MUST leave
`scope_key` empty (matching strictly by `scope_hash`), preventing restricted
file paths or entry IDs from leaking across scopes.

### 4.6 Predicate-Guarded `Label` (`wc.label`)

```rust
pub struct RequiredProof {
    pub suite_name: String,
    pub suite_hash: SuiteHash,
    pub env_hash: EnvHash,
    pub max_age_ms: i64, // default 86_400_000 (24 h, matching DEFAULT_FAST_FORWARD_MAX_AGE_SECS)
    pub max_clock_skew_ms: i64, // default 300_000 (5 min, matching MAX_FAST_FORWARD_CLOCK_SKEW_SECS)
    pub allowed_attestors: BTreeSet<String>, // non-empty; e.g. {"agent:verifier"}
    pub allow_skipped_checks: bool,          // default false
}

#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    /// `head_entry_id` itself must hold the required `ReviewVerdict::Approved` tags.
    DirectOnHead,
    /// Either `head_entry_id` is directly approved, OR `head_entry_id` is a
    /// single multi-parent mechanical `Join` (`conflict_count == 0`, zero
    /// intervening `Step(Resolve)`) authored by a principal in
    /// `LabelPredicate::allowed_promoters` (and constructed/recomputed by
    /// `converge` itself), whose `parents[0]` is `prev_entry_id` and every
    /// `parents[1..]` holds `DirectOnHead` approvals on its exact
    /// `(entry_id, state_id)`. Externally submitted `Join` candidates MUST
    /// hold `DirectOnHead` approval (preventing forged-`Join` bypass). A fresh
    /// `ProofReceipt` on the combined `head_state_id` is STILL mandatory.
    MechanicalJoinOfApproved,
}

pub struct ReviewRequirement {
    pub min_approvals: u32,
    pub allowed_reviewers: BTreeSet<String>, // empty => any principal >= `min_reviewer_role`
    pub min_reviewer_role: PolicyRole,
    pub forbid_self_approval: bool,          // default true
    pub collapse_by_controller: bool,        // default true
    pub block_on_changes_requested: bool,    // default true
    pub mode: ReviewMode,
}

pub struct ProtectedPathRule {
    pub pattern: String,             // e.g. "core/**", "imp/**"
    pub min_human_role: PolicyRole,  // e.g. `PolicyRole::Owner`
    pub min_human_approvals: u32,    // >= 1
}

pub struct LabelPredicate {
    pub require_conflict_free: bool, // MUST be `true` when tagged `wc_guarded`
    pub required_proofs: Vec<RequiredProof>, // len <= 8
    pub review: ReviewRequirement,
    pub allowed_promoters: BTreeSet<String>, // non-empty when `MechanicalJoinOfApproved`
    pub protected_path_rules: Vec<ProtectedPathRule>,
    pub require_fast_forward: bool,  // default true (`prev_entry_id ∈ parent_ancestors(head_entry_id)`)
    pub non_ff_override_role: Option<PolicyRole>, // e.g. `Some(PolicyRole::Owner)`
    /// Default 8, clamped `1..=16` (matches `MAX_JOIN_OTHERS`). Keeps a single
    /// 17-parent `Join`'s `parents` + `sides` + 16 `merge_base_states` (~4.5 KiB
    /// resolved / ~5.6 KiB conflicted) within the 16 KiB `EntryNode` cap and
    /// keeps total `PromotionWitness` references
    /// (`2 + required_proofs.len() + k * (1 + min_approvals)`, e.g.
    /// `2 + 8 + 16 + 32 = 58` for `min_approvals = 2`) within `GAP-03`'s `<= 64`
    /// referenced-node cap (`MAX_SNAPSHOT_READS`); when `min_approvals > 2`,
    /// `converge` trims the effective batch size `k` to preserve `<= 64`.
    pub max_batch_size: u32,
}

pub struct PromotionWitness {
    pub proof_tag_ids: Vec<TagId>,
    pub review_tag_ids: Vec<TagId>,
    pub approved_constituent_entries: Vec<EntryId>,
    pub promoted_by: String,
    pub promoted_at_ms: i64,
    pub override_reason: Option<String>, // required when non-fast-forward override used
}

/// Plane 3 node (`NodeKind = "wc.label"`, `id = "wc_label:<repo_id>:<name>"`).
/// Carries Store index tag `wc_guarded` when `predicate` is enforced.
/// `predicate` is gated to `Admin`/`Owner` via `NodePolicyRule::role_gated_fields`.
pub struct LabelNode {
    pub schema_version: u32, // 1
    pub label_id: String,    // "<repo_id>:<name>"
    pub repo_id: RepoId,
    pub name: LabelName,
    pub head_entry_id: EntryId,
    pub head_state_id: StateId,
    pub prev_entry_id: Option<EntryId>,
    pub generation: u64,         // strictly increases by 1 per advance
    pub last_fencing_token: u64, // from `lease:wc_label:<repo_id>:<name>`
    pub predicate: LabelPredicate,
    pub witness: PromotionWitness,
}
```

### 4.7 Fenced TTL `Lease` Namespaces

Work Calculus reuses `LeaseGraphNode` (`packages/store/src/policy/lease.rs`)
verbatim with zero schema changes (`holder_principal`, `holder_boot_id`,
`fencing_token`, `acquired_at_ms`, `expires_at_ms`, `ttl_ms`,
`completed_at_ms`). Because `LeaseGraphNode` sets `deny_unknown_fields`,
human-readable scope metadata lives in the paired `wc_claims` table row rather
than inside the lease body. All four namespaces match `[a-z0-9_-]+` as required
by `parse_lease_node_id`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Namespace | Key Formula | Guards | Default TTL | One-Shot `status:completed`? |
|---|---|---|---|---|
| `wc_scope` | `sha256(repo_id + "\0" + canonical_scope_key)` (64 hex) | `Exclusive` path-glob or symbol claim | `60_000` ms (renew at `20_000` ms) | No (released in place, reusable) |
| `wc_label` | `<repo_id>:<label_name>` | Single active `converge` promoter per `Label` | `120_000` ms (renew at `40_000` ms) | No (released in place, reusable) |
| `wc_strand` | `<strand_id>` | Single active writer/resumer per `Strand` | `60_000` ms (renew at `20_000` ms) | No (released in place; stealable after crash expiry) |
| `wc_export` | `sha256(repo_id + "\0" + adapter + "\0" + entry_id + "\0" + target)` (64 hex) | Single in-flight external `export` per `(repo, adapter, entry, target)` | `120_000` ms (renew at `40_000` ms) | Only when `status == Landed` (released in place without `status:completed` for `Draft`/`Mailed`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Overlapping `Exclusive` globs:** Two distinct globs (for example
`migrations/**` and `migrations/001.sql`) have distinct `scope_hash`es.
`claim` MUST therefore acquire the `wc_scope` lease keyed by the **canonical
matching `PathCoordRule.pattern`** from `wc.coord_policy` (not an arbitrary
sub-path string), so all writers touching `migrations/001.sql` contend on the
exact same `lease:wc_scope:<sha256(repo + "\0" + "migrations/**")>` key. For
ad-hoc caller-requested `Exclusive` globs, `claim` additionally checks
`wc_claims` for overlapping active globs and, when multiple rules match, sorts
all required `scope_hash`es ascending, acquires sequentially, and releases
every acquired lease in reverse order on the first conflict (no hold-and-wait,
preventing deadlock).

**`SpeculativeGroup` sharing with `holder_principal == caller`:** Because
`LeaseValidator` `[HEAD]` binds each `LeaseGraphNode` to a single
`holder_principal`, siblings `S1` and `S2` in the same `SpeculativeGroup(g)`
do not overwrite each other's lease. The first sibling (`S1`) acquires
`lease:wc_scope:<hash>` and records `speculative_group_id = g` in `wc_claims`.
When `S2` claims the same scope under `OnFirstMutation`, it observes the active
`wc_claims` row matching `g` and `S1`'s active lease, inserts its own
`wc_claims` row referencing `g`, and proceeds in its isolated workspace without
blocking (if `S1` releases or expires while `S2` remains active, `S2` acquires
the lease with `fencing_token + 1`; because an external `S3` can acquire the
lease during the window between `S1`'s release/expiry and `S2`'s re-acquire,
`S2` MUST re-check or re-acquire the group's lease on every `step` touching that
scope and receives `ScopeLocked` if `S3` now holds it). Any external strand
`S3` outside `g` receives `ScopeLocked` while a member of `g` holds the lease.
Under `OnConverge`, the single `PickOne` winner (or
`converge` promoter) acquires `lease:wc_scope:<hash>` directly under its own
principal.

### 4.8 Out-of-Band `TraceBlobRef` and Retention / ACL Classes

```rust
#[serde(tag = "storage", rename_all = "snake_case")]
pub enum BlobLocator {
    /// Inline in `Store` (`<= MAX_STORE_FILE_ACTION_BYTES`, 16 MiB).
    StoreInline { partition: String, sha256: Digest },
    /// External object-storage Capability Server (`service-topology.md` §2.4, §6).
    ExternalObject { service_id: String, object_key: String, sha256: Digest },
    /// Unreplicated local worker cache (never valid on a shared `ArtifactPermanent` ref).
    LocalOnly { host_id: String, sha256: Digest },
}

pub struct BlobRef {
    pub locator: BlobLocator,
    pub size_bytes: u64,
    pub mime_type: String,
}

#[serde(rename_all = "snake_case")]
pub enum RetentionClass {
    ArtifactPermanent,
    ArtifactEphemeral,
    TraceStandard,
    TraceRestricted,
    TracePinned,
}

#[serde(rename_all = "snake_case")]
pub enum TraceEncoding {
    TapeNdjsonGzip,
    LocalSegmentNdjsonGzip,
    RawUtf8Gzip,
}

/// Inclusive tape sequence span (`start <= end`); mirrors `TapeSeqRange` in
/// `packages/flywheel/src/proof_receipt.rs` without importing `impromptu_flywheel`.
pub struct SeqRange {
    pub start: u64,
    pub end: u64,
}

pub struct TraceBlobRef {
    pub locator: BlobLocator,
    pub size_bytes: u64,
    pub mime_type: String,
    pub retention_class: RetentionClass,
    pub acl_scope: Option<String>,       // required when `TraceRestricted`
    pub taint_labels: BTreeSet<String>,  // non-empty => MUST be `TraceRestricted`
    pub expires_at_ms: Option<i64>,      // required for `ArtifactEphemeral`, `TraceStandard`, `TraceRestricted`
    pub tape_seq_range: Option<SeqRange>,
    pub encoding: TraceEncoding,
}

pub enum TraceReadOutcome {
    Available(Vec<u8>),
    Expired { expired_at_ms: i64 }, // returned only to callers authorized for `acl_scope`
    Redacted,                       // returned only to callers authorized for `acl_scope`
    UnavailableLocal { host_id: String },
    NotFoundOrDenied,               // uniform opaque outcome for unauthorized or missing
}
```

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `RetentionClass` | Plane | Default TTL | TTL Extendable? | Partition Key | `taint_labels` | Promotion / Deletion Rule |
|---|---|---|---|---|---|---|
| `ArtifactPermanent` | 1a | None (reachability GC) | N/A | `pub` (or `a_<sha256(repo_scope)>`) | Must be empty | Reclaimed only when unreachable from all `Label`s, active `Strand`s, and retained `Entry`s past grace window. |
| `ArtifactEphemeral` | 1a | 7 days (matches `TapeRetentionConfig`) | Yes (promoted to `ArtifactPermanent` on publish) | Same as `ArtifactPermanent` | Must be empty | Deleted on TTL expiry if never promoted to a shared milestone. |
| `TraceStandard` | 1b | 30 days (configurable) | Yes (up to policy max) | `t_<sha256(acl_scope)>` (or `t_pub` if unscoped; never `pub` or `a_*`) | Must be empty | May be promoted to `TracePinned` after scrub check + `Admin`/`Owner` approval. |
| `TraceRestricted` | 1b | 14 days (hard cap, configurable downward) | **No** | `tr_<sha256(acl_scope)>` (mandatory; never `pub`, `a_*`, or `t_*`) | Required / allowed | Hard-deleted at `expires_at_ms` (or earlier on redaction). **Never** promoted directly to `TracePinned`; requires an audited redaction step emitting a new scrubbed blob with a new SHA-256 and empty `taint_labels`. |
| `TracePinned` | 1b | None (explicit delete) | N/A | `t_<sha256(acl_scope)>` or `t_pub` (never `pub` or `a_*`) | Must be empty | Used for scrubbed evaluation/training fixtures (`P5`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.9 Declarative `policy:*` Overlay (`policy_overlay_work_calculus.json` `[planned]`)

Following the `[HEAD]` overlay pattern
(`packages/swarm/policy_overlay_side_chat.json`,
`packages/agents/policy_overlay_durable_turns.json`), Work Calculus installs all
server-side rules as data across the eight `ALL_POLICY_NODE_IDS` documents:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Policy Document ID | Work Calculus Rules | Status |
|---|---|---|
| `policy:protected_writes` | `enforce_leases: true`. Intentionally omits `wc_coord:` and `wc_guarded` because `validate_protected_writes_extras` (`packages/store/src/policy/engine.rs`) exempts only `STORE_PRINCIPAL` and `PolicyRole::Owner` (not `Admin`); both are gated to `Admin`+ via `policy:rbac` and `role_gated_tags` below. | `[HEAD]` |
| `policy:rbac` | `node_kind_rules` and `node_id_prefix_rules` for `wc.coord_policy` / `wc_coord:` (`min_write_role: admin`), `wc.label` (`allowed_write_principals` or `allowed_elevation` for promoter, combined as `OR` with `min_write_role: admin` for `predicate`/`wc_guarded` administration while holding `lease:wc_label`), `wc_tag_kind:proof_receipt` and `wc_tag_kind:proof_revocation` (matched via `Node.tags`; `allowed_write_principals` for attested verifiers, combined as `OR` with `min_write_role: admin`); `blob_ref` with `check_scope_acls: true, check_visibility: true`; `table_rules` for all 7 `wc_*` tables (`row_scope_col` on `wc_touch_index`/`wc_attempt_index`/`wc_claims`). | `[HEAD]` + `GAP-03`, `GAP-05`, `GAP-06` |
| `policy:graph_schema` | `DeclarativeNodeSchema` (`deny_unknown_fields: true`, `id_prefix`, `id_regex`, `field_equals_id_suffix`, `json_schema`) for `wc.state`, `wc.entry`, `wc.tag`, `wc.label`, `wc.coord_policy`; `EdgeSchema` `from_kinds`/`to_kinds` for all 10 `wc.*` edge kinds (9 Plane 2 + `wc.label_head`; forbidding any `wc.entry -> wc.tag` edge). | `[HEAD]` |
| `policy:table_rules` | `require_silent: true`, `allowed_columns`, `stamp_now_cols: ["updated_at_ms"]`, `non_negative_cols` (`last_fencing_token`, `local_unpushed_count`, `attempt`), `reject_stale_monotonic_cols: ["last_fencing_token"]` on `wc_strands`, `require_lease_prefix: { lease_prefix: "lease:wc_strand:", token_field: "last_fencing_token" }` on `wc_strands`, `target_node_checks` (`wc_strands.head_entry_id` and `base_entry_id`, stored as full `wc_entry:<EntryId>` node IDs, must exist with tag `wc.entry`), `reject_untrusted_provenance: true`. | `[HEAD]` + `GAP-04` |
| `policy:tag_rules` | `TagNamespaceRule` restricting `wc_kind:`, `wc_tag_kind:`, `wc_verdict:`, `wc_repo:`, `wc_state:` (`max_per_node: 1`, exact `syntax_regex`, `applies_to_kinds`). | `[HEAD]` |
| `policy:node_rules` | `wc.state`, `wc.entry`, `wc.tag`: `create_only: true`, `forbid_delete: true`, `immutable_tags: true`, `reject_provenance: ["untrusted_data"]`; `field_equals_caller: ["author"]` on `wc.entry` and `["attestor"]` on `wc.tag`. `wc.tag` `body_field_bindings` on `/binding/payload/kind`: `proof_receipt` requires tag `wc_tag_kind:proof_receipt` + edge `wc.tags_state`; `proof_revocation` requires tag `wc_tag_kind:proof_revocation` + edge `wc.supersedes_tag -> wc_tag:<revoked_tag_id>`; `review_verdict` requires tag `wc_tag_kind:review_verdict` + edge `wc.reviews_entry -> wc_entry:<entry_id>` (blocking raw-commit tag/edge omission). `wc.label`: `role_gated_fields: { "predicate": "admin" }`, `role_gated_tags: { "wc_guarded": "admin" }` (checks `has != had` across `PutNode`/`AddTags`/`RemoveTags`), `forbid_delete: true`, `require_lease_prefix: { lease_prefix: "lease:wc_label:", strip_id_prefix: "wc_label:", token_field: "last_fencing_token" }`. Selector `kinds: ["wc_guarded"]` (so unguarded labels such as `upstream` updated by `import` are not blocked): `json_schema` enforcing `predicate.require_conflict_free: { "const": true }` (because `require_true_fields` checks top-level keys only at `[HEAD]`), and `RequireReferencedNodeRule` evaluated on initial creation or whenever `head_entry_id`/`head_state_id` changes (so `Admin` can tighten `predicate` without re-proving the existing head; with `id_prefix` `"wc_entry:"` / `"wc_state:"` / `"wc_tag:"`, `distinct: true`, `cover_self_array` over `/predicate/required_proofs`, `min_count_from_self_ptr` over `/predicate/review/min_approvals`, `forbid_incoming_edge_kind: "wc.supersedes_tag"` emitting `Precondition::NoIncomingEdge`). | `[HEAD]` + `GAP-01`, `GAP-03`, `GAP-04` |
| `policy:edge_rules` | All 9 Plane 2 edge kinds: `require_src_exists: true`, `require_dst_exists: true`, `require_src_new: true`, `require_dst_prior_or_earlier: true`, `forbid_delete: true`. `wc.reviews_entry` (emitted on `ReviewVerdict` tags, keeping `wc.tags_entry` open for author-written `Cost`/`Outcome` tags): `forbid_self_target_owner: true`, `check_controller_conflict: true` (bidirectional). `wc.supersedes_tag`: `require_caller_owns_dst_or_role: "admin"` (blocks workers from revoking a verifier's `ProofReceipt` or superseding another reviewer's `ChangesRequested`). `wc.label_head`: `require_src_exists: true`, `require_dst_exists: true` (mutable on `Label` advance). | `[HEAD]` + `GAP-01`, `GAP-02`, `GAP-03` |
| `policy:state_machine` | `wc.label` guarded by `wc_guarded`: `require_field_if_tag` requiring non-empty top-level `witness` (paired with `policy:node_rules` `json_schema` and `RequireReferencedNodeRule` above for nested `predicate.require_conflict_free` and non-empty witness coverage). | `[HEAD]` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`LabelPredicate` enforcement split (`Store` vs. promoter):** To keep
`imp state` $O(1)$ and domain-free (no unbounded graph walks, globbing over
file blobs, or 3-way merge recomputation), promotion checks partition cleanly
between `DeclarativePolicyEngine` (enforced on every raw `/api/v1/commit`) and
the `allowed_write_principals`-gated `converge` promoter:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `LabelPredicate` Clause | Enforced in `imp state` (`policy:*` + `GAP-03`/`GAP-04`) | Enforced by `converge` Promoter (`allowed_write_principals`) |
|---|---|---|
| Caller authorization & active `lease:wc_label` fence | **Yes** (`allowed_write_principals` + `require_lease_prefix`) | Yes |
| `predicate` & `wc_guarded` immutability for non-`Admin` | **Yes** (`role_gated_fields`, `role_gated_tags`) | N/A |
| `head_entry_id` exists, `head_entry.state_id == head_state_id`, `conflict_count == 0` | **Yes** (`RequireReferencedNodeRule`, `id_prefix`) | Yes |
| `required_proofs` coverage (distinct, `(state_id, suite_hash, env_hash)`, `verdict == Pass`, `owner ∈ allowed_attestors`, `max_age_ms`, `max_clock_skew_ms`, `expires_at_ms`, `allow_skipped_checks`, unrevoked) | **Yes** (`cover_self_array` + `Precondition::NoIncomingEdge`; `allow_skipped_checks` checked when `false` via `checks_skipped == 0`) | Yes (also checks `s_before == s_after` and `receipt_sha256`) |
| `ReviewVerdict` authenticity, non-self/controller conflict, `min_approvals` distinct tags, unrevoked, `wc.reviews_entry` edge | **Yes** (`body_field_bindings`, `wc.reviews_entry`, `min_count_from_self_ptr`, `distinct`, `NoIncomingEdge`) | Yes |
| `MechanicalJoinOfApproved` `Join` author in `allowed_promoters` & `parents[0] == prev_entry_id` | **Yes** (`owner_in_self_ptr` on `head_entry` when `kind.type == "join"` and not directly approved) | **Yes** (also enforces `DirectOnHead` on every candidate `c_i` and constructs/recomputes the 3-way merge `state_id`) |
| `require_fast_forward` (unbounded `parent_ancestors` walk) | No (avoids unbounded BFS in `Store`) | **Yes** |
| `ProtectedPathRule` (glob match over full `diff(prev, head)`) | No (requires Plane 1a tree diff) | **Yes** |
| `block_on_changes_requested` & `collapse_by_controller` across all incoming reviews | No (requires scanning/grouping all `wc.reviews_entry` tags + `owned_agent_controller` identities; `pub(super)` in `packages/store/src/policy/engine.rs` at `[HEAD]`, expose `pub` in `M1` if called directly) | **Yes** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 5. Minimal Operation Algebra and Agentic Boundary

### 5.1 Core Trait and Error Taxonomy (10 Operations)

The Work Calculus exposes exactly **10 operations** (with `claim`/`release` and
`export`/`import` paired as symmetric lifecycle and boundary operations). Every
operation takes a single typed request struct so callers never pass long
positional argument lists. Every mutating request carries an optional
`client_op_id: Option<String>` (`1..=128` bytes, matching
`MAX_CLIENT_OP_ID_LEN`) for idempotent retry, except `ExportReq`, which requires
a non-empty `client_op_id: String` because `export` is `DoorClass::OneWay`.

```rust
#[async_trait]
pub trait WorkCalculus: Send + Sync {
    // 1. Create an isolated Strand cursor (and optional workspace) at an Entry.
    async fn fork(&self, req: ForkReq) -> Result<StrandHandle, WcError>;

    // 2. Auto-snapshot workspace and append a Step entry (local or shared).
    async fn step(&self, req: StepReq) -> Result<StepReceipt, WcError>;

    // 3. Append a compensating Revert entry restoring an ancestor's StateId.
    async fn revert(&self, req: RevertReq) -> Result<EntryReceipt, WcError>;

    // 4. Append a state-preserving Summarize entry (and/or publish a local milestone).
    async fn summarize(&self, req: SummarizeReq) -> Result<EntryReceipt, WcError>;

    // 5. Deterministically merge 1+k entries into a Join entry (0 LLM calls).
    async fn join(&self, req: JoinReq) -> Result<JoinReceipt, WcError>;

    // 6. Attach an immutable state-bound or entry-bound Tag (or revocation).
    async fn tag(&self, req: TagReq) -> Result<TagReceipt, WcError>;

    // 7. Bounded, ACL-filtered lookup of prior attempts and active claims.
    async fn query_prior_attempts(
        &self,
        req: PriorAttemptsQuery,
    ) -> Result<PriorAttemptsPage, WcError>;

    // 8. Acquire/renew or release scoped coordination claims and fenced leases.
    async fn claim(&self, req: ClaimReq) -> Result<ClaimReceipt, WcError>;
    async fn release(&self, req: ReleaseReq) -> Result<(), WcError>;

    // 9. Batch-merge, verify, bisect, and CAS-advance a guarded Label.
    async fn converge(&self, req: ConvergeReq) -> Result<ConvergeReport, WcError>;

    // 10. Linearize across an external VCS boundary (OneWay export / idempotent import).
    async fn export(&self, req: ExportReq) -> Result<ExportReceipt, WcError>;
    async fn import(&self, req: ImportReq) -> Result<ImportReceipt, WcError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WcError {
    NotFound { kind: &'static str, id: String },
    MissingAncestor { entry_id: EntryId, missing: Vec<EntryId> },
    InvalidAnchor { head: EntryId, anchor: EntryId },
    NotAnAncestor { head: EntryId, target: EntryId },
    PreconditionFailed { target: String, detail: String },
    LeaseLost { lease_id: String, expected_token: u64 },
    ScopeLocked {
        scope_key: String,
        holder_principal: String,
        expires_at_ms: i64,
    },
    IdempotencyConflict { client_op_id: String },
    EffectOutcomeUnknown { client_op_id: String },
    PermissionDenied { reason: String },
    PredicateFailed { label_id: String, reasons: Vec<String> },
    BaselineRed { label_id: String, base_state: StateId, failing_check: String },
    WorkspaceMutatedDuringVerify { before: StateId, after: StateId },
    ScrubFailed { findings: Vec<String> },
    TaintViolation { reason: String },
    LineageExpired { segment_sha256: Digest },
    PayloadTooLarge { actual_bytes: usize, max_bytes: usize },
    Validation { reason: String },
    Adapter { adapter: String, retryable: bool, detail: String },
    Store(CommitError),
}
```

### 5.2 Request / Response Types (Key Fields)

```rust
pub enum ContextInheritance { Inherit, Fresh }
pub enum MaterializeMode { Eager, Lazy }
pub enum PublishTier { Local, Shared }
pub enum ClaimAction { Acquire, Renew }

pub struct ForkReq {
    pub repo_id: RepoId,
    pub strand_id: StrandId,
    pub from_entry_id: EntryId,
    pub context: ContextInheritance,
    pub mode: CoordinationMode,
    pub speculative_group: Option<SpeculativeGroup>,
    pub publish_tier: PublishTier, // default: Local
    pub materialize: MaterializeMode,
    pub scope_id: Option<String>,
    pub holder_boot_id: String,
    pub client_op_id: Option<String>,
}

pub struct StepReq {
    pub strand_id: StrandId,
    pub expected_head: EntryId,
    pub strand_fencing_token: u64,
    pub origin: StepOrigin,
    pub summary: String,
    pub effects: Vec<ExternalEffectRef>,
    pub trace_blob_ref: Option<TraceBlobRef>,
    pub publish: Option<PublishTier>, // overrides strand default when Some
    pub client_op_id: Option<String>,
}

pub struct RevertReq {
    pub strand_id: StrandId,
    pub expected_head: EntryId,
    pub strand_fencing_token: u64,
    pub reverts_to: EntryId,
    pub reason_code: RevertReason,
    pub summary: String,
    pub record_failure_tag: bool, // default: true (attaches `Outcome::Failed` to `failed_tip`)
    pub client_op_id: Option<String>,
}

pub struct SummarizeReq {
    pub strand_id: StrandId,
    pub expected_head: EntryId,
    pub strand_fencing_token: u64,
    pub anchor: Option<EntryId>, // None compacts from root
    pub constructed_from: Option<EntryId>,
    pub strategy: String,
    pub summary: String,
    pub publish_to_shared: bool, // replicates local segment as milestone if unpushed
    pub client_op_id: Option<String>,
}

pub struct JoinReq {
    pub strand_id: StrandId,
    pub expected_head: EntryId,
    pub strand_fencing_token: u64,
    pub others: Vec<EntryId>,     // 1..=MAX_JOIN_OTHERS (16), distinct, excludes `expected_head`
    pub summary: Option<String>,  // None => `SummaryStatus::Mechanical`
    pub client_op_id: Option<String>,
}

pub struct TagReq {
    pub repo_id: RepoId,
    pub scope_id: Option<String>,
    pub binding: TagBinding,
    pub client_op_id: Option<String>,
}

pub struct PriorAttemptsQuery {
    pub repo_id: RepoId,
    pub base_entry_id: Option<EntryId>, // enables merge-base lineage-union overlap
    pub paths: Vec<String>,             // exact or directory prefix ("packages/foo/")
    pub symbols: Vec<String>,
    pub outcomes: Vec<AttemptOutcome>,  // empty => all outcomes
    pub since_ms: Option<i64>,
    pub exclude_strand: Option<StrandId>,
    pub include_active_claims: bool,
    pub limit: usize,                   // clamped 1..=100 (default 20)
    pub max_tokens_budget: usize,       // clamped 64..=8_192 (default 1_000)
    pub cursor: Option<String>,
}

pub struct ClaimReq {
    pub repo_id: RepoId,
    pub strand_id: StrandId,
    pub action: ClaimAction,
    pub scopes: Vec<String>,       // normalized paths, globs, or `sym:...`
    pub mode: CoordinationMode,    // raised to `max` with matching `PathCoordRule`
    pub ttl_ms: Option<i64>,       // clamped [5_000, 300_000]
    pub holder_boot_id: String,
    pub existing_tokens: BTreeMap<String, u64>, // required when `action == Renew`
    pub client_op_id: Option<String>,
}

pub struct ReleaseReq {
    pub repo_id: RepoId,
    pub strand_id: StrandId,
    pub scopes: Vec<String>,
    pub holder_boot_id: String,
    pub fencing_tokens: BTreeMap<String, u64>,
    pub client_op_id: Option<String>,
}

pub struct ConvergeReq {
    pub repo_id: RepoId,
    pub label: LabelName,
    pub candidates: Option<Vec<EntryId>>, // None => dequeue up to `predicate.max_batch_size`
    pub holder_boot_id: String,
    pub max_cas_retries: u32,             // default 3
    pub client_op_id: Option<String>,
}

pub struct ExportReq {
    pub repo_id: RepoId,
    pub entry_id: EntryId,
    pub base_entry_id: EntryId,
    pub adapter: String,                  // e.g. "git", "github_pr", "patch_bundle", or downstream
    pub target: String,                   // e.g. remote branch or existing external change ID
    pub mode: ExportMode,                 // Draft | MailForReview | PushLanded
    pub holder_boot_id: String,
    pub client_op_id: String,             // mandatory (DoorClass::OneWay)
}

pub enum ExportMode { Draft, MailForReview, PushLanded }

pub struct ImportReq {
    pub repo_id: RepoId,
    pub adapter: String,
    pub external_rev: String,
    pub target_label: LabelName,          // default: "upstream"
    pub client_op_id: Option<String>,
}

// Response types (all mutating operations except `release` include `deduped: bool`).
pub struct StrandHandle {
    pub strand_id: StrandId,
    pub head_entry_id: EntryId,
    pub state_id: StateId,
    pub fencing_token: u64,
    pub workspace_uri: Option<String>,
    pub deduped: bool,
}

pub struct OverlapNotice {
    pub peer_strand_id: StrandId,
    pub scope_key: String,
    pub via_merge_base_drift: bool,
}

pub struct StepReceipt {
    pub entry_id: EntryId,
    pub state_id: StateId,
    pub published_tier: PublishTier,
    pub overlaps: Vec<OverlapNotice>,
    pub deduped: bool,
}

pub struct EntryReceipt {
    pub entry_id: EntryId,
    pub state_id: StateId,
    pub auto_snapshot_entry_id: Option<EntryId>,
    pub failure_tag_id: Option<TagId>,
    pub unreversed_effects: Vec<String>,
    pub unreversed_effects_count: u32,
    pub unreversed_effects_blob_ref: Option<BlobRef>,
    pub deduped: bool,
}

pub struct JoinReceipt {
    pub entry_id: EntryId,
    pub state_id: StateId,
    pub conflict_count: u32,
    pub conflicts_sample: Vec<ConflictSummary>,
    pub summary_status: SummaryStatus,
    pub deduped: bool,
}

pub struct TagReceipt {
    pub tag_id: TagId,
    pub created: bool,
    pub deduped: bool,
}

pub struct PriorAttemptItem {
    pub entry_id: EntryId,
    pub state_id: StateId,
    pub author: String,
    pub outcome: Option<AttemptOutcome>,
    pub failure_class: Option<FailureClass>,
    pub matched_keys: Vec<String>,
    pub summary: String,
    pub trace_blob_ref: Option<TraceBlobRef>, // handle only; never raw bytes
    pub created_at_ms: i64,
}

pub struct PriorAttemptsPage {
    pub items: Vec<PriorAttemptItem>,
    pub active_overlaps: Vec<OverlapNotice>,
    pub estimated_tokens: usize,
    pub next_cursor: Option<String>,
}

pub struct ClaimReceipt {
    pub fencing_tokens: BTreeMap<String, u64>, // canonical scope_key -> token
    pub expires_at_ms: i64,
    pub overlaps: Vec<OverlapNotice>,
    pub deduped: bool,
}

pub struct PeeledCandidate {
    pub entry_id: EntryId,
    pub failure_class: FailureClass,
    pub interacting_entries: Vec<EntryId>,
    pub outcome_tag_id: TagId,
    pub conflict_entry_id: Option<EntryId>,
}

pub struct ConvergeReport {
    pub advanced: bool,
    pub new_head_entry_id: Option<EntryId>,
    pub new_head_state_id: Option<StateId>,
    pub generation: u64,
    pub landed: Vec<EntryId>,
    pub peeled: Vec<PeeledCandidate>,
    pub deferred: Vec<EntryId>,
    pub proof_cache_hits: u32,
    pub deduped: bool,
}

pub struct ExportReceipt {
    pub external_id: String,
    pub external_url: Option<String>,
    pub status: ExternalSyncStatus,
    pub tag_id: TagId,
    pub deduped: bool,
}

pub struct ImportReceipt {
    pub entry_id: EntryId,
    pub state_id: StateId,
    pub created: bool,
    pub deduped: bool,
}
```

### 5.3 Formal Contract Table (Preconditions, Postconditions, Idempotency, Failures)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Operation | Preconditions | Postconditions (Atomic Commit) | Idempotency | Failure Modes |
|---|---|---|---|---|---|
| 1 | `fork` | `from_entry_id` exists and is readable by caller; `strand_id` unused (`TableVersion { expected: 0 }`); if `speculative_group` set, active group count `< max_strands`. | Acquires `lease:wc_strand:<strand_id>` (`fencing_token = 1`); inserts `wc_strands` row (`head = base = wc_entry:<from_entry_id>`, `pending_fresh_context = (context == Fresh)`, `silent: true`). Creates **zero** `wc.entry` nodes. If `Eager`, materializes `state(from_entry_id)` into an isolated workspace directory. | `client_op_id` returns existing `StrandHandle` with `deduped: true`. | `NotFound`, `PreconditionFailed`, `PermissionDenied`, `Validation`, `IdempotencyConflict`. |
| 2 | `step` | Caller holds active `lease:wc_strand:<id>` at `strand_fencing_token`; `strand.head == expected_head`; for any touched path with `effective_mode == Exclusive` and `OnFirstMutation`, caller holds active `lease:wc_scope:<hash>` (or re-verifies/re-acquires an active lease held by a `SpeculativeGroup` sibling); `trace_blob_ref` satisfies §4.8 taint rules; body `<= 16 KiB` after Plane 1a spills. | Auto-snapshots workspace into Plane 1a (writes missing blobs/trees *before* commit); computes `Footprint`; consumes `pending_fresh_context` (setting `fresh_context = true` and clearing the column to `false`); spills overflow `effects` to Plane 1a `effects_blob_ref`; commits `wc.state` (if new) + `wc.entry` (`Step`) + edges + `wc_strands` cursor update + `wc_touch_index` (in target tier: local sidecar or shared `Store`) in one atomic batch. Updates `wc_claims` footprint; on `Advisory` overlap with a peer (including merge-base drift), emits `wc.overlap.detected` without blocking. | `client_op_id` deduplicates commit; repeated call without `client_op_id` creates a distinct `EntryId` (Law 1). | `LeaseLost`, `PreconditionFailed`, `ScopeLocked`, `TaintViolation`, `PayloadTooLarge`, `MissingAncestor`, `IdempotencyConflict`. |
| 3 | `revert` | Active `lease:wc_strand:<id>`; `strand.head == expected_head`; `reverts_to ∈ parent_ancestors(expected_head)`. | If workspace is dirty, first auto-snapshots a `Step` `d` (so dirty bytes are never lost) and sets `failed_tip = d`, else `failed_tip = expected_head`. Collects all `DoorClass::OneWay` `effects` (including `effects_blob_ref`) in `span(reverts_to, failed_tip)` into `unreversed_effects` (spilling `> 32` to Plane 1a `unreversed_effects_blob_ref`). Commits `Revert` entry (`parents = [failed_tip]`, `context_parent = Some(failed_tip)`, `state_id = state(reverts_to)`) + optional `Outcome::Failed` `Tag` on `failed_tip` + `wc_attempt_index` + `wc_strands` update. On `Local` strands (unless `scope_id` forbids), publishes a closed failure record to the shared `Store` preserving `INV-WC-20` and lifting all `OneWay` `effects` from each covered local span: when `req.reverts_to` is already shared (either `S0` or an earlier shared ancestor), emits milestone `Step` `F` (`parents = [S0]`, `state_id = state(failed_tip)`, `local_lineage = Some(S0..failed_tip)`), `Outcome::Failed` `Tag` on `F`, and shared `Revert` `R` (`parents = [F]`, `reverts_to = req.reverts_to`, `state_id = state(req.reverts_to)`); when `req.reverts_to` is an unpushed local entry `L_r`, first emits milestone `M_r` for `S0..L_r`, then `F` (`parents = [M_r]`, `local_lineage = Some(L_r..failed_tip)`), `Outcome::Failed` on `F`, and `R` (`parents = [F]`, `reverts_to = M_r`). Materializes `state(reverts_to)` into workspace. | `client_op_id` returns same `EntryReceipt`; re-materializing an already-matching workspace is a no-op. | `LeaseLost`, `PreconditionFailed`, `NotAnAncestor`, `NotFound`, `IdempotencyConflict`. |
| 4 | `summarize` | Active `lease:wc_strand:<id>`; `strand.head == expected_head`; `anchor ∈ context(expected_head) ∪ {None}`; if `constructed_from` is `Some(c)`, `c` exists. | If workspace is dirty, first auto-snapshots a `Step` `d` (preserving `INV-WC-03`). Locally (or when `expected_head` is already shared), appends `Summarize` with `state_id == state(head)` and `context_parent = anchor`. If `publish_to_shared` and unpushed local entries `S0..L_n` exist: uploads compressed `local_lineage` segment blob + `state(L_n)` blobs/manifest, lifting all `DoorClass::OneWay` `effects` from `span(S0, L_n)` into `effects` / Plane 1a `effects_blob_ref`; when `state(L_n) != state(S0)`, commits shared milestone `Step` `M` (`parents = [S0]`, `state_id = state(L_n)`, `local_lineage = Some(S0..L_n)`), and if `req.anchor` is strictly older than `S0` (or `None`) or `req.constructed_from` is `Some(c)` (where `c` must exist in the shared `Store`, else `MissingAncestor`), appends a `Summarize` entry `Z` over `M` (`parents = [M]`, `state_id = state(M)`, `context_parent = req.anchor` if shared/`None` else `Some(S0)`, `constructed_from = req.constructed_from`) in the same atomic commit; when `state(L_n) == state(S0)`, commits `Summarize` directly over `S0` (anchoring at `Some(S0)` if `req.anchor` is local, with `local_lineage` and lifted `effects`), preserving `INV-WC-07`. Resets `local_unpushed_count = 0`. | `client_op_id` returns same `EntryReceipt`; already-published `local_lineage` is skipped. | `LeaseLost`, `PreconditionFailed`, `InvalidAnchor`, `MissingAncestor`, `TaintViolation`, `PayloadTooLarge`. |
| 5 | `join` | Active `lease:wc_strand:<id>`; `strand.head == expected_head`; `1 <= others.len() <= MAX_JOIN_OTHERS` (`16`), distinct, all exist and readable; no duplicate of `expected_head`; compatible `TreeMode` (all `Full`, or all `Overlay` sharing `(adapter, base_external_rev)` after any prior `Materializer` rebase). | If workspace is dirty, first auto-snapshots a `Step`. Computes **lowest common ancestors (LCAs)** (deepest shared ancestors in `parents`) across `expected_head` and `others` (recursively combining multiple LCAs on criss-cross merges). Runs deterministic `MergeDriver` pipeline (hash equality -> line 3-way -> configured AST 3-way -> `TreeMerge` conflict). Commits `wc.state` + `Join` entry (`parents = [head, others...]`, `context_parent = Some(head)`, `summary_status = Mechanical` if `summary.is_none()`) + edges + `wc_strands` update. **Never** fails on file conflicts; **never** calls an LLM or verifier. | `client_op_id` returns same `JoinReceipt`; `StateId` is deterministic for identical inputs and `merge_driver`. | `LeaseLost`, `PreconditionFailed`, `NotFound`, `Validation`, `PermissionDenied`. (Never `Conflict`.) |
| 6 | `tag` | Target `wc.state` or `wc.entry` exists; caller authorized for tag kind (`ProofReceipt` attestor / `ReviewVerdict` non-self & non-shared-controller); for `ReviewVerdict`, `bound_state_id == target.state_id`; for `ProofReceipt`, `expires_at_ms <= verified_at_ms + 7 d` and `receipt_sha256` valid; if `supersedes`/`revoked_tag_id` set, target `wc.tag` exists and caller equals `target.owner` or holds `Admin`+. | Computes content-addressed `tag_id` with `attestor = caller`. Commits `wc.tag` (`expected: 0`) + `wc.tags_state` (or `wc.tags_entry`, plus `wc.reviews_entry` for `ReviewVerdict`) + optional `wc.supersedes_tag` + silent update to `wc_proof_index` / `wc_attempt_index` / `wc_external_refs`. | Content-addressed `tag_id` + `client_op_id`: if identical `wc_tag:<tag_id>` already exists, returns existing `TagReceipt` with `created: false`. | `NotFound`, `PermissionDenied`, `Validation`, `PayloadTooLarge`, `IdempotencyConflict`. |
| 7 | `query_prior_attempts` | Caller authenticated; `repo_id` valid; `paths.len() + symbols.len() <= 64`. | Pure read (zero writes). Queries `wc_touch_index` (prefix via `FilterOp::Gte` + `Lt`), `wc_attempt_index`, and (if `include_active_claims`) `wc_claims` with `expires_at_ms > now_ms`; for private scopes pre-`GAP-06`, queries `query_tagged_page`. If `base_entry_id` is set, expands overlap to the **lineage union** (paths changed since each candidate's LCA with `base_entry_id`). Hydrates `wc.entry`/`wc.tag` in `<= 64`-read `StoreRead::Snapshot` batches through `ReadAuthorizer`. Orders deterministically by `(relevance_tier, created_at_ms DESC, entry_id DESC)`, truncating at `limit` and `max_tokens_budget` with `next_cursor`. Returns zero raw transcript bytes. | Pure, read-only, deterministic for a fixed `Store` snapshot. | `Validation`, `PermissionDenied`. |
| 8 | `claim` / `release` | `strand_id` exists; caller holds `lease:wc_strand:<id>`; for `Renew`/`release`, `fencing_tokens` and `holder_boot_id` match active lease. | `claim`: maps each scope to canonical matching `PathCoordRule.pattern`s, computes `effective_mode`, sorts `Exclusive` `scope_hash`es ascending, acquires/renews `lease:wc_scope:<hash>` (releasing all newly acquired leases in reverse order on first conflict), and writes `wc_claims` (`silent: true`). For `Advisory`, writes `wc_claims` only and returns current overlapping claims. `release`: expires each `lease:wc_scope:<hash>` in place (`expires_at_ms = 0`, `holder_boot_id = ""`, never `DeleteNode`) and deletes `wc_claims` row (`silent: true`). | `claim` with `client_op_id` deduplicates; `release` of an already-released lease with matching token returns `Ok(())`. | `ScopeLocked`, `LeaseLost`, `PreconditionFailed`, `Validation`. |
| 9 | `converge` | Caller authorized to advance `wc_label:<repo>:<label>` (and in `predicate.allowed_promoters` when `MechanicalJoinOfApproved`); acquires `lease:wc_label:<repo>:<label>` (and any `OnConverge` `Exclusive` `wc_scope` leases for candidate paths, sorted ascending). | Executes the 6-stage deterministic algorithm in §5.4. Advances `wc.label` atomically (`generation + 1`, `PromotionWitness`, replaces `wc.label_head` edge, emits `wc.label.advanced`) iff winning set is non-empty and satisfies Law 4. Tags peeled candidates with `Outcome::Peeled` and emits `wc.converge.peeled`. Releases `wc_label` lease in place on exit. | `client_op_id` deduplicates; already-landed candidates (`c ∈ {label.head} ∪ parent_ancestors(label.head)`) are skipped as no-ops; retries reuse cached `ProofReceipt`s. | `LeaseLost`, `ScopeLocked`, `BaselineRed`, `PredicateFailed`, `WorkspaceMutatedDuringVerify`, `PreconditionFailed` (after `max_cas_retries`). |
| 10 | `export` / `import` | `export`: `entry_id` and `base_entry_id` exist, `conflict_count == 0`, scrub gate passes (zero secrets, zero `TraceRestricted` payloads embedded), caller holds `DoorClass::OneWay` authorization, `client_op_id` non-empty. `import`: caller authorized for `target_label`; `adapter` registered. | `export`: acquires `lease:wc_export:<key>`, calls `reserve_op(client_op_id)`, invokes `EdgeAdapter::export` (renewing `op_dedupe` and lease at `TTL / 3`) with `diff(base.state, entry.state)`, `entry.summary`, and `Entry-Id:` / `State-Id:` trailers, calls `complete_op` (or `fail_op_unknown` on ambiguous timeout), attaches `ExternalRef` `Tag`, marks `lease:wc_export` `status:completed` when `Landed` (or releases it in place without `status:completed` when `Draft`/`Mailed`), emits `wc.export.completed`. `import`: checks `wc_external_refs` for `(repo_id, adapter, Imported, external_rev)`; if absent, snapshots external tree into `StateId`, and atomically commits `Step(ExternalImport)` + `ExternalRef` `Tag` + `wc_external_refs` row guarded by `Precondition::TableVersion { table: "wc_external_refs", pk, expected: 0 }` (on `PreconditionFailed`, re-reads `wc_external_refs` and returns the existing `EntryId` with `created: false`), then CAS-advances `target_label`. | `export`: `op_dedupe` + `lease:wc_export`; on `Unknown`, returns `EffectOutcomeUnknown` and polls `EdgeAdapter::status` instead of re-sending. `import`: exact no-op returning existing `EntryId` when `(repo_id, adapter, external_rev)` already exists (including concurrent calls targeting distinct `target_label`s). | `ScrubFailed`, `TaintViolation`, `EffectOutcomeUnknown`, `LeaseLost`, `PermissionDenied`, `PreconditionFailed`, `Adapter`, `IdempotencyConflict`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Pure read-only projections (outside the 10-op surface):** Clients compute
`history(entry_id)`, `context(entry_id)`, `hydrate_segment(local_lineage)`, and
`extract_trajectory(base_entry_id, head_entry_id)` directly from bounded
`StoreRead::Snapshot` and `Blob` reads with zero new `Store` RPCs.
`extract_trajectory` returns the deterministic tuple
`(base_state, failed_attempts, winning_entries, winning_diff, proof_tags,
context_epochs, trace_blob_refs)`, skipping or marking `TraceReadOutcome` for
any expired or restricted trace blob so evaluation/training extraction (`P5`)
never leaks `TraceRestricted` data.

### 5.4 Deterministic `converge` Algorithm (Batch, Baseline-Red, and Interaction Bisect)

Given label $L$ at `(base_entry, base_state, version v)` and ordered eligible
candidates $C = [c_1, \dots, c_n]$
($1 \le n \le L.\text{predicate.max\_batch\_size}$,
ordered by `(priority ASC, enqueued_at_ms ASC, entry_id ASC)`):

<!-- disableFinding(LINE_OVER_80) -->

1.  **Pre-check:** Drop candidates already in
    `{base_entry} ∪ parent_ancestors(base_entry)`. Reject (peel with
    `FailureClass::PolicyRejected`) any candidate failing **`DirectOnHead`**
    `ReviewRequirement` (even when `L.predicate.review.mode` is
    `MechanicalJoinOfApproved`, so an externally submitted `Join` entry cannot
    bypass review with an unverified `state_id`), `ProtectedPathRule`, or
    lacking a required `OnConverge` `wc_scope` lease. If no candidates remain,
    return `ConvergeReport` with `advanced: false`.
2.  **Speculative mechanical merge:** Compute the combined `TreeMerge` locally
    (in memory, without committing intermediate `Join` nodes) across
    `base_entry` and each remaining $c_i$ in order (first pre-materializing any
    `TreeMode::Overlay` delta onto `base_state`'s `base_external_rev` via
    `Materializer`). If adding $c_i$ produces `conflict_count > 0`, exclude
    $c_i$ immediately from the batch, record its conflicted `Join` entry, tag
    $c_i$ with `Outcome::Peeled(TextualConflict)`, and continue with the
    remaining candidates (catching both overlapping-file and diverged-base
    disjoint-authored-file textual conflicts before spending verifier compute).
    Let $M = [m_1, \dots, m_k]$ ($k \le 16$) be the conflict-free batch. If $M$
    is empty, return `ConvergeReport` with `advanced: false`. If $k = 1$ and
    `base_entry ∈ parent_ancestors(m_1)`, set $e_M = m_1$ and
    $s_M = \text{state}(m_1)$ (fast-forward; `0` new `Join` nodes). Otherwise,
    construct a **single multi-parent `Join`** entry $e_M$ authored by the
    promoter with `parents = [base_entry, m_1, ..., m_k]`,
    `context_parent = Some(base_entry)`, and combined state $s_M$ (so
    `parents[0] == prev_entry_id` always holds for `MechanicalJoinOfApproved`,
    matching Proof A's `0..2` new nodes per batched promotion).
3.  **Proof-cache lookup:** For every `RequiredProof` in `L.predicate`, query
    `wc_proof_index` for `(s_M, suite_hash, env_hash, Pass)` and verify the
    underlying `wc.tag` against `INV-WC-10` and `INV-WC-11`. If all pass, jump
    to stage 6.
4.  **Full-suite verification:** Materialize $s_M$, confirm `s_before == s_M`,
    run missing required suites, confirm `s_after == s_M` (else fail with
    `WorkspaceMutatedDuringVerify`), and record `ProofReceipt` `Tag`s (both
    `Pass` and `Fail`). If `Timeout` or `InfraError`, retry once; if still
    transient, defer the batch without peeling candidates. If all pass, jump to
    stage 6.
5.  **Baseline-red probe and binary-search bisection:** Let $f$ be the first
    failing check name (sorted lexicographically).
    -   *5a. Baseline-red guard:* Check cached proof or run $f$ alone on
        `base_state`. If `base_state` fails $f$, emit
        `wc.converge.baseline_red`, peel **zero** candidates, and return
        `Err(WcError::BaselineRed)`.
    -   *5b. Prefix-bisect against a passing base:* Maintain a verified-on-$f$
        accepted list $W$ (initially `[]`, state `base_state`) and remaining
        list $R$ (initially $M$). The verifier is **never** invoked on a
        `StateId` with `conflict_count > 0`. On the first iteration,
        **re-test** $f$ on $\text{merge}(\text{base}, M)$ to confirm the
        stage-4 failure is reproducible; if it passes, abort bisection
        immediately, tag `InfraError`, defer $M$, and peel **zero** candidates.
        While $R$ is non-empty:
        -   On subsequent iterations (after peeling a `culprit`), first
            re-filter $R$ mechanically and sequentially in order against $W$
            plus the already-kept prefix of $R$ (matching stage 2, so every
            prefix $\text{merge}(\text{base}, W \mathbin{\Vert} R[0..=j])$ stays
            conflict-free): any $r \in R$ whose addition yields
            `conflict_count > 0` (for example, a candidate stacked on the peeled
            `culprit`) is excluded immediately without running the verifier and
            tagged `Outcome::Peeled(TextualConflict)` with
            `interacting_entries = [culprit]`. If $R$ is now empty, break.
            Then test $f$ on $\text{merge}(\text{base}, W \mathbin{\Vert} R)$;
            if it passes, set $W \leftarrow W \mathbin{\Vert} R$,
            $R \leftarrow []$, and break.
        -   Otherwise, binary-search the smallest index $j \in [0, |R|-1]$ such
            that $\text{merge}(\text{base}, W \mathbin{\Vert} R[0..j])$ passes
            $f$ and $\text{merge}(\text{base}, W \mathbin{\Vert} R[0..=j])$
            fails $f$ (at most $\lceil \log_2 |R| \rceil$ check runs). If any
            re-test of a previously failing `StateId` returns `Pass`, abort
            bisection as `InfraError` and defer without peeling.
        -   Set $W \leftarrow W \mathbin{\Vert} R[0..j]$, `culprit` $= R[j]$,
            $R \leftarrow R[j+1..]$.
        -   *5c. Classify single culprit vs. interaction conflict:* If $W$ is
            empty, classify `culprit` as `SingleCulpritTest`. Otherwise, form
            $s_c = \text{merge}(\text{base}, [\text{culprit}])$. If
            $s_c$ has `conflict_count == 0`, test $f$ on $s_c$; if it fails,
            classify as `SingleCulpritTest`. If $s_c$ passes $f$ (or has
            `conflict_count > 0`, meaning `culprit` structurally depends on
            $W$, in which case the verifier is skipped), `culprit` is an
            `InteractionConflict` with $W$: binary-search $W$ (at most
            $\lceil \log_2 |W| \rceil$ runs of $f$) to find the earliest
            $w_i \in W$ such that
            $s_i = \text{merge}(\text{base}, W[0..=i] \mathbin{\Vert} [\text{culprit}])$
            is conflict-free and fails $f$ (treating any conflicted $s_i$ as
            missing a prerequisite in $W$ and advancing the lower bound without
            invoking the verifier). If $i = 0$ and $s_0$ passes on re-test (or
            if $\text{merge}(\text{base}, W \mathbin{\Vert} [\text{culprit}])$
            passes on re-test), abort bisection as `InfraError` and defer
            without peeling. For $i > 0$, form
            $s_{\text{pair}} = \text{merge}(\text{base}, [w_i, \text{culprit}])$:
            if `conflict_count == 0` and $f$ fails on $s_{\text{pair}}$, record
            `interacting_entries = [w_i]`; otherwise (passes or conflicted),
            record `interacting_entries = W[0..=i]`. For $i = 0$, record
            `interacting_entries = [w_0]`. Tag `culprit` with `Outcome::Peeled`
            and emit `wc.converge.peeled`.
    -   *5d. Full re-verification of $W$:* If $W$ is empty, return
        `ConvergeReport` with `advanced: false`. Otherwise reconstruct $e_M$
        (single-candidate fast-forward or single multi-parent `Join` over
        `[base_entry, W...]`) and return to stage 3 with $M \leftarrow W$ so
        **every** required suite (not only $f$) passes on the exact final
        `StateId` of $W$ (reusing cached `Pass` tags for unchanged `StateId`s).
6.  **Atomic CAS promotion:** Commit `PatchNode` on `wc_label:<repo>:<label>`
    (`head_entry_id = e_M`, `head_state_id = s_M`, `prev_entry_id = base_entry`,
    `generation + 1`, `last_fencing_token`, `witness`), `DeleteEdge` old
    `wc.label_head` + `PutEdge` new `wc.label_head`, silent
    `wc_converge_queue` updates (`status = landed`), and
    `EmitEvent("wc.label.advanced")`, guarded by
    `Precondition::NodeVersion { id: label_id, expected: v }` and the active
    `lease:wc_label` fence (`Precondition::LeaseHeld` under `GAP-04`, or
    same-commit lease renew at `[HEAD]`), plus `Precondition::NoIncomingEdge`
    (`wc.supersedes_tag`) injected by `GAP-03` for every witnessed tag. On
    `PreconditionFailed`, retry from
    stage 1 up to `max_cas_retries`, reusing all cached `ProofReceipt`s.

<!-- enableFinding(LINE_OVER_80) -->

**Worst-case check bound:** For a batch of $k$ candidates with $1$ failing
candidate, stage 5 runs at most $1$ (baseline) $+ 1$ (confirm $M$ failure)
$+ \lceil \log_2 k \rceil$ (locate culprit) $+ 1$ (single-vs-interaction)
$+ \lceil \log_2 k \rceil + 1$ (isolate interacting partner) $+ 1$ (verify
remaining suffix) invocations of the single failing check $f$, plus $1$
full-suite run on $W$ (versus $k$ sequential full-suite runs when all $k$ pass,
where `converge` runs $1$ full-suite run total). Note: if a check is flaky
(passes the initial 5b confirmation re-test of $M$, or flips from `Fail` to
`Pass` on any re-tested `StateId` during 5b/5c), `converge` MUST abort
bisection, classify as `InfraError`, and defer rather than peeling an arbitrary
candidate.

### 5.5 Algebraic Properties

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Property | Formal Statement | Holds Strictly? |
|---|---|---|
| `summarize` state identity | $\text{state}(\text{summarize}(h, a)) = \text{state}(h)$ | Yes (when workspace is clean; dirty bytes first become a `Step`). |
| `revert` state restoration | $\text{state}(\text{revert}(h, r)) = \text{state}(r)$, while $h \in \text{ancestors}(\text{revert}(h, r))$ | Yes (state reverts; `Entry` DAG strictly grows). |
| `TreeMerge` cancellation | `A - A + B = B` and `A - B + A = A` | Yes (canonical multiset simplification). |
| `TreeMerge` commutativity | `canonical(A - B + C) = canonical(C - B + A)` | Yes on raw `TreeMerge` terms; line/AST `MergeDriver`s MUST be deterministic for a fixed input order, and `converge` fixes candidate order because 3-way text/AST merge is **not** universally associative across 3 overlapping edits. |
| `tag` commutativity | Inserting `Tag`s $t_1, t_2$ in either order yields the same $\mathcal{T}$ and identical `TagId`s | Yes (except when $t_2$ explicitly supersedes $t_1$, which requires $t_1$ first). |
| `fork` non-interference | `fork(e)` adds `0` nodes to $\mathcal{E}$ and leaves all existing `Strand`s unchanged | Yes. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.6 Algorithmic Core vs. Minimal Agentic Touch (3 Cognitive Moves)

Every deterministic rule executes in zero-LLM code. Actors (human or agent) are
invoked only where an algorithm cannot determine semantic intent, correctness
judgment, or conflict repair.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Workflow Area | Operations | Algorithmic Core (0 LLM Tokens, Always Enforced) | Minimal Agentic Touch |
|---|---|---|---|
| Workspaces & snapshots | `fork`, `step`, `revert` | CoW directory provisioning, auto-snapshot on boundary, canonical SHA-256 Merkle/HAMT hashing, exact file rollback, `unreversed_effects` collection, crash-recovery snapshot. | **None** for VCS mechanics. Actor produces edits/findings only (**Work**). |
| Overlap & coordination | `claim`, `release`, `step` | Path/symbol `Footprint` indexing, `effective_mode` lattice, sorted TTL lease acquisition/renewal/expiry, merge-base-aware `merge-tree` drift check, `wc.overlap.detected` wakeup, stale-strand reclaim. | Decide whether to split scope, defer, or continue speculatively on a genuine `Advisory` intent clash. |
| Merging & promotion | `join`, `converge`, `export`, `import` | LCA computation, 3-way/AST merge, first-class `TreeMerge` conflicts, `(StateId, SuiteHash, EnvHash)` proof cache, baseline-red probe, binary-search & interaction bisect, CAS `Label` advance, scrub gate, `op_dedupe` export/import. | Repair an irreducible conflict or isolated failing/interacting pair (**Resolve**). |
| Context & prior attempts | `summarize`, `query_prior_attempts` | Dual-pointer `context(e)` / `history(e)` traversal, bounded path/symbol/lineage-union lookup, `ReadAuthorizer` filtering, token-budget truncation, `local_lineage` compression. | Write the concise rationale explaining *why* a change works or *why* an attempt failed (**Summarize / Judge**). |
| Provenance, status & evals | `tag`, `extract_trajectory` | Live client-side status views over `table_revs` + SSE, causal `inputs(e)` lineage, `ProofReceipt`/`Cost`/`ExternalRef` attachment, deterministic 7-tuple `extract_trajectory` projection (§5.3), TTL/taint enforcement. | High-level goal decomposition, architectural/correctness `ReviewVerdict`, and human escalation (**Summarize / Judge**). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**The three cognitive moves exposed to an agent:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Cognitive Move | Exact Input Contract (Engine-Supplied) | Exact Output Contract (Actor-Produced) | Engine Operation Triggered |
|---|---|---|---|
| **1. Work** | Task specification, `context(head)`, bounded `PriorAttemptsPage` (default `<= 1_000` tokens), active `Advisory` overlaps, materialized workspace path. | File edits in workspace, findings, and optional `DoorClass`-gated tool calls (plus short step note). | `step` (or `revert` when abandoning a failed hypothesis). |
| **2. Summarize / Judge** | `diff(anchor.state, head.state)`, compacted `Entry` headers (not raw transcripts unless explicitly requested), `ProofReceipt` and `Outcome` `Tag`s. | Either a concise `summary` (`<= 4_096` bytes) explaining intent and rejected alternatives, OR a `ReviewVerdict` (`Approved \| ChangesRequested \| Comment`). | `summarize` (with `publish_to_shared`) or `tag(ReviewVerdict)`. |
| **3. Resolve** | Either a conflicted `Join` entry (`ConflictSummary` list + per-side `JoinSide` hunks + base), OR an `Outcome::Peeled` record (`culprit`, `interacting_entries`, `failing_check`, minimal diff, failure log). | Repaired conflict-free workspace state + concise explanation of the resolution. | `step(StepOrigin::Resolve)` (followed by fresh verification and review per `INV-WC-11`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Agents MUST NOT be required to run manual staging, branch-creation, stash,
rebase, lock-ordering, proof-cache lookup, batch-bisection, or workspace-cleanup
commands.

--------------------------------------------------------------------------------

## 6. Architectural Calls on the Five Design Tensions

Each decision below states one concrete call, its falsifiable revisit trigger,
and the rejected alternatives.

### T1 — Per-Task vs. Per-Path Coordination

-   **Decision:** **Hybrid lattice** combining a repository-level per-path
    `CoordPolicyNode` (`default_mode = Advisory`), a per-strand
    `CoordinationMode`, and a `SpeculativeGroup` sibling exemption, evaluated by
    `effective_mode` (§4.5), paired with continuous merge-base-aware
    `merge-tree` drift checks.
-   **Why:** MERGEGYM (`arXiv:2610.04779`) shows blanket scope-collision
    serialization inflates makespan by 65.0%, while static authored-file lists
    miss 47.3% (79/167) of textual conflicts caused by base-vs-merge-base drift.
    Meanwhile, Xu et al. (`arXiv:2607.04697`) show 41.7% cross-agent textual
    conflicts without coordination. Defaulting to `Advisory` + fast merge-tree
    replay (0.02 s median) avoids the 65.0% makespan penalty, while restricting
    `Exclusive` leases to rare singleton paths (such as `Cargo.lock` or
    sequential schema migrations) prevents wasted retries on known hotspots, and
    `SpeculativeGroup` preserves lock-free $k$-way exploration.
-   **Falsifiable revisit trigger:** Add automatic contention-driven escalation
    (promoting a path from `Advisory` to `Exclusive(OnConverge)`) only if, over
    a rolling 14-day window of `>= 200` `converge` candidates, a single
    unlisted path causes `> 20%` `TextualConflict` peels and manual
    `CoordPolicyNode` updates prove insufficient.
-   **Alternatives rejected:**
    -   *Per-task (per-strand) only:* Cannot lock `Cargo.lock` without
        serializing unrelated edits in the same task, and cannot prevent two
        `Speculative` tasks from repeatedly colliding on a singleton migration
        file.
    -   *Per-path `Exclusive` everywhere:* Reproduces the 65.0% makespan
        inflation and blocks $k$-way speculative races on the same module.
    -   *Dynamic auto-locking in v1:* Adds hidden, non-obvious state transitions
        and oscillation risk before baseline conflict telemetry exists.

### T2 — Mechanical vs. Active `Join`

-   **Decision:** **Strictly deterministic, mechanical `Join`.** `join` runs
    hash equality, line-level 3-way merge, and an optional deterministic AST
    3-way `MergeDriver` (such as Mergiraf), records any remaining conflict as a
    first-class `TreeMerge` value, sets `SummaryStatus::Mechanical` when no
    caller summary is supplied, and makes zero LLM, network, or verifier calls.
    Conflict repair and semantic summary writing execute as separate
    `Step(Resolve)` and `Summarize` entries.
-   **Why:** File trees admit deterministic algebraic merging; natural-language
    summaries and semantic conflict fixes do not. Keeping `join` pure makes it
    fast, replayable, testable, and safe inside `converge` stage 2 and
    `ReviewMode::MechanicalJoinOfApproved` (because zero unreviewed model edits
    can enter a `Join` entry).
-   **Falsifiable revisit trigger:** Never put an LLM inside `join` itself. If
    callers want single-call convenience, add a separate higher-level
    orchestrator helper (`join_and_resolve`) composed from `join` +
    `Step(Resolve)` + `tag`, preserving the distinct audit trail and
    `INV-WC-11` re-review boundary.
-   **Alternatives rejected:**
    -   *Active `Join` invoking an LLM/verifier inline:* Makes a core DAG
        primitive non-deterministic, slow, costly, and able to fail mid-merge;
        blurs mechanical merges with unreviewed agent edits, breaking
        `MechanicalJoinOfApproved`.
    -   *Hard-failing `Join` on conflict (no first-class conflicts):* Blocks
        headless workflows, leaves half-merged dirty working directories, and
        prevents recording a reproducible conflicted `StateId` to hand to a
        `Resolve` worker.

### T3 — Two-Tier Local-vs-Shared Snapshot Replication

-   **Decision:** **Two-tier replication by default** (`PublishTier::Local`),
    with opt-in `PublishTier::Shared` per `Strand` or per `step`.
    -   *Tier 1 (local worker sidecar):* Records every turn/operation boundary
        `Entry` and `StateId` (never every `write(2)` syscall) into a local
        sidecar `Store` and local object cache.
    -   *Tier 2 (shared `Store`):* Receives (a) `Summarize` milestones (with
        compressed `local_lineage` segment blob in Plane 1b), (b) compact
        `Revert` + `Outcome::Failed` headers immediately (so peers discover
        dead ends before a task finishes), (c) `Join`, `converge`, and
        `export`/`import` entries, (d) explicit `PublishTier::Shared`
        checkpoints (for mid-task handoff or peer `fork`), and (e) coalesced
        `silent: true` `wc_strands` / `wc_claims` footprint updates for live
        overlap detection.
-   **Why:** At 100 concurrent agents averaging 200 steps/task, streaming every
    step writes 20,000 shared `wc.entry` nodes and `node.put` events per batch
    (reproducing the ephemeral-step write churn that forced Gas Town to cut
    materialized rows from ~6,000+/day to ~400/day). Two-tier replication drops
    shared Plane 2 writes to roughly 1–5 milestone/revert entries per task while
    preserving 100% of local micro-steps in `local_lineage` for `P5` trajectory
    extraction and allowing live overlap visibility via `wc_claims`.
-   **Falsifiable revisit trigger:** Switch the default to `PublishTier::Shared`
    (or add timed auto-checkpointing every $N$ minutes) if `> 5%` of active
    tasks suffer unrecoverable host loss with `> 10` minutes of unpushed local
    work, or if shared `Store` commit p99 stays `< 5 ms` under full streaming at
    peak concurrency. (Workers on preemptible hosts SHOULD enable periodic
    `PublishTier::Shared` checkpoints, e.g. every 5 minutes.)
-   **Alternatives rejected:**
    -   *Stream every `write(2)` or every micro-step globally:* Amplifies shared
        `events.seq` and `PostgresBackend` `head_seq` contention and fills
        shared `query_prior_attempts` with noisy intermediate typos.
    -   *Milestone-only with discarded local steps:* Destroys fine-grained
        intra-task crash recovery, exact rewind, and `P5` trajectory extraction.

### T4 — Files Only vs. Files Plus Structured Tables

-   **Decision:** **POSIX Merkle file trees only in `ArtifactState` v1** (with
    canonical `DirObject::Sharded` HAMT for `> 1_024`-entry directories and
    pluggable deterministic format-aware `MergeDriver`s for structured text
    files such as JSON/TOML), while tasks, strands, claims, and indexes live in
    Plane 2 `Node`s and Plane 3 `Store` `Table`s.
-   **Why:** Every existing compiler, linter, test runner, editor, and external
    VCS operates on POSIX files. Adding **Prolly trees** (content-addressed,
    rolling-hash-chunked probabilistic B-trees supporting cell-level SQL 3-way
    merge, as in Dolt) substantially expands `ArtifactState` schema,
    materialization, and merge complexity while paying a write-throughput cost
    (Dolt runs at ~40% of MySQL TPC-C throughput). Plane 2 + Plane 3 already
    handle structured coordination records without branching SQL tables.
-   **Falsifiable revisit trigger:** Introduce a second `TreeEntryKind` or
    `ArtifactState` namespace for content-addressed key-value/table snapshots
    only when an active Impromptu workload requires speculative $k$-way
    branching and cell-level 3-way merge over datasets `> 100 MB` where
    format-aware file `MergeDriver`s exceed a 1 s merge budget or 10% false
    conflict rate.
-   **Alternatives rejected:**
    -   *Prolly-tree SQL inside `ArtifactState` v1:* Premature engine complexity
        with no current workload requiring branched relational datasets inside
        `StateId`, and no lossless Git export mapping.
    -   *Structured-AST-only store (no POSIX files):* Incompatible with
        polyglot repositories and standard build/test toolchains.

### T5 — Impromptu-Native vs. Standalone Crate Seam

-   **Decision:** **One new, zero-SQLite, zero-LLM workspace crate
    `packages/work` (`impromptu_work` `[planned]`, bare-noun `core::Plugin`
    struct `Work`)** layered strictly *above* `impromptu_store` (`default = []`)
    — neither inside `packages/store/` nor in a separate external repository —
    split internally into two strict layers:
    1.  `impromptu_work::{model, algebra}`: pure types, canonical hashing,
        `DirObject` HAMT, `TreeMerge`, `LabelPredicate` evaluator, and the
        `converge` bisection state machine. Depends directly only on `serde`,
        `serde_json`, `sha2`, `hex`, `schemars`, and `uuid` (with `v7`, added
        in `M0` — not yet in root `Cargo.toml` at `[HEAD]`), plus the plain data
        enums `PolicyRole` from `impromptu_store` with `default = []` (gains
        `#[derive(JsonSchema)]` in `M1` under `GAP-03`; wrapped via
        `#[schemars(with = ...)]` if `M0` lands ahead of `M1`) and `DoorClass`
        from `impromptu_turn` (already derives `JsonSchema` at `[HEAD]`). Makes
        zero `StoreBackend` calls, zero direct `tokio` usage (note:
        `packages/turn/Cargo.toml` transitively pulls `tokio`/`tokio-util`),
        zero SQLite, and zero filesystem I/O, so it can be extracted into a
        standalone crate by replacing those two enums if an external host later
        requires it.
    2.  `impromptu_work::{store_adapter, engine}`: implements `WorkCalculus`
        over `impromptu_store::Store` plus four narrow traits (`Materializer`,
        `MergeDriver`, `Verifier`, `EdgeAdapter`). Imports **zero** symbols from
        `packages/swarm`, `packages/flywheel`, `packages/tape`, or
        `packages/workspace`, keeping the workspace crate DAG strictly acyclic
        (those plugins implement the adapter traits or depend on
        `impromptu_work`, never the reverse).
-   **Why:** Putting Work Calculus inside `packages/store/` violates Option B
    (`NG1`). Starting in a separate external repository delays real validation
    against `Store`, `Tape`, `WorkspaceBackend`, `VerifyProofReceipt`, and
    `MergeTrainCoordinator` and duplicates `LeaseGraphNode`, `op_dedupe`, and
    `DeclarativePolicyEngine`. The two-layer `packages/work` crate achieves both
    immediate reuse and a clean, extractable pure core.
-   **Falsifiable revisit trigger:** Split `model` + `algebra` into an
    independent published crate only when a second non-Impromptu consumer
    commits to importing it without `impromptu_store`.
-   **Alternatives rejected:**
    -   *Embed directly in `packages/store/` or `imp state`:* Violates Option B
        purity (`INV-WC-01`) and couples every `Store` backend to VCS semantics.
    -   *Separate out-of-repo standalone crate first:* Duplicates storage,
        lease, RBAC, and conformance infrastructure and stalls integration with
        live Impromptu workloads.

--------------------------------------------------------------------------------

## 7. Incremental, Verifiable Migration Slices

### 7.1 Component Mapping from `[HEAD]` Plugins

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `[HEAD]` Plugin & Symbol | Current Role | Target Role in Work Calculus | Disposition |
|---|---|---|---|
| `packages/store/` (`DeclarativePolicyEngine`, `LeaseGraphNode`, `StoreBackend`) | Pure 6-primitive Store + 8 `policy:*` docs + `store.lease` | Unchanged substrate + opt-in generic `GAP-01`..`GAP-04`, `GAP-06` | Extend generically (0 domain code) |
| `packages/store_http/` (`leases_blobs.rs`, `traces.rs`) | HTTP/SSE, `/api/v1/leases/*`, `/api/v1/blobs/*`, `/api/v1/traces` | Unchanged + opt-in generic `GAP-05`, `GAP-06` | Extend generically (0 domain code) |
| `packages/workspace/` (`WorkspaceBackend`, `GitWorktree`, `TempDir`, `WorkspaceInfo`, `RuntimeCwd`) | Workspace creation, diff, sync, merge, removal | Implements `Materializer` trait (adds snapshot/materialize by `StateId`) | Retain & adapt |
| `packages/tape/` (`TapeRecord`, `TapeNode`, `TapeHeader`, `CompactionCheckpointRecord`, `ContextEditRecord`, `TapeRetentionConfig`) | Fast local per-event turn recording, compaction deltas, retention | Remains local per-event recorder; emits gzipped `TraceBlobRef` chunks (`TapeSeqRange`) and triggers `summarize` on compaction | Retain & bridge |
| `packages/swarm/` (`packages/swarm/src/lease.rs`, `swarm.lease`) | Duplicate `LeaseGraphNode`/`LeaseNormalizer`/`LeaseValidator` | Replaced by `packages/store/src/policy/lease.rs` (`store.lease`) | Delete in `M6` |
| `packages/swarm/` (`PathLocks`, `LockLease`, `LockMode`, `STATE_LOCKS_INDEX`) | Opt-in single-index-node file/glob lock | Replaced by `claim`/`release` + `lease:wc_scope:*` + `wc_claims` | Delete in `M6` |
| `packages/swarm/` (`ScopeHoldPolicy`, `extract_task_file_scopes`) | Dispatch-time static file-scope deferral | Reads `wc.coord_policy`, `wc_claims`, and `query_prior_attempts` | Adapt in `M4` |
| `packages/swarm/` (`PauseCheckpoint`, `ReviewGate`) | Crash/pause metadata; review-approval gate | `PauseCheckpoint` links to `StrandId`/`EntryId`; `ReviewGate` emits/reads `ReviewVerdict` `wc.tag` | Adapt in `M3`–`M4` |
| `packages/flywheel/` (`TreeDigest`, `VerifyProofReceipt`, `ProofReceiptStore`) | Local-disk `(tree_sha256, suite_sha256, tool_env_sha256)` cache | `VerifyProofReceipt` maps to shared `StateTagPayload::ProofReceipt` + `wc_proof_index` | Dual-write `M4`; drop disk-primary in `M6` |
| `packages/flywheel/` (`MergeTrainCoordinator`, `IntegrationWorkspaceOps`, `ActivePrepState`) | Batch-and-bisect landing with local PID prep recovery | Replaced by `converge` (holding `lease:wc_label:*`) + `Verifier` adapter | Canary `M5`; delete legacy path in `M6` |
| `packages/flywheel/` (`PrewarmedWorkspacePool`, `WorkspaceCleaner`) | Prewarmed checkout slots and post-done GC | Backs `Materializer` fast `fork` and TTL-aware retired-`Strand` cleanup | Retain & adapt |
| `packages/flywheel/` (`LandingGate`, `LandingVerificationReceipt`, `PromoteTrain`) | Landing receipt validation; binary/stage promotion | `LandingGate` maps to `LabelPredicate` + `ExternalRef`; `PromoteTrain` watches `wc_label:<repo>:main` | Adapt in `M5` |
| `packages/git/` (`StoredSnapshot`, `RawFormatPatch`) | Git snapshot and `format-patch` serialization | Backs OSS `GitEdgeAdapter` (`export`/`import`) | Retain & adapt |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.2 Ordered Migration Slices (`M0`–`M6`)

All slices preserve a running live `imp ui` instance (default port `7700`) and
its backing `imp state` with zero downtime. `M0` is strictly file-disjoint from
`M1` and `M2`; `M1` and `M2` MAY execute in parallel by keeping `GAP-04`'s HTTP
`silent_renew` edit in `packages/store_http/src/leases_blobs.rs` sequenced after
`M2` (or splitting lease and blob handlers into separate files first).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope & Touched Paths | Depends On | Live `:7700` Impact & Rollback | Exit Gate (Verifiable) |
|---|---|---|---|---|
| `M0` | Create `packages/work` pure core (`model`, `algebra`: `Digest`, `DirObject` HAMT, `TreeMerge` incl. `TreeEntryKind::Tombstone`, `EntryNode` with 16 KiB Plane 1a spill, `TagRecord` with RFC 8785 JCS, `LabelPredicate` evaluator with `max_batch_size <= 16`, symmetric `effective_mode`, `converge` bisect state machine). Add `uuid` (`v7`) to root `Cargo.toml` (or workspace-approved RFC 9562 UUIDv7 generator); use a temporary `#[schemars(with = ...)]` wrapper for `PolicyRole` if landing before `M1`. | None | **Zero** (not wired into live binary or `Store`). Rollback: revert slice. | Unit + property tests for `T-WC-02`, `T-WC-03`, `T-WC-04`, `T-WC-08` (pure), `T-WC-12`, `T-WC-13`, `T-WC-18`; `T-WC-20` purity check; clippy `-D warnings`. |
| `M1` | Generic `Store` hardening: `GAP-01`, `GAP-02`, `GAP-03` (incl. `PolicyRole: JsonSchema`, `body_field_bindings`, `require_caller_owns_dst_or_role`, `Precondition::NoIncomingEdge`), `GAP-04` (incl. `Precondition::LeaseHeld`, `require_lease_prefix`) in `packages/store/`, `packages/postgres_store/`, `packages/store_http/` (all fields `default = false` / `None`), plus `contract_matrix.toml` and `run_conformance`. | None | **Zero behavior change** for existing `policy:*` docs. Rollback: keep new policy fields unset / revert binary. | `run_conformance` + `run_conformance_with_clock` green on `MemoryBackend`, `SqliteBackend`, `PostgresBackend`, and `store_http`; `T-WC-06` (policy fence), `T-WC-07`, `T-WC-09`, `T-WC-10`, `T-WC-15`; `doctor.sh --strict`. |
| `M2` | Generic blob hardening: `GAP-05` (partitioned `blob:<partition>:<sha256>`, atomic ACL/TTL upload, pre-`304` expiry check, opaque denial, `DELETE` + TTL sweeper, `service_id`/`object_key` signed-URL redirect) and optional `GAP-06` in `packages/store_http/` and `packages/services/src/blobs.rs`. | None (coordinate `store_http` files with `M1`) | Backward-compatible (legacy `blob:<sha256>` stays readable as `pub`). Rollback: stop issuing partitioned uploads. | `T-WC-05` and `T-WC-16` (if `GAP-06` included) green across HTTP & `StoreBackend::file_action`. |
| `M3` | `packages/work` `store_adapter` + `engine` + `policy_overlay_work_calculus.json` + `workspace`/`tape` adapters (`fork`, `step`, `revert`, `summarize`, `tag`, `query_prior_attempts`, `extract_trajectory`). Add `[work] mode = "off" \| "shadow" \| "active"` (default `"off"`). | `M0` (`M1`, `M2` required for `active`; `shadow` MAY start on `M0` via §3.4 v0 workarounds per `OD-WC-02`) | **Additive only:** register `wc.*` schemas *before* enabling `shadow` so `enforce_registered_schemas: true` stays valid. Zero writes to existing `swarm`/`tasks` nodes. Rollback: set `[work] mode = "off"`. | `T-WC-01`, `T-WC-06`, `T-WC-11`, `T-WC-14`, `T-WC-15`, `T-WC-16` green; 48 h shadow soak on `:7700` with `0` `Store` commit errors and `< 5%` p99 commit-latency regression. |
| `M4` | Shared `ProofReceipt` `Tag`s + `claim`/`release` coordination: dual-write `VerifyProofReceipt` to `wc.tag` + `wc_proof_index`; wire `ScopeHoldPolicy`, `PathLocks`, and `ReviewGate` to `wc.coord_policy`, `wc_claims`, and `ReviewVerdict` tags. | `M3` | Dual-write first; verify 100% cache-hit/reject agreement between `ProofReceiptStore` and `wc_proof_index` before flipping reads. Rollback: flip read flag back to local `ProofReceiptStore` / `PathLocks`. | `T-WC-07`, `T-WC-08`, `T-WC-09` green; `>= 100` consecutive live proof lookups with `0` false-positive mismatches. |
| `M5` | `join` + `converge` + `GitEdgeAdapter` (and downstream `EdgeAdapter`s) for `export`/`import`. Run first on `wc_label:<repo>:canary`, then cut over `wc_label:<repo>:main`. | `M1`, `M2`, `M4`, plus `service-topology.md` `S2` (or wire `MergeTrainCoordinator` to acquire `lease:flywheel:submit` `[planned]` first in `M5`) | **Dual-promoter exclusion:** at `[HEAD]`, `PromoteTrain` and `MergeTrainCoordinator` serialize only via an in-process `submit_lock: Arc<Mutex<()>>` (`packages/flywheel/src/promote_train.rs`, `packages/flywheel/src/merge_train.rs`) and do **not** yet acquire `lease:flywheel:submit` (`[planned]` in `service-topology.md` `S2`). Before enabling `main` cutover, `MergeTrainCoordinator` MUST first acquire `lease:flywheel:submit` (via `S2` or a prerequisite `M5` commit); during cutover, `converge` then acquires *both* `lease:wc_label:<repo>:main` and `lease:flywheel:submit` (in fixed order) so `MergeTrainCoordinator` and `converge` can never advance or submit concurrently. Rollback: set `[work] mode = "shadow"` to return authority to `MergeTrainCoordinator`. | `T-WC-02`, `T-WC-03`, `T-WC-04`, `T-WC-13`, `T-WC-17`, `T-WC-19` green; `>= 20` consecutive canary batches landed with `0` unverified promotions and `0` duplicate exports. |
| `M6` | Legacy subtraction: delete duplicate `packages/swarm/src/lease.rs`, `PathLocks` `STATE_LOCKS_INDEX`, disk-primary `ProofReceiptStore` path, and legacy PID-based `MergeTrainCoordinator` `ActivePrepState`; drop `lease:flywheel:submit` bridge once zero legacy callers remain. | `M5` (after 7-day clean soak) | Removes dead code only after `active` mode is verified across all live loops. Rollback: revert subtraction slice. | Full `./tools/verify/doctor.sh --strict`, `./tools/verify/compile.sh`, `./tools/verify/test.sh`, `./tools/verify/pre_push_audit.sh --skip-tests`, and `T-WC-20` green. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Live `:7700` non-disruption invariants:** (1) All new node kinds (`wc.*`),
node IDs (`wc_*`), table names (`wc_*`), lease namespaces (`wc_*`), and event
kinds (`wc.*`) are strictly disjoint from existing `swarm`, `tasks`, `views`,
`diff`, and `flywheel` namespaces. (2) No existing `Node`, `Edge`, or `Table`
schema is rewritten or backfilled in `M0`–`M5`. (3) Existing UI clients
ignore unknown `wc.*` `StoreEvent` kinds; `wc_*` tables use `silent: true` so
live `:7700` SSE fanout and `POST /api/read` budgets stay unchanged.

--------------------------------------------------------------------------------

## 8. Adversarial Edge-Case Matrix and Behavioral Test Oracles

### 8.1 Testing Seams

Following the fewest-and-highest-seam rule, all tests execute against four
external behavioral seams (never asserting on private struct fields):

1.  **Seam S1 — Pure algebra (`impromptu_work::{model, algebra}`):**
    Deterministic unit and property tests with zero I/O (canonical hashing,
    HAMT permutation invariance, `TreeMerge` laws, `LabelPredicate`, bisect
    state machine).
2.  **Seam S2 — `Store` + `DeclarativePolicyEngine` conformance & raw HTTP:**
    Runs across `MemoryBackend`, `SqliteBackend`, `PostgresBackend`, and raw
    `POST /api/v1/commit` + `/api/v1/{leases,blobs}/*` (reusing
    `run_conformance_with_clock`) to prove untrusted callers cannot bypass
    invariants by skipping `packages/work`.
3.  **Seam S3 — `WorkCalculus` trait integration:** Real `Store` +
    deterministic fake `Materializer`, `MergeDriver`, `Verifier`, `EdgeAdapter`,
    and injectable server clock (zero sleeps, deterministic fault injection).
4.  **Seam S4 — Real filesystem & process-crash end-to-end (E2E):** Real
    `GitWorktree` and
    `TempDir` workspaces, real `git` remote, and subprocess `SIGKILL` injection.

### 8.2 Adversarial Edge-Case Matrix (`T-WC-01`–`T-WC-20`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Test ID | Scenario / Adversarial Input | Seam | Invariants | Concrete Behavioral Test Oracle (Pass Condition) |
|---|---|---|---|---|
| `T-WC-01` | **Crash mid-`step` (4 fault points):** (a) `SIGKILL` during file write before snapshot; (b) crash after Plane 1a blob write, before `wc.entry` commit; (c) crash after local `step` commit, before shared `publish`; (d) crash mid-`DoorClass::OneWay` call after `reserve_op`, then advance clock past `OP_DEDUPE_LEASE_TTL_MS` (`60_000` ms). | S3, S4 | `INV-WC-03`, `INV-WC-04`, `INV-WC-19` | (a) `strand.head` unchanged; recovery snapshots partial dirty files into `Step(CrashRecovery)` with zero lost committed state. (b) Zero dangling `wc.entry`; orphan blob is harmless and reclaimed by GC; retry succeeds cleanly. (c) Shared `Store` remains closed at prior `S0`; local `Store` intact at `L_n`; resume after stealing expired `lease:wc_strand` publishes `L_n` with no duplicate. (d) `op_status` returns `Unknown`; recovery records `EffectOutcome::Unknown` and invokes the fake `OneWay` endpoint **0** additional times. |
| `T-WC-02` | **Diverged-base disjoint-authored-file textual conflict (MERGEGYM 47.3% class):** `B0` has `x.rs = v0, y.rs = v0`. `Strand A` forks `B0` and edits `x.rs -> vA` (authored `{x.rs}`). `B1` lands on `main` editing `x.rs -> v1`. `Strand B` forks `B1` and edits `y.rs -> vB` (authored `{y.rs}`). Authored sets `{x.rs} ∩ {y.rs} = ∅`. | S1, S3 | `INV-WC-08`, `INV-WC-22` | `query_prior_attempts` with `base_entry_id` detects `x.rs` in the lineage union against LCA `B0`. `join(A, B)` succeeds (does not error) with `conflict_count == 1`, `conflict_paths_sample = [{ path: "x.rs", kind: Content, side_count: 2 }]`, and `y.rs == vB` cleanly resolved. `converge` peels the conflicting candidate in stage 2 with **0** verifier invocations on the conflicting candidate and `FailureClass::TextualConflict`. |
| `T-WC-03` | **Clean-merge disjoint-file semantic conflict, interaction bisect, & stacked-subset conflict:** (a) Batch `[A, C, B, D]` on `base`. `A` changes `foo()` behavior in `a.rs`; `B` relies on old `foo()` in `b.rs`; `C` (`c.rs`) and `D` (`d.rs`) are independent. All 4 pass individually on `base`; `join` of all 4 has `conflict_count == 0`; `A + B` fails check `test_ab` while `test_lint` passes. (b) Batch `[S1, S2]` where `S1` fails `test_ab` and `merge(base, [S2])` yields `conflict_count > 0` once `S1` is peeled. | S1, S3 | `INV-WC-12`, `INV-WC-13` | (a) `converge` advances `Label` to a single multi-parent `Join` (`parents = [base, A, C, D]`, matching `merge(base, [A, C, D])`) with a fresh full-suite `ProofReceipt` on that exact `StateId`. `B` is peeled with `Outcome::Peeled`, `failure_class = InteractionConflict`, `interacting_entries = [A]`. `C` and `D` are NOT peeled. `test_ab` runs during stage 5 stay `<= 1 + 1 + 2 + 1 + 2 + 1 + 1 = 9` (and `test_lint` is NOT re-run during bisection steps, only on the final winning `StateId`). (b) `S1` is peeled as `SingleCulpritTest`; `S2` is peeled as `TextualConflict` (`interacting_entries = [S1]`) with **0** verifier invocations on any conflicted `StateId`. |
| `T-WC-04` | **Baseline-red guard & flaky-check abort:** (a) `base.state` fails `test_x` when batch `[A, B]` fails `test_x`. (b) `base.state` passes `test_x`, `A + B` (and separately single-candidate `[A]`) fails once in stage 4, then passes on every subsequent call (including the stage-5b confirmation re-test). (c) `test_x` fails stage 4 and 5b confirmation, then flips to `Pass` on a re-tested `StateId` in 5b/5c. | S1, S3 | `INV-WC-13` | (a) Returns `Err(BaselineRed)`, emits `wc.converge.baseline_red`, `Label.generation` unchanged, **0** `Outcome::Peeled` tags written. (b, c) Abort bisection, tag `InfraError`, defer batch, peel **0** candidates (never falsely peeling `B` or `A`), `Label.generation` unchanged. |
| `T-WC-05` | **Silo-tainted / restricted blob TTL expiry & cross-ACL/cross-plane isolation:** Upload identical bytes `X` as `ArtifactPermanent` in `pub` and in `a_<sha256("sec")>`, as `TraceStandard` in `t_pub` and in `t_<sha256("sec")>`, and as `TraceRestricted` (`acl_scope = "sec"`, `taint_labels = {"silo-a"}`, TTL 14 d) in `tr_<sha256("sec")>`, referenced by `Entry E` (with `StateId S` and passing `ProofReceipt P`). Advance clock by 14 d + 1 ms and run sweeper. Also test unauthorized caller `U` before expiry, `If-None-Match: "<etag>"` after expiry, and direct `TraceRestricted -> TracePinned` promotion. | S2, S3 | `INV-WC-18` | All 5 uploads occupy distinct partition paths and `blob_ref` nodes. Before expiry: `U` receives identical HTTP status and body for existing restricted blob vs. nonexistent restricted blob (no existence oracle); `pub` and `a_<sha256("sec")` uploads of `X` succeed without `403`. After expiry: `tr_<sha256("sec")` `GET`/`HEAD` (including with `If-None-Match`) never returns `200` or `304`; authorized reader gets `TraceReadOutcome::Expired`; `pub`, `a_<sha256("sec")>`, `t_pub`, and `t_<sha256("sec")` copies of `X` still return `200` byte-identical (same-scope `ArtifactPermanent` untouched); `S`, `E`, `history(E)`, `context(E)`, `P`, and `Label` remain valid and unchanged. Direct promotion to `TracePinned` fails with `TaintViolation`; TTL extension fails. |
| `T-WC-06` | **Cross-workspace / cross-strand cursor isolation:** Fork `Strand A` and `Strand B` from `E0`. Run concurrent `step`, `revert`, `summarize`, `join`, and `SIGKILL` on `A`. Also have `B` attempt to mutate `wc_strands[A]` while `A`'s lease is active — both via `WorkCalculus` and via raw `/api/v1/commit` omitting `Precondition::LeaseHeld` (with `last_fencing_token = 99`). | S2, S3, S4 | `INV-WC-16` | `B`'s `wc_strands` row, materialized workspace directory digest, `context(B.head)`, and `history(B.head)` are byte-identical before and after `A`'s operations. Both unauthorized writes by `B` to `wc_strands[A]` fail (`LeaseLost`/`PreconditionFailed`/`PermissionDenied` via `require_lease_prefix`). After `A`'s lease expires, a resumer steals `lease:wc_strand:A` with `fencing_token = prev + 1`. |
| `T-WC-07` | **Hot-file lease fencing & deadlock freedom:** (a) `A` claims `Cargo.lock` (`Exclusive`, `token = 1`, TTL 5 s), pauses 6 s; `B` steals (`token = 2`); `A` attempts fenced commit. (b) `A` pauses 6 s with **no** stealer and attempts fenced commit. (c) `A` or `B` sends `DeleteNode` on `lease:wc_scope:*`. (d) `A` claims `[p1, p2]` concurrently with `B` claiming `[p2, p1]` (100 trials). (e) `S1, S2` in same `SpeculativeGroup` vs. external `S3` on `migrations/001.sql` under rule `migrations/**`, then `S1` releases, `S3` acquires, and `S2` calls `step`. (f) `A` (`Exclusive` strand) vs. `B` (`Advisory` strand) on an `Advisory` path. | S2, S3 | `INV-WC-17` | (a) `A` rejected (`PreconditionFailed`/`LeaseLost`); `B` succeeds. (b) `A` rejected (expired-but-unstolen). (c) `DeleteNode` rejected (`PermissionDenied`); next acquire yields `token = 3`, never `1`. (d) Zero deadlocks across 100 trials; loser holds **0** lingering leases. (e) `S1` and `S2` contend on canonical `migrations/**` key against `S3` (`S3` gets `ScopeLocked`), while `S1` and `S2` do not block each other; after `S1` releases and `S3` acquires, `S2`'s `step` re-checks and returns `ScopeLocked`. (f) `effective_mode` evaluates symmetrically to `Exclusive` in both directions. |
| `T-WC-08` | **Proof invalidation on drift (11 sub-cases):** Starting from valid `ProofReceipt` on `(S, H_suite, H_env)`, mutate one at a time: (1) 1 byte in file, (2) `chmod +x` executable bit, (3) symlink target, (4) add untracked file, (5) change check arg (`H_suite`), (6) change `RUSTFLAGS` from unset to `""` (`H_env`), (7) mutate file mid-verify, (8) `verified_at_ms` > `now + 300_000` ms or `now >= expires_at_ms`, (9) `now - verified_at_ms > max_age_ms`, (10) `checks_skipped = 1` with `allow_skipped_checks = false`, (11) append `ProofRevocation` tag (including racing concurrently between policy validation and `commit_with_meta`). Also set secret value in a tracked env var. | S1, S3, S4 | `INV-WC-02`, `INV-WC-09`, `INV-WC-10` | All 11 sub-cases reject proof reuse and block `Label` promotion (sub-case 7 returns `WorkspaceMutatedDuringVerify` and writes zero `Pass` tag; concurrent sub-case 11 fails atomically via `Precondition::NoIncomingEdge`). Serialized `wc.tag` JSON contains the env key name and **never** the secret value. Conversely, an independent `Strand` reaching the exact same `(S, H_suite, H_env)` reuses the valid proof with **0** verifier runs. |
| `T-WC-09` | **Raw `/api/v1/commit` bypass attacks:** Untrusted `agent:worker-1` (and, for immutability, `human:owner`) sends raw HTTP commits to: overwrite/patch/`AddTags`/`RemoveTags`/`DeleteNode` `wc.entry`, `wc.state`, or `wc.tag`; `DeleteEdge` `wc.parent`; create `wc.entry -> wc.tag` edge; forge `ProofReceipt` with `attestor = "agent:verifier"` or omit `wc_tag_kind:proof_receipt`; self-approve own entry, approve via shared controller (both `agent -> human` and `human -> own agent`), or omit `wc.reviews_entry`; emit `wc.supersedes_tag` onto a verifier's `ProofReceipt` or another reviewer's `ChangesRequested` (or omit `wc.supersedes_tag` on `ProofRevocation`); patch `wc.label.predicate`, edit `wc_coord:*`, or add/remove `wc_guarded` as non-`Admin` (plus positive check that `human:admin` succeeds); advance `wc.label` omitting `Precondition::LeaseHeld`, with `conflict_count = 1`, with empty/duplicate/partial-suite `witness.proof_tag_ids`, with a `ProofReceipt` for a different `StateId`, or to a worker-authored forged `Join` (`parents = [base, approved_c1]`, `state_id = evil_state`) without `DirectOnHead` review. | S2 | `INV-WC-05`, `INV-WC-09`, `INV-WC-11`, `INV-WC-12` | Every forbidden commit is rejected (`403` `PermissionDenied` or `400`/`422` `Validation` or `409` `PreconditionFailed`) with zero partial mutation across `MemoryBackend`, `SqliteBackend`, and `PostgresBackend`; `human:admin` `wc_coord:*` and `wc_guarded` writes (holding `lease:wc_label`) succeed (not locked out by `policy:protected_writes`). |
| `T-WC-10` | **Deep DAG acyclicity & intra-batch cycles:** (a) Append a linear chain of `10_000` `wc.entry` nodes (far past `AcyclicEdgeRule`'s default `64`). (b) Submit self-loop `E -> E`. (c) Submit same-batch `E1 -> E2` and `E2 -> E1`. (d) Add `wc.parent` from an existing `E_old` to a new `E_new`. | S2 | `INV-WC-04` | (a) All `10_000` commits succeed with flat `O(1)` per-commit validation reads (no BFS growth). (b), (c), and (d) are all rejected with zero partial mutation. |
| `T-WC-11` | **`Revert` with dirty workspace, `OneWay` effect spill, & `parent_ancestors`:** (a) `E0 -> E1` (records `40` `OneWay` effects `op-1..op-40`, spilling to Plane 1a `effects_blob_ref`) plus uncommitted dirty edit in `foo.rs`. Expire all Plane 1b trace blobs, then call `revert(reverts_to = E0)` and `query_prior_attempts(paths = ["foo.rs"])` from a fresh `Strand`. (b) Attempt `revert(reverts_to = Z)` where `Z` is reachable only via `constructed_from` (not in `parent_ancestors`). | S3, S4 | `INV-WC-03`, `INV-WC-06`, `INV-WC-19` | (a) Dirty edit is captured in `Step` `E2` before `Revert` `E3`; `E3.parents == [E2]`, `E3.context_parent == Some(E2)`, `E3.state_id == E0.state_id`, `E3.unreversed_effects_count == 40` (inline `<= 32` + full remainder in Plane 1a `unreversed_effects_blob_ref`, `E3` body `<= 16 KiB`, intact after Plane 1b expiry); workspace matches `E0`; zero effects replayed; `query_prior_attempts` returns `E2`'s `Outcome::Failed` summary. (b) Rejected with `NotAnAncestor`. |
| `T-WC-12` | **`Summarize` semantics & invalid anchor:** Chain `E0 -> E1 -> E2 -> E3` (plus sibling `X` not in `context(E3)` and summarizer strand tip `Z`). (a) `summarize(anchor = E1, constructed_from = Z)`. (b) `summarize(anchor = X)`. (c) `summarize(anchor = E2)` after (a) (since `E2` was compacted out of `context`). | S1, S3 | `INV-WC-07` | (a) Produces `E4` with `state_id == E3.state_id`, `context(E4) == [E0, E1, E4]`, `history(E4) == [E0, E1, E2, E3, E4]`, `Z ∈ ancestors(E4)`. (b) and (c) fail with `InvalidAnchor`. |
| `T-WC-13` | **Criss-cross merge, `TreeMerge` / `Overlay` algebra, `Resolve` re-review, & forged `Join`:** (a) Property-test `A - A + B = B`, `A - B + A = A`, and `adds.len() == removes.len() + 1` across `ModifyDelete`, `AddAdd`, `FileDir`, `Mode`, `Symlink`, `Binary` (in both `TreeMode::Full` and `TreeMode::Overlay` using per-term `TreeEntryKind::Tombstone`, plus rejecting `Tombstone` in `Full`, `Full`+`Overlay`, and differing `base_external_rev`s). (b) Criss-cross DAG with 2 LCAs. (c) Approved `A` and `B` conflict in `Join J`; worker commits `Step(Resolve) R` and submits `R` to `converge` under `MechanicalJoinOfApproved` without new review on `R`. (d) Worker submits `evil_join` (`kind = Join`, `parents = [base, A]`, `conflict_count = 0`, `state_id = evil_state`, passing `ProofReceipt`) without `DirectOnHead` review. | S1, S3 | `INV-WC-08`, `INV-WC-11` | (a) All identities hold; `conflict_count == 0` iff `adds.len() == 1`; `Overlay` `ModifyDelete` retains `Tombstone` on the deleting term and `File` on the modifying term; invalid `TreeMode` combinations return `Validation`. (b) `join` produces deterministic `StateId` with zero error. (c) `converge` stage 1 peels `R` with `Outcome::Peeled(PolicyRejected)` (`advanced: false`) until a fresh `ReviewVerdict::Approved` binds `(R, R.state_id)`. (d) `converge` stage 1 peels `evil_join` with `Outcome::Peeled(PolicyRejected)` (`advanced: false`). |
| `T-WC-14` | **Two-tier replication closure, `OneWay` lifting, & `local_lineage` expiry:** (a) Run 50 local `step`s on `S0` (including a local `OneWay` effect `op-local`), 1 local `revert` at step 20, and `summarize(publish_to_shared = true)` at step 50 with `anchor = S0` (or local) and `constructed_from = None`. (b) Repeat with `anchor = S_prev` (strictly older shared ancestor of `S0`) and `constructed_from = Some(C)`, and test a local `revert(reverts_to = S_prev)`. (c) Attempt publishing an entry referencing an unpushed parent, then expire the `local_lineage` blob and run a shared `revert` across `M`. | S3 | `INV-WC-07`, `INV-WC-19`, `INV-WC-20` | (a) Shared `Store` has `<= 4` new `wc.entry` nodes (not 50; assumes `anchor` is `S0`/local and no `constructed_from`); peer sees step-20 failure header before step 50; `hydrate_segment` recovers all 50 local entries matching `segment_sha256`. (b) Appends `Summarize` `Z` over `M` (`<= 5` nodes, `context_parent = Some(S_prev)`, `constructed_from = Some(C)`); local `revert(S_prev)` publishes shared `R` with `reverts_to == S_prev` (not `S0`). (c) Unpushed-parent publish fails with `MissingAncestor`; after expiry, `hydrate_segment` returns `LineageExpired` while shared `history()` and `StateId` stay valid and the shared `revert` still reports `op-local` in `unreversed_effects`. |
| `T-WC-15` | **Ephemeral churn & index rebuild parity:** Execute `10_000` `wc_strands`/`wc_claims` updates (including `TableDelete`) + `1_000` `/api/v1/traces` frames + `100` lease renewals, including a `wc.entry` with `touched_count = 120` (spilled to Plane 1a `footprint_blob_ref`). Then drop and rebuild all 4 derived index tables from Plane 2 (plus Plane 1a `ArtifactPermanent` `footprint_blob_ref`). | S2, S3 | `INV-WC-14`, `INV-WC-15` | `0` new `wc.entry`/`wc.state`/`wc.tag` nodes; `0` `events.seq` increments from tables and traces (and `0` from lease renewals with `GAP-04`, `100` at `[HEAD]`). Rebuilt `wc_touch_index` (all 120 paths), `wc_attempt_index`, `wc_proof_index`, and `wc_external_refs` match pre-drop rows identically (excluding `updated_at_ms`). |
| `T-WC-16` | **Private-scope `query_prior_attempts` & budget caps:** Seed 200 public failed entries + 10 private (`scope_id = "priv"`) failed entries and 1 private active `wc_claims` row on `secret.rs`. Query as unauthorized caller with `limit = 500`, `max_tokens_budget = 500`. | S2, S3 | `INV-WC-22` | Zero private entries, summaries, or `secret.rs` paths (including `wc_claims.scope_key`, empty pre-`GAP-06` and filtered under `GAP-06`) returned to unauthorized caller; `limit` clamped to `100`; serialized payload obeys `500`-token budget; zero raw transcript bytes; paging via `next_cursor` returns deterministic, duplicate-free order; every `StoreRead::Edges` is bounded. |
| `T-WC-17` | **`export` / `import` idempotency & crash recovery:** (a) Retry `export` with same `client_op_id` and same vs. different payload, and export `Draft` then advance the same `(repo, adapter, entry, target)` to `Landed`. (b) Simulate timeout after `EdgeAdapter::export` sent remotely (no response). (c) Run `import(repo = "r1", rev = "abc")` twice concurrently targeting distinct `target_label`s (`upstream`, `mirror`), plus `import(repo = "r2", rev = "abc")`. (d) Attempt `export` containing a secret token or `TraceRestricted` payload. | S3, S4 | `INV-WC-19`, `INV-WC-21` | (a) Same payload returns `deduped: true` (1 remote call); different payload returns `IdempotencyConflict`; `Draft` releases `lease:wc_export` in place without `status:completed`, allowing `Landed` to acquire and mark `status:completed`. (b) Returns `EffectOutcomeUnknown`; retry polls `status` and attaches `ExternalRef` without creating a second remote PR/commit. (c) Exactly 1 `Step(ExternalImport)` and 1 `wc_external_refs` row created in `r1` (loser sees `TableVersion` conflict, re-reads, returns `created: false`); `r2` gets its own non-colliding `wc_external_refs` row. (d) Rejected with `ScrubFailed`/`TaintViolation` (0 remote calls). |
| `T-WC-18` | **Wide-directory canonical HAMT hashing:** Insert `2_000` files into one directory in ascending, descending, and 10 random shuffled orders; then modify 1 file; then delete `976` files (back to `1_024`). | S1 | `INV-WC-02` | All 12 insertion orders yield the identical `DirObject::Sharded` `TreeId`. Modifying 1 file writes `<= 3` new `DirObject` blobs (not all 2,000 entries). Shrinking to `1_024` collapses canonically back to `DirObject::Flat` matching a freshly built 1,024-entry directory. |
| `T-WC-19` | **Concurrent `converge` & `Label` CAS race:** (a) Two promoters call `converge` on `main` simultaneously. (b) While promoter verifies `A` on `base`, `main` advances externally (simulated via `Label` CAS after lease expiry/override) to `base'`. | S3 | `INV-WC-12`, `INV-WC-17` | (a) Exactly one acquires `lease:wc_label:<repo>:main`; loser fails cleanly without running duplicate verification. (b) Stale `Label` commit fails with `409` `PreconditionFailed`; promoter retries from stage 1 against `base'`, reusing any cached `ProofReceipt` whose `StateId` is unchanged. |
| `T-WC-20` | **Option B purity & OSS audit gate:** Inspect crate dependency graph, `packages/store/`, `packages/store_http/`, `core/`, `imp/`, and `specs/work-calculus.md`. | S2 / CI | `INV-WC-01` | `impromptu_work` is absent from dependencies of `core`, `impromptu_store`, `impromptu_store_http`; zero `wc.`/`wc_` literals in those crates; `./tools/verify/doctor.sh --strict` and `./tools/verify/pre_push_audit.sh` exit `0` with zero findings. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 8.3 Open Decisions for Sign-Off (`OD-WC-01`–`OD-WC-04`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Question | Recommended Default (Answer "yes" to accept) |
|---|---|---|
| `OD-WC-01` | Standardize v1 `Digest` on `sha256:<64-hex>` (reusing `sha2 = "0.10"`, `blob:<sha256>`, and `VerifyProofReceipt`) rather than adding `blake3` now? | **Yes.** Keep the `sha256:` prefix for future agility; add `blake3:` only if hashing dominates measured `step` latency. |
| `OD-WC-02` | Require `GAP-01`..`GAP-04` (`M1`) and `GAP-05` (`M2`) before enabling `converge` on `main` (`M5`), while allowing `M3` shadow mode to start with the v0 interim workarounds if `M1`/`M2` are still landing? | **Yes.** Shadow mode carries no promotion authority; `main` cutover requires full server-side enforcement against raw `/api/v1/commit` and partitioned blob isolation. |
| `OD-WC-03` | Set `TraceRestricted` default hard-cap TTL to `14` days (configurable downward only per deployment) and `TraceStandard` default TTL to `30` days? | **Yes.** Matches strict short-retention compliance needs while keeping `TracePinned` available for explicitly scrubbed eval fixtures. |
| `OD-WC-04` | Default `Label("main")` `ReviewMode` to `MechanicalJoinOfApproved` (requiring fresh `ProofReceipt` on the combined `StateId`, and fresh review whenever a `Step(Resolve)` runs)? | **Yes.** Avoids re-reviewing every conflict-free batch merge while never accepting unreviewed agent edits or unverified combined trees. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 8.4 References (Public Primary Sources)

-   Bailis, P., Fekete, A., Franklin, M. J., Ghodsi, A., Hellerstein, J. M., &
    Stoica, I. (2014). *Coordination Avoidance in Database Systems*
    ($\mathcal{I}$-confluence). <https://arxiv.org/abs/1402.2237>
-   Guo (2026). *Git-Bound Memory for ADLC (`rekal`)*.
    <https://arxiv.org/abs/2607.14390>
-   Hellerstein, J. M., & Alvaro, P. (2019). *Keeping CALM: When Distributed
    Consistency is Easy*. <https://arxiv.org/abs/1901.01930>
-   Jujutsu (`jj`) per-workspace operation heads:
    <https://github.com/jj-vcs/jj/pull/10123>,
    <https://github.com/jj-vcs/jj/pull/10299>,
    <https://github.com/jj-vcs/jj/pull/10427>
-   Khatua et al. (2026). *CooperBench*. <https://arxiv.org/abs/2601.13295>
-   Kung, H. T., & Robinson, J. T. (1981). *On Optimistic Methods for
    Concurrency Control*. ACM TODS, DOI `10.1145/319566.319567`.
-   Lamport, L. (1978). *Time, Clocks, and the Ordering of Events in a
    Distributed System*. CACM, DOI `10.1145/359545.359563`.
-   Merkle, R. C. (1988). *A Digital Signature Based on a Conventional
    Encryption Function*. CRYPTO/LNCS, DOI `10.1007/3-540-48184-2_32`.
-   Nikolaev (2026). *Claim Plane*. <https://arxiv.org/abs/2607.21909>
-   Sang (2026). *Everything Is a Commit (`git-harness`)*.
    <https://arxiv.org/abs/2611.40368>
-   Shapiro, M., Preguiça, N., Baquero, C., & Zawirski, M. (2011). *A
    Comprehensive Study of Convergent and Commutative Replicated Data Types*.
    <https://inria.hal.science/inria-00555588>
-   Subramanian, Xu, & Karthik (2026). *MERGEGYM*.
    <https://arxiv.org/abs/2610.04779>
-   Xu, Subramanian, & Karthik (2026). *AI Agent PRs on GitHub*.
    <https://arxiv.org/abs/2607.04697>
-   Beads / Gas Town: <https://github.com/gastownhall/beads>
