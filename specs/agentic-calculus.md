---
title: Agentic Calculus over the Pure 6-Primitive Store
status: review
summary: Stratified operational calculus, scoped protocols, Rosetta KB index, and five operating regimes over Option B Store primitives.
updated: 2026-12-27
---

<!-- disableFinding(LINE_OVER_80) -->
<!-- disableFinding(SNIPPET_EM_DASH) -->

# Agentic Calculus over the Pure 6-Primitive Store

This specification defines the **Agentic Calculus**, Impromptu's top-level
operational model for single-agent execution across time (turns, compaction, and
restarts) and multi-agent coordination across space (concurrent, isolated, or
heterogeneous agents and humans). Three kinds of participants share one
transactional-outbox event fabric — **Agents** (every `imp` process *is* an
agent implementing or hosting `trait Agent`, addressed by protocol-scoped
`AgentId`), **Humans** (via the bare `ui/` host shell and mounted package
views), and trusted deterministic **State** (`Store` as the Trusted Computing
Base) — connected by two-method real-code **Protocols** (`trait Protocol { bind,
on }`) and **Tools**, shipped as equal-peer packages per
[`packages.md`](./packages.md). It specifies three data sorts, a three-class
trust taxonomy paired with an information-flow control (IFC) product lattice, an
`8+1` stratified primitive basis, a scoped execution frame (`with_scope`),
small-step operational rules, 22 preservation invariants (`INV-AC-01` through
`INV-AC-22`), compaction-proof protocols over transactional-outbox pub/sub, a
`6+1`-anchor Rosetta Stone knowledge-base (KB) index with two-phase cascading
redaction, and five operating regimes.

Everything in this specification executes strictly on top of Impromptu's
Option B pure 6-primitive `Store` (`Node`, `Edge`, `Event`, `Table`, `Lease`,
`Blob`) and its data-driven `policy:*` engine defined in
[`service-topology.md`](./service-topology.md) and [`store.md`](./store.md). It
adds zero domain plugins, zero `--dialect` flags, zero `ac.*` or `wc.*` code,
and zero server-side domain projections to `imp state` (compatibility alias
`imp store`), and it adds zero embedded workflow engines, custom JSON protocol
DSLs, or orchestration languages to `imp/` (preserving
[`workflows.md`](./workflows.md)).

**Status:** Review (proposed specification; no runtime code or configuration
keys ship with this document). \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` denote normative
requirement levels (RFC 2119 convention). `[HEAD]` marks types, constants,
routes, and behaviors verified in the current repository; `[planned]` marks
additions proposed by this specification or by its companion specifications
[`packages.md`](./packages.md) and [`work-calculus.md`](./work-calculus.md).
Existing code is cited by
file path and symbol name rather than volatile line numbers. All timestamps are
UTC Unix epoch milliseconds (`i64`) unless a cited `[HEAD]` symbol specifies
seconds.

Pair with [`store.md`](./store.md),
[`service-topology.md`](./service-topology.md),
[`workflows.md`](./workflows.md),
[`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md),
[`multi-user.md`](./multi-user.md),
[`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`tool-access.md`](./tool-access.md), [`tasks.md`](./tasks.md),
[`agent-runtimes.md`](./agent-runtimes.md),
[`model-usage-quota.md`](./model-usage-quota.md),
[`packages.md`](./packages.md), and the optional Layer 2 companion
[`work-calculus.md`](./work-calculus.md).

### Core Terminology (Defined on First Use)

<!-- mdformat off -->

| Term | Definition | Disambiguation / Avoid |
|---|---|---|
| **Participant (Agent, Human, State)** | One of the three kinds of participants on the event fabric: an **Agent** (`trait Agent`; every `imp` process *is* an agent), a **Human** (operating `ui/`), or trusted deterministic **State** (`Store` as the TCB: ACID, `policy:*`, durability). | Conceptually all three exchange messages like the Actor model; practically State stays distinct as the authoritative TCB (§4.5). |
| **Principal & `AgentId`** | A **principal** is an authenticated human (`human:<id>`) or agent (`agent:<id>`) identity verified by `Store` authorization (`is_human_principal`, `is_agent_principal` `[HEAD]`). An **`AgentId`** (`core::types::AgentId` `[planned]`) is a protocol-local identity minted and returned by `Protocol::bind()` (e.g., `worker42` under namespace `swarm`, qualified `swarm:worker42`, inbox `inbox:swarm:worker42`). | Distinct from the internal `store` principal (`STORE_PRINCIPAL` `[HEAD]`). Use `AgentId` and `trait Agent` (never `ActorId` or `trait Actor`); `[HEAD]` `CommitOp::EmitEvent.actor` keeps its existing field name when cited verbatim. |
| **Controller** | The human principal responsible for an owned or delegated agent principal (resolved via `owned_agent_controller` / `owned_agent_namespace_owner` `[HEAD]`). | Used for separation of duty; two sibling agents with one controller are not independent humans. |
| **Grammar** | A syntactic recognition rule defining well-formed payloads (for example, a JSON Schema subset for a protocol move). | Governs shape only; says nothing about ordering, concurrency, authority, or equivalence. |
| **Algebra** | A carrier set of values, operations, and equational laws (for example, `TreeMerge` cancellation in [`work-calculus.md`](./work-calculus.md), or a join-semilattice). | Does not model running agents, wall-clock time, or external side effects. |
| **Behavioral type** | A constraint over permitted interaction sequences, causal bindings, and resource bounds (such as session types, typestate, or graded coeffects). | Enforced in real `trait Protocol` code + deterministic unit tests, physical tool stripping, and `Store` `policy:*` physics (no custom JSON state-machine DSL). |
| **Calculus** | A minimal term and effect syntax, small-step operational reduction rules, an equivalence notion, and soundness properties (preservation and bounded progress). | Distinct from an arbitrary API catalog, which lacks reduction rules and preservation laws. |
| **MECE** | Mutually exclusive (no primitive is locally macro-expressible from the others without changing the trust, consistency, or failure model) and collectively exhaustive (covers target control-flow and workload classes without smuggling effects through an untyped escape hatch). | Evaluated under the five formal separation axes in §2.1, not Turing completeness. |
| **Monotonic / Non-monotonic** | Under the CALM theorem, an operation is **monotonic** if adding new inputs never retracts a prior valid output, and **non-monotonic** if it depends on absence, negation, timeout, revocation, or choosing a single winner. | Monotonic writes need no consensus; non-monotonic commitments require compare-and-swap (CAS) or a clock oracle. |
| **Compare-and-swap (CAS)** | An atomic conditional write that succeeds only when stated version, edge-absence, or lease preconditions hold, and otherwise aborts with no partial mutation. | Distinct from content-addressed storage (always written "content-addressed store" here). |
| **Consensus number** | The maximum number of asynchronous processes for which a shared object can solve wait-free consensus (Herlihy 1991). Read/write registers have consensus number `1`; CAS has `∞`. | Separates `commit.append` (fresh ID, `1`) from `commit.cas` (`∞`). |
| **IFC (Information-Flow Control)** | Tracking confidentiality (who may read a value) and integrity (how trustworthy its origin is) as labels in a mathematical lattice across every computation and write. | Distinct from RBAC, which checks caller identity rather than data or instruction provenance. |
| **Join-semilattice** | A partially ordered set $(L, \sqsubseteq)$ in which every pair of elements has a unique least upper bound (join, $a \sqcup b$) that is associative, commutative, and idempotent. | In this spec, $\sqcup$ always moves toward *more restrictive* confidentiality and *lower* (more tainted) integrity. |
| **Coeffect** | The dual of an effect: what a computation *requires* from its surrounding execution context (capabilities, live scope, and finite resource budgets), rather than what it does to the world. | Additive budgets are linear coeffects conserved across `spawn` ($B = B_1 + B_2$). |
| **KV cache / Prefix caching** | Reuse of cached transformer key-value attention tensors across consecutive model calls that share a byte-identical leading token prefix. | Invalidated from the first mutated byte onward; forces static-to-dynamic prompt ordering. |
| **Compaction epoch** | The span of turns between agent spawn (or the most recent context compaction, restart, or explicit scope switch) and the next such boundary. | The pinned `Protocol` slot (`system[1]`) and wire `tools` stay byte-identical within an epoch. |
| **BSPL** | Blindingly Simple Protocol Language (Singh 2011): an information-based protocol model declaring roles, enactment keys, and message fields adorned `in` (already bound), `out` (newly bound, write-once), or `nil` (not yet bound). | Requires no ordered pairwise FIFO channels; maps directly onto immutable `Store` records and CAS. |
| **HITL vs. MPA** | **HITL** (human-in-the-loop) is 1-party supervisory confirmation by one directly authenticated human. **MPA** (multi-party authorization) requires `k >= 2` distinct directly authenticated humans signing the exact action digest. | `HITL` MUST NEVER substitute for `MPA`; agents MUST NEVER cast `MPA` votes. |
| **Bitemporal validity** | Recording two orthogonal time axes on a fact (Snodgrass & Ahn 1985): **transaction time** (when `Store` recorded it) and **valid time** (when the claim holds in the world). | Prevents stale evidence and conflation of temporary states with permanent facts. |
| **Rosetta Stone KB Index** | The shared `N × 1` cross-protocol index schema (`ac.rosetta`, `6+1` anchors) mapping heterogeneous task protocols into one queryable envelope with pointers back to raw records. | A lossy one-way routing index, never a lossless bidirectional translation or a replacement for raw records. |
| **Structured concurrency (nursery)** | A scoping rule ensuring every spawned child agent belongs to a lexical parent `scope` that cannot exit until all registered children reach a terminal state or are cancelled. | Eliminates orphaned background agents and leaking grandchildren on parent failure. |
| **Existence oracle** | Any observable difference in status code, error body, or diagnostic detail (such as `403` vs. `404`) that reveals to an unauthorized caller whether a hidden record exists. | Closed by uniform opaque denials (`OPAQUE_PERMISSION_DENIED` `[HEAD]`, `GAP-05`, `GAP-11`, `GAP-12`). |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 1. Problem, Thesis, Goals, Non-Goals, and Architectural Relationships

### 1.1 Problem Statement: Tight Invariants, Relaxed Exploration

Impromptu already separates its passive, domain-agnostic storage substrate
(`imp state`, compatibility alias `imp store`; six primitives plus eight declarative `policy:*` documents) from
client-side coordination plugins such as `plugins/swarm`, `plugins/tasks`,
`plugins/knowledge`, `plugins/tape`, and `plugins/flywheel`. However, today's
coordination layer relies heavily on loose natural-language conventions,
ad-hoc prompt instructions, and one-size-fits-all chat-oriented loops. That
creates two opposite failure modes across seven recurring problems:

1.  **Under-formalized execution and trust boundaries:** When coordination
    rules, role restrictions, proof bindings, and task schemas live only in
    prose inside compactable conversation history, agents drop rules after
    compaction, repeat prior dead ends, collide on concurrent edits, fabricate
    or silently trust unverified claims, and suffer unbounded retry loops. In
    the MAST taxonomy of 1,600+ annotated multi-agent traces across seven
    frameworks (Cemri et al. 2025, `arXiv:2503.13657`), all 14 failure modes
    cluster into system design, inter-agent misalignment, and task verification.
    Under the $\lambda_A$ formalization, 94.1% of 835 inspected public GitHub
    agent configurations were structurally incomplete (Liu 2026,
    `arXiv:2604.11767`).
2.  **Over-formalized or unnecessary collaboration:** Conversely, forcing every
    task through a rigid upfront schema, a multi-agent chat loop, or a
    file-tree version-control layer degrades both exploration and throughput.
    Premature formalization imposes cognitive overhead, loses tacit context,
    and causes abandonment (Shipman & Marshall 1999,
    `10.1023/A:1008716330212`). Across 260 controlled configurations at matched
    compute, multi-agent systems span `+80.8%` (decomposable financial
    reasoning) to `−70.0%` (sequential planning) relative to a single agent
    (Kim et al. 2025/2026, `arXiv:2512.08296`). On 600+ paired-feature coding
    tasks in CooperBench, two cooperating agents average `30%` lower success
    than one agent performing both tasks individually (Khatua et al. 2026,
    `arXiv:2601.13295`).

Both failure modes stem from the same missing distinction: **relaxing
versioning and control during exploration while enforcing strict, deterministic
invariants at irreversible boundaries.** Relaxing *versioning* replaces
mandatory upfront curation with cheap, append-only causal records projected at
multiple resolutions (raw traces, compact folded context, incremental KB index
entries, and net file diffs). Relaxing *control* matches Complete CALM's *tight
coordination* (Hellerstein 2026, `arXiv:2602.09435`): keep monotonic
exploration coordination-free, and pay synchronization strictly at irrevocable
commitments (exclusive claims, winner selection, revocation checks, guarded
reference advancement, budget decrements, external side effects, and erasure).

<!-- mdformat off -->

| Problem ID | Target Problem | How the Agentic Calculus Addresses It | Companion / Primary Section |
|---|---|---|---|
| `P1` | **Agent's own context limits & compaction drift** | Layered compaction (observation masking, scoped folding, incremental deltas), epoch-frozen `system[1]` `Protocol` slot outside evicting `PinnedNotes`, and `context_mode: Inherit \| Fork \| Clear`. | §3, §4.3, §4.4 |
| `P2` | **Seeing what was tried before (self or peers)** | Append-only causal `Record` DAG (failed attempts retained on rollback) plus `6+1`-anchor `ac.rosetta` KB index queried by typed `scope` with raw `derived_from` drill-down. | §2.2, §5.1–§5.4 |
| `P3` | **Coordination without unnecessary overhead** | `Solo` default (Swarm of 1 in `packages/swarm`) plus four composable regimes (`Factory`, `Race`, `Pipeline`, `Lab`), structured `scope` nurseries with `seal`, two-method `trait Protocol { bind, on }` (or disposable `PROTOCOL.md`), and `blinded_until(barrier)`. | §2.5, §4, §6.1–§6.3 |
| `P4` | **Slow parallel merging** | Delegated to [`work-calculus.md`](./work-calculus.md) (`join` + batch-and-bisect `converge` + merge-base-relative overlap checks); skipped entirely by non-file scopes. | §6.5, [`work-calculus.md`](./work-calculus.md) §5.4 |
| `P5` | **Trajectory analysis, planning, & example extraction** | Per-conversation unflattened trace grain (`driver: conversation \| engine`), explicit `unhinted` vs. `hinted` fork tags, preserved `signature` fields, and `constructed_from` lineage. | §3.4 |
| `P6` | **Causal provenance & trust** | Server-stamped `observed` envelope (`GAP-08`), 3-class trust split, monotonic IFC product lattice, explicit `endorse`/`declassify`, and two-phase cascading `redact` (`GAP-11`). | §2.2, §2.3, §5.5 |
| `P7` | **Next-generation agentic version control** | Optional Layer 2 `ArtifactState` (`StateId`) algebra in [`work-calculus.md`](./work-calculus.md), generalized to `Option<StateId>` at Layer 1 so non-file work pays zero VCS cost. | §1.5, §6.5 |

<!-- mdformat on -->

### 1.2 Core Thesis and the Four-Layer Stack

**Thesis:** Impromptu does not need a new storage engine, a monolithic
multi-agent framework, or a built-in workflow DSL. Most required runtime
mechanisms already exist in the repository (`Store`, `DeclarativePolicyEngine`,
`scope_rbac`, `TurnJournal`, `preserve_wire_tool_specs`, `CachePreserving`,
`CodeMode`, `Tape`, `plugins/knowledge`, `ProofReceipt`, and `cron_trigger`).
The missing piece is a single small, formal **Agentic Calculus** over the
existing 6-primitive `Store`—plus four strictly domain-free `Store` safety gaps
(`GAP-08`, `GAP-09`, `GAP-11`, `GAP-12`; see §7.4) atop
[`work-calculus.md`](./work-calculus.md)'s `GAP-01`–`GAP-06`, the two-method
`trait Protocol { bind, on }` in `core::protocol` ([`packages.md`](./packages.md)),
and five client-side runtime-harness upgrades (`RT-01`–`RT-05`)—that:

1.  **Unifies intra-agent and inter-agent work** under one `8+1` primitive
    basis while encoding their four irreducible operational asymmetries as
    explicit `with_scope` parameters and invariants (§3).
2.  **Minimizes agentic surface area** by keeping deterministic, enforceable,
    and safety-critical mechanics in zero-LLM handlers and `Store` `policy:*`,
    reserving stochastic `infer` for semantic work, synthesis/judgment, and
    irreducible conflict repair.
3.  **Separates hard invariants from local task conventions** so an agent group
    can bind a real-code `trait Protocol` package, pin a lightweight disposable
    `PROTOCOL.md`, or stay unstructured in `Lab`, translating lazily into the
    shared `6+1` Rosetta Stone KB Index only at scope/communication boundaries.
4.  **Reuses one physical substrate across four cleanly separated logical
    layers** mapped onto the five-directory depth-1 star root (`core/`, `imp/`,
    `ui/`, `skills/`, `packages/` in [`packages.md`](./packages.md)), keeping
    `imp state` and `imp/` strictly minimal:

```mermaid
flowchart TB
  subgraph L3["Layer 3: Operating Regimes & Workflows (outside imp/ and imp state)"]
    W1["Solo (default = Swarm of 1) · Factory · Race · Pipeline · Lab (blinded_until)"]
    W2["External scripts, skills/ SKILL.md, and equal-peer packages/*"]
  end
  subgraph L2["Layer 2: Algebras, Real-Code Protocols & Rosetta Index"]
    A1["Optional Artifact Algebra & Merge Train (work-calculus.md, packages/work-calculus, wc.*)"]
    A2["Protocols: trait Protocol { bind, on } + PROTOCOL.md + typed Tools (ac.protocol snapshot)"]
    A3["Rosetta Stone KB Index (ac.rosetta: 6+1 anchors, lossy get + raw lineage)"]
  end
  subgraph L1["Layer 1: Agentic Calculus Core (this spec; pure traits in core/)"]
    C1["3 Participants (Agents · Humans · State) · 3 Data Sorts (Value · Record + IFC · Cursor)"]
    C2["8+1 Primitives: commit · query · redact · transform · infer · actuate · yield · scope/spawn/cancel + emit"]
    C3["Frame: with_scope(principal, model, context_mode, capabilities, linear_global_budget, protocol_ref)"]
  end
  subgraph L0["Layer 0: Option B Pure 6-Primitive Store (imp state, alias imp store)"]
    S0["Node · Edge · Event (transactional outbox) · Table · Lease · Blob + 8 policy:* + GAP-01..06,08,09,11,12"]
  end
  L3 --> L2 --> L1 --> L0
```

<!-- mdformat off -->

| Layer | Formal Role | Repository Location (`[HEAD]` → [`packages.md`](./packages.md) target) | Contains Domain Logic? | Optional? |
|---|---|---|---|---|
| **Layer 0** | Externalized state TCB, transactional outbox pub/sub, reference monitor, retention, ephemeral trace ring | `core/src/state/` (traits) + `plugins/{store,postgres_store,store_http}/` → `packages/{store,postgres-store}`, `imp state` | **No** (Option B: zero `ac.*`/`wc.*` symbols, zero `--dialect`) | No (foundation) |
| **Layer 1** | Operational semantics (`8+1` primitives, `with_scope`, IFC, budgets, `trait Protocol`, `trait Agent`, `INV-AC-01..22`) | Pure traits/types in `core/src/types.rs` & `core/src/{state,agent,protocol,tool}/` + `imp/` binder/dispatcher + `plugins/turn/` → `packages/agent` (`RT-01`–`RT-03`) | Generic traits and runtime only; zero workflow or JSON protocol DSL in `imp/` | No (contract) |
| **Layer 2** | Algebras, `trait Protocol` packages, `N × 1` KB index, ergonomic macros | `packages/work-calculus` ([`work-calculus.md`](./work-calculus.md)), `packages/swarm` (sole default protocol), `plugins/knowledge/` → `packages/knowledge`, `ac.protocol` snapshots & `ac.rosetta` nodes | Yes, as real-code equal-peer packages and data-driven `policy:*` overlays | `work-calculus.md` is optional for non-file scopes; `PROTOCOL.md` snapshot is optional in `Solo` |
| **Layer 3** | Composed operating regimes and task workflows (programs) | External scripts, `skills/` (`SKILL.md`), `plugins/{swarm,flywheel,tasks,cron}/` → `packages/*` | Yes (user/task-specific) | Chosen per task (`Solo` = Swarm of 1 default) |

<!-- mdformat on -->

### 1.3 Goals

-   **`GOAL-1` (Option B & kernel purity):** Express every server-side rule as
    data inside the eight `ALL_POLICY_NODE_IDS` documents `[HEAD]` using only
    generic, default-off, domain-free extensions (`GAP-01`–`GAP-06`, `GAP-08`,
    `GAP-09`, `GAP-11`, `GAP-12`). Keep `core/`, `plugins/store/`,
    `plugins/store_http/` (target `packages/store`), and `imp state` free of
    `ac.*`/`wc.*` identifiers, and keep `imp/` free of any workflow or JSON
    protocol DSL.
-   **`GOAL-2` (Minimal, stratified, honest calculus):** Replace the informal
    `6+1` candidate primitive list with an `8+1` basis verified against five
    formal separation axes and all 43 Workflow Control-Flow Patterns
    (`WCP-1`–`WCP-43`), stating explicitly both what the calculus proves and
    what it cannot prove (§2.8).
-   **`GOAL-3` (Unified intra/inter-agent semantics):** Model one agent across
    turns/compaction and many agents in parallel with identical primitives,
    while enforcing KV-cache locality, default read-only child KB authority,
    confidentiality compartments, and separation of duty (§3).
-   **`GOAL-4` (Compaction-proof, KV-cache-safe real-code protocols):** Let
    any agent speak swappable protocols without compiling via the two-method,
    `Store`-free `trait Protocol { bind, on }` (returning `AgentId`,
    `pinned_instructions` from `PROTOCOL.md`, and typed `tools`), routed over
    server-side filtered transactional-outbox pub/sub
    (`inbox:<ns>:<agent_id>`), with zero `policy:node_rules` writes for
    overlay-free/disposable `PROTOCOL.md` sprints, zero mid-epoch KV-cache
    invalidation, and three-way rejection dispositions (§4).
-   **`GOAL-5` (Sound, bounded, erasable cross-protocol memory):** Provide a
    `6+1`-anchor `ac.rosetta` KB index (`<= 8 KiB` target, `12 KiB` hard cap)
    that preserves raw-archive drill-down, resists the five empirically
    documented consolidation failure modes, and supports two-phase cascading
    `redact` with zero surviving derived summaries of redacted data (§5).
-   **`GOAL-6` (Empirical regime selection & non-disruptive rollout):** Default
    to `Solo`, switch among five regimes on observable hysteresis-guarded
    predicates, integrate [`work-calculus.md`](./work-calculus.md) and
    [`packages.md`](./packages.md) cleanly without duplication, and roll out in
    seven rollback-safe slices (`A0`–`A6`) that preserve a running live `imp ui`
    (default port `7700`) and `imp state` (alias `imp store`).

### 1.4 Strict Non-Goals

-   **`NG-1` (No new `Store` primitive or server-side dialect):** This spec
    does not add a seventh `Store` primitive, a `--dialect` flag, a server-side
    `ProjectionRegistry`, semantic/RAG query predicates (RAG is strictly an
    optional read-only `Tool` package, `packages/rag`), or `ac.*`-specific HTTP
    endpoints to `imp state`.
-   **`NG-2` (No embedded workflow DSL or custom JSON protocol DSL):**
    Per [`workflows.md`](./workflows.md), `imp/` remains stateless across
    one-shot spawns with no `workflow/` crate, no bespoke orchestration
    language, and no custom JSON state-machine protocol schema or linter.
    Protocols are ordinary tested code implementing `trait Protocol { bind, on }`
    (Rust or out-of-process `core::rpc`) or a plain pinned `PROTOCOL.md` for
    zero-code sprints; `ac.protocol` is strictly an un-interpreted, immutable
    provenance snapshot of that binding.
-   **`NG-3` (No universal global ontology or mentalistic semantics):**
    `Protocol` packages and `ac.rosetta` never require all tasks to share one domain
    schema and never specify unverifiable internal agent beliefs (Singh 1998,
    `10.1109/2.735849`). Protocols constrain only observable `Store` moves and
    attested records.
-   **`NG-4` (No duplication of `specs/work-calculus.md`):** File-tree Merkle
    encoding (`DirObject`, `TreeMerge`, `TreeEntryKind::Tombstone`), POSIX
    materialization, the 10-operation `WorkCalculus` trait, and the
    batch-and-bisect `converge` algorithm remain owned exclusively by
    [`work-calculus.md`](./work-calculus.md).
-   **`NG-5` (No full-text semantic guarantee or exactly-once external RPC):**
    The calculus does not guarantee that an LLM tells the truth, that a test
    suite catches all bugs, or that a non-idempotent third-party API executes
    exactly once across a dropped network reply (§2.8).
-   **`NG-6` (No weight-space training or custom cryptographic token format):**
    Model fine-tuning and continual weight-space learning are out of scope
    (§3.4 specifies only trace-export invariants). If offline-attenuable
    cryptographic delegation tokens are later needed across federated `Store`s,
    prefer existing audited libraries (such as Biscuit or Cedar) rather than a
    custom token format.
-   **`NG-7` (No mandatory MVCC historical time-travel in `Store`):** At
    `[HEAD]`, `StoreRead::Snapshot` executes a repeatable-read batch at the
    current head, not arbitrary past-`seq` time-travel. Deterministic replay
    relies on immutable `create_only` records plus journaled read outcomes.

### 1.5 Relationship to `specs/work-calculus.md`, Option B `Store`, and Sibling Specs

`specs/agentic-calculus.md` is the **top-level operational specification**
(Layer 1 plus the generic Layer 2 `trait Protocol`/`ac.rosetta` contracts and
Layer 3 regime map). [`packages.md`](./packages.md) is its **repository layout
and six-slot packaging companion** (the five-directory depth-1 star root
`core/`, `imp/`, `ui/`, `skills/`, `packages/` and `W0`–`W5` unbundling).
[`work-calculus.md`](./work-calculus.md) is its **optional Layer 2 Artifact
Algebra and Merge-Train companion** (`packages/work-calculus`). None replaces
another:

-   **When a task does not touch files** (for example, `Lab` brainstorming,
    literature synthesis, incident triage, or policy review), it runs directly
    over Layer 0 + Layer 1 with `state_id: None` and emits **zero** `wc.*`
    nodes, edges, tables, or leases.
-   **When a task touches files** (for example, `Factory` code waves, `Race`
    patch optimization, or `Solo` repository edits), it invokes
    `specs/work-calculus.md`'s 10 operations as Layer 2 macros compiled down to
    the `8+1` primitives (§2.7, §6.5). All five Work Calculus laws, all 22
    invariants (`INV-WC-01`–`INV-WC-22`), and all six generic `Store` gaps
    (`GAP-01`–`GAP-06`) remain intact and uncontradicted.
-   **One deliberate generalization and one retention clarification:**
    (1) `specs/work-calculus.md` requires every `wc.entry` to bind a `StateId`
    (`INV-WC-03`); Layer 1 `ac.move` and `ac.rosetta` make `state_id` optional
    (`Option<StateId>`), leaving `wc.entry` strictly unchanged. (2) Passive TTL
    expiry of a Plane 1b trace blob preserves `wc.entry` and summaries
    (`INV-WC-18`), whereas explicit privileged `redact(target, Hide | Purge)`
    (§5.5) cascades across `ac.derived_from` edges to quarantine derived
    `AdvisoryMemory` while retaining a `NodeVersion > 0` tombstone stub so
    `GAP-01`/`GAP-02` acyclicity (`INV-WC-04`, `INV-WC-05`) is never broken.
-   **Strict Option B `Store` boundary:** Every `GAP-08`, `GAP-09`, `GAP-11`,
    and `GAP-12` rule in §7.4 is parameterized strictly by generic node kinds,
    tags, RFC 6901 JSON Pointers, table columns, and `PolicyRole`/principal
    sets—never by `Protocol`, `Rosetta`, `Factory`, `ac.*`, or `wc.*`.
    Client-side runtime changes (such as the epoch-frozen `TurnState` scope
    slot) are classified separately as `RT-01`–`RT-05` (§7.5) so they never
    bleed into `imp state`.

<!-- mdformat off -->

| Sibling Specification | Status | Owned by Sibling | Seam with `specs/agentic-calculus.md` |
|---|---|---|---|
| [`service-topology.md`](./service-topology.md) | `active` | Option B `imp {store, agent, ui}`, HTTP/SSE contract, Capability Servers | Layer 0 boundary; `imp state` (alias `imp store`) hosts domain-free `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12` and transactional-outbox SSE. |
| [`store.md`](./store.md) | `landed` | Typed `Node`/`Edge` schemas, `GraphSchemaRegistry`, `policy:graph_schema` | `ac.*` node/edge kinds register declaratively under `GRAPH_KIND_PATTERN`. |
| [`workflows.md`](./workflows.md) | `landed` | External workflow composition over `imp spawn` and `Context`; no DSL in `imp/` | Layer 3 Rung-2 scripts live outside `imp/`; `A6` fixes stale `imp/src/{spawn,tool}.rs` doc refs. |
| [`multiplayer-and-durable-turns.md`](./multiplayer-and-durable-turns.md) | `review` | `TurnJournal` crash-safe turns, `scope_rbac` upward-cap RBAC, `ApprovalPolicy` quorum, side-chat, `INV-MP-*` | Reused directly for `yield`, `actuate` effect sandwich, `HITL ≠ MPA`, `blinded_until`, and `OPAQUE_PERMISSION_DENIED`. |
| [`multi-user.md`](./multi-user.md) | `review` | Personal/shared Stores, `PolicyTenancyMode`, `PolicyRole`, multi-Store routing | Defines `SingleUser` vs. `MultiUser` (gating `MpaQuorum`) and cross-Store taint. |
| [`concentric-trust-rings.md`](./concentric-trust-rings.md) | `landed` | Four inward-only trust rings and single composition root | Pure traits live in `core/`; every `packages/*` implementation depends strictly on `core/` (depth-1 star; zero sibling imports). |
| [`tool-access.md`](./tool-access.md) | `landed` | `DoorClass::{Read, TwoWay, OneWay}` risk tiers and escalation | Mapped to `actuate` classes (`Sandboxed`, `Compensable`, `OneWay`) in §2.4. |
| [`tasks.md`](./tasks.md) | `review` | Recursive task CRUD, DAG, and review UI/plugin | Tasks are Layer 3 work items (`packages/tasks`) that MAY bind an `ac.scope` and `Protocol` (`protocol_ref`); zero `tasks` schema rewrite. |
| [`agent-runtimes.md`](./agent-runtimes.md) | `active` | Peer agent runtimes and `agent_runtime = 1` wire seam | External/peer runtimes execute inside an `ac.scope` as untrusted endpoints monitored at `Store`. |
| [`model-usage-quota.md`](./model-usage-quota.md) | `active` | Canonical usage events and quota rollups | Feeds observed token/cost debits into `ac_budgets` (§2.5). |
| [`packages.md`](./packages.md) | `review` | 5-dir depth-1 star root (`core/`, `imp/`, `ui/`, `skills/`, `packages/`), six-slot `package.toml`, `imp state`/`ui`/`agent`/`pkg` + `imp install`/`uninstall`, `W0`–`W5` | Houses `core::{state,agent,protocol,tool,pkg}` (with `[slots.ui]` and `SkillMeta` manifest structs inside `core::pkg`; `ui/` and `skills/` stay outside `core/`), `trait Agent`, `trait Compactor`, `packages/swarm` (sole default), and `packages/rag`; aligns `A0`–`A6` with `W0`–`W5`. |
| [`work-calculus.md`](./work-calculus.md) | `review` | Layer 2 `ArtifactState`, `wc.*` DAG, 10-op algebra, `converge`, `GAP-01`–`GAP-06`, `M0`–`M6` | Optional file-backed companion (`packages/work-calculus`); `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12` extend `GAP-01`–`GAP-06` with zero overlap. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 2. Formal Agentic Calculus Core

### 2.1 Five Separation Axes and Audit of the Candidate `6+1` Basis

Turing completeness cannot test whether a primitive set is minimal, because
almost any stateful language collapses under it. Following programming-language
and distributed-systems theory, this specification evaluates mutual exclusivity
(ME) and collective exhaustiveness (CE) against **five orthogonal separation
axes**:

1.  **Local macro-expressibility** (Felleisen 1991,
    `10.1016/0167-6423(91)90036-W`; Gorla 2010, `10.1016/j.ic.2010.05.002`): a
    primitive is redundant only if a local, compositional translation into the
    remaining primitives preserves observational equivalence, divergence
    reflection, and the trust/failure model.
2.  **Consensus number and choice separation** (Herlihy 1991,
    `10.1145/114005.102808`; Palamidessi 2003, `10.1017/S0960129503004043`):
    no wait-free composition of consensus-number-`1` append/read registers can
    implement CAS (consensus number `∞`) or symmetric leader election for even
    two processes.
3.  **Monotonicity and absence-testing** (Ameloot, Neven & Van den Bussche
    2013, `10.1145/2450142.2450151`; Hellerstein & Alvaro 2019,
    `arXiv:1901.01930`; Hellerstein 2026, `arXiv:2602.09435`; Busi, Gorrieri &
    Zavattaro 2000, `10.1006/inco.1999.2823`): monotonic presence writes/reads
    are strictly separated from non-monotonic negation, absence, revocation,
    and timeout.
4.  **Determinism, replayability, and reversibility** (Moggi 1991,
    `10.1016/0890-5401(91)90052-4`; Burckhardt et al. 2021,
    `10.1145/3485510`; Garcia-Molina & Salem 1987, `10.1145/38713.38742`):
    pure zero-effect computation, stochastic journal-memoizable inference,
    sandboxed-reversible execution, compensable effects, and irreversible
    one-way effects obey incompatible replay and forking rules.
5.  **Authority and trust boundary** (Abadi et al. 1993,
    `10.1145/155183.155225`; Myers & Liskov 1997, `10.1145/268998.266669`): an
    unprivileged agent cannot manufacture another principal's `says`
    attestation, widen a capability, or drop a taint/confidentiality label by
    composing unprivileged primitives.

Auditing the earlier informal `6+1` candidate basis (`commit`, `annotate`,
`query`, `transform`, `coordinate`, `actuate`, plus `spawn/cancel`) against
these five axes exposes **four primary ME defects** (plus `wake`/`steer`
overlap) and **seven CE gaps**, all resolved in §2.4:

<!-- mdformat off -->

| Candidate `6+1` Item | Audit Verdict | Exact Formal Defect | Resolution in `8+1` Basis (§2.4) |
|---|---|---|---|
| `commit` | **Keep (stratify)** | Conflated monotonic fresh-ID append (consensus `1`) with conditional CAS (consensus `∞`) and duplicated CAS inside `coordinate`. | Single atomic `commit` stratified into `commit.append` (monotonic, `1`) and `commit.cas` (non-monotonic, `∞`, incl. fenced `Lease` and atomic durable `EmitEvent`). |
| `annotate` | **Fails ME (redundant)** | In `Store`, a tag (`wc.tag`, `ac.rosetta`) is an immutable `Node` + `Edge`. Unforgeability comes from server-stamped `caller says`, not a separate write verb. | Demoted to a typed macro over `commit.append` with `GAP-08` `observed` provenance and `EdgeSchema` non-parentability. |
| `query` | **Keep (stratify)** | Blurred monotonic immutable-ID reads, non-monotonic live/absence reads, reactive blocking waits, and deterministic prompt rendering. | Stratified into `query.mono` and `query.live`; blocking waits move to `yield`; prompt rendering is typed `project` inside `transform`. |
| `transform` | **Fails ME (2-way conflation)** | Mixed pure deterministic value functions (`diff`, `TreeMerge`) with impure POSIX I/O (`workspace materialize`, which can fail, race, or leak files). | Restricted to pure, zero-effect, taint-join-preserving host computation (incl. `project`). `materialize` moves to `actuate(Sandboxed)`. |
| `coordinate` | **Fails ME (3-way bundle)** | Bundled non-blocking linearizable CAS, server-clock-fenced `Lease` (needed under FLP 1985, `10.1145/3149.214121`), and crash-safe suspending `barrier`. | CAS and clock-fenced `Lease` move to `commit.cas`; suspending `barrier` moves to `yield(Threshold ⊕ Timer)`. |
| `actuate` | **Fails ME (4-way bundle)** | Conflated stochastic LLM inference, sandboxed/reversible execution, compensable/one-way external effects, and human approval gates (`HITL ≠ MPA`). | Split into `infer`, `actuate` (`Sandboxed \| Compensable \| OneWay`), and `yield(Elicit)` (awaiting attested `human says` records). |
| `spawn / cancel` | **Partial ME & CE failure** | `wake` and `steer` reduce to `commit` + `yield`. Bare unstructured `spawn` leaks orphan children and omits scope restriction ($\nu$), `seal`, and typed return handshakes. | Replaced by structured `scope` / `spawn` / `cancel` nursery paired with `with_scope`. |
| *Missing (CE gaps)* | **7 gaps closed** | (1) Stochastic `infer`; (2) deterministic `project` (visibility/prefix/signature rules); (3) durable `yield` with deferred choice, timers, triggers, and `Elicit`; (4) $\nu$-scope restriction, capability attenuation, global linear budgets, and `endorse`/`declassify`; (5) two-phase cascading `redact` (passive blob TTL misses user deletion and derived summaries); (6) saga compensation + `OneWay` outbox; (7) ephemeral `emit` separated from durable `events.seq`. | Added as `infer`, `project` (in `transform`), `yield`, `with_scope` + `ac.reclassify`, `redact`, `Compensable(C)`/`OneWay` outbox, and `+1` `emit`. |

<!-- mdformat on -->

**Three unsound assumptions explicitly rejected by this specification:**

-   **Rejected Assumption A — "Composing individually atomic primitives is
    race-free by construction."** False. Atomic `claim`, `barrier`, and CAS
    still produce AB-BA lease deadlocks, cross-session deadlocks (Bettini et
    al. 2008, `10.1007/978-3-540-85361-9_33`), cyclic-repair non-termination
    when retry budgets are per-node rather than global (Bhardwaj, Singh &
    Bhardwaj 2026, `arXiv:2609.27871`), and all four mechanically verified
    multi-agent isolation anomalies of Khan (2026, `arXiv:2606.17182`):
    *stale-generation* (generating against superseded state), *phantom-tool*
    (tool registry shifting mid-generation), *causal-cascade* (retracted
    upstream output propagating), and *tool-effect reordering*. Compositional
    safety requires the §4.7 protocol safety contracts, sorted lease acquisition, global linear
    budgets, frozen mid-epoch `tools`, and commit-time CAS preconditions.
-   **Rejected Assumption B — "`verify` is merely `annotate`."** False.
    `verify` is a two-step cross-principal protocol: `actuate(Sandboxed,
    oracle, state_id)` executed by an *independent* verifier principal (never
    the author), followed by `commit.append(verifier says Proof)` carrying a
    non-vacuity witness (`checks_run > 0`). In a 69-loop catalogue of shipped,
    reviewed code, 47 gates were vacuous (Bhardwaj et al. 2026,
    `arXiv:2609.27871`).
-   **Rejected Assumption C — "`select` is merely `annotate`."** False.
    Recording a score is monotonic (`commit.append`). Selecting the single
    winner of a `Race` so a late-arriving strand cannot also win is a
    non-monotonic irrevocable commitment: `commit.cas` on `winner_move_id`
    followed by `cancel` on losing child scopes (Hellerstein 2026,
    `arXiv:2602.09435`).

### 2.2 Three Data Sorts and the Three-Class Trust Split

Physically, everything in Layer 0 is stored as `Node`, `Edge`, `Event`,
`Table`, `Lease`, and `Blob`. Semantically, Layer 1 partitions all persistent
state into **three data sorts**:

<!-- mdformat off -->

| Data Sort | Identity Rule | Mutability & Revision Law | Trust / Authority Rule | Layer 0 Encoding |
|---|---|---|---|---|
| **1. `Value`** | Content-addressed `sha256:<64-lower-hex>` (71 bytes; matches [`work-calculus.md`](./work-calculus.md) §4.1 and `sha2 = "0.10"` `[HEAD]`). | Pure, immutable, deduplicated within an ACL partition (`GAP-05`); domain algebra (`diff`, `TreeMerge`). | **Byte identity ≠ origin integrity:** SHA-256 proves bytes match the digest, *not* that the content is safe or trusted. Still carries an `IfcLabel`. | `Blob` + immutable manifest `Node` (e.g., `wc.state`, `ac.protocol` snapshot digest). |
| **2. `Record`** | Unique immutable ID: canonical lowercase RFC 9562 UUIDv7 (36 bytes, via `mint_uuid_v7` `[HEAD]`) for occurrences, or `sha256:` for deterministic tags/protocols. Two identical retries receive distinct UUIDv7s. | Append-only (`create_only`, `forbid_delete`, `immutable_tags`, `GAP-01`); causal edges acyclic in $O(1)$ (`GAP-02`). Revised only by appending a superseding `Record`; erased only by privileged `redact` (`GAP-11`). | Carries server-stamped `observed: ObservedMeta` (`GAP-08`), `RecordClass` (below), and `IfcLabel` (§2.3). Split structurally into parentable *occurrences* (`wc.entry`, `ac.move`) and non-parentable *tags* (`wc.tag`, `ac.rosetta`, `ac.forget`). | `Node` + `Edge` (`<= 16 KiB` inline body; `ac.rosetta` `<= 12 KiB`). |
| **3. `Cursor`** | Named mutable key (`label`, `scope_id`, `strand_id`, `lease:<ns>:<key>`). | Linearizable `commit.cas` (versioned) or server-clock TTL + strictly increasing `fencing_token`. Kept strictly off the permanent causal DAG. | Policy-guarded predicate (`wc.label`), coordinator/lease-fenced (`ac.scope_state`), or linearly conserved (`ac_budgets` `Grant`/`Budget` rows). | Mutable `Node` (CAS), `Table` (`silent: true`), `Lease` (`LeaseGraphNode` `[HEAD]`). |

<!-- mdformat on -->

A two-way split between "evidence" and "memory" is insufficient because
authoritative rules (opt-outs, deny lists, standing approvals, and active
protocols) are neither oracle observations nor lossy probabilistic memories.
Every `Record` therefore belongs to exactly one of **three disjoint trust
classes** (`RecordClass`):

<!-- mdformat off -->

| `RecordClass` | Examples | Who May Write | May Gate `actuate` / `Label` / `proven`? | Revision, Compaction & Retention |
|---|---|---|---|---|
| **`AttestedEvidence`** | `wc.tag` (`ProofReceipt`, `ReviewVerdict`), `ApprovalVoteBody` `[HEAD]`, `ac.reclassify`, `ac.completion` (supervisor-stamped). | `STORE_PRINCIPAL`, configured independent attestor (`allowed_write_principals`), or directly authenticated distinct `human:*`. | **Yes** — bound to exact digest, environment, `expires_at_ms`, and atomic non-revocation (`NoIncomingEdge`). | Never lossily rewritten. Monotonic insertion; **non-monotonic** validity under `supersedes` revocation and expiry. |
| **`NormativePolicy`** | `policy:*` (8 global docs), `ac.protocol` (narrowing-only `PROTOCOL.md` binding snapshot), `ac.scope`, opt-out/deny lists, owner-approved decisions (`OWNER_APPROVED_PROVENANCE_PREFIX` `[HEAD]`), provisional decisions. | `Owner` (`policy:*`), `Admin`/human (`PartyThresholds`), or authorized lead (narrowing-only `ac.protocol` snapshot and auto-expiring provisional decisions). | **Yes** — defines rules and permissions. **MUST NOT** be stored in or derived silently from `AdvisoryMemory`. | Versioned and explicitly superseded; **never** dropped by compaction. Provisional decisions auto-expire (`DEFAULT_PROVISIONAL_TTL_MS` = 30 d `[HEAD]`). |
| **`AdvisoryMemory`** | `ac.rosetta`, worker `ac.move` / `ac.blind_move` / `ac.reveal`, `ac.forget`, `kb:candidate`, `kb:lessons`, exploratory `Lab` notes. | Scope-local moves: assigned agent or human. Shared KB (`ac.rosetta`): root agent or dedicated `no_recurse` consolidator (**read-only for delegated children**). | **Never** — reference-only data, fenced in prompts with `KB_FENCE_OPEN` / `KB_FENCE_CLOSE` `[HEAD]`. | AGM-style belief revision (Alchourrón, Gärdenfors & Makinson 1985, `10.2307/2274239`) via append-only `supersedes`; lossy consolidation, rank decay, `<= 8–12 KiB` cap, cascading `redact`. |

<!-- mdformat on -->

*Note on `ac.rosetta` with `outcome = proven`:* An `ac.rosetta` node always has
`record_class = AdvisoryMemory` and still MUST NOT itself satisfy a promotion
gate. Its `outcome.status = "proven"` is strictly a verified index pointer
requiring `outcome.evidence_ref` to reference an unrevoked, unexpired
`AttestedEvidence` node at commit time (`GAP-03` + `Precondition::NoIncomingEdge`);
any gate MUST inspect the underlying `AttestedEvidence` record directly.

### 2.3 Server-Stamped Provenance and the IFC Product Lattice

Building on Myers & Liskov's decentralized label model (1997,
`10.1145/268998.266669`), CaMeL (Debenedetti et al. 2025, `arXiv:2503.18813`),
Fides (Costa et al. 2025, `arXiv:2505.23643`), LLMbda (Garby, Gordon & Sands
2026, `arXiv:2602.20064`), and APPA (Kravchenko et al. 2026,
`arXiv:2607.24625`), every `Record` separates **server-observed provenance**
(output-only; client values overwritten or rejected under `GAP-08`) from its
**IFC label** in the bounded product join-semilattice:

$$\mathcal{L} = (I, \sqsubseteq_I) \times (\mathcal{P}(K), \subseteq) \times (A, \sqsubseteq_A)$$

```rust
/// Output-only server-stamped provenance envelope (`GAP-08` [planned]).
/// Client-supplied values are rejected (or unconditionally overwritten by the
/// Store normalizer) before `validate_node_rules` executes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservedMeta {
    /// Authenticated caller principal (`human:<id>`, `agent:<id>`, or `store`).
    pub caller: String,
    /// Resolved human controller for owned/delegated agents, if any.
    pub controller: Option<String>,
    /// True iff `caller` is a directly authenticated human principal.
    pub is_human: bool,
    /// Authoritative server commit timestamp (UTC epoch ms; transaction time).
    pub record_time_ms: i64,
    /// Verified commit provenance (`PolicyProvenance` [HEAD]; adds `JsonSchema` in GAP-08).
    pub provenance: PolicyProvenance,
    /// Optional initiating principal from `CommitMeta::initiating_principal` [HEAD].
    pub initiating_principal: Option<String>,
}

/// Integrity ordering: rank 0 is most trusted; rank 4 is least trusted.
/// Lattice join is `max` (moves toward lower integrity / higher taint).
/// Missing or unrecognized values fail closed to `UntrustedExternal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrustClass {
    TrustedSystem = 0,
    VerifiedHuman = 1,
    InternalTool = 2,
    ModelGenerated = 3,
    UntrustedExternal = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordClass {
    AttestedEvidence,
    NormativePolicy,
    AdvisoryMemory,
}

/// Product IFC label carried by every `Record` and tracked as the harness
/// session read-set high-water mark (`hwm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IfcLabel {
    pub trust_class: TrustClass,
    /// Confidentiality restriction compartments (<= 8 on `ac.rosetta`, <= 16 on `ac.move`;
    /// each `^[a-z0-9][a-z0-9._:-]{0,47}$`). Join is set union.
    pub compartments: BTreeSet<String>,
    /// Reader allow-list (<= 16 entries, each <= 64 bytes).
    /// `["*"]` denotes workspace-wide (bottom element of restriction order;
    /// `"*"` MUST NOT be mixed with other entries). `[]` denotes closed
    /// (top element; rejected on normal commits unless `allow_empty_intersection`).
    /// Join is set intersection with `["*"]` as identity.
    pub audience: BTreeSet<String>,
}
```

**Why `ModelGenerated` (rank 3) is distinct from `UntrustedExternal` (rank 4):**
An `infer` output is always stochastic and untrusted for hard gates—it can
never be labeled `TrustedSystem`, `VerifiedHuman`, or `InternalTool`, and its
`RecordClass` is always `AdvisoryMemory`. However, collapsing clean model
output into `UntrustedExternal` would immediately trip `TurnState.tainted =
true` `[HEAD]`, causing `DefaultTaintAuthorizer` `[HEAD]` to clamp every
normal turn to `DoorClass::Read` and block ordinary `DoorClass::TwoWay` edits.
Separating the two ranks preserves exact alignment with `[HEAD]`:
`trust_class == UntrustedExternal` sets `TurnState.tainted = true` (sticky,
restricting the turn to `DoorClass::Read` + `return_output` and blocking
unconfirmed `DoorClass::OneWay`), while `ModelGenerated` permits
capability-authorized `TwoWay` actions without ever satisfying an
`AttestedEvidence` or `NormativePolicy` gate.

**Lattice join and anti-laundering law:** For labels $\ell_1 = (i_1, K_1, A_1)$
and $\ell_2 = (i_2, K_2, A_2)$:

$$\ell_1 \sqcup \ell_2 = \bigl(\max(i_1, i_2),\; K_1 \cup K_2,\; A_1 \sqcap_{\text{aud}} A_2\bigr)$$

where `{"*"}` $\sqcap_{\text{aud}} S = S$ and otherwise $A_1 \sqcap_{\text{aud}}
A_2 = A_1 \cap A_2$. If $A_1 \cap A_2 = \emptyset$, the commit fails closed
unless the target node explicitly sets `allow_empty_intersection` (quarantine
only, readable solely by `Owner`/`STORE_PRINCIPAL`). If `|K_1 ∪ K_2|` exceeds
the node kind's compartment cap (`8` on `ac.rosetta`, `16` on `ac.move`), the
commit fails closed rather than dropping a compartment.

-   **No schema-round-trip taint laundering:** Constructing a typed struct,
    validating against a typed protocol tool or `state` JSON Schema, calling
    `transform`, returning via `return_output`, or emitting an `ac.rosetta`
    summary MUST preserve $\ell_{\text{out}} \sqsupseteq \bigsqcup_{x \in
    \text{inputs}} \ell(x)$. A constructor or schema validator MUST NEVER reset
    a label to a clean default.
-   **Explicit, audited reclassification (`ac.reclassify`):** The *only* way to
    move downward in $\mathcal{L}$ is to append an immutable `ac.reclassify`
    record (`RecordClass::AttestedEvidence`) binding `(source_id,
    source_digest, from_label, to_label, kind, reason, schema_ref?)` and
    reference it from the derived node's `reclassify_ref` (`GAP-03` + `GAP-08`):
    -   `endorse` / `endorse_schema` (lowers `trust_class` rank; leaves
        `compartments` and `audience` unchanged or tighter): `endorse` is gated
        to `PartyThresholds { human: Member, agent: None }`; `endorse_schema`
        is gated to a configured independent deterministic sanitizer/verifier
        in `allowed_write_principals` with a required non-null `schema_ref`
        enforcing a shape-bounded exit schema (for example,
        boolean/enum/integer-only outputs from a disposable tainted child
        scope, following APPA, `arXiv:2607.24625`). Splitting the two kinds
        keeps `agent: None` intact on human `endorse`. The author of
        `source_id` (and any principal sharing its controller) MUST NOT endorse
        `source_id` (`forbid_self_target_owner` + bidirectional controller
        check).
    -   `declassify` (removes a compartment from `compartments` or widens
        `audience`; leaves `trust_class` unchanged or higher): gated strictly to
        `PartyThresholds { human: Admin, agent: None }` (or `Owner` for
        deployment-restricted compartments). Agents MUST NEVER declassify.
    -   `from_label` MUST equal `source_id`'s label, and `reclassify_ref`
        substitutes `to_label` **only** for the single `derived_from` entry
        matching `source_id` (joining all remaining entries unchanged; §7.3–§7.4).
-   **`Store` vs. harness enforcement split (omitted-edge threat model):**
    `Store` (`GAP-08`) mechanically checks $\ell_{\text{out}} \sqsupseteq
    \bigsqcup_{r \in \text{derived\_from}} \ell(r)$ over *declared*
    `derived_from` references, and forces `trust_class = UntrustedExternal`
    whenever `observed.provenance == PolicyProvenance::UntrustedData`. However,
    a stateless `Store` cannot detect that an agent *read* a tainted node
    earlier in its turn and intentionally *omitted* it from `derived_from` on a
    raw `/api/v1/commit`. Therefore, the runtime harness (`plugins/turn`,
    `RT-02`) MUST maintain a sticky per-session read-set high-water mark
    `hwm: IfcLabel`, join every `query` and `actuate` result's label into
    `hwm`, join `hwm` into every outbound `commit` and `return_output`, and
    keep the session's `Store` bearer token outside the untrusted agent shell.
    If a deployment grants an agent process an unmediated raw `Store` token,
    `Store` enforces declared-edge joins plus `ScopeAclEntry` read-ACL
    isolation only (see `OD-AC-01`).

### 2.4 The `8+1` Stratified MECE Primitives

Following algebraic effects and handlers (Plotkin & Power 2002,
`10.1007/3-540-45931-6_24`; Plotkin & Pretnar 2009,
`10.1007/978-3-642-00590-9_7`; Brachthäuser et al. 2020, `10.1145/3428194`),
Layer 1 specifies *what* operations a program performs, while the handler
supplies *how* (live `Store` execution, deterministic journal replay, or
in-memory simulation testing). The core consists of **8 irreducible primitives**
(spanning the pure host tier and three effect tiers) plus **1 ephemeral
streaming primitive (`+1`)**:

<!-- mdformat off -->

| # | Tier | Primitive & Conceptual Signature | Monotonic? | Consensus # | Replay / Fork Rule | Layer 0 / Runtime Seam |
|---|---|---|---|---|---|---|
| **1** | T1 / T2 · Store Write | `commit(ops, preconds, meta) -> Ok(CommitResult) \| Err(CommitError)` — stratified into **`commit.append`** (fresh UUIDv7 / idempotent content-addressed `Node`+`Edge`+`Blob`, no competing-key/absence precondition) and **`commit.cas`** (conditional `Precondition`, incl. deterministic-key `expected: 0`, `Label`, `Table`, `seal`, and clock-fenced `Lease`). | `append`: **Yes**; `cas`: **No** | `append`: `1`; `cas`: `∞` (+ server clock for `Lease`) | `append`: idempotent via `client_op_id`, safe to fork. `cas`: journal outcome; never blindly re-apply. Atomic `CommitOp::EmitEvent` provides durable outbox (WCP-24). | `StoreBackend::commit_with_meta`, `POST /api/v1/commit`, `/api/v1/leases/*` `[HEAD]` |
| **2** | T1 / T2 · Store Read | `query(mode, bounded_req) -> Page` — stratified into **`query.mono`** (immutable `create_only` IDs/blobs or repeatable-read `StoreRead::Snapshot`) and **`query.live`** (latest `Cursor`, unrevoked/absence checks). | `mono`: **Yes** (on fixed immutable set); `live`: **No** | `1` | Memoize returned versions/values in journal on replay. `query.live` MUST be re-validated via `commit.cas` before irrevocable writes (Laddad et al. 2022, `arXiv:2210.12605`). | `StoreRead` (13 variants, `MAX_SNAPSHOT_READS = 64`), `POST /api/v1/{read,query,table_revs}` `[HEAD]` |
| **3** | T0 · Privileged Erasure | `redact(target, phase: Hide \| Unhide \| Purge, redaction_id) -> RedactReceipt` — **not an agent verb** (`Admin`/`Owner`/`STORE_PRINCIPAL` only; agents emit value-free `request_forget`). | **No** | `∞` (linearizable lifecycle) | Never replayed by agents; `Purge` is irreversible and retains a `NodeVersion > 0` value-free tombstone stub. Cascades across reverse `ac.derived_from`. | `GAP-11` + `GAP-05` (`StoreFileAction::Delete` `[HEAD]`) |
| **4** | Host · 0-Effect | `transform(fn, values) -> Value` — pure, deterministic, bounded, zero-I/O, taint-join-preserving compute; includes `diff`, `TreeMerge`, `argmax`, schema validation, and **`project(dag, scope, epoch) -> Prompt`**. | N/A (pure) | `0` | Re-run freely; zero journal entry; safe to fork $k$-way. Excludes POSIX `materialize`. | Pure Rust host functions; `plugins/compaction` `align_cut_backward` / `tool_pairing_is_valid` `[HEAD]` |
| **5** | T3 · Stochastic | `infer(prompt, model, grammar, cache_mode, budget_slice) -> InferOutput` *(also written `sample` in statistical literature)* — stochastic, token-billed, non-world-mutating model generation. | N/A (stochastic) | `0` (local) | **Memoize** on replay; **safe to fork $k$-way** (multi-shot). Preserves `signature` and token usage. Output has `AdvisoryMemory` and `trust_class = max(ModelGenerated, ⊔ inputs)`. | `Model::complete_cancellable` / `complete_with_effort`, `TurnPhase::{ModelCalling, ModelCompleted}` `[HEAD]` |
| **6** | T3 · External Effect | `actuate(cap, class, call_id, payload, comp?) -> Ok(v) \| Err(e) \| Unknown` where `class ∈ {Sandboxed, Compensable(C), OneWay}`. | **No** (external) | External | **One-shot** (never fork across uncommitted `OneWay`). Structural `call_id` + `payload_digest`; 2-phase `op_dedupe`; `OneWay` staged in outbox; never auto-retry `Unknown`. | `reserve_op`/`renew_op`/`complete_op`/`fail_op_unknown`, `DoorClass`, `ToolReplaySafety` `[HEAD]` |
| **7** | T2 · Suspension | `yield(guards: NonEmpty<[Guard]>) -> GuardHit` — crash-safe, dehydratable wait over `Threshold \| Event(filter, since_seq) \| ChildDone(h) \| Elicit(spec) \| Timer(deadline_ms)`. | Single `Threshold`: **Yes**; `⊕` / `Timer`: **No** | `1` (threshold) / `∞` (paired with `commit.cas`) | Record winning `GuardHit` in journal on replay. Every `yield` MUST include a `Timer` or live `cancel` escape. | `TurnPhase::Parked`, `ParkReleaseOutcome`, `TurnSignalKind`, `cron_trigger:` `[HEAD]` |
| **8** | T3 · Lifecycle | `scope(νs, frame) { spawn(spec, child_frame) -> Handle; seal(s); }` and `cancel(s)` — structured nursery with monotonic `members` set, non-monotonic `seal`, typed `ac.completion`, and cascading region cancel. | `spawn` (add member): **Yes** (while unsealed); `seal`/`cancel`: **No** | `∞` (via `commit.cas` on `ac_sstate`/`ac_members`) | `cancel(s)` cascades to all descendants, revokes child leases/grants, and runs registered `Compensable` handlers `C_i` in reverse completion order. | `core::protocol` + `imp/` / `packages/swarm` `[planned]` + `imp spawn` + `CancellationToken` `[HEAD]` |
| **`+1`** | Ephemeral | `emit(scope_node_id, trace_item) -> ()` — best-effort, non-durable, lossy live progress/token streaming (transient trigger, WCP-23). | N/A (lossy) | `0` | Dropped / no-op on replay; **zero** DAG growth and **zero** `events.seq` increment; never relied on for safety or wakeups. | `POST/GET /api/v1/traces`, `GET /api/v1/traces/stream` (`TraceAppendItem` `[HEAD]`) |

<!-- mdformat on -->

*Subtraction check (ME):* Removing any one of the `8+1` primitives breaks a
distinct separation axis: `commit.append` cannot replace `commit.cas`
(consensus `1` vs. `∞`), and neither can be omitted (no durable state); `query`
cannot be synthesized from writes; `redact` cannot be built from append-only
`commit` (non-monotonic byte erasure); `transform` is the zero-effect pure host
(separated from `actuate` so replay needs zero journaling and zero I/O);
`infer` is neither `transform` (stochastic, billed) nor `actuate`
(non-world-mutating, safe to fork $k$-way and never yields
`E_EXECUTION_UNKNOWN`); `actuate` alone crosses the external OS/network
boundary; `yield` alone dehydrates a single agent with zero children across
crashes, timers, and `Elicit` without busy-polling; `scope`/`spawn`/`cancel`
alone mints fresh $\nu s$ nurseries, concurrent agents, and cascading
cancellation regions; and `emit` cannot be replaced by `CommitOp::EmitEvent`
without inflating durable `events.seq` (and conversely `emit` cannot replace
`CommitOp::EmitEvent` because a crashed subscriber loses transient traces).

*Note on `commit.append` vs. `commit.cas`:* Keeping both as stratified
sub-modes of `commit` matches Impromptu's single atomic
`StoreBackend::commit_with_meta` wire operation (so appending an `ac.move`,
updating a `Cursor`, and emitting a durable `CommitOp::EmitEvent` happen in one
transaction with zero phantom pre-commit messages), while preserving the exact
CALM/Herlihy distinction in every step rule and proof. A `Lease` is
`commit.cas` plus the `Store`-local bounded-skew clock oracle (`now_ms`) and a
strictly increasing `fencing_token` (Gray & Cheriton 1989,
`10.1145/74850.74870`; Kleppmann 2016), replacing destructive Linda `in(t)`
(Gelernter 1985, `10.1145/2363.2433`) so a crashed worker never permanently
loses a claimed work item.

#### `actuate` Effect Classes, Call Identity, and `HITL ≠ MPA`

<!-- mdformat off -->

| `actuate` Class | `[HEAD]` `DoorClass` | `[HEAD]` `ToolReplaySafety` | Examples | Durability & Rollback Contract |
|---|---|---|---|---|
| **`Sandboxed`** | `Read` or `TwoWay` (isolated CoW/sandbox) | `Safe` (`Read`) or `Unsafe` (`TwoWay`, re-runnable after sandbox reset) | Read file, hermetic test oracle, POSIX `workspace materialize`, CoW edit | Isolated to a disposable sandbox; discarded on `revert`/`cancel`. `Read` allowed when `TurnState.tainted == true`; `TwoWay` blocked when tainted. |
| **`Compensable(C)`** | `TwoWay` (external/shared) | `Unsafe` (default for `TwoWay` `[HEAD]`) | Create draft PR/branch, reserve staging resource, allocate temporary VM | 2-phase `op_dedupe` + registered reverse handler `C` (Garcia-Molina & Salem 1987; Bruni et al. 2005, `10.1145/1040305.1040323`). On `cancel`/abort, run `C_i` in reverse completion order; if `C_i` fails or returns `Unknown`, record `CompensationFailed` and escalate (never silently drop). |
| **`OneWay`** | `OneWay` | **Strictly `Unsafe`** (`ToolReplaySafety::validate_for_door` `[HEAD]`, `INV-MP-07`) | Merge/push to upstream, deploy binary, send external email/message, delete external data | Staged in a commit-gated outbox (AaOS, `arXiv:2612.14107`); 2-phase `reserve_op` → `renew_op` → `complete_op` / `fail_op_unknown`. On crash/expiry (`OpStatusKind::Unknown` / `E_EXECUTION_UNKNOWN`), **MUST NOT** auto-retry. Never reversed by `cancel` or `revert`. |

<!-- mdformat on -->

-   **Structural call identity (Jiang, Pan & Wu 2026, `arXiv:2611.06967`):**
    Every `Compensable` and `OneWay` call derives `client_op_id` (`<= 128`
    bytes, `MAX_CLIENT_OP_ID_LEN` `[HEAD]`) from
    `sha256(lineage_root_scope_id, callsite, fanout_pos, occurrence_count)`
    (where a fresh scope sets `lineage_root_scope_id = scope_id` and a
    mid-run `Protocol v2` successor scope inherits `v1`'s
    `lineage_root_scope_id`, §4.8) and passes
    `request_hash = canonical_json_sha256(payload)` to `reserve_op` `[HEAD]`.
    Replaying an unchanged call returns the journaled outcome with zero
    duplicate dispatch; changing `payload` for an already-reserved
    `client_op_id` returns `CommitError::IdempotencyConflict` and halts before
    spending.
-   **Tool-effect ordering:** Within one turn, `Compensable` and `OneWay` calls
    execute sequentially in declared `occurrence_count` order (never
    reordered by concurrent completion), eliminating Khan's (2026)
    *tool-effect reordering* anomaly. Parallel dispatch within one turn is
    permitted only for `Sandboxed` `DoorClass::Read` calls, whose results are
    still appended in declared call-index order.
-   **Failed-tool non-grounding:** When an `actuate` call returns `Err`
    (`is_error`) or `Unknown`, the harness MUST NOT extract or promote URLs,
    attachments, or claims from its error payload into trusted assets or
    `AttestedEvidence`.
-   **`Elicit` and `HITL ≠ MPA`:** Human gates are *not* outbound `actuate`
    calls; they are `commit.append(ac.elicit)` followed by
    `yield(Elicit(spec) ⊕ Timer(ttl))` awaiting directly authenticated
    `human says` records, reusing `ApprovalPolicy`, `ApprovalRule`,
    `ApprovalVoteBody`, `compute_effective_eligible`, and
    `evaluate_approval_tally` in `plugins/store/src/policy/scope_rbac.rs`
    `[HEAD]` (wired into `verify_one_way_approval` in
    `plugins/agents/src/command_approval.rs` `[HEAD]`):
    -   `HitlConfirm` (1-party supervisory): confirms that one directly
        authenticated `human:*` intended a unilateral action matching
        `params_sha256`. In `SingleUser` mode, the owner confirms directly. In
        `MultiUser` mode, because `compute_effective_eligible` `[HEAD]` strips
        `proposed_controller` when `is_multi_user == true`, a unilateral
        supervisory `HitlConfirm` is satisfied either by an inline human-owned
        command (per `verify_one_way_approval`) or an explicit 1-party
        `HitlConfirm` node omitting `proposed_controller` and tagged
        `ac_gate:hitl` (never `ac_gate:mpa`).
    -   `MpaQuorum { min_distinct_humans: k, exclude_proposer_controller }`
        (non-unilateral, `k >= 2`): requires `PolicyTenancyMode::MultiUser`
        and **fails closed with `TerminalDeny` in `SingleUser` mode**. Vote
        nodes carry `PartyThresholds { human: min_approver_role, agent: None }`
        so agents can never vote or endorse justifications. When
        `exclude_proposer_controller == true` (default), `ApprovalPolicy` uses
        `ApprovalRule::Quorum` with `quorum_count = Some(k)` (`k >= 2`, which
        rejects `k > eligible_count` at `[HEAD]`) over
        `compute_effective_eligible` (`require_non_empty_eligible = true`). If
        `Majority` or `Everyone` is selected—both ignore `policy.quorum_count`
        at `[HEAD]` (`scope_rbac.rs`)—`RT-03` MUST also enforce
        `effective_eligible.len() >= k` and `approves >= k`, failing closed with
        `TerminalDeny` when `eligible_count < k`. When `false`, it requires `1`
        directly authenticated `HitlConfirm` from `proposed_controller` *plus*
        `k - 1 >= 1` independent `ApprovalVoteBody` approvals from
        `compute_effective_eligible` (with `proposed_controller` stripped,
        enforcing the same `>= k - 1` floor). In
        both modes, at least `k >= 2` **distinct** directly authenticated
        `human:*` principals approve the exact `params_sha256`.
    -   `OobUrl` (out-of-band elicitation), `InputRequired`, and
        `AuthRequired`: bubble hierarchically from a child `scope` to its
        parent coordinator (or directly to the owning human UI). `OobUrl`
        inputs (credentials, secrets, confirmation tokens) MUST stay strictly
        outside `ModelContext` and `ac.move` bodies; tool-supplied URLs default
        to untrusted unless verified by host policy.

#### Collective Exhaustiveness Cross-Walk: All 43 Workflow Patterns (`WCP-1`–`WCP-43`)

Checked against Russell et al. (2006, `BPM-06-22`; building on van der Aalst
et al. 2003, `10.1023/A:1022883727209`, and YAWL, `10.1016/j.is.2004.02.002`):

<!-- mdformat off -->

| Pattern Family (`BPM-06-22`) | WCP Numbers | Encoding in `8+1` Basis | Notes on Soundness |
|---|---|---|---|
| **Basic Control Flow** | `1–5` | Host `seq`/`if` + `spawn` + `yield(Threshold(all))` | Pure `Pipeline` is a determinate Kahn Process Network (Kahn 1974) up to `infer` memoization. |
| **Advanced Branching & Sync** | `6–9, 28–33, 37–38, 41–42` | `yield(Threshold(k-of-N))` + `commit.cas(winner)` + `cancel(scope)` | Avoids YAWL's non-local OR-join (`7, 37, 38`) via explicit `ac_members` set + `seal` bit. |
| **Structural & Iteration** | `10–11, 21–22` | Fuel-bounded `fix_b` / `refine(k)` + global `global_repairs` budget | Arbitrary unbounded cycles halt at `global_repairs` / `steps` / `deadline_ms` (§4.7, `arXiv:2609.27871`). |
| **Multiple Instances** | `12–15, 34–36` | `scope` nursery: `commit.cas` inserts into `ac_members` while `seal_state == "false"`; `seal(s)` closes set before `yield(all)` | Eliminates late-`spawn` race in `WCP-15` (dynamic MI without a priori runtime count). |
| **State-Based** | `16–18, 39–40` | `yield(⊕)` + `commit.cas` (`16`, deferred choice); `commit.cas` precondition (`18`, milestone); fenced `Lease` (`17, 39, 40`) | `Lease` keys sorted canonically in ascending order to avoid AB-BA deadlock (§4.7). |
| **Cancellation & Force Complete** | `19–20, 25–27, 43` | Hierarchical `cancel(s)` + reverse saga `C_i` + `ac.completion` | Propagates to all descendants; revokes child leases/grants; leaves `OneWay` logged. |
| **Triggers** | `23–24` | `emit` on `/api/v1/traces` (`23`, transient) vs. `commit` + `CommitOp::EmitEvent` + `yield(Event(since_seq))` (`24`, persistent) | Never conflates lossy progress with crash-safe wakeups. |

<!-- mdformat on -->

### 2.5 Scoped Execution Frame (`with_scope`), Capabilities, and Linear Budgets

Every execution runs inside a typed scoping frame:

```text
with_scope(principal, model, context_mode, capabilities, linear_global_budget, protocol_ref) { body }
```

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextMode {
    /// Continue the same conversation prefix and KV cache (intra-agent next turn).
    /// Requires `child.principal == parent.principal` and `child.model == parent.model`.
    Inherit,
    /// Copy-on-write branch from a parent prefix snapshot (e.g., speculative probe).
    /// Inherits parent `hwm: IfcLabel`; uses `PromptCacheMode::ReadOnlyPrefix` by default.
    Fork,
    /// Fresh empty `messages` window; `hwm` starts at the label of the explicit
    /// initial brief + `protocol_ref` only (confines taint and breaks anchoring).
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptCacheMode {
    Default,
    /// Read a shared cached prefix without writing speculative child turns to it.
    ReadOnlyPrefix,
    Disable,
}

/// Linear global budget (`i64` >= 0 for additive fields to match `ColType::Int` [HEAD]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeBudget {
    // --- Additive (linearly conserved: parent.spent + parent.reserved <= parent.limit) ---
    pub tokens: i64,
    pub cost_micros: i64,
    pub steps: i64,
    /// Remaining child-spawn quota; spawning 1 child consumes 1 + `child.agents`.
    pub agents: i64,
    /// Global cyclic repair/retry budget shared across the entire scope tree (never per-node).
    pub global_repairs: i64,
    // --- Non-additive (monotonically tightened, NOT summed across parallel children) ---
    /// Absolute UTC epoch ms; `child.deadline_ms <= parent.deadline_ms`.
    pub deadline_ms: i64,
    /// Remaining nesting depth; `child.max_depth <= parent.max_depth - 1` (default root: 2).
    pub max_depth: i64,
}
```

**Four-layer monotonic capability algebra:** For a *delegated* child scope, the
effective capability set $E_{\text{child}}$ is:

$$E_{\text{child}} = C \cap C_d \cap (P_{\text{scope}} \triangleright D) \cap E_{\text{parent}}$$

where $C$ is the un-overridable deployment ceiling (`policy:rbac` and host
sandbox policy), $C_d$ is the protocol-derived allow-list (pruning protocol
tools not returned in `Binding.tools` by `Protocol::bind()`), $P_{\text{scope}}
\triangleright D$ is the scope's explicit policy overriding defaults $D$
(default-deny for unlisted actions, and `kb_write = false` for delegated
children), and $E_{\text{parent}}$ is the parent's effective capability set.
Hence $E_{\text{child}} \subseteq E_{\text{parent}}$ always holds (Dennis & Van
Horn 1966, `10.1145/365230.365252`; Birgisson et al. 2014; AgentCap,
`arXiv:2611.00729`).

*Delegated `spawn` vs. cross-principal invocation:* A parent `lead` that lacks
permission to emit `ProofReceipt` MUST still be able to request verification
from an independent `agent:verifier` without violating $E_{\text{child}}
\subseteq E_{\text{parent}}$. The calculus distinguishes:
1.  **Delegated `spawn`:** Creates a subordinate worker inheriting
    $E_{\text{child}} \subseteq E_{\text{parent}}$ (cannot gain any authority
    the parent lacks).
2.  **Cross-principal invocation:** The parent commits a typed request and
    transfers *only* a budget slice $B' \le B$ and an input scope handle to an
    independently authenticated, supervisor-provisioned principal $q$ (such as
    `agent:verifier`, `agent:reviewer`, or a `human:*` approver). Principal
    $q$'s authority comes strictly from $C_q \cap C_d$ in `policy:rbac`, never
    from the parent, and the parent can never forge `q says _`.

**Linear budget conservation (`split`, `debit`, `reclaim`):** Budgets are
graded/linear coeffects (Petricek, Orchard & Mycroft 2014,
`10.1145/2628136.2628160`; Orchard, Liepelt & Eades 2019,
`10.1145/3341714`; Concordat, `arXiv:2610.37461`). Each scope's row in
`ac_budgets` tracks, for every additive dimension
$d \in \{\text{tokens}, \text{cost\_micros}, \text{steps}, \text{agents},
\text{global\_repairs}\}$, three non-negative `i64` columns:
`limit_d` (`RbacTableRule::immutable_cols` `[HEAD]`), `spent_d`
(`reject_stale_monotonic_cols`, `GAP-04`), and `reserved_d`
(`non_negative_cols` `[HEAD]`), constrained by `checked_add(spent_d,
reserved_d) <= limit_d` (`GAP-09` `col_sum_lte_bounds`). `deadline_ms` and
`max_depth` use `reject_increasing_cols` (`GAP-09`). `TableDelete` is forbidden
via `allowed_ops: [Put, Patch]` `[HEAD]`.

-   **`split(p -> c, b)`** (atomic supervisor `commit.cas` with
    `Precondition::TableVersion` on `p` and `expected: 0` on `c`): requires
    `p.max_depth >= 1`, `b.max_depth <= p.max_depth - 1`,
    `b.deadline_ms <= p.deadline_ms`, and for each additive $d$,
    `p.spent_d + p.reserved_d + b_d <= p.limit_d` (for `agents`, adds `1` to
    `p.spent_agents` for spawning `c` itself plus `b.agents` to
    `p.reserved_agents`). Sets `p.reserved_d += b_d`, inserts `c` with
    `limit_d = b_d, spent_d = 0, reserved_d = 0, reclaimed = false`.
-   **`debit(s, δ)`** (atomic `commit.cas`, `δ_d >= 0`): sets
    `s.spent_d += δ_d`, rejected if `s.spent_d + s.reserved_d > s.limit_d`.
    Enforced **inside** each attempt (not only between attempts, per Bhardwaj
    et al. 2026, `arXiv:2609.27871`) using `StreamDeadline` `[HEAD]`,
    `CancellationToken`, `max_steps_per_turn` (`DEFAULT_MAX_STEPS_PER_TURN =
    200` `[HEAD]`), and provider `max_output_tokens` caps; any in-flight
    `infer` or `actuate` exceeding its remaining slice is cancelled and debits
    actual observed usage (clamped against an explicit pre-reserved per-call
    headroom so `spent_d <= limit_d` never under-reports; if a provider returns
    usage exceeding the cap, `spent_d` is set to `limit_d - reserved_d`, the
    overage is logged in `overage_tokens`, and the scope terminates with
    `BudgetExceeded`).
-   **`reclaim(c -> p)`** (atomic supervisor `commit.cas` once `c` is terminal,
    `c.reserved_d == 0` for all $d$, and `c.reclaimed == false`): sets
    `c.reclaimed = true`, `p.reserved_d -= c.limit_d`, and
    `p.spent_d += c.spent_d`. Because `c.spent_d <= c.limit_d`, `p.spent_d`
    only increases, `p.limit_d` stays immutable, and
    `p.spent_d + p.reserved_d` decreases by `c.limit_d - c.spent_d >= 0`.
    Storing `(limit, spent, reserved)` instead of a mutable `remaining` column
    supports reclaiming unused child budget without ever relaxing monotonicity,
    and `c.reclaimed` (checked under `Precondition::TableVersion`) prevents
    double-reclaim.

*Note on `global_repairs`:* Every cyclic repair edge (schema-repair retry,
`verify`-fail → `Resolve`, `review`-changes → revise) decrements
`global_repairs` via `debit(s, { global_repairs: 1 })`. A downstream stage
MUST NOT reset an upstream stage's repair budget. For a root scope with
`limit_global_repairs = R` and `limit_steps = S`, total repair transitions
across the entire scope tree are strictly `<= R` and total steps are strictly
`<= S`.

### 2.6 Small-Step Operational Semantics

A system configuration is $\langle \Sigma, \mathcal{O}, \mathcal{T},
\mathcal{A}, t \rangle$, where:

-   $\Sigma$ is the `Store` state (nodes with `visibility_state`, edges,
    tables, leases, partitioned blobs, `events` log with monotonic `seq`, and
    compiled `policy:*` bundle $\Pi$);
-   $\mathcal{O}$ is the 2-phase `op_dedupe` and external-world outbox map
    (`client_op_id -> (request_hash, Pending | Done(v) | Unknown)`, where
    `Done(v)` abstracts `OpStatusKind::{Committed, Rejected}` `[HEAD]`);
-   $\mathcal{T}$ is the bounded, lossy, in-memory `/api/v1/traces` ring buffer
    (strictly disjoint from $\Sigma$);
-   $\mathcal{A}$ is the finite map of active/parked/terminal scopes
    $s \mapsto (F_s, \text{hwm}_s, J_s, K_s, e_s)$ holding frame $F_s$,
    session IFC high-water mark $\text{hwm}_s \in \mathcal{L}$, durable
    journal $J_s$, completed-compensation stack $K_s$ (LIFO list of `C_i`),
    and continuation term $e_s$;
-   $t \in \mathbb{Z}_{\ge 0}$ is the `Store`-local monotonic/bounded-skew
    clock (UTC epoch ms).

Host combinators are standard `let x = e1 in e2` (`seq`), `if/match`,
fuel-bounded `fix_b(n, f)` (each iteration debits `steps`; each repair edge
debits `global_repairs`), `par(max_conc, min_success, fail_fast)` (desugared
to `scope` + `spawn` + `seal` + `yield` + `cancel`), and `try e rescue d`
(dispatching on `RejectionDisposition`: `Repairable`, `NeedsElicitation`,
`TerminalDeny`). The labeled transition rules
$\langle \Sigma, \mathcal{O}, \mathcal{T}, \mathcal{A}, t \rangle
\xrightarrow{\alpha} \langle \Sigma', \mathcal{O}', \mathcal{T}',
\mathcal{A}', t' \rangle$ are:

<!-- mdformat off -->

| Rule | Premises (Guards) | State Transition & Effect |
|---|---|---|
| **`R-Transform`** | $f$ is pure, total, and terminates within host step bound; inputs $v_1,\dots,v_n$ carry labels $\ell_1,\dots,\ell_n$. | Returns $v = f(v_1,\dots,v_n)$ with label $\ell_v = \bigsqcup_j \ell_j$. $\Sigma, \mathcal{O}, \mathcal{T}, J_s$ unchanged. For `project`, drops `display_only` and `OobUrl` fields, preserves `signature`, keeps `system[0..=1]` frozen for epoch, and keeps `tool_pairing_is_valid`. |
| **`R-Commit-Ok`** | `preconds` hold on $(\Sigma, t)$ (for `commit.append`: fresh/idempotent IDs only); `ops'` = normalize(`ops`, stamp `observed(F_s.principal, t)`); $\Pi$ accepts `ops'` (incl. `GAP-01`–`GAP-06`, `GAP-08`, `GAP-09`); every written `Record` satisfies $\ell \sqsupseteq \text{hwm}_s \sqcup \bigsqcup_{r \in \text{refs}} \ell(r)$ (or valid `ac.reclassify`); no `ref` is `Hidden`/`Purging`/`Purged`. | $\Sigma' = \text{apply}(\Sigma, \text{ops}')$ atomically (including any `CommitOp::EmitEvent`, advancing `seq` once per non-silent event; `silent: true` tables emit `0` events). Appends `CommitResult` to $J_s$. |
| **`R-Commit-Err`** | Any premise of `R-Commit-Ok` fails with diagnostic `diag` (`GAP-12`). | $\Sigma' = \Sigma$ (zero partial write, zero emitted `Event`). Returns `Err(diag)`. If `diag.disposition == TerminalDeny`, strips all hints/hidden-node details and increments repeat-error counter; if `Repairable`, retrying debits `global_repairs`. |
| **`R-Query`** | `req` is bounded (`<= 64` snapshot reads, bounded `Edges`); `ReadAuthorizer` filters $\Sigma$ for `F_s.principal`. | Returns `page` (`Expired(h)` for expired authorized blob, `Redacted` for `Hidden`/`Purged` authorized node, uniform opaque denial for unauthorized). Updates $\text{hwm}_s' = \text{hwm}_s \sqcup \bigsqcup_{x \in \text{page}} \ell(x)$; if `trust_class == UntrustedExternal`, sets `tainted = true`. Memoizes `(req, page)` in $J_s$. |
| **`R-Redact-Hide`** | Caller is `Admin`/`Owner`/`STORE_PRINCIPAL`; `target` is `Visible`. | Sets `target.visibility_state = Hidden`, synchronously hides up to `64` direct incoming `ac.derived_from` dependents, enqueues `(redaction_id, target, deletion_scope, status="sweeping")` in `ac_redaction_queue`, emits value-free `node.redacted(hidden)`. (`R-Redact-Unhide` reverses `Hidden -> Visible` only before `Purging`.) |
| **`R-Redact-Purge`** | Caller is `Admin`/`Owner`/`STORE_PRINCIPAL`; `target` is `Hidden`; cascade sweep for `redaction_id` has converged (`status="quarantined"`). | Transitions `Hidden -> Purging -> Purged`: sets `body = {}`, strips non-tombstone tags, bumps `version` (`> 0`), scrubs inline `body`/`title`/`tags` from prior `events` rows for `target` (preserving `seq`), deletes owned partitioned blobs, evicts matching `scope_node_id` from $\mathcal{T}$, emits value-free `node.redacted(purged)`. |
| **`R-Infer`** | `t < F_s.deadline_ms`; `debit(s, {steps: 1})` succeeds; remaining `tokens`/`cost_micros` `> 0`; `prompt` produced by `project` with epoch-frozen `tools` and `system[0..=1]`. | If `(call_idx)` is in $J_s$ (replay), returns memoized `out` with `0` model call. Else invokes `model` under `StreamDeadline` + `cancel_s`, debits observed `(tokens, cost_micros)`, labels `out` with `AdvisoryMemory` and $\ell_{\text{out}} = (\max(\text{ModelGenerated}, \text{hwm}_s.i), \text{hwm}_s.K, \text{hwm}_s.A)$, preserves `signature`, appends `out` to $J_s$. |
| **`R-Actuate-Exec`** | `cap ∈ F_s.capabilities`; `ToolAuthorizer::check_call` passes (if `tainted`, only `Sandboxed`/`Read` or `return_output`); for `OneWay`, required `HitlConfirm`/`MpaQuorum` matches `payload_digest` and `replay_safety == Unsafe`; `t < F_s.deadline_ms`. | For `Compensable(C)`/`OneWay`: `reserve_op(call_id, payload_digest)` in $\mathcal{O}$ (`IdempotencyConflict` if hash differs; return cached if `Done`; return `Unknown` without calling if `Unknown`). Executes call (one-shot). On `Ok(v)`: `complete_op`, push `C` onto $K_s$ (if `Compensable`), update $\text{hwm}_s' = \text{hwm}_s \sqcup \ell(v)$. On `Err(e)`: `complete_op(Err)`, do **not** ground assets from `e`, and set $\text{hwm}_s' = \text{hwm}_s \sqcup \ell(e)$ whenever `e` enters `ModelContext`. On crash/timeout/lease-expiry: `fail_op_unknown` → `Unknown` (`E_EXECUTION_UNKNOWN`), **never** auto-retry. |
| **`R-Yield-Park` / `R-Yield-Wake`** | `guards` is non-empty and contains `Timer(d)` (with `d <= F_s.deadline_ms`) or active `cancel_s`. | If no guard holds on $(\Sigma, t)$, checkpoints $J_s$ (`TurnPhase::Parked`), releases turn lease (`ParkReleaseOutcome`), and dehydrates. When guard $g \in \text{guards}$ holds (or `t >= d` or `cancel_s`), records winning `GuardHit(g)` in $J_s$ (for `OobUrl`, keeps secret payload outside `ModelContext`) and resumes (`TurnPhase::Resuming`). |
| **`R-Spawn`** | Parent `s` has `seal_state == "false"` and is non-terminal; `F_s.max_depth >= 1`; `split(s -> c, b)` succeeds; if delegated, $E_c \subseteq E_s$ and `kb_write ∉ E_c` (unless explicit consolidator/root grant); if `protocol_ref = Some(P)`, `P` is a verified `ac.protocol` snapshot (`<= 16_384` B, matching SHA-256 digest) and `Protocol::bind()` returns a namespaced `Binding` (§4.2, §4.7). | Mints fresh $\nu c$ (`ac_scope`, `ac_sstate`, `ac_budgets`), adds `c` to `ac_members(s)` atomically. Sets $\text{hwm}_c = \text{hwm}_s$ for `Inherit`/`Fork`, or $\ell(\text{brief}) \sqcup \ell(P)$ for `Clear`. Returns `Handle(c)`. |
| **`R-Seal`** | Caller is `s.coordinator`; `s.seal_state == "false"`. | Atomic `commit.cas` sets `s.seal_state = "true"` (monotonic via `monotonic_min_enum` `[HEAD]`; `R-Spawn` in `s` is now permanently rejected). |
| **`R-Cancel`** | Caller is `s.coordinator`, an ancestor coordinator (routed via `Admin`+/supervisor per §7.3 `bypass_roles`), `Admin`+, or `t >= F_s.deadline_ms` / `BudgetExceeded`. | Marks `s` `cancelling` (and `seal_state = "true"`); recursively fires `R-Cancel` on all non-terminal children $c \in \text{members}(s)$; awaits their terminal `ac.completion`; revokes `s`'s leases/grants; pops and runs each `C_i` from $K_s$ in LIFO order via `R-Actuate-Exec` (leaving `OneWay` records untouched); appends terminal `ac.completion(Cancelled)`; triggers `reclaim(s -> parent)`. |
| **`R-Exit`** | `s.seal_state == "true"`; every $c \in \text{members}(s)$ has a terminal `ac.completion` and `c.reclaimed == true`; `s` produced typed terminal outcome `r`. | Appends immutable `ac.completion(r)` with $\ell(r) \sqsupseteq \text{hwm}_s$; transitions `ac_sstate(s)` to terminal; runs `reclaim(s -> parent)`. |
| **`R-Emit`** | `trace_item` fits `MAX_TRACE_ENTRY_BYTES` (64 KiB `[HEAD]`); if `s` is blinded, `scope_node_id = Some(ac_blind_slot)`. | Appends `trace_item` to $\mathcal{T}$ (best-effort; may drop on ring eviction). $\Sigma, \mathcal{O}, J_s$, and `events.seq` are **strictly unchanged**. |

<!-- mdformat on -->

### 2.7 Compilation of Higher-Level Macros into the `8+1` Basis

No ergonomic verb is lost by shrinking the core. Every prior coordination and
Work Calculus operation compiles compositionally into the `8+1` primitives:

<!-- mdformat off -->

| Higher-Level Macro | Layer | Exact Compilation into `8+1` Primitives |
|---|---|---|
| `annotate(target, tag)` / `tag` | L2 | `commit.append(TagNode, [edge -> target])` (server stamps `observed`; non-parentable via `EdgeSchema`). |
| `endorse` / `endorse_schema` / `declassify` | L2 | Privileged `commit.append(ac.reclassify, [ac.reclassifies -> source])` (gated by `PartyThresholds` / `allowed_write_principals`). |
| `request_forget(topic, target_id)` | L2 | `commit.append(ac.forget { topic, target_id })` (value-free; triggers human/admin `redact`). |
| `fork(entry)` | L2 (`wc`) | `commit.cas(wc_strands, new_cursor -> entry)` + optional `actuate(Sandboxed, materialize(entry.state_id))`. |
| `step(strand)` | L2 (`wc`) | `actuate(Sandboxed, snapshot_ws)` → `commit.append(wc.entry)` + `commit.cas(wc_strands, h -> e')` (one atomic `commit`). |
| `revert(strand, r)` | L2 (`wc`) | `commit.append(wc.entry { kind: Revert, reverts_to: r, unreversed_effects })` + `commit.cas(wc_strands)` + `actuate(Sandboxed, materialize(r.state_id))`. |
| `summarize(strand, anchor)` | L2 (`wc`/KB) | `transform(project)` → `infer(summary_schema)` → `commit.append(Summarize \| ac.rosetta, label = ⊔ inputs)`. |
| `join(p_0, p_1..p_k)` | L2 (`wc`) | `transform(tree_merge(states))` → `commit.append(wc.entry { kind: Join })` (zero `infer`). |
| `verify(state, suite)` | L2 | Cross-principal invocation of independent `verifier`: `actuate(Sandboxed, run_suite)` → `commit.append(ProofReceipt { checks_run > 0 })`. |
| `barrier(s, k, ttl)` | L2 | If `k == all`: `commit.cas(seal(s))`; then `yield(Threshold(terminal_count(s) >= k) ⊕ Timer(ttl))`. |
| `select(s, score_fn)` | L2 | `query.mono(scores)` → `transform(argmax)` → `commit.cas(ac_sstate.winner, None -> Some(w))` → `cancel(losers)`. |
| `human_gate(spec, ttl)` | L2 | `commit.append(ac.elicit(spec))` → `yield(Elicit(spec) ⊕ Timer(ttl))`. |
| `bisect` / `converge` | L2/L3 (`wc`) | Bounded `fix_b` over `commit.cas(lease:wc_label)` → `join` → `verify` → `commit.cas(wc.label, [Proofs, NoIncomingEdge, LeaseHeld])`. |
| `export` (to Git / forge) | L2 (`wc`) | `actuate(OneWay, call_id, push_diff)` → `commit.append(ExternalRefTag)`. |

<!-- mdformat on -->

### 2.8 What the Calculus Can — and Cannot — Prove

Following Wright & Felleisen's (1994, `10.1006/inco.1994.1093`) separation of
*preservation* and *progress*, this specification states its exact soundness
boundary assuming a trusted `imp state` (with `GAP-01`–`GAP-06`, `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12`) and a trusted
runtime harness (with `RT-01`–`RT-05`):

-   **Provable (preservation, safety, and bounded termination):**
    1.  *DAG acyclicity and prefix closure* at unbounded depth in $O(1)$ per
        edge (`GAP-01` + `GAP-02`), preserved even after `redact(Purge)`
        because `NodeVersion` stays `> 0`.
    2.  *No unattested, self-attested, or revoked gate passage* (`GAP-03` +
        `GAP-04` + `Precondition::NoIncomingEdge` + `HITL ≠ MPA`).
    3.  *Monotonic capability attenuation and non-malleable IFC labels* across
        delegated `spawn`, `transform`, `infer`, schema round-trips, and
        `ac.rosetta` (up to the explicit `Store` vs. harness omitted-edge
        boundary in §2.3).
    4.  *Bounded termination and spend conservation:* every `scope` tree
        terminates in `<= limit_steps` steps and `<= limit_global_repairs`
        repair transitions, with `0 <= spent + reserved <= limit` on every
        additive budget dimension (`arXiv:2604.11767`, `arXiv:2609.27871`).
    5.  *Single-protocol conformance and zero orphan children:* runtime
        monitors reject illegal moves before side effects; structured `scope`
        exits only after all descendants reach terminal `ac.completion`.
    6.  *At-most-once outbox dispatch intent and explicit `Unknown`:* no silent
        duplicate `OneWay` call on replay of an unchanged
        `(client_op_id, request_hash)`.
-   **Not provable (fundamental limits):**
    1.  *Semantic correctness of an oracle:* the calculus proves
        `verifier says Pass` with `checks_run > 0`, not that the test suite
        detects every defect. Even after achieving `0/209` false accepts on one
        mutant set, a fresh mutant operator family yielded a `23.3%`
        false-accept rate (Bhardwaj et al. 2026, `arXiv:2609.27871`).
    2.  *Unbounded asynchronous liveness without timeouts:* by FLP (Fischer,
        Lynch & Paterson 1985, `10.1145/3149.214121`), consensus progress
        cannot be guaranteed asynchronously with even one faulty participant.
        Progress here is **bounded progress**: every `yield` has a `Timer` or
        `cancel` escape, and every `Lease` has a bounded TTL.
    3.  *Semantic fidelity of `infer` or `summarize`:* a model can emit a
        schema-valid falsehood or drop detail under the Data Processing
        Inequality (DPI; Shin 2026, `arXiv:2605.01704`).
    4.  *Exactly-once execution on non-idempotent third-party APIs:* if a
        remote server commits and drops the reply, the calculus guarantees only
        durable `OpStatusKind::Unknown` (`E_EXECUTION_UNKNOWN`), never silent
        auto-retry.
    5.  *Complete erasure of data already exfiltrated externally:* `redact`
        purges `Store`, `events`, partitioned blobs, `/api/v1/traces`, and
        managed local `Tape`s; it cannot retract a completed `OneWay` external
        transmission.

### 2.9 Preservation Invariant Matrix (`INV-AC-01`–`INV-AC-22`)

Every invariant below maps symmetrically to the adversarial behavioral test
oracles `T-AC-01`–`T-AC-20` in §8.2 (zero orphan invariants, zero orphan
tests).

<!-- mdformat off -->

| ID | Scope | Invariant Statement | Enforcement Layer | Test Oracle |
|---|---|---|---|---|
| `INV-AC-01` | Option B / Kernel | `core/` holds strictly pure traits and wire types (zero I/O, zero heavy deps, zero cross-imports among `core::protocol`, `core::state`, and `core::agent`). `core/`, `plugins/store/`, `plugins/store_http/` (target `packages/store`), and `imp state` contain zero `packages/*` domain imports, zero `ac.*`/`wc.*` constants, zero `--dialect` flags, and zero domain HTTP routes or projections; `imp/` contains zero workflow or JSON protocol DSL and no `workflow/` crate. | Build graph + `verifiers/doctor.sh` + `pre_push_audit.sh` | `T-AC-20` |
| `INV-AC-02` | Sorts & Trust | Every `Record` has exactly one `RecordClass` (`AttestedEvidence`, `NormativePolicy`, `AdvisoryMemory`). `AdvisoryMemory` NEVER satisfies a hard gate; `NormativePolicy` is NEVER stored in or silently promoted from `AdvisoryMemory`. A valid SHA-256 `Value` digest NEVER resets or upgrades `TrustClass`. | `policy:graph_schema` `[HEAD]` + `GAP-03` + `GAP-08` + `core::types` | `T-AC-01`, `T-AC-12` |
| `INV-AC-03` | Immutability & DAG | `ac.protocol`, `ac.scope`, `ac.move`, `ac.blind_move`, `ac.blind_slot`, `ac.reveal`, `ac.completion`, `ac.reclassify`, `ac.rosetta`, `ac.forget`, and `ac.elicit` reject overwrite, `PatchNode`, tag mutation, and `DeleteNode` for all non-`store` callers. Causal edges are acyclic at unbounded depth (`> 64`) in $O(1)$; non-parentable tags accept zero outgoing-from-occurrence parent edges. `Purged` tombstones retain `NodeVersion > 0`. | `GAP-01` + `GAP-02` + `GAP-11` + `EdgeSchema` `[HEAD]` | `T-AC-01`, `T-AC-15` |
| `INV-AC-04` | CALM & Isolation | `query.live` NEVER authorizes an irrevocable write without atomic `commit.cas` preconditions (`NodeVersion`, `TableVersion`, `NoIncomingEdge`, or `LeaseHeld`). `select` sets `winner_move_id` at most once via `commit.cas`. Concurrent phase changes and revocations abort stale commits (blocking *stale-generation* and *causal-cascade*). | `StoreBackend` + `monotonic_min_enum` `[HEAD]` + `GAP-03` + `GAP-04` | `T-AC-02`, `T-AC-17` |
| `INV-AC-05` | Provenance & IFC | `observed` is server-stamped (client values rejected/overwritten). `transform`, `infer`, `Protocol` schema round-trips, `return_output`, and `ac.rosetta` enforce $\ell_{\text{out}} \sqsupseteq \bigsqcup \ell_{\text{in}}$; `infer` sets `trust_class >= ModelGenerated`; missing/unknown fails closed to `UntrustedExternal`; empty `audience` intersection and compartment-cap overflow fail closed; harness `hwm` joins all session reads. Only a gated `ac.reclassify` performs `endorse` or `declassify` (agents never `declassify`). | `GAP-08` + `GAP-03` + `PartyThresholds` `[HEAD]` + `RT-02` | `T-AC-03`, `T-AC-13` |
| `INV-AC-06` | Pure `transform` | `transform` executes zero I/O, zero network, zero `Store` mutation, and zero `infer`. `project` strips `display_only` fields and `OobUrl` secrets from `ModelContext`, preserves `Message.signature` and `ToolCall.signature` verbatim, and never splits a `ToolCall`/`ToolResult` pair. | `packages/agent` + `align_cut_backward` / `tool_pairing_is_valid` `[HEAD]` + `RT-01` | `T-AC-04`, `T-AC-09` |
| `INV-AC-07` | `infer` vs. `actuate` | `infer` is memoized on replay and safe to fork $k$-way. `actuate` is one-shot; `Compensable` and `OneWay` bind `(client_op_id, request_hash)` via 2-phase `op_dedupe`, execute sequentially in `occurrence_count` order (no *tool-effect reordering*), and reject payload drift with `IdempotencyConflict`. `OneWay` uses a commit-gated outbox, enforces `ToolReplaySafety::Unsafe`, and NEVER auto-retries `Unknown`/`E_EXECUTION_UNKNOWN`. Failed tool calls NEVER ground trusted assets. | `op_dedupe` + `TurnJournal` + `ToolReplaySafety` `[HEAD]` + `RT-02` | `T-AC-05` |
| `INV-AC-08` | `HITL ≠ MPA` | `HitlConfirm` NEVER satisfies an `MpaQuorum` gate. `MpaQuorum` requires `k >= 2` distinct directly authenticated `human:*` principals signing exact `params_sha256`, enforces `agent: None`, and fails closed with `TerminalDeny` in `SingleUser` mode or on empty `effective_eligible`. `OobUrl` secrets NEVER enter `ModelContext` or `ac.move`. | `ApprovalPolicy` / `evaluate_approval_tally` / `PartyThresholds` `[HEAD]` + `RT-03` | `T-AC-06` |
| `INV-AC-09` | `yield` & `emit` | Every `yield` carries a `Timer(d <= deadline_ms)` or live `cancel` escape and survives crash/dehydration. Persistent triggers (WCP-24) commit atomically inside `commit` (zero phantom pre-commit messages). `emit` (WCP-23) routes strictly to `/api/v1/traces` with zero DAG nodes and zero `events.seq` delta. `cron_trigger` trips a circuit breaker after `max_consecutive_failures` (default `3`). | `TurnJournal` + `traces.rs` `[HEAD]` + `RT-05` | `T-AC-07` |
| `INV-AC-10` | Structured `scope` | Every `spawn` belongs to an unsealed parent `scope`. `yield(all)` fires only when `seal_state == "true"` and every `ac_members` entry has a terminal `ac.completion`. `cancel(s)` cascades to all descendants, revokes child leases/grants, runs `Compensable` `C_i` in LIFO order, never removes `OneWay` records, and exits with zero orphan children. | `imp/` / `Protocol` nursery + `monotonic_min_enum` `[HEAD]` + `GAP-01` + `GAP-04` | `T-AC-08` |
| `INV-AC-11` | Caps & Budgets | Delegated `spawn` satisfies $E_{\text{child}} \subseteq E_{\text{parent}}$; cross-principal invocation transfers only budget and input, never `says`. Every additive budget satisfies `0 <= spent + reserved <= limit` (checked `i64`), `limit` immutable, `spent` non-decreasing, `reclaimed` flipped at most once; `deadline_ms` is non-increasing and `max_depth` strictly decreases. `global_repairs` is global across all cycles and enforced inside attempts. | `RbacTableRule::immutable_cols` `[HEAD]` + `GAP-04` + `GAP-09` + `RT-02` | `T-AC-08`, `T-AC-11` |
| `INV-AC-12` | Child KB & Traces | Delegated child scopes are read-only to shared `ac.rosetta` by default (enforced at both harness and `Store`). Separate agent conversations are NEVER flattened into one transcript; exports preserve `driver: conversation \| engine` and tag `Race` forks `unhinted` vs. `Revert`-with-hint retries `hinted`. | `policy:rbac` + `GAP-03` + `RT-02` + `RT-04` | `T-AC-04`, `T-AC-14` |
| `INV-AC-13` | Separation of Duty | Protocol capability limits are enforced by physical tool stripping (`Binding.tools`) / `ToolAuthorizer` plus `Store` `policy:*`, never prompt prose alone. Review, endorsement, and gate edges enforce `forbid_self_target_owner` and unconditional bidirectional controller conflict (including two sibling agents sharing one controller). Gated protocols forbid author == test-writer and judge == candidate-writer and require positive non-vacuity witnesses (`checks_run > 0`). | `ToolAuthorizer` + `EdgePolicyRule` + `scope_rbac` `[HEAD]` + `GAP-03(e)` + §4.7 | `T-AC-06`, `T-AC-11` |
| `INV-AC-14` | Pinned `Protocol` | Active `Binding.pinned_instructions` (archived as `ac.protocol` snapshot) sits in `system[1]` (separate from `system[0]` and outside `PinnedNotes`'s 16 KiB eviction pool), stays byte-identical within a compaction epoch, and survives repeated compactions verbatim. Mutable scope state is appended at the `messages` tail. Execution/security hooks and `policy:*` remain live mid-epoch. `ac.protocol` `> 16_384` bytes fails loud (never truncated). | `NodePolicyRule::max_body_bytes` + `plugins/compaction` `[HEAD]` + `RT-01` | `T-AC-09` |
| `INV-AC-15` | Tool Prefix & Revision | Wire `tools` and `tool_choice` stay byte-identical mid-epoch via startup `Protocol::bind()` (single or multi-protocol, namespaced) or `preserve_wire_tool_specs = true` + call-time gating (zero *phantom-tool* anomaly). Unconstrained reasoning precedes typed move emission. Mid-run protocol edits publish an immutable `v2` snapshot in a successor scope and freeze committed `(client_op_id, request_hash)` calls. | `TurnState::preserve_wire_tool_specs` `[HEAD]` + `RT-01` + `imp/` | `T-AC-09`, `T-AC-10` |
| `INV-AC-16` | Outbox Pub/Sub & Errors | Overlay-free `ac.protocol` snapshot writes cause zero `policy:node_rules` writes and zero `CompiledPolicyBundle` invalidations. `ac.move.protocol_ref` MUST equal `ac.scope.protocol_ref` (narrowing-only authority; opaque denial on invisible `ref_id`). Every outbox `EmitEvent` commits atomically with its `Store` write; `topic=inbox:<ns>:<agent_id>` filters strictly server-side with exact match (0 bytes to idle/prefix-sibling agents) and direct fan-out `<= 32` (broadcasts use `channel:<id>`). `TerminalDeny` omits all bypass/retry hints and hidden-node details. | `CommitOp::EmitEvent` `[HEAD]` + `store_http` SSE + `GAP-03` + `GAP-12` + `RT-02` | `T-AC-10` |
| `INV-AC-17` | Protocol Safety & BSPL | `Protocol::bind()` mints a protocol-scoped `AgentId` with zero `&StoreView` in `trait Protocol`; `ac.protocol` snapshots match their canonical SHA-256 digest. `Store` rejects `visibility_state` (`open -> blinded`) and `seal_state` (`true -> false`) regressions (`monotonic_min_enum` `[HEAD]`), unauthorized `ac.scope_state` writes (`GAP-03`/`GAP-04`), and competing BSPL `out`/`nil` bindings (`GAP-01` `ac_bindings` + `GAP-03` `NoIncomingEdge`). Protocol code and harness enforce sorted ascending multi-lease acquisition, positive non-vacuity gates, and bounded `global_repairs` (§4.7). | `monotonic_min_enum` `[HEAD]` + `GAP-01` + `GAP-03` + `GAP-04` + `Protocol` tests | `T-AC-11` |
| `INV-AC-18` | Rosetta `6+1` & Cap | `ac.rosetta` uses `Option<StateId>`, incremental `deltas` (never monolithic overwrite), `<= 8_192` B split target, and `12_288` B hard `max_body_bytes`. `outcome = proven` requires an unrevoked, unexpired `AttestedEvidence` `evidence_ref`. `derived_from` (`1..=32`) and `protocol_ref` stay preserved; `sources_elided > 0` forces `trust_class = UntrustedExternal`, tag `ac_lineage:partial`, and conservative scope-level redaction quarantine. | `NodePolicyRule::max_body_bytes` `[HEAD]` + `GAP-03` + `GAP-08` + `plugins/knowledge` | `T-AC-12`, `T-AC-13` |
| `INV-AC-19` | Validity & Consolidation | Every `ac.rosetta` carries bitemporal validity (`observed.record_time_ms` + `valid_from_ms`/`invalid_at_ms?`/`expires_at_ms?`/`aspect`) and optional `verbatim_quote`. Expired, invalidated, or superseded entries never rank as current. Corroboration deduplicates by `provenance_roots`. Consolidators run with `NormativePolicy` read-only, `no_recurse = true`, and audience-partitioned inputs. | `plugins/knowledge` + `GAP-03` + `GAP-08` | `T-AC-13`, `T-AC-14` |
| `INV-AC-20` | Cascading `redact` | `redact` follows `Visible -> Hidden -> Purging -> Purged` (`Unhide` only from `Hidden`). `request_forget` and `node.redacted` are value-free. `Hide` blocks reads immediately and quarantines transitive reverse-`ac.derived_from` dependents plus `ac_lineage:partial` nodes in `deletion_scope`. `Purge` scrubs `body`, tags, prior inline `node.put` payloads, blobs, and traces while keeping `NodeVersion > 0`. Unauthorized callers receive uniform opaque denial. User-owned core memory has no forced default TTL; taint-bounded traces keep hard TTL. | `GAP-05` + `GAP-11` + `plugins/knowledge` + `plugins/tape` | `T-AC-15` |
| `INV-AC-21` | Blinded Scopes | While `ac_sstate.visibility_state == "blinded"`, sibling `worker_j` cannot read `worker_i`'s `ac.blind_move`, its `node.put`/`edge.put` events, or its `scope_node_id`-bound `/api/v1/traces`. `worker_i` cannot emit public `ac.move` or redirect `coordinator`. `coordinator` cannot mutate `ac.blind_move` or forge `ac.reveal` payload/author. `ac.reveal` fails if any `derived_from` source is `Hidden`/`Purging`/`Purged`. | `sender_and_assignee_only` + `ScopeAclEntry` + `traces.rs` `[HEAD]` + `GAP-01` + `GAP-03` + `GAP-08` + `GAP-11` | `T-AC-16` |
| `INV-AC-22` | Regimes & L2 Seam | `Solo` (Swarm of 1 in `packages/swarm`) is the default regime. Transitions require observable predicates, minimum dwell/cooldown hysteresis, and `<= max_regime_transitions`; `Factory`/`Race` → `Lab` spawns a fresh `Clear` scope. Non-file scopes emit zero `wc.*` writes. File-backed scopes preserve `INV-WC-01`–`INV-WC-22`, disjoint `ac.*`/`wc.*`/`swarm` namespaces, `silent: true` `ac_*` tables, and `<= 64` `MAX_SNAPSHOT_READS` per commit. | `packages/swarm` + `packages/work-calculus` `[planned]` + `policy:*` | `T-AC-17`, `T-AC-18`, `T-AC-19` |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 3. Intra-Agent vs. Inter-Agent Unification and the Four Operational Asymmetries

### 3.1 One Calculus Across Time and Space

Because an LLM retains no mutable weights between calls, a single agent at turn
$t + 1$ (especially after compaction or process restart) is structurally a
fresh computation reading persisted state emitted at turn $t$. In Linda's
generative communication model (Gelernter 1985, `10.1145/2363.2433`; Carriero
& Gelernter 1989, `10.1145/63334.63337`), `Store` decouples producers and
consumers symmetrically across *time* (intra-agent) and *space* (inter-agent).
In the Actor model (Hewitt, Bishop & Steiger 1973; Agha 1986,
`10.7551/mitpress/1086.001.0001`), a turn transition or compaction is
`become(next_context)`, and in CoALA (Sumers et al. 2023, `arXiv:2309.02427`),
both operate over working, episodic, semantic, and procedural memory.

Both axes execute the exact same `8+1` primitives and the same causal DAG:

<!-- mdformat off -->

| Primitive | Intra-Agent (One Agent Across Time / Compaction) | Inter-Agent (Multiple Agents in Parallel / Across Namespaces) |
|---|---|---|
| `commit` | Checkpoint a turn or failed attempt; rewind `context_parent` on a model-fault retry while keeping the failed `Record` linked in `parents` (same dual-pointer join as inter-agent merge). | Publish an `ac.move`, `ac.blind_move`, `ac.completion`, or `wc.entry` with atomic `CommitOp::EmitEvent`; CAS-advance `ac.scope_state`, `wc.label`, or `Lease`. |
| `query` | Reload prior dead ends, active leases, and compacted raw records after compaction or restart. | Read peer artifacts, `ac.rosetta` entries by `scope`, and attested `ProofReceipt`s across protocols. |
| `redact` | Privileged erasure of a leaked secret or user-deleted memory and its derived self-summaries. | Same two-phase `Hide → Purge` cascade across all reverse `ac.derived_from` dependents written by any agent or human. |
| `transform` | Pure local `diff`, schema check, and `project(dag, scope, epoch) -> Prompt` (preserving `signature` and call/result pairs). | Pure mechanical 3-way/AST `TreeMerge` (`join`), `argmax` over race scores, and deterministic `ProtocolSnapshot` digest / schema checks. |
| `infer` | Next-turn generation reusing the append-only KV-cache prefix (`Inherit`). | Parallel $k$-way generation across isolated or heterogeneous models (`Fork` or `Clear`). |
| `actuate` | Local file read/edit, sandboxed test run, or `OneWay` external call under 2-phase `op_dedupe`. | Cross-principal verifier oracle run, `Compensable` staging step, or gated `export`/deploy. |
| `yield` | Dehydrate across a timer, `cron_trigger:`, or 1-party `HitlConfirm` without holding a live process. | Wait on `k`-of-`N` `barrier`, `ChildDone`, peer `Event(since_seq)`, or `k`-human `MpaQuorum`. |
| `scope` / `spawn` / `cancel` | Open a disposable `Clear` sub-scope to fold a noisy subtask or confine taint; cancel a wedged sub-attempt. | Launch `k` `Factory`/`Race`/`Lab` children under `seal`, cancel losing subtrees, and unwind sagas. |
| `emit` (`+1`) | Stream live tokens and step progress to the UI via `/api/v1/traces`. | Stream per-worker progress gated by `TraceAppendItem::scope_node_id` (isolated while blinded). |

<!-- mdformat on -->

*Unified causal-join rule:* An intra-agent retry after a model-visible failure
(such as malformed output or truncation) and an inter-agent receipt of a child
completion or peer message use the same causal shape: the new `Record` links
the active `context_parent` (rewound to the pre-error record on retry, or kept
at the recipient's tip on message receipt) while attaching `ac.derived_from`
edges to the failed attempt or source peer records. Compaction likewise records
a `CompactionCheckpointRecord` (`plugins/tape/src/context_deltas.rs` `[HEAD]`)
with a `constructed_from` pointer (`RT-04`) to the summarization call so
neither causal provenance nor the active token window is conflated.

### 3.2 The Four Irreducible Operational Asymmetries

Sharing one primitive basis does **not** make a spawned subagent operationally
identical to the next turn of the same agent. Four asymmetries MUST be enforced
as explicit compilation and security rules—never flattened away:

<!-- mdformat off -->

| Asymmetry | Intra-Agent (`Inherit`) | Inter-Agent / Child (`Fork` or `Clear`) | Mandatory Rule & Invariant | Public Evidence |
|---|---|---|---|---|
| **1. KV-cache locality & information loss (DPI)** | Append-only prefix reuses cached KV tensors and preserves opaque `Message.signature` / `ToolCall.signature` `[HEAD]` at zero handoff serialization loss, but executes strictly serially in wall-clock time. | Distinct models or divergent histories cannot share KV caches; every handoff re-prefills context, and every summary handoff obeys $I(E; O^{t+1}) \le I(E; O^t)$ unless readers can re-read primary evidence $E$. Separate conversations cannot be concatenated into one legal transcript. | Compile homogeneous sequential steps into one `Inherit` scope; keep `Fork` on `PromptCacheMode::ReadOnlyPrefix`; keep `derived_from` pointers to primary evidence; never flatten separate conversations (`INV-AC-06`, `INV-AC-12`, `INV-AC-14`). | OneFlow (`arXiv:2601.12307`); SGLang (`arXiv:2312.07104`); `git-harness` (`arXiv:2611.40368`); Tran & Kiela (`arXiv:2604.02460`); Shin (`arXiv:2605.01704`). |
| **2. Read-only child KB authority (default)** | A root agent (or a dedicated, isolated `no_recurse` consolidator) holds direct interaction context with the user/owner and MAY write shared `ac.rosetta` entries within its `IfcLabel`. | A delegated child scope sees only a task brief and partial context; treating a parent brief or local hypothesis as a standing global fact pollutes shared memory and risks authority collapse and origin laundering. | Delegated children have **read-only** access to shared `ac.rosetta` by default (`kb_write ∉ E_child` in `ToolAuthorizer` **and** denied by `Store` `policy:rbac` on raw `/api/v1/commit`). Children emit scope-local `ac.move`s and MAY return a `rosetta_draft` inside `ac.completion` for root/consolidator promotion (`INV-AC-12`). | AuthMem-Bench (`arXiv:2608.01679`); TMA-NM (`arXiv:2606.24322`); Terrarium (`arXiv:2510.14312`); AgentCap (`arXiv:2611.00729`). |
| **3. Confidentiality compartments & taint/anchoring isolation** | Monotone context accumulates both `hwm: IfcLabel` (once `UntrustedExternal`, `TurnState.tainted` stays `true`) and early-turn wrong assumptions (multi-turn conversations drop `39%` on average across 200,000+ conversations). | A fresh `Clear` scope starts with only $\ell(\text{brief}) \sqcup \ell(P)$, confines untrusted reads or private compartments locally, exits only through `ac.completion` (or shape-bounded `ac.reclassify`), and prevents cross-conversation leaks (e.g., private 1:1 data surfacing in a shared channel) and evaluation contamination. | Enforce `compartments` union and `audience` intersection (`GAP-08`) plus `ScopeAclEntry` (`isolated: true`) `[HEAD]`. Isolate evaluation runs in a dedicated `comp:eval-<id>` compartment excluded from default KB consolidation. Reset stuck agents into a fresh `Clear` scope (`INV-AC-05`, `INV-AC-21`). | LLMbda (`arXiv:2602.20064`); APPA (`arXiv:2607.24625`); Fides (`arXiv:2505.23643`); Laban et al. (`arXiv:2505.06120`). |
| **4. Separation of duty & independent judgment** | Same `principal` and same `controller`—**cannot** self-attest an independent review, `endorse`, `ProofReceipt`, or promotion gate, even after compaction or switching to a `Clear` context. | Distinct principals (`agent:verifier`, `agent:reviewer`, `human:*`) with distinct controllers (and `Clear` context + physically stripped write/shell tools) break authorship bias and enable `attestor ≠ author`. | Enforce `EdgePolicyRule::forbid_self_target_owner` and unconditional bidirectional `check_controller_conflict` (`GAP-03(e)`), plus `PartyThresholds` (`agent: None` for MPA) and physical tool stripping via `ToolAuthorizer`—never prompt prose alone (`INV-AC-08`, `INV-AC-13`). | Abadi et al. (1993, `10.1145/155183.155225`); PCM (`arXiv:2610.39109`); Bounded Loops (`arXiv:2609.27871`). |

<!-- mdformat on -->

### 3.3 `ContextMode` Transition Semantics and Layered Compaction

<!-- mdformat off -->

| `ContextMode` | Allowed `principal` / `model` | Initial `messages` | Initial `hwm_c` | `tools` & `system[1]` | Typical Use |
|---|---|---|---|---|---|
| `Inherit` | MUST match parent `principal` and `model` | Same append-only prefix | `hwm_parent` (monotonic) | Frozen; unchanged mid-epoch | Next turn of a `Solo` or monolingual worker. |
| `Fork` | Same `model` (same `principal` or delegated child) | Snapshot of parent prefix up to `fork_seq` | `hwm_parent` (at `fork_seq`) | Same prefix (`ReadOnlyPrefix` cache mode) | Speculative side-query or same-prefix `Race` branch. |
| `Clear` | Any authorized `principal` / `model` | Empty (plus explicit typed `brief`) | `ℓ(brief) ⊔ ℓ(protocol_ref)` | Freshly compiled at spawn | Taint-confined scout, independent reviewer, `Factory`/`Lab` worker, post-jam reset. |

<!-- mdformat on -->

**Three-tier compaction order (cheapest deterministic step first):** Naive LLM
summarization is not the first line of compaction. In *The Complexity Trap*
(Lindenbauer et al. 2025, `arXiv:2508.21433`), deterministic observation
masking halved cost relative to the raw agent while matching LLM summarization,
and a hybrid cut cost a further `7%` vs. masking and `11%` vs. summarization.
Context-Folding (Sun et al. 2025, `arXiv:2510.11967`) matched or beat ReAct
with a `10×` smaller active context, and Recursive Language Models (Zhang,
Kraska & Khattab 2025, `arXiv:2512.24601`) outperformed compaction by a median
`26%` on GPT-5 across four long-context benchmarks by keeping long inputs
outside the window as a queryable environment. Accordingly, `plugins/turn` and
`plugins/compaction` apply compaction in strict order:

1.  **Tier 1 — Deterministic offload & observation masking (0 LLM tokens):**
    Offload large tool outputs to partitioned `Blob`s (or local `Tape` spill
    blobs) and retain compact deterministic references under
    `CompactionStrategy::CachePreserving` `[HEAD]` (which caps the post-summary
    tail at `clamp(thresh / 10, 1, 48_000)` tokens and preserves call/result
    pairing via `align_cut_backward` and `tool_pairing_is_valid` `[HEAD]`).
    Never split a `ToolCall` from its `ToolResult`.
2.  **Tier 2 — Procedural scoped folding:** Execute noisy subtasks (broad
    search, untrusted web/doc reads, log triage) inside a child
    `with_scope(..., Clear, ...)` and return only a typed, bounded
    `ac.completion` summary with `derived_from` IDs, keeping raw child turns
    off the parent's `messages` window.
3.  **Tier 3 — Synchronous epoch-boundary compaction:** When the active window
    still crosses threshold, emit a compaction checkpoint (recording
    `CompactionCheckpointRecord` and `constructed_from` in `Tape`), keep
    `system[0]` and `system[1]` untouched (or refresh `system[1]` to a newly
    selected `protocol_ref` at this exact epoch boundary), and append a fresh
    deterministic live-state block (active `ac_sstate.phase`, legal moves,
    remaining `ScopeBudget`, live child handles, held `Lease`s, and raw
    `Tape`/`Blob` pointers) at the head of the new `messages` window. Put only
    structural invariants in Layer 1—avoid brittle, model-specific heuristic
    replay caches.

*Note on `SingleUser` vs. `MultiUser` separation of duty:* In `SingleUser`
mode, two distinct agent roles (e.g., `agent:worker` and `agent:reviewer`) may
still be owned by the single human `human:owner`. When `agent:reviewer` is a
non-owned/independent service principal (no `controller`),
`forbid_self_target_owner` allows `agent:reviewer` to review `agent:worker`
while blocking `agent:worker` from reviewing itself; when both are
controller-owned by `human:alice` in `MultiUser` mode, `GAP-03(e)` blocks
sibling-agent cross-approval on any edge with `check_controller_conflict: true`
(and in `SingleUser` mode, `MpaQuorum` always fails closed per `INV-AC-08`).

### 3.4 Trajectory-to-Example Export Invariants (Problem `P5`)

To keep multi-agent and compacted runs cleanly exportable for evaluation,
debugging, or downstream supervised/preference/RL dataset construction without
corrupting training semantics (`RT-04`, extending `plugins/tape/`):

1.  **One record stream per conversation (zero flattening):** Every `scope`
    with its own `messages` history writes a distinct `Tape` (`trajectory_id`).
    Multi-agent runs link child trajectories via a pointer-only JSONL run
    manifest tagged `driver: "conversation"` (an LLM parent orchestrated `N`
    children) or `driver: "engine"` (deterministic host code drove the DAG
    with no parent LLM). Exporters MUST NOT concatenate two distinct agents'
    conversations into one synthetic transcript.
2.  **Explicit `ForkHint` tagging:** Every `ac.scope` and `ac.rosetta` outcome
    records `fork_hint: Unhinted | Hinted | NotApplicable`. Parallel `Race`
    branches spawned from an identical `(parent_record_id, state_id)` with
    `blinded_until(barrier)` and zero cross-reading are `Unhinted` (valid
    same-prefix preference pairs). Retries after `Revert` or after reading a
    prior failure/review summary MUST be tagged `Hinted` so preference-pair
    exporters never confuse a hinted retry with an independent blind sample.
3.  **No hidden orchestrator leakage & preserved signatures:** Exporters
    converting a scoped child run into a standalone single-agent example MUST
    preserve `Message.thought`, `Message.signature`, `ToolCall.signature`,
    `Message.model`, `ToolDeclDigest` `[HEAD]`, and `IfcLabel`, and MUST flag
    or strip injected stage banners, undeclared pseudo-tools, and out-of-band
    workspace snapshot rollbacks (never exporting a `Hinted` or
    `Compensable`-reverted workspace jump as an unexplained single-agent step).
    Keeping `UiTranscript` distinct from `ModelContext`
    (`plugins/tape/src/context_deltas.rs` `[HEAD]`) ensures human-only UI
    annotations never leak into exported model trajectories.

--------------------------------------------------------------------------------

## 4. Compaction-Proof Protocols and the Transactional-Outbox Event Fabric

### 4.1 Why Real-Code Protocols + BSPL (Not a JSON DSL, FIFO MPST, or Prose)

A **Protocol** is a swappable event-queue reactor and agent binding — **not** a
custom JSON state-machine DSL, and **not** unpinned chat prose. A bespoke JSON
protocol schema always becomes a weak mini-language with an imperative escape
hatch the moment a team builds real coordination such as `swarm` or `flywheel`:
94.1% of 835 inspected public agent configs were structurally incomplete, and
declarative YAML-only checking dropped to 54% precision once rules leaked into
imperative code (Liu 2026, `arXiv:2604.11767`; cf. Syntropy, Li, Hou & Yoshida
2026, `arXiv:2607.27964`). Classic multiparty session types (MPST; Honda,
Yoshida & Carbone 2008, `10.1145/1328438.1328472`; 2016, `10.1145/2827695`) and
choreographies (Carbone & Montesi 2013, `10.1145/2429069.2429101`) likewise
assume ordered pairwise FIFO channels, static cooperative roles, and statically
typed endpoints.

Agents already natively speak **two** things without compiling a third DSL:
(1) plain Markdown (`PROTOCOL.md` / `SKILL.md`) pinned in the non-compactable
active-scope slot explaining rules and conventions, and (2) normal typed `Tool`s
whose parameter schemas are exposed in the model's `tools` list. Over an
append-only `Store` with black-box, untrusted LLM endpoints, three theoretical
principles guide every real-code `Protocol` implementation:

1.  **BSPL information causality** (Singh 2011; Chopra, Christie & Singh 2019,
    `arXiv:1901.08441`): moves correlate on an enactment `key` with parameters
    treated as `in` (must already exist—monotonic, `GAP-02`/`GAP-03`), `out`
    (newly bound, write-once—`GAP-01` `ac_bindings`), and `nil` (must not yet
    be bound—non-monotonic, `commit.cas` + `Precondition::TableVersion {
    expected: 0 }` / `Precondition::NoIncomingEdge`). This tolerates
    out-of-order asynchronous arrivals and replay with zero FIFO router.
2.  **Runtime-monitored typestate in real code** (Bocchi et al. 2013,
    `10.1007/978-3-642-38592-6_5`; Scalas & Yoshida 2019,
    `10.1145/3290343`; Concordat, Sikaroudi 2026, `arXiv:2610.37461`):
    instead of fragile syntactic global-type projection or a JSON transition
    interpreter inside `Store`, each protocol enforces its phase transitions in
    ordinary tested Rust (or out-of-process `core::rpc`) code plus `Store`
    `policy:*` physics, rejecting illegal moves before side effects. In
    Concordat, typestate gating reduced confirmation-skipping violations from
    `13/50` (`gpt-4.1`) and `29/128` (second evaluated frontier model) to `0` on
    $\tau$-bench airline tasks.
3.  **`MCP+` completeness and operational profile** (Schlapbach 2026,
    `arXiv:2603.24747`): bare JSON input schemas lose behavioral equivalence.
    Every protocol move tool states its semantic description, explicit
    `DoorClass` / `EffectClass` action boundary, failure modes, and causal
    preconditions, and every archived `ProtocolSnapshot` records an
    `OperationalProfile` (delivery mode, replay mode, and whether internal
    thoughts/tool traces are stripped at the scope boundary) because wire-schema
    compatibility alone does not guarantee interoperability across heterogeneous
    runtimes.

`PROTOCOL.md` text and tool schemas MUST use plain identifiers and familiar
descriptions—never invented cryptic shorthand that degrades model comprehension
or post-hoc auditability.

### 4.2 The Two-Method `trait Protocol`, `AgentId`, and Immutable `ProtocolSnapshot`

In `core/src/protocol/` `[planned]` (see [`packages.md`](./packages.md) §2.4),
the entire protocol contract is **two methods** with **zero** `&StoreView` in
the trait signature, **zero** `role` parameter, and **zero** untyped `opts` bag.
The protocol's `namespace` comes from `package.toml` (enforced unique and
`_`-prefix-free by `imp/`). `AgentId` lives in `core::types` and `ToolSpec`
lives in `core::tool`, so `core::protocol`, `core::state`, and `core::agent`
have **zero** cross-dependencies:

```rust
// core/src/protocol/mod.rs [planned] — pure traits & wire types, zero I/O,
// zero imports from core::state or core::agent.
use crate::tool::ToolSpec;
use crate::types::AgentId;

pub const MAX_PROTOCOL_TARGET_BYTES: usize = 8 * 1024;
pub const MAX_PROTOCOL_BODY_BYTES: usize = 16 * 1024; // == MAX_NODE_PUT_INLINE_BODY_BYTES

/// Returned by `Protocol::bind()` when an agent process joins a protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Protocol-local identity minted and registered by `bind()` (no colon;
    /// e.g., "worker42" under namespace "swarm", qualified `swarm:worker42`,
    /// routed to `inbox:swarm:worker42`).
    pub agent_id: AgentId,
    /// Plain Markdown (`PROTOCOL.md`) pinned into epoch-frozen `system[1]`.
    pub pinned_instructions: String,
    /// Exact typed move tools this agent may call (physical stripping, C_d).
    pub tools: Vec<ToolSpec>,
}

/// Fabric event delivered to `Protocol::on(&event)` (distinct from the
/// in-process kernel hook `core::types::Event` [HEAD]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub topic: String,
    pub kind: String,
    pub seq: u64,
    pub sender: Option<String>,
    pub payload: Value,
}

/// Pure, Store-free actions returned by `Protocol::on(&event)` and executed by `imp`.
/// Durable protocols that also mutate `Store` nodes commit via their
/// constructor-injected `Store` client (never a `core::state` import here).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Publish a targeted wake/directive to `inbox:<ns>:<to>`.
    Send { to: AgentId, kind: String, payload: Value },
    /// Publish a topic event (e.g., `<ns>.*` or shared `channel:<id>`).
    Emit { topic: String, kind: String, payload: Value },
    /// Request spawning a child agent/scope under the structured nursery.
    Spawn { scope_id: String, spec: Value },
    /// Request cascading cancellation of a child agent/scope.
    Cancel { target: String, reason: String },
    /// Schedule a durable timer event at `at_ms` (UTC epoch ms).
    Schedule { timer_id: String, at_ms: i64, topic: String, payload: Value },
}

/// The complete, Store-free protocol trait. `namespace` comes from `package.toml`.
pub trait Protocol: Send + Sync {
    /// Register the joining agent, mint its protocol-scoped `AgentId`, and
    /// return its static `{ agent_id, pinned_instructions, tools }` binding.
    fn bind(&self) -> Binding;
    /// React to a fabric event (Store commit, UI write, timer, barrier,
    /// turn.done, budget.exhausted) and return follow-up actions.
    fn on(&self, event: &Event) -> Vec<Action>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Pure,
    Sandboxed,
    Compensable,
    OneWay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum VisibilityMode {
    Open,
    BlindedUntil {
        /// Barrier name that flips `ac_sstate.visibility_state` to `open`.
        barrier_state: String,
        /// When true, `ac.reveal` omits `original_author` from peer-facing prompt projection
        /// (still stored in `ac.reveal` metadata for audit) to avoid prestige/lead anchoring.
        anonymize_on_project: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationalProfile {
    /// `"sync_turn"` | `"async_store"` (typed enum in implementation).
    pub delivery: DeliveryMode,
    /// `"journal_replay"` | `"stateless_snapshot"`.
    pub replay: ReplayMode,
    /// Strip `Message.thought` and raw internal tool traces at scope-exit boundaries.
    pub strip_thoughts_at_boundary: bool,
}
```

-   **Constructor-injected `Store` (zero trait coupling):** If a durable
    protocol such as `packages/swarm` reads or writes `Store` (for its roster,
    roles, or coordination state), `imp` injects a `Store` client (plus any
    protocol-local config, such as a `swarm`-local role/profile) into
    `SwarmProtocol::new(store, cfg)` at construction time — **never** in the
    `trait Protocol` signature. Simple, in-memory, or unit-tested protocols need
    no `Store` at all (`given events -> assert actions`).
-   **`bind()` mints `AgentId` and has no duplicate `subscriptions` field:**
    `bind()` records the joining agent in the protocol's roster (in `Store` for
    durable protocols) and returns `Binding { agent_id, pinned_instructions,
    tools }`. The `imp` agent process then subscribes strictly to
    `inbox:<ns>:<agent_id>` (§4.5); there is no second static `subscriptions`
    list competing with `on(&event)`. (Optional shared `channel:<id>` broadcast
    topics in §4.5 are attached by `imp/` from `Store` membership/config,
    keeping `Binding` unchanged.) Because `bind()` and `on()` are synchronous,
    `imp/` invokes them off the async executor (e.g., `spawn_blocking`) whenever
    a durable protocol performs blocking `Store` I/O (or the constructor, such
    as `SwarmProtocol::new`, pre-registers asynchronously).
-   **Multi-protocol binding via namespaces:** Agents stay simple — usually
    monolingual, and optionally binding multiple protocols (e.g., `[swarm,
    tasks, work-calculus]`) at startup, freezing the combined `tools` and
    `pinned_instructions` prefix for the compaction epoch. Because every
    protocol is namespaced (`<ns>` from `package.toml`), tools, prompt blocks,
    qualified `AgentId`s (`swarm:worker42`, `flywheel:promoter`), and inbox
    topics (`inbox:swarm:worker42`, `inbox:flywheel:promoter`) never collide.
    Semantic conflicts across bound protocols are resolved by the protocols
    themselves.
-   **Sole default protocol (`packages/swarm`; Solo = Swarm of 1):** Impromptu
    ships `packages/swarm` as its single default protocol (no `packages/solo`,
    and no `packages/race` or `packages/factory` shipped out of the box). With
    one agent it runs with zero ceremony (direct human ↔ agent thread, no
    kanban/review tools); adding a second agent or opening a task scales inside
    the same protocol. Any future protocol drops in later as an equal-peer
    package on `trait Protocol` with zero edits to `core/`, `imp/`,
    `packages/agent`, or `packages/store`.
-   **Zero-code disposable sprints (`MarkdownProtocol`):** For a one-off
    sprint, `imp/` provides a tiny `MarkdownProtocol` adapter that reads a plain
    `PROTOCOL.md`, returns it as `Binding.pinned_instructions` with no extra
    move tools, and returns `vec![]` from `on(&event)` — zero Rust, zero
    compile, zero schema maintenance.
-   **Immutable `ac.protocol` provenance snapshot (`ProtocolSnapshot`, NOT a
    DSL):** So `ac.scope.protocol_ref` and `ac.rosetta.lineage.protocol_ref`
    stay permanently self-describing after a disposable sprint retires or a
    package upgrades, the overlay defines a tiny `create_only`, `forbid_delete`,
    `immutable_tags` `Record` (`RecordClass::NormativePolicy`) with ID
    `ac_proto:sha256:<64-lower-hex>` (`80` bytes, matching
    `canonical_json_sha256` in `plugins/turn/src/durable_journal.rs` `[HEAD]`
    over the body with `id` and `observed` omitted). It stores **only**
    `{ schema_version, id, deletion_scope, namespace, version, package_sha256?,
    extends?, regime, visibility, operational_profile, pinned_instructions,
    tool_specs_sha256, observed }` — **zero** JSON state-machine, role-map,
    transition-table, or move-schema DSL fields, and `Store` never interprets or
    executes it. `NodePolicyRule::max_body_bytes` `[HEAD]` enforces a **hard
    `16_384`-byte (16 KiB) ceiling** (including server-stamped `observed`;
    recommended soft target `<= 8_192` bytes). Oversized snapshots **MUST fail
    loud** with `CommitError::Validation`—never silently truncate. (Keeping
    `ProtocolSnapshot` and `ac_proto:` outside `core/` preserves `INV-AC-01`.)

*Note on narrowing-only authority:* A `Protocol` binding or `PROTOCOL.md`
snapshot can **only narrow**—never widen—global `policy:rbac` or the spawning
parent's `capabilities`. Even if `Binding.tools` includes a `OneWay` tool, the
4-layer intersection
$C \cap C_d \cap (P_{\text{scope}} \triangleright D) \cap E_{\text{parent}}$
and `Store`'s `policy:rbac` still block any unauthorized caller.

### 4.3 Epoch-Frozen Four-Slot Prompt Layout (Outside `PinnedNotes`)

Storing an active protocol in compactable chat history loses it on compaction.
Storing it inside Impromptu's `PinnedNotes`
(`plugins/compaction/src/strategies.rs` `[HEAD]`) is also **unsafe**:
`PinnedNotes` lives inside `MAX_CHECKPOINT_SUMMARY_BYTES = 16 * 1024`
(`plugins/compaction/src/contract.rs` `[HEAD]`) and omits older notes with a
`PINNED_OMITTED_SUFFIX` marker when full. Conversely, re-rendering a pinned
protocol block live from `Store` on every turn with timestamps, retry counts,
or mutable status destroys KV-cache reuse: in Anthropic's prompt-caching
hierarchy (`tools → system → messages`), mutating `tools` invalidates the
entire cache, and mutating `system` invalidates all downstream `messages`
(and at ~100:1 input-to-output token ratios, prefix invalidation dominates
cost; Manus 2025; Reprise, Liu et al. 2026, `arXiv:2612.25827`).

`RT-01` therefore defines a strict **four-slot static-to-dynamic layout**:

<!-- mdformat off -->

| Slot | Wire Position | Content | Stability / Refresh Rule | `[HEAD]` Seam |
|---|---|---|---|---|
| **Slot 0** | `tools` (+ constant `tool_choice`) | Deterministically sorted tool declarations (`sort_tool_specs` `[HEAD]`) + namespaced `Binding.tools` returned by `Protocol::bind()` (or static `protocol_move` envelope). | **Frozen per compaction epoch / agent lifetime.** Never add/remove tools or flip `tool_choice` mid-epoch on hosted APIs without cache-preserving masking. | `TurnState::tool_specs`, `TurnState::preserve_wire_tool_specs` `[HEAD]`. |
| **Slot 1** | `system[0]` | Base safety, identity, and instruction-provenance prompt (cache breakpoint 1). **Never** mingled with task-authored `PROTOCOL.md` text. | **Frozen globally** for the agent session. | `TurnState::system_prompt` → `msgs[0]` (`plugins/turn/src/engine.rs` `[HEAD]`). |
| **Slot 2** | `system[1]` | Dedicated `TurnState::active_scope: Option<FrozenScopeSlot>` `[planned]`: immutable `Binding.pinned_instructions` (`PROTOCOL.md` snapshot, `protocol_ref` digest, subordinate-protocol provenance fence; cache breakpoint 2). **Zero** live timestamps, counters, or mutable status. | **Frozen per compaction epoch.** Refreshed *only* at spawn, compaction (`EVENT_COMPACTION_DONE`), restart, or explicit scope switch. Unpinned on scope exit. | `plugins/compaction/src/lib.rs` `[HEAD]` *already* counts `take_while(\|m\| m.role == "system")` and sums all leading system messages via `sys_text` into `fixed_floor_bytes`, keeping `system[1]` completely outside `PinnedNotes` and compaction! |
| **Slot 3** | `messages[2..]` | Append-only, compactable conversation history. **Mutable scope-state deltas** (current `phase`, `legal_moves`, remaining `ScopeBudget`, active `Lease`s, mid-epoch policy notices) are appended as compact **tail** updates (and re-materialized once at the head of `messages[2..]` immediately after compaction). | Append-only within epoch; compacted per §3.3. | `TurnState::messages` `[HEAD]`; `SystemCheckpointRecord` / `SystemDeltaRecord` (`plugins/tape/src/context_deltas.rs` `[HEAD]`). |

<!-- mdformat on -->

**Frozen prompt view vs. live execution hooks:** Freezing `system[1]` and
`tools` is strictly a *prompt-rendering* optimization, **never** a security
freeze. `ToolAuthorizer::check_call`, `Store` `policy:*`, `ScopeAclEntry`,
revoked credentials, `TurnState.tainted`, `hwm: IfcLabel`, `ac_sstate.phase`,
and `ac_budgets` remain **100% live on every single call**. If a permission is
revoked or an MCP server emits `notifications/tools/list_changed`
(`EVENT_MCP_TOOLS_CHANGED` in `plugins/mcp/src/plugin.rs` `[HEAD]`) mid-epoch,
call-time gating enforces the revocation immediately, a compact notice is
appended at the `messages` tail, and the wire `tools` array updates only at the
next compaction/spawn epoch.

*Provider-adapter note:* At `[HEAD]`, `plugins/turn/src/engine.rs` updates only
`msgs[0]` (`first_mut().filter(|m| m.role == "system")`). `RT-01` inserts/keeps
`system[1]` as the second contiguous `role: "system"` `Message` tagged by
`active_scope.protocol_ref`. Provider adapters (`plugins/models/`,
`plugins/{claude,gemini,codex}/`) emit `system[0]` and `system[1]` as separate
ordered system blocks with cache breakpoints where supported (or pass
`pinned_instructions` via an appended system prompt on external agent CLIs), or
concatenate them deterministically with an explicit subordinate-scope delimiter
when a provider accepts a single system string. Because `system[1]` is
task-authored (potentially by an agent lead), it MUST be framed as subordinate
to `system[0]` and can never override `system[0]` safety rules or `Store`
policy.

### 4.4 Spawn-Time vs. Wire-Static Tool Binding ("Think Free, Emit Typed")

Two patterns expose `Binding.tools` from `Protocol::bind()` without breaking KV
caches or causing `phantom-tool` anomalies (Khan 2026, `arXiv:2606.17182`):

1.  **Pattern A — Spawn-time binding (monolingual worker, `<= 10` move tools):**
    Call `protocol.bind()` and verify the `ac.protocol` snapshot digest and
    `<= 16_384` B ceiling *before* allocating a workspace or starting the agent
    loop. Expose the returned typed `Binding.tools` (with `0..=2` concrete
    examples on complex schemas; Anthropic's *Advanced Tool Use* reports
    `72% → 90%` accuracy on complex parameter handling with tool-use examples)
    plus a terminal typed exit tool (reusing `build_return_output_tool` /
    `RunOpts::output_schema` in `imp/src/runner.rs` `[HEAD]`, which rejects
    invalid arguments and fails if the model exits without calling
    `return_output`). Keep all bound move tools declared in `tools` for the
    entire epoch; enforce per-phase legality via tail `legal_moves` hints,
    decode-time logit masking (only on engines that preserve the prefix KV
    cache), and pre-effect `ToolAuthorizer::check_call` + protocol-tool
    rejection.
2.  **Pattern B — Wire-static envelope + call-time gating (long-lived /
    multi-protocol agent, `> 10` move tools, or large tool catalogs):** Keep
    `TurnState::preserve_wire_tool_specs = true` `[HEAD]` so `tool_specs` stays
    byte-identical across phases and taint transitions, and expose either one
    static `protocol_move(move_kind, payload)` dispatcher or deferred discovery
    via `ToolAuthorizer::filter_visible_tool_names` `[HEAD]` and
    `plugins/codemode` (`CodeMode`, `tool_search`, `tool_execute` `[HEAD]`;
    cf. CodeAct, Wang et al. 2024, `arXiv:2402.01030`, and Anthropic's deferred
    tool search cutting token use by `85%` and programmatic tool calling
    cutting average tokens by `37%`). Enforce phase, capability, and parameter
    schema at `ToolAuthorizer::check_call`, inside the protocol tool handler,
    and at `Store` (`policy:graph_schema`, `policy:node_rules`, `GAP-03`,
    `GAP-08`).

**"Think free, emit typed":** Grammar-constrained decoding (Outlines,
`arXiv:2307.09702`; XGrammar, `arXiv:2411.15100`) guarantees syntactic
conformance, but forcing strict JSON/XML formatting on the full response
significantly degrades LLM reasoning (Tam et al. 2024, `arXiv:2408.02442`).
Therefore, the harness MUST NEVER constrain an agent's reasoning trace to JSON
(following the free-reasoning-then-typed-output pattern, cf. BAML
Schema-Aligned Parsing). Agents emit unconstrained reasoning first, then invoke
a typed move tool call validated strictly at the tool and `Store` write
boundaries.

### 4.5 Three Participants, Transactional-Outbox Pub/Sub, and `1 → 10,000+` Scaling

**Three participants on one event fabric:** Every Impromptu deployment consists
of three kinds of participants — **Agents** (every `imp` process *is* an agent
running `trait Agent`, with zero central in-memory broker), **Humans**
(interacting through bare `ui/` and mounted package views), and trusted
deterministic **State** (`Store`). Conceptually, in pure Actor-model terms,
State is a deterministic participant that accepts `read`/`commit` messages and
emits events. Practically, State stays strictly distinct as the **Trusted
Computing Base (TCB)** for three reasons: (1) **ACID atomicity + transactional
outbox** across all agents, (2) **authoritative enforcement** of `policy:*`,
RBAC, leases, and unforgeable `observed` stamps (agents are untrusted callers
subject to those rules), and (3) **deterministic durability** (it never
hallucinates, compacts away ground truth, or forgets across restarts).

**Externalized State vs. Context vs. Outside Knowledge:** *Context* is what sits
inside one agent's ephemeral prompt window right now. *State* (`Store`) is
externalized, durable agent state — frozen strictly at the 6 primitives (`Node`,
`Edge`, `Event`, `Table`, `Lease`, `Blob`) plus `policy:*`, `state/events`, and
standard HTTP `302` redirect on `GET /api/v1/blobs/<id>` for `> 16 MiB` external
blobs (`GAP-05`, zero new API verbs). *Outside knowledge* (RAG, semantic search,
external corpora) is accessed strictly through optional read-only `Tool`
packages (e.g., `packages/rag`, `query -> Vec<NodeId>`, RBAC-scoped and evicting
immediately on `node.redacted` per `INV-AC-20`; see
[`packages.md`](./packages.md) §2.2) — never by adding semantic predicates to
`Store`.

**Transactional-outbox pub/sub (zero central broker, zero client-side
scanning):** Every `Store` commit is atomic with `EmitEvent(topic, payload)`,
mapped directly onto `[HEAD]` `CommitOp::EmitEvent { kind, actor, target: topic,
payload }` (`plugins/store/src/backend.rs`) with zero new `Store` primitive.
Each `imp` agent process calls `protocol.bind()`, receives its protocol-scoped
`agent_id`, and opens a **server-side filtered** durable subscription strictly
to its own inbox topic — feeding one local ordered event queue in `agent/loop`
(the exact same pipe for 1 process, 20 local processes, or remote hosts):

-   **Subscription endpoint:** `GET /api/v1/events?topic=inbox:<ns>:<agent_id>&since=last_seq`
    `[planned]`. *(At `[HEAD]`, `parse_sse_params` in
    `plugins/store_http/src/sse.rs` accepts `since_seq`, `Last-Event-ID`,
    `handle`/`handles`, and `WatchFilter`
    `include_prefix`/`exclude_prefix`/`include_tag`/`exclude_tag` and rejects
    unknown query parameters. The `[planned]` `topic` parameter and `since`
    alias for `since_seq` / `Last-Event-ID` MUST match `inbox:<ns>:<agent_id>`
    and `channel:<id>` by **exact** equality — never bare prefix, so
    `inbox:swarm:worker1` never receives `inbox:swarm:worker10`'s events — and
    match coordinator wildcards `<ns>.*` by delimiter-bounded `<ns>.` prefix.)*
    While online, `Store` pushes only matching events (idle agents receive **0
    bytes**); after a crash or restart, `since=last_seq` replays only missed
    events on that agent's own topic (zero lost wakes).
-   **Topic visibility & read/write RBAC (no silent drop, no cross-inbox
    leak):** At `[HEAD]`, `is_event_visible_observed`
    (`plugins/store/src/rpc_server/read_policy.rs`) calls `backend_node_visible`
    on every non-empty `ev.target`, and `is_non_node_handle` allows only `*`,
    `STORE_PRINCIPAL`, `table:`, `role:`, `supervisor:`, and
    `is_actor_principal(t)` — not `inbox:<ns>:<agent_id>` or `<ns>.*` — so an
    unbacked `inbox:` event without inline visibility metadata is silently
    dropped (`Ok(false)`) for every `Principal` subscriber. Implementations
    MUST NOT naively add `inbox:` to `is_non_node_handle` (which would expose
    every agent's inbox). Instead, `read_policy.rs` `[planned]` gates
    `inbox:<ns>:<agent_id>` via a backing principal-owned inbox/roster `Node`
    created on `bind()` registration (or an explicit declarative `policy:rbac` /
    `is_event_visible_observed` owner rule) so **only** the owning bound
    principal (or `Admin`/`Owner`) may read or subscribe; any other principal
    receives `0` events / uniform `OPAQUE_PERMISSION_DENIED`. Coordinator
    `<ns>.*` and shared `channel:<id>` topics remain gated by `policy:rbac` /
    `can_read_event` (`plugins/store/src/policy/engine.rs` `[HEAD]`) and
    channel/scope membership. `inbox:` payloads MUST carry only minimal wake
    references/metadata (node ID, kind, scope ID, `seq`) — **never** blinded
    `ac.blind_move` bodies or hidden payloads. On write, `imp/` and `Store`
    commit validation scope `Ring2`/`Ring3a` `Action::Send { to, .. }` strictly
    to `inbox:<ns>:<to>` and `Action::Emit` / `Action::Schedule` / `emit_allow`
    strictly to `<ns>`, `<ns>.*`, or own `inbox:<ns>:*` — never
    `inbox:<other>:*` or an unauthorized `channel:<id>` (which requires explicit
    `policy:rbac` write authority).
-   **Direct moves (~90% of moves, zero extra hop):** A protocol tool (such as
    `swarm.post` or `task_update`) commits its `Node`/`Edge` **and** emits
    `inbox:<ns>:<agent_id>` in the **same atomic transaction**. `Store` pushes
    the event straight to the target agent with zero coordinator hop.
-   **Reactive moves (~10% of moves):** Events where no agent invoked a
    direct-addressed protocol tool — `ui/` direct-writes, a barrier reaching
    `k`-of-`N`, timer/TTL expiry, agent crash or budget exhaustion, and Merge
    Train batches — are consumed by a lease-held protocol coordinator subscribed
    to `topic=<ns>.*` (sharded per scope/channel below). It calls
    `protocol.on(&event)` (microseconds, zero LLM call) and commits the
    follow-up transaction plus targeted `inbox:<ns>:<agent_id>` events
    atomically. `ui/` continues subscribing to `Store` SSE directly for live
    rendering.

**Four scaling invariants (`1 → 10,000+` agents, zero change to `trait
Protocol`):** All four bottlenecks sit strictly underneath `Store` and `imp/`;
`trait Protocol { bind, on }` stays unchanged across every tier:

<!-- mdformat off -->

| Scale Tier | Expected Semantic Load | Bottleneck | Scaling Invariant (Underneath `Store` & `imp/`) |
|---|---|---|---|
| **1–100 agents** (SQLite WAL + 1 `store_http`) | `~1–20` commits/s | None (effortless today) | Direct outbox pub/sub is $O(1)$ per target; heartbeats and `ac_*` tables stay `silent: true` (`0` event writes); server-side `topic=` keeps idle agents at `0` bytes. |
| **100–1,000 agents** (PostgreSQL / distributed SQL) | `~50–300` commits/s | Single coordinator lease on `<ns>.*`; broadcast write amplification | **(1) Per-scope coordinator leases:** shard the `protocol.on` coordinator lease by `scope_id` / `channel_id` (never one global `<ns>.*` lease).<br/>**(2) Capped broadcast fan-out:** cap direct `inbox:` emits per commit at `<= 32`; publish wider broadcasts once to a shared `channel:<id>` topic (subscribed by `imp/` from `Store` membership/config alongside `inbox:<ns>:<agent_id>`, keeping `Binding` unchanged). |
| **1,000–10,000+ agents** (distributed SQL + SSE edge tier) | `~500–5k` commits/s | Global monotonic `events.seq` hotspot; hot CAS rows & SSE file descriptors | **(3) Per-topic sharded cursors:** shard event cursors as `(topic, commit_ts/seq)` on PostgreSQL / distributed SQL backends instead of one global monotonic counter.<br/>**(4) Batched shared-pointer advances & stateless SSE edge:** batch hot CAS pointer updates (e.g., Merge Train `<= 16`) and run stateless `store_http` SSE fan-out replicas over HTTP/2. |

<!-- mdformat on -->

**No protocol-swap bypass & bounded schema subset:** Overlay-free `ac.protocol`
snapshots cause **zero** `policy:node_rules` writes and **zero**
`CompiledPolicyBundle` invalidations (avoiding the `is_owner`-only write gate
and global `invalidate()` on the 8 `ALL_POLICY_NODE_IDS` documents in
`plugins/store/src/policy/{model,engine}.rs` `[HEAD]`). `ac.move` and
`ac.blind_move` use `GAP-03` `RequireReferencedNodeRule` to enforce
`move.protocol_ref == ac_scope.protocol_ref` (where `ac.scope` is
`create_only`), returning `OPAQUE_PERMISSION_DENIED` `[HEAD]` if a referenced
node is invisible to the caller and counting toward `MAX_SNAPSHOT_READS = 64`.
For package `state/<id>/*.schema.json`, tool parameter schemas, and `imp pkg
codegen`, `imp/` enforces the bounded `core/src/rpc/schema.rs` `[HEAD]` JSON
Schema subset (`validate_schema_definition`, local `#` RFC 6901 `$ref` via
`resolve_ref`, `RefVisitSet` cycle rejection, tightened at validation/codegen
time from `MAX_SCHEMA_DEPTH = 64` to `max_schema_bytes <= 12_288`,
`max_depth <= 16`, `max_eval_steps <= 4_096`, and rejecting unsupported keywords
such as `pattern`, `format`, `minLength`, `maxLength`, `not`,
`if`/`then`/`else`, `patternProperties`, and `uniqueItems` — see
[`packages.md`](./packages.md) §4.2 and `OD-AC-02`).

### 4.6 Three-Way Error Disposition (`GAP-12`)

Immediate, structured feedback helps agents repair malformed edits (SWE-agent,
Yang et al. 2024, `arXiv:2405.15793`; APPA, `arXiv:2607.24625`), **but**
giving retry hints on a security denial encourages agents to probe around a
permission fence. Every `Store` rejection (`GAP-12`) and `ToolAuthorizer`
denial (`RT-02`) MUST carry a machine-readable `RejectionDisposition`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectionDisposition {
    /// Schema, protocol phase, or CAS precondition mismatch; safe to retry
    /// after fixing the payload/state (debits `global_repairs`).
    Repairable,
    /// Missing human confirmation, MPA quorum, input, or out-of-band auth;
    /// caller MUST pause via `yield(Elicit)` rather than retrying blindly.
    NeedsElicitation,
    /// Authority, RBAC, taint/IFC, ceiling, or budget block; MUST NOT emit
    /// retry/bypass hints or hidden-node details. Stop or escalate to parent/human.
    TerminalDeny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitDiagnostic {
    pub disposition: RejectionDisposition,
    pub code: String,
    pub rule_id: Option<String>,        // MUST be None on opaque PermissionDenied
    pub target_id: Option<String>,      // MUST be None on TerminalDeny for hidden targets
    pub ref_id: Option<String>,         // e.g., `ac_scope:...` (None on TerminalDeny)
    pub json_pointer: Option<String>,   // RFC 6901 path (Repairable only)
    pub expected: Option<String>,       // Repairable only
    pub actual_summary: Option<String>, // Repairable only (<= 256 B, never raw secret)
    pub allowed_next: Vec<String>,      // Legal moves/states (Repairable) or empty
}
```

<!-- mdformat off -->

| Disposition | Trigger Examples | Returned Fields | Harness Action |
|---|---|---|---|
| **`Repairable`** | Typed tool or `policy:graph_schema` mismatch, protocol phase rejection, `monotonic_min_enum` regression, `PreconditionFailed` CAS conflict, `max_body_bytes` exceeded. | `code`, `rule_id`, `target_id`, `ref_id`, `json_pointer`, `expected`, `actual_summary`, `allowed_next`. | Return compact diagnostic to model; debit `global_repairs` on retry; escalate at repeat-error cap (default `3` identical `(code, rule_id, json_pointer)`). |
| **`NeedsElicitation`** | `OneWay` awaiting `HitlConfirm`/`MpaQuorum`, `InputRequired`, `AuthRequired`, `OobUrl`, or unconfirmed `cross_store_read_taint_source` `[HEAD]`. | `CommitDiagnostic` `code`, `rule_id`; `RT-02` harness wrapper attaches `gate_kind` (`hitl`/`mpa`/`oob_url`) and `params_sha256` (no secret values). | Do not retry; emit `ac.elicit` and `yield(Elicit ⊕ Timer)` (or bubble to parent scope). |
| **`TerminalDeny`** | `PermissionDenied`, `PartyThresholds` (`agent: None`), `MpaQuorum` in `SingleUser`, IFC/taint/compartment violation, delegated child `ac.rosetta` write, `BudgetExceeded`, `IdempotencyConflict`, `E_EXECUTION_UNKNOWN`. | `code` only (on `PermissionDenied`, matches `OPAQUE_PERMISSION_DENIED` / `store_http` `ErrorCode` `[HEAD]`); **all** detail/hint fields `None`/empty. | Strip any sandbox-bypass or retry hint; halt the offending action, increment repeat-error counter, and surface to parent/human. |

<!-- mdformat on -->

### 4.7 Protocol Safety Contracts (Code, Tests, and `Store` Physics)

Rather than maintaining a custom JSON state-machine linter that breaks down when
coordination logic moves into code (Liu 2026, `arXiv:2604.11767`), Impromptu
enforces six concrete protocol safety properties directly across **`Store`
`policy:*` physics**, the **`imp/` runtime harness**, and **deterministic
package unit/property tests** (`given events -> assert actions`, zero LLM
tokens; cf. Scalas & Yoshida 2019, `10.1145/3290343`; Syntropy, Li, Hou &
Yoshida 2026, `arXiv:2607.27964`):

<!-- mdformat off -->

| Property | Enforcement Mechanism | Failure Prevented |
|---|---|---|
| **BSPL single-writer / `nil` safety** | `Store`: `ac_bindings` (`append_only` + `reject_overwrite`, `GAP-01`) + `Precondition::TableVersion { expected: 0 }` and `ac.decides` (`forbid_incoming_edge_kind` + `Precondition::NoIncomingEdge`, `GAP-03`). | Silent double-binding and conflicting concurrent `accept`/`reject` or `select(1)` moves. |
| **Irreversible scope latches & phase fencing** | `Store`: `NodePolicyRule::monotonic_min_enum` `[HEAD]` on `visibility_state` (`["blinded", "open"]`) and `seal_state` (`["false", "true"]`) paired with `GAP-03(b)` `body_field_bindings`, plus coordinator-only `field_equals_caller` and `require_lease_prefix` (`GAP-04`). Protocol-specific phase graphs live in `Protocol` code + `tests/`. | Re-blinding an opened scope, unsealing a closed nursery, stale-lease phase overwrites, and unauthorized phase flips. |
| **Bounded progress & timeout escape** | Harness + `Protocol` tests: every `yield` includes `Timer(d <= deadline_ms)` or live `cancel`; every `Lease` has a bounded TTL; every non-terminal phase (including `BlindedUntil`) reaches a terminal outcome or escalates (`ProtocolEscalate`) on timeout. | Deadlocked phases, unreachable completion, and permanently stuck blinded scopes. |
| **Global linear repair budget** | `Store` (`GAP-09`) + harness (`RT-02`): `ScopeBudget` enforces `steps > 0`, `tokens > 0`, `global_repairs >= 0`, `max_depth >= 0`, and non-increasing `deadline_ms` across the whole scope tree (no per-node-only retry bypass); every repair/retry cycle debits `global_repairs`. | Exponential/unbounded cyclic repair livelock (Bhardwaj et al. 2026, `arXiv:2609.27871`). |
| **Independent gates, non-vacuity & anti-cheating** | `Store` (`GAP-03(e)`, `forbid_self_target_owner`, `PartyThresholds`) + `Binding.tools` stripping + `Protocol` tests: gated protocols separate candidate author from oracle/test-writer and judge (by both `principal` and `controller`), require a strictly positive non-vacuity witness (e.g., `checks_run > 0`), and enforce `MpaQuorum` (`k >= 2` distinct `human:*`). | Self-attestation, vacuous absence-satisfied gates (47/69 in `arXiv:2609.27871`), and author-edits-tests cheating. |
| **Sorted leases, snapshot digest & Rosetta exit** | Harness + `Protocol` tests: multi-lease acquisitions MUST be deduplicated and sorted in strictly ascending lexicographic order; `ac.protocol` snapshots MUST satisfy `id == format!("sha256:{}", canonical_json_sha256(body_without_id_and_observed))` and `<= 16_384` B (reserving `512` B for `observed`); scope-exit summaries populate all `6+1` `ac.rosetta` anchors (§5.2). | AB-BA lease deadlock, silent `PROTOCOL.md` truncation, digest mismatch, and orphaned archives. |

<!-- mdformat on -->

### 4.8 Mid-Run Revision Contracts and the Four-Rung Graduation Ladder

-   **Mid-run protocol revision (Jiang, Pan & Wu 2026, `arXiv:2611.06967`):**
    An active `ac.protocol` snapshot or `ac.scope.protocol_ref` is **never**
    mutated in place. To revise a protocol mid-run, the lead publishes an
    immutable `v2` snapshot (`extends: Some(v1_id)`), closes/seals the old
    scope, and opens a successor `ac.scope` inheriting `v1`'s
    `lineage_root_scope_id` and carrying forward the journal of already
    committed `(client_op_id, request_hash)` records. Any step whose
    `client_op_id` matches with an identical `request_hash` reuses the
    committed outcome without re-spending; any step that alters a committed
    call's payload fails closed with `IdempotencyConflict` before dispatch.
    (No local call identity is simultaneously relocation-invariant and immune
    to wrong reuse; moved calls MUST receive a fresh `callsite`.)
-   **Four-rung bottom-up graduation ladder** (aligned with
    [`workflows.md`](./workflows.md) and [`packages.md`](./packages.md);
    grounded in AWM `arXiv:2409.07429`, Voyager `arXiv:2305.16291`, DSPy
    `arXiv:2310.03714`, ADAS `arXiv:2408.08435`, and Zhang et al. 2024,
    `arXiv:2410.10762`):
    1.  *Rung 0 — Default `packages/swarm` (Solo = Swarm of 1):* Start with the
        sole default protocol and pick an operating regime (`Solo`, `Factory`,
        `Race`, `Pipeline`, `Lab`) with a short task brief, oracle, and
        `ScopeBudget` — zero new package or schema.
    2.  *Rung 1 — Disposable `PROTOCOL.md` (`MarkdownProtocol`):* Pin a
        one-page plain-Markdown `PROTOCOL.md` in the scope (zero code, zero
        compile, zero `policy:*` writes). It retires from active use when the
        scope closes; its immutable `ac.protocol` snapshot stays in `Store` so
        `protocol_ref` links remain self-describing.
    3.  *Rung 2 — Reusable `SKILL.md` + external script:* Only after a Rung-1
        protocol succeeds repeatedly, promote it to a named skill and external
        script composing `imp spawn` and Layer 1 macros (keeping `imp/` free of
        a workflow DSL). Prune unused skills so the catalog stays small.
    4.  *Rung 3 — Tested `trait Protocol` package:* Only when measured
        telemetry shows high coordination-token overhead or tight concurrency
        invariants (as with `packages/swarm`, `packages/flywheel`, or
        `converge` in [`work-calculus.md`](./work-calculus.md)), ship a
        self-contained `packages/<name>/` implementing `trait Protocol { bind,
        on }` in Rust or out-of-process `core::rpc` (with optional typed
        `tool/`, `ui/`, `skill/`, and `Owner`-approved `policy_overlay`),
        strictly outside `imp state`.
--------------------------------------------------------------------------------

## 5. Rosetta Stone KB Index and Lazy Consolidation

### 5.1 Index, Not a Lossy Replacement

To avoid both $N \times N$ pairwise translators between disposable task
protocols and a brittle global ontology (Gruber 1993,
`10.1006/knac.1993.1008`; Lenat 1995, `10.1145/219717.219745`; Halevy,
Rajaraman & Ordille 2006), every protocol projects into **one** thin shared
envelope: `ac.rosetta`. Following boundary objects (Star & Griesemer 1989,
`10.1177/030631289019003001`), pay-as-you-go dataspaces (Franklin, Halevy &
Maier 2005, `10.1145/1107499.1107502`), and bidirectional lenses (Foster et al.
2007, `10.1145/1232420.1232424`; Fagin et al. 2005,
`10.1016/j.tcs.2004.10.033`):

-   **One-way lossy `get`, never `put`:** An `ac.rosetta` entry is a lossy
    `get` projection, not a round-trip lens (`PutGet` does not hold). Callers
    MUST NEVER reconstruct, mutate, or gate a strict `AttestedEvidence` proof
    from an `ac.rosetta` summary.
-   **Index-not-replacement raw lineage rule:** Under the Data Processing
    Inequality (Shin 2026, `arXiv:2605.01704`), closed-system reasoning over
    summaries alone monotonically loses mutual information with primary
    evidence ($E[I(E; O^{t+1})] \le E[I(E; O^t)]$; in Shin 2026, majority-vote
    debate dropped faithfulness SFS to `1.7%` of baseline while
    evidence-grounded inquiry recovered `98%`). Similarly, in Rekal (Guo 2026,
    `arXiv:2607.14390`), single-shot raw episode retrieval achieved only
    `0.07–0.20` sufficiency whereas routed synthesis reached `0.83` at
    `382–980` tokens/query. Therefore, retiring a disposable protocol removes
    it only from the *default retrieval view*—it MUST NOT delete the raw
    `protocol_ref`-tagged records or transcripts (subject to retention TTL and
    explicit `redact`). Every `ac.rosetta` node is a **pointer-bearing routing
    index** carrying `derived_from[]` and `protocol_ref` (matching W3C
    PROV-DM's `wasDerivedFrom` structure) so readers drill down to exact raw
    evidence on demand.

### 5.2 The `6+1` Anchor Schema and Exact Byte Budget

The initial 4-anchor sketch `(state_id, scope, summary, outcome)` omitted
non-malleable authority/trust, bitemporal validity, and bounded lineage rules,
and forced `state_id` on non-file tasks. `ac.rosetta` defines **6 semantic
anchors + 1 mandatory lineage envelope** (plus `deletion_scope` and
server-stamped `observed`):

<!-- mdformat off -->

| # | Anchor | Required? | Type & Constraints | Failure Mode Prevented |
|---|---|---|---|---|
| **1** | `state_id` | Optional | `Option<String>` (`sha256:<64-hex>`, 71 B). `None` for non-file scopes. | Lets `Lab`, research, and ops skip `specs/work-calculus.md` with zero VCS cost. |
| **2** | `scope` | Required | `1..=16` normalized keys (`<= 64` B each): `path:`, `symbol:`, `topic:`, `repo:`. | Zero-LLM associative cross-protocol lookup (e.g., `Lab` note + `Factory` failure on one file). |
| **3** | `summary` | Required | Serialized JSON `<= 4_096` B: `deltas` (`1..=16` ID-keyed `{id, op: add\|refine\|supersede, text}`), optional `verbatim_quote` (`<= 512` B), optional `display_only_title` (`<= 128` B, **never** projected into `ModelContext`). | Brevity bias / context collapse (ACE, `arXiv:2510.04618`), aspectual flattening (`arXiv:2609.36457`), and prompt injection via untrusted source titles. |
| **4** | `outcome` | Required | `{ status: proven \| failed \| open \| superseded \| rejected_alt, evidence_ref: Option<NodeId>, fork_hint: ForkHint }`. `proven` REQUIRES unrevoked, unexpired `AttestedEvidence` `evidence_ref` (`GAP-03` + `NoIncomingEdge`). | Fabricated `proven` claims (PCM, `arXiv:2610.39109`) and conflating hinted retries with blind forks. |
| **5** | `authority` | Required (non-malleable) | `{ record_class: AdvisoryMemory, trust_class, compartments (<= 8, <= 48 B), audience (<= 16, <= 64 B), provenance_roots (<= 16), roots_elided: u32, reclassify_ref? }`. Joined via `GAP-08` + harness `hwm`. | Authority collapse (`arXiv:2608.01679`), origin laundering (`arXiv:2606.24322`), cross-compartment leaks, and collective misremembering (`arXiv:2602.00428`). |
| **6** | `validity` | Required (bitemporal) | `{ valid_from_ms, invalid_at_ms?, expires_at_ms?, supersedes?, aspect: transient \| ongoing \| snapshot \| durable }`. Transaction time is strictly `observed.record_time_ms` (not duplicated/client-forgeable). | Stale evidence (`10/10` of PCM's remaining accepted lies) and temporary-to-permanent flattening (`arXiv:2609.36457`; Snodgrass & Ahn 1985, `10.1145/318898.318921`). |
| **`+1`** | `lineage` | Required (bounded) | `{ derived_from: Vec<NodeId> (1..=32), protocol_ref: Option<NodeId>, sources_elided: u32, lineage_complete: bool, lineage_blob_ref: Option<String> }`. Each `derived_from[i]` MUST have a companion `ac.derived_from` edge. | Broken raw drill-down, orphaned disposable-protocol shorthand, and missed dependents during `redact` cascade. |

<!-- mdformat on -->

```rust
pub const MAX_ROSETTA_TARGET_BYTES: usize = 8 * 1024;  // matches KB_BUDGET_DEFAULT_BYTES [HEAD]
pub const MAX_ROSETTA_BODY_BYTES: usize = 12 * 1024;   // hard NodePolicyRule::max_body_bytes
pub const MAX_ROSETTA_SUMMARY_JSON_BYTES: usize = 4 * 1024;
pub const MAX_ROSETTA_DERIVED_FROM: usize = 32;        // keeps commit refs <= 36 <= 64

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RosettaOutcomeStatus {
    Proven,
    Failed,
    Open,
    Superseded,
    RejectedAlt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemporalAspect {
    Transient,
    Ongoing,
    Snapshot,
    Durable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeltaOp {
    Add,
    Refine,
    Supersede,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SummaryDelta {
    pub id: String,
    pub op: DeltaOp,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RosettaNode {
    pub schema_version: u32,
    pub id: String,             // UUIDv7 (36 B); node ID `ac_rosetta:<id>` (47 B)
    pub deletion_scope: String, // owning tenant/project/scope key (<= 64 B)
    pub state_id: Option<String>,
    pub scope: Vec<String>,
    pub summary: RosettaSummary,
    pub outcome: RosettaOutcome,
    pub authority: RosettaAuthority,
    pub validity: RosettaValidity,
    pub lineage: RosettaLineage,
    /// Server-stamped by `GAP-08`; `observed.record_time_ms` is transaction time.
    pub observed: Option<ObservedMeta>,
}
```

**Immutable supersession:** Because `ac.rosetta` is `create_only` (`GAP-01`),
it has no mutable `superseded_by` field. Later invalidation or revision appends
a *new* `ac.rosetta` node setting `validity.supersedes = Some(old_id)` and an
`ac.supersedes -> old_id` edge; the rebuildable `ac_rosetta_index` table
materializes `superseded_by` and effective `invalid_at_ms` for fast queries.
`validity.invalid_at_ms` on the immutable node itself is used only when the
end of valid time is already known at write time (for example, recording a
completed incident window).

**Why `derived_from <= 32` (and `sources_elided` fail-closed rule):** Capping
inline `derived_from` at `32` keeps total per-commit referenced-node reads at
`32` (`derived_from`) + `1` (`protocol_ref`) + `1` (`evidence_ref`) + `1`
(`reclassify_ref`) + `1` (`supersedes`) = **`36 <= 64`**
(`MAX_SNAPSHOT_READS` `[HEAD]`). When consolidating more than `32` sources,
the consolidator MUST use **hierarchical `<= 32`-way fan-in** (intermediate
`ac.rosetta` nodes, each with `sources_elided = 0`) so every single source
stays covered by `GAP-08` label join and reverse-`ac.derived_from` `redact`.
If an external import or legacy migration cannot enumerate all parents and sets
`sources_elided > 0`, it MUST: (a) store the full available list in
`lineage_blob_ref` (same `deletion_scope`), (b) carry tag `ac_lineage:partial`
(enforced via `GAP-03` `body_field_bindings`), (c) fail closed to
`trust_class = UntrustedExternal`, and (d) be conservatively quarantined on
*any* `redact` within the same `deletion_scope` (§5.5).

**Exact `< 8–12 KiB` byte budget (verified against `serde_json::to_vec` in
`NodePolicyRule::max_body_bytes` `[HEAD]`):** For standard `<= 80`-byte
`ac_*`/`wc_*` node IDs and `<= 64`-byte principals (without `recorded_at_ms`
duplication, and including `u32::MAX` `sources_elided`/`roots_elided` and
`137`-byte partitioned `lineage_blob_ref`):

<!-- mdformat off -->

| Component | Worst-Case Compact JSON Bytes | Typical Entry (4 refs, 2 roots, 3 scopes) |
|---|---|---|
| `schema_version`, `id`, `deletion_scope`, `state_id`, top-level keys/punctuation | `312` B | `312` B |
| `scope` (`16 × 64` B max) | `1,073` B | `130` B |
| `outcome` (incl. `78` B `evidence_ref`, `not_applicable`) | `150` B | `150` B |
| `authority` (`8 × 48` B `compartments`, `16 × 64` B `audience`, `16 × 80` B `provenance_roots`, `u32::MAX` `roots_elided`, `reclassify_ref`) | `3,021` B | `260` B |
| `validity` (`valid_from_ms`, `invalid_at_ms`, `expires_at_ms`, `supersedes`, `aspect`) | `175` B | `175` B |
| `lineage` (`32 × 80` B `derived_from`, `80` B `protocol_ref`, `u32::MAX` `sources_elided`, `lineage_complete`, `137` B `lineage_blob_ref`) | `2,984` B | `375` B |
| `observed` (server-stamped, `<= 64` B principals) | `325` B | `325` B |
| `summary` (serialized JSON cap) | `4,096` B | `4,096` B |
| **Total** | **`12,136` B** (`152` B below `12,288` B hard cap) | **`5,823` B** (below `8,192` B target) |

<!-- mdformat on -->

*(Counts assume unescaped ASCII for `scope`/`deletion_scope`/`audience`. If a
node uses JSON-escaped characters, external `NodeId`s `> 80` B, or principals
`> 64` B, `NodePolicyRule::max_body_bytes = 12_288` remains the
authoritative hard ceiling and rejects the write with `Repairable`, prompting
the writer to split into smaller fan-in nodes. During consolidation, any topic
exceeding `MAX_ROSETTA_TARGET_BYTES = 8_192` bytes is split into `< 8 KiB`
subtopic `ac.rosetta` nodes plus a compact index node, preventing read
truncation and keeping `kn-kb-index` within `KB_INDEX_MAX_BYTES = 2048`
`[HEAD]`.)*

### 5.3 Defenses Against the Five Quantified Consolidation Failure Modes

<!-- mdformat off -->

| Failure Mode | Verified Public Finding | Structural Defense in `ac.rosetta` |
|---|---|---|
| **1. Brevity bias & context collapse** | Iterative monolithic rewriting steadily erodes edge cases and heuristics (ACE, Zhang et al. 2025, `arXiv:2510.04618`; incremental deltas gained `+10.6%` on agents, `+8.6%` on finance). | `summary.deltas` uses ID-keyed incremental `add`/`refine`/`supersede` bullets; never overwrite a whole topic monolithically. |
| **2. Authority collapse** | Consolidation stripped source constraints in `48/49` configs (`50.3%` mean unauthorized-action rate); persisting authority labels cut end-to-end unauthorized actions `16.9% → 0.0%` (AuthMem-Bench, Zhan et al. 2026, `arXiv:2608.01679`). | `record_class` is fixed to `AdvisoryMemory`; consolidators hold `NormativePolicy` read-only and can never promote memory into `AttestedEvidence` or `Directive`. |
| **3. Origin laundering** | Summarization, trusted-tool echo, and manufactured corroboration reached up to `68%` attack success across 8 frontier models; write-time origin binding hit `0%` (TMA-NM, Louck 2026, `arXiv:2606.24322`). | `GAP-08` enforces `trust_class = max(inputs)` at write time plus harness `hwm` (`RT-02`); `display_only_title` excluded from `ModelContext`; `sources_elided > 0` forces `UntrustedExternal`. |
| **4. Aspectual / temporal flattening** | Three writer models flattened temporary progressive statements into permanent simple-present in `210/381` pairs (never the reverse), holding across all 11 tested models and in Mem0, Graphiti, and Letta (LAPSE, Panthi et al. 2026, `arXiv:2609.36457`). | Mandatory bitemporal `validity` + `TemporalAspect` (`transient \| ongoing \| snapshot \| durable`) + optional `verbatim_quote` preserving original wording (cf. Zep/Graphiti, `arXiv:2501.13956`). |
| **5. Collective misremembering** | Multi-agent groups reinforce false details through shared memory; anchoring and source scrutiny + alignment cut it by `74.40%` on average (MANBENCH, Xu et al. 2026, `arXiv:2602.00428`). | Generalizing a lesson (`MIN_LESSON_EVIDENCE_SESSIONS = 2` `[HEAD]`) deduplicates by `provenance_roots` (union of original non-derived source IDs), never counting $k$ summaries of one root as $k$ independent confirmations. If `roots_elided > 0`, the node contributes at most `1` root and cannot lift a lesson alone. |

<!-- mdformat on -->

### 5.4 Three-Tier Lazy Consolidation and Triggers

Eager per-turn LLM extraction wastes compute on discarded exploratory branches.
LazyGraphRAG indexes at `0.1%` of full GraphRAG's cost (`arXiv:2404.16130`;
Microsoft Research 2024), and *Sleep-time Compute* (Lin et al. 2025,
`arXiv:2504.13171`) cuts test-time compute `~5×` (`2.5×` lower amortized
cost/query) specifically when queries are predictable (see also Complementary
Learning Systems, McClelland, McNaughton & O'Reilly 1995,
`10.1037/0033-295X.102.3.419`; MemGPT, `arXiv:2310.08560`; Generative Agents,
`arXiv:2304.03442`; Reflexion, `arXiv:2303.11366`; A-MEM, `arXiv:2502.12110`;
Mem0, `arXiv:2504.19413`). Extending `plugins/knowledge/src/dream.rs`
(`plan_dream_consolidation`, `METHOD_KNOWLEDGE_DREAM_CONSOLIDATE`,
`DreamObservationKind::{TapeFriction, ResolvedDefect, DismissedProposal}`,
`DREAM_DISMISSED_TAG_PREFIX` `[HEAD]`):

1.  **Tier 1 — Free write-time anchors (0 LLM tokens):** Every `ac.move` and
    `wc.entry` receives machine-known anchors (`observed`, `scope`,
    `state_id`, `protocol_ref`, `IfcLabel`) at commit time.
2.  **Tier 2 — Exit-boundary delta:** When a scope closes (or hands off to
    another team/regime), the root agent or coordinator emits one `ac.rosetta`
    delta (reviewing any child `rosetta_draft`s). Because interactive sessions
    often lack an explicit close hook, consolidation also triggers on
    `idle_duration_ms`, `fixed_interval_ms`, `event_count`, or `token_limit`,
    carrying `overlap_event_count` trailing events across consecutive windows
    (without counting overlap events toward the next trigger).
3.  **Tier 3 — Recurrence-triggered offline consolidation:** Run only on
    recurring or frequently queried scopes (never on every discarded one-off
    branch), plus an idle-skip bypass to split oversized `> 8 KiB` nodes.
    Every consolidator runs in an isolated `with_scope(..., Clear, ...)`
    holding `lease:ac_dream:<scope_hash>` with:
    -   `NormativePolicy` (`policy:*`, `system[0]`, owner-approved decisions)
        strictly **read-only**;
    -   `no_recurse = true` (consolidator outputs and transcripts never
        trigger recursive consolidation of themselves);
    -   **Audience/compartment partitioning:** one consolidation pass reads
        only inputs sharing a compatible `(compartments, audience)` bucket and
        excludes `comp:eval-*` and `private`/`owner_only` nodes from shared
        workspace passes;
    -   **Rank decay, not silent deletion:** unreferenced `ac.rosetta` entries
        decay in retrieval rank and are gated by scope + confidence before
        injection (fenced with `KB_FENCE_OPEN` / `KB_FENCE_CLOSE` `[HEAD]`).

### 5.5 Two-Phase Cascading `redact` and Retention Regimes

**Two distinct retention regimes (never conflate them):**
1.  **Taint-bounded ephemeral traces (mandatory hard TTL):** `TraceRestricted`
    (default `14` days, configurable downward only) and `TraceStandard`
    (default `30` days) follow [`work-calculus.md`](./work-calculus.md) §4.8 and
    `GAP-05`. Note a `[HEAD]` mismatch: `TapeRetentionConfig::max_age_secs`
    (`plugins/tape/src/retention.rs` `[HEAD]`) defaults to `7 * 86_400` (7
    days, `512 MiB` caps for `max_trajectories_bytes` and `max_blobs_bytes`),
    which is shorter than `DEFAULT_PROVISIONAL_TTL_MS` (30 days `[HEAD]`).
    `A5` / `OD-AC-04` promotes referenced non-restricted raw transcripts to
    `TraceStandard` (or `TracePinned` for scrubbed fixtures) when an
    `ac.rosetta` entry graduates so drill-down links do not vanish after 7
    days.
2.  **User-owned core memory (no forced default TTL):** User-owned durable
    `ac.rosetta` entries and `NormativePolicy` decisions leave `expires_at_ms`
    unset by default (only *provisional* agent-authored candidates/decisions
    carry `DEFAULT_PROVISIONAL_TTL_MS = 30 d`). Deletion happens through
    explicit, auditable two-phase `redact`, not surprise background expiry.

**Two-phase `Hide → Purge` protocol (`GAP-11`):** Every `ac.*` node, blob, and
table row carries an owning `deletion_scope` (preventing orphaned rows when a
project or scope is deleted). Agents cannot invoke `redact`; they emit a
value-free `ac.forget { topic, target_id, deletion_scope }` (naming the target
ID and topic, **never** repeating the removed secret or text).

```mermaid
stateDiagram-v2
  [*] --> Visible
  Visible --> Hidden: redact(Hide) [Admin/Owner/store]
  Hidden --> Visible: redact(Unhide) [before Purging only]
  Hidden --> Purging: redact(Purge) [after cascade sweep converges]
  Purging --> Purged: body/tags/events/blobs/traces scrubbed (version > 0 kept)
```

1.  **Phase 1 — `Hide` (immediate block + quarantine cascade):**
    -   Atomically transitions `target.visibility_state` to `Hidden`,
        synchronously transitions up to `64` direct 1-hop incoming
        `ac.derived_from`/`ac.reveals` dependents to `Hidden`, pairs a caller/overlay `TablePut` inserting
        `(redaction_id, target_id, deletion_scope, status = "sweeping",
        start_seq)` into `ac_redaction_queue` in the same atomic commit (not
        hardcoded in generic `GAP-11`), and emits a value-free
        `node.redacted { target_id, phase: "hidden", redaction_id,
        deletion_scope }` event.
    -   `GAP-08`/`GAP-11` immediately rejects any *new* commit whose
        `derived_from` references a `Hidden`, `Purging`, or `Purged` node.
    -   A fenced cascade sweeper (holding
        `lease:ac_redact:<sha256(deletion_scope)>`) runs a bounded BFS over
        reverse `ac.derived_from`/`ac.reveals` edges (including cross-scope dependents),
        plus all `ac.rosetta` nodes in `deletion_scope` tagged
        `ac_lineage:partial` (`sources_elided > 0`). Because
        `check_node_party_and_sender_assignee` `[HEAD]` has no
        `Admin`/`Owner`/`STORE_PRINCIPAL` bypass on `sender_and_assignee_only`,
        unrevealed `ac.blind_move` nodes are quarantined via `GAP-11`'s
        server-side `cascade_ref_ptrs` scan directly on `StoreBackend` (matching
        `deletion_scope` **plus** `ac_cross_scope_lineage`-tagged nodes whose
        `derived_from` contains a hidden ID, returning counts only—never
        exposing bodies over `/api/v1/read`). The sweeper marks each reachable
        dependent `Hidden` (and marks
        `ac_rosetta_index` rows `quarantined = true`), then re-scans
        `events.seq` from `start_seq` for any concurrent `ac.derived_from`
        edge inserted before a node flipped `Hidden`, repeating until a fixed
        point, and sets `status = "quarantined"`.
    -   **Zero-window read guard during `sweeping`:** While any
        `ac_redaction_queue` row is `sweeping` for a node's `deletion_scope`
        (or any row is `sweeping` for a node tagged `ac_cross_scope_lineage`),
        `plugins/knowledge` suppresses `ac.rosetta` reads in that scope (or
        verifies all transitive `derived_from` ancestors are `Visible` before
        returning the node). Once marked `Hidden`, `Store` itself blocks raw
        `/api/v1/read` of the quarantined node.
    -   **Safe re-summarization:** A quarantined `ac.rosetta` node MUST NOT be
        edited or copied from; if a replacement is wanted, a fresh
        `ac.rosetta` node is synthesized strictly from the remaining `Visible`
        source records.
2.  **Phase 2 — `Purge` (irreversible byte erasure):**
    -   Allowed only after `status == "quarantined"`. Transitions `Hidden ->
        Purging -> Purged` on `target` and every quarantined dependent (unless
        explicitly `Unhide`d prior to `Purging`), including
        `cascade_ref_ptrs`-hidden nodes tracked and purged server-side by
        `redaction_id` (since `Hide` returns counts only).
    -   Overwrites `Node.body = {}`, strips all `Node.tags` except the
        policy-configured `retain_tags` (node kind) and `tombstone_tag`
        (`ac_tombstone` in the overlay), **preserves `Node.id` and increments
        `Node.version` (`> 0`)** (invalidating stale `NodeVersion` preconditions
        while keeping `expected: 0` failing and `GAP-02`'s $\tau(n)$ acyclicity
        proof intact), scrubs inline `body`, `title`, and `tags` from prior
        `node.put` (covering `PutNode` and `PatchNode`), `node.tags_added`, and
        `node.tags_removed` rows for that node in the `events` log without
        breaking `events.seq` monotonicity, clears `ac_rosetta_index.scope_keys`
        (sweeper `TablePatch`), deletes owned partitioned blobs via
        `StoreFileAction::Delete` (`GAP-05`), and evicts matching
        `scope_node_id` entries from `/api/v1/traces`.
    -   **Responses:** Unauthorized callers receive uniform opaque denial
        (`OPAQUE_PERMISSION_DENIED` / `GAP-05`, zero existence oracle).
        Authorized callers receive typed `Redacted { phase, redaction_id }`
        with zero body bytes.
    -   **Active sessions & local `Tape`:** Harnesses subscribing to
        `node.redacted` check their session read-set; if an active turn
        already read a redacted ID, it restarts into a fresh `Clear` scope,
        and `plugins/tape` scrubs or evicts matching local `Tape` files.
    -   **Reconciliation with `INV-WC-18`:** Passive TTL expiry of a Plane 1b
        `TraceBlobRef` returns `Expired(digest)` and does **not** quarantine
        `wc.entry`, `StateId`, `ProofReceipt`, or summaries (`INV-WC-18`).
        Only explicit `redact` cascades across `ac.derived_from` edges.

--------------------------------------------------------------------------------

## 6. Five Operating Regimes, Transitions, and the Layer 2 Work Calculus Seam

### 6.1 Empirical Grounding (Including Three Exact Benchmark Qualifications)

Coordination is a cost, not a default benefit (Amdahl 1967,
`10.1145/1465482.1465560`; Kung & Robinson 1981, `10.1145/319566.319567`;
Malone & Crowston 1994, `10.1145/174666.174668`). Every regime rule below is
anchored to exact verified public findings:

-   **Topology variance:** Across 260 matched-compute configurations, MAS vs.
    single-agent spans `+80.8%` (decomposable financial reasoning) to `−70.0%`
    (sequential planning), with a predictor choosing the best architecture on
    `87%` of held-out configs (Kim et al. 2025/2026, `arXiv:2512.08296`).
    Anthropic (2025) reports `+90.2%` for multi-agent breadth-first research
    while noting agents use `~4×` and multi-agent systems `~15×` chat tokens
    (token usage explains `80%` of variance); Cognition (2025) highlights that
    coupled coding actions carry implicit decisions requiring shared traces.
-   **CooperBench qualification** (Khatua et al. 2026, `arXiv:2601.13295`):
    across 600+ paired-feature tasks (12 libraries, 4 languages), two
    cooperating agents average `30%` lower success than **one agent performing
    both tasks individually** (not vs. a two-agent blind-with-contract arm).
-   **MERGEGYM qualification** (Subramanian, Xu & Karthik 2026,
    `arXiv:2610.04779`): on 715 stratified pairs (167 **textual** conflicts),
    `79` (`47.3%`) had disjoint *authored* file sets due to
    PR-base-vs-merge-base drift (not clean-merge semantic conflicts; `48/79`
    reconstructed patches were all clean, `31` inconclusive). The `65.0%`
    makespan inflation came from a **decision-time scope-collision gate**
    (removing median `91.7%` of labeled collisions), whereas local
    `git merge-tree` replay took `0.02 s` median.
-   **GitHub agent PRs qualification** (Xu, Subramanian & Karthik 2026,
    `arXiv:2607.04697`): `33,596` PRs (`2,807` repos) measure temporal
    co-activity (`79.4%` exact overlap, `0.5%` of co-active pairs
    cross-agent); the `41.7%` cross-agent vs. `19.8%` intra-agent textual
    conflict rates come from 3-way merge replay on `747` unique co-active
    pairs (one per repo).
-   **Debate, visibility, and sampling:** Vanilla homogeneous debate is a
    martingale (Choi, Zhu & Li 2025, `arXiv:2508.17536`); beating majority
    vote requires initial viewpoint diversity and calibrated confidence
    (Wu, Li & Li 2025, `arXiv:2511.07784`; Zhu et al. 2026,
    `arXiv:2601.19921`; MoA, `arXiv:2406.04692`). Social pressure causes
    cognitive loafing and lead-anchor bias (Shehata & Li 2026,
    `arXiv:2605.10698`). Under *simultaneous* revision, full visibility cut
    goal attainment `41 pp` and `15 pp` below isolation, whereas *sequential*
    revision exceeded `97%` (Cao 2026, `arXiv:2612.06884`). Repeated sampling
    lifts SWE-bench Lite from `15.9%` (1 sample) to `56%` (250 samples) *with*
    an automatic verifier, but plateaus without one (Brown et al. 2024,
    `arXiv:2407.21787`; Snell et al. 2024, `arXiv:2408.03314`). Fixed
    deterministic pipelines remain strong low-cost baselines (Agentless:
    `32.00%` at `$0.70`, `arXiv:2407.01489`).

### 6.2 The Five Operating Regimes (`Solo` Default)

<!-- mdformat off -->

| Regime | When to Use | Layer 1 Composition | Visibility & Chatter | Dominant Failure Mode | Uses `wc.*`? |
|---|---|---|---|---|---|
| **`Solo`** *(default)* | Sequential, tightly coupled, tool-heavy, or fits in one effective context; no separation-of-duty gate needed mid-loop. | `with_scope(1, Inherit)` → `fix_b(query, project, infer, actuate, commit)` + §3.3 compaction. | Single warm KV cache; zero peer chatter. | Context rot, early-turn anchoring (`−39%`), self-attestation. | Optional (only if editing files). |
| **`Factory`** | Clear interface contract, `>= 2` disjoint *merge-base-relative* scopes, deterministic non-vacuous oracle. | `lease(hot)` / `Advisory` → `scope(k)` parallel `Solo` (`Clear`) → `converge` (`join` + `verify` + `bisect` + `commit.cas(main)`) → `ac.rosetta`. | **Zero** mid-flight peer chatter; continuous `merge-tree` drift check (cf. AgentRoom, `arXiv:2608.23740`; Claim Plane, `arXiv:2607.21909`). | Base-drift conflicts, hidden semantic coupling, over-serialization (`+65.0%` makespan). | **Yes** (for code); optional for disjoint non-file shards. |
| **`Race`** | Uncertain solution path or optimization headroom, **strong automatic verifier/metric**, bounded `k`-way budget. | `scope(k, blinded_until, unhinted)` → parallel `Solo` → `yield(score \| k-of-N \| Timer)` → optional mid-flight `cancel` pruning → `verify`/`score` → `select(1)` (`commit.cas` + `cancel(losers)`) → loser `rejected_alt`/`failed` `ac.rosetta`. | **Blinded** until `barrier`; zero peer chatter. | Vacuous oracle (reward hacking), wasted `k×` spend without verifier. | Optional (yes for patch races; no for pure-text/proof races). |
| **`Pipeline`** | Ordered heterogeneous stages with typed handoffs or mandatory separation of duty (e.g., author → verify → review → deploy). | `scope(s_1)` → `commit(T_1)` → `yield` → `scope(s_2, principal_2, Clear)` → ... (optional `Compensable` saga `T ÷ C`). | Typed artifact + `derived_from` pointer; sequential revision. | Lossy handoff (DPI), cyclic review-fix livelock. | Optional. |
| **`Lab`** *(incl. Brainstorm)* | Unknown problem framing/contract, greenfield design, breadth-first research, cross-week learning. | `scope(k, blinded_until(barrier), diverse)` → `commit(ac.blind_move)` → `yield(barrier ⊕ Timer)` → `ac.reveal` → open-system synthesis (re-reading `derived_from`) → lazy `ac.rosetta` exit delta. | **Blinded** round 1 (prevents anchoring/overshoot), then shared/sequential revision. | Martingale debate, collective misremembering, authority collapse, unbounded spend. | **No** (`state_id: None`, unless an idea graduates to a prototype). |

<!-- mdformat on -->

*Sole default protocol & mostly-monolingual agents:* Out of the box,
`packages/swarm` is the sole shipped protocol (`Solo` is simply a Swarm of 1;
`Factory`, `Race`, `Pipeline`, and `Lab` are operating regimes composed over
`packages/swarm` or optional future `trait Protocol` packages — no separate
`packages/solo`, `packages/race`, or `packages/factory` ships by default). Most
worker sessions stay **monolingual** (one bound protocol per epoch), though an
agent MAY bind multiple namespaced protocols at startup (freezing the combined
`tools` and `system[1]` prefix for the epoch, §4.2). Cross-protocol translation
happens at scope boundaries by leads, planners, or offline consolidators that
read `ac.rosetta` entries (drilling into `derived_from` when needed) and emit a
new scope's `PROTOCOL.md` snapshot or exit delta.

### 6.3 `blinded_until(barrier)` Protocol (Zero New `Store` Visibility Gap)

`blinded_until(barrier)` reuses `RbacNodeRule::{sender_and_assignee_only,
assignee_field}` and `ScopeAclEntry`
(`plugins/store/src/policy/scope_rbac.rs` `[HEAD]`) plus
`TraceAppendItem::scope_node_id` (`plugins/store_http/src/traces.rs` `[HEAD]`):

1.  **Setup:** Coordinator creates immutable `ac_scope:<S>`
    (`initial_visibility = "blinded"`, `coordinator = C`), mutable
    `ac_sstate:<S>` (`visibility_state = "blinded"`, tag `ac_vis:blinded`),
    and for each worker `i` (`0..k`) an immutable
    `ac_blind_slot:<S>:<i>` (`owner = C`, `body.worker = worker_i`).
    `policy:rbac` configures `sender_and_assignee_only: true` on both
    `node_kind_rules` and `node_id_prefix_rules`:
    -   `ac.blind_slot` / `ac_blind_slot:` with `assignee_field: "worker"`;
    -   `ac.blind_move` / `ac_blind:` with `assignee_field: "coordinator"`.
    *(Note: the trailing colon prevents `ac_blind:` from matching
    `ac_blind_slot:`.)* For deployments also requiring zero existence oracle
    against guessed IDs (since `is_target_id_read_authorized_sync` `[HEAD]`
    checks `read_party`, `min_read_role`, and `scope_acl`, not
    `sender_and_assignee_only` on absent IDs), additionally attach an
    `isolated: true` `ScopeAclEntry` with `allow_principals: [worker_i, C]`
    (and note `traces.rs` `[HEAD]` returns `404` on absent vs. `403` on
    invisible `scope_node_id`; `GAP-11` unifies both to `403`).
2.  **Blinded submission:** `worker_i` writes `ac_blind:<uuidv7>`
    (`max_body_bytes = 15_360`, reserving `1_024` B headroom for `ac.reveal` —
    worst-case `913` B delta even for `256` B unescaped-ASCII principals;
    `body.coordinator = C`, `derived_from` length `<= 31` so `ac.reveal` stays
    `<= 32`) and emits one edge
    `ac.in_blind_slot -> ac_blind_slot:<S>:<i>`.
    -   Because `body <= MAX_NODE_PUT_INLINE_BODY_BYTES` (16 KiB `[HEAD]`),
        `node.put` inlines `body`, so `eval_can_read_event` `[HEAD]` delivers
        the `node.put` wakeup to `C` and `worker_i` and blocks every sibling
        `worker_j` (`j != i`).
    -   `ac.blind_move` intentionally defers outgoing edges to public nodes
        (`ac_proto:*`, `ac_rosetta:*`) until reveal, because `edge.put` sets
        `event.target = dst` and would otherwise leak `(src, actor)` timing to
        peers watching `dst`. Its `protocol_ref` and `derived_from` fields are
        still validated immediately by `GAP-03` (`protocol_ref == ac_scope.protocol_ref`) and `GAP-08`.
    -   `GAP-03` rejects `worker_i` redirecting `body.coordinator !=
        ac_scope.coordinator`, requires `ac_cross_scope_lineage` if any
        `derived_from` entry differs in `deletion_scope`, and rejects any public
        `ac.move` or `ac.reveal` while `ac_sstate.visibility_state != "open"`.
    -   `GAP-01` (`create_only`, `forbid_delete`, `immutable_tags`) prevents
        `C` from overwriting or deleting `worker_i`'s `ac_blind:<uuidv7>`
        (even though `sender_and_assignee_only` permits `assignee` on the
        party check).
    -   Live `emit` calls set `TraceAppendItem.scope_node_id =
        Some("ac_blind_slot:<S>:<i>")`, which `traces.rs` `[HEAD]` gates via
        `is_node_visible_for_backend` so `worker_j` cannot read `worker_i`'s
        live progress stream.
3.  **Barrier & tamper-evident reveal:** Once `seal_state == "true"` and
    `k`-of-`N` blinded moves arrive (or `Timer` expires), `C` first transitions
    `ac_sstate:<S>` `visibility_state` `"blinded" -> "open"` (and tag
    `ac_vis:blinded -> ac_vis:open`, one-way and never re-blinded via
    `NodePolicyRule::monotonic_min_enum` `[HEAD]` + `GAP-03(b)`
    `body_field_bindings`), then commits one `ac_reveal:<uuidv7>` per submitted
    `ac_blind:<id>` containing `blind_ref`, `scope_id`, `deletion_scope`,
    `payload`, `original_author`, and
    `derived_from = [ac_blind:<id>, ...orig_derived_from]` (`<= 32`, with
    required same-commit `ac.reveals -> blind_ref` and `ac.derived_from` edges).
    `GAP-03` verifies `ac_sstate.visibility_state == "open"`,
    `reveal.observed.caller == ac_scope.coordinator`, `scope_id`,
    `deletion_scope`, `payload`, and
    `original_author == blind.observed.caller` (`field_eq_self`), plus
    `forbid_incoming_edge_kind: "ac.reveals"` (`NoIncomingEdge`); `GAP-08`
    `inherit_union_set_from_refs` verifies
    `reveal.derived_from ⊇ blind.derived_from` (plus IFC label join); `GAP-11` rejects the reveal if `ac_blind:<id>` or any
    `derived_from` source became `Hidden`/`Purging`/`Purged` before reveal. If
    `anonymize_on_project == true`, `project` strips `original_author` during
    peer evaluation.

### 6.4 Observable Tighten/Loosen Transitions (With Hysteresis)

Transitions MUST fire on observable predicates—never vague intuition—and MUST
enforce **hysteresis** (minimum dwell `min_dwell_steps >= 1`, cooldown
`cooldown_ms`, and a root-scoped `max_regime_transitions`, default `4`) so a
flaky check cannot oscillate `Factory → Lab → Factory → Lab`:

<!-- mdformat off -->

| Transition | Direction | Observable Trigger Predicate | Context & Hysteresis Rule |
|---|---|---|---|
| `Solo → Factory` | Fan out | `>= 2` subtasks with disjoint *merge-base-relative* scopes, non-vacuous oracle, isolated workspaces, and expected parallel gain above handoff/prefill cost. | Spawn `k` `Clear` children; binds a `Protocol` / `PROTOCOL.md` meeting §4.7. |
| `Solo → Race` | Fan out | Strong automatic verifier/metric exists, single-attempt outcome is uncertain (or optimization headroom is high), and budget covers `k` `unhinted` samples. | Spawn `k` `blinded_until` children (`Fork` or `Clear`). |
| `Solo / Factory → Pipeline` | Gate | Substantive deliverable needs separation of duty (independent verifier/reviewer) or ordered heterogeneous stages / `MpaQuorum`. | Fresh `Clear` scope on distinct `principal` with stripped write tools. |
| `Lab → Solo / Race / Factory` | **Tighten** | A `Protocol` / `PROTOCOL.md` satisfies §4.7 with a non-vacuous oracle, explicit interface/scope contract, and single-writer `out` bindings. | Blocked during `cooldown_ms` after a prior loosen unless `protocol_ref` changed. |
| `Factory / Race → Lab` | **Loosen** | `>= 3` consecutive verification/bisect failures sharing a premise (excluding `InfraError`/`BaselineRed`), recurring conflict rate above threshold, or child `global_repairs` exhausted. | **Always** spawn a fresh `Clear` `Lab` scope (never reuse the stuck worker's polluted context; Laban et al. 2025), funded from remaining parent budget (`global_repairs = 0` diagnosis-only if root repairs are spent; escalate if `tokens`/`steps` are spent). Increments `regime_transitions`. |
| `Factory → Solo` | **Collapse** | Continuous `merge-tree` replay or `converge` bisect shows tight pairwise coupling between two strands (`>= 2` interactions on the same pair). | Merge remaining work into one `Solo` scope with both strands' `ac.rosetta` + `derived_from` refs. |
| `Any → Human Escalate` | Halt | `regime_transitions == max_regime_transitions`, `BudgetExceeded`, `TerminalDeny` on required gate, or `E_EXECUTION_UNKNOWN` on `OneWay`. | Emit `ac.completion(ProtocolEscalate)` and `yield(Elicit)`. |

<!-- mdformat on -->

### 6.5 Layer 2 `specs/work-calculus.md` Seam and Edge Adapters

When a scope edits files, [`work-calculus.md`](./work-calculus.md) (`packages/work-calculus`) plugs in as the
Layer 2 Artifact Algebra and Merge-Train companion across four narrow seams
(zero duplication of `wc.*` schemas or `converge` internals):

<!-- mdformat off -->

| Seam | `specs/agentic-calculus.md` (`ac.*`) | `specs/work-calculus.md` (`wc.*`) | Contract Rule |
|---|---|---|---|
| **Artifact binding** | `ac.move.state_id: Option<StateId>`, `ac.rosetta.state_id: Option<StateId>` | `wc.state` (`wc_state:<StateId>`), `wc.entry` (`wc_entry:<EntryId>`) | `None` for non-file scopes (`0` `wc.*` writes). When `Some(s)`, `s` references an existing `wc.state` (`INV-WC-03`). |
| **Evidence & `proven`** | `ac.rosetta.outcome.evidence_ref`, §4.7 gate checks | `wc.tag` (`ProofReceipt`, `ReviewVerdict`, `ProofRevocation`) | `wc.tag` `ProofReceipt`/`ReviewVerdict` map to `RecordClass::AttestedEvidence`; `ac.rosetta` NEVER substitutes for `wc.tag` in `LabelPredicate` (`INV-WC-10`, `INV-WC-12`). |
| **Merge Train & `Factory`** | `Factory` `ac.scope` + `ac_budgets` (`global_repairs`) | `converge` (batch `<= 16`, `BaselineRed` probe, binary bisect, `lease:wc_label`) | Each `converge` peel/resolve cycle debits `global_repairs`; `BaselineRed` and `InfraError` do **not** trigger `Factory → Lab` loosen. |
| **Snapshot-read & namespace budget** | `ac.*`, `ac_*`, `lease:ac_*` | `wc.*`, `wc_*`, `lease:wc_*` | Strictly disjoint namespaces. Combined `GAP-03` + `GAP-08` referenced-node reads in any single commit MUST stay `<= 64` (`MAX_SNAPSHOT_READS` `[HEAD]`). |

<!-- mdformat on -->

**External protocols as untrusted edge adapters:** MCP (spec `2026-07-28`,
stateless, removing protocol-level sessions and moving tasks to an extension),
A2A (spec `v1.0.0`, repo release `v1.0.1`), and Agent Client Protocol (ACP)
remain strictly **edge adapters** (`plugins/mcp/`, `plugins/acp/`), never the
internal trust boundary. In PCM (Ghosh 2026, `arXiv:2610.39109`), plain A2A
accepted `712/712` fabricated claims across 16 classes (vs. `10/712`, `1.4%`,
all stale evidence, with signed Merkle-log proofs). All inbound MCP/A2A claims
enter as `RecordClass::AdvisoryMemory` with `TrustClass::UntrustedExternal`
until verified by an independent attestor or gated `ac.reclassify`.

### 6.6 Seven Falsifiable Architectural Trade-Offs

<!-- mdformat off -->

| # | Decision | Chosen Bet | Falsifiable Prediction | Kill-Criterion / Revert Trigger |
|---|---|---|---|---|
| `T1` | Mid-session tool updates | Freeze `tools` per epoch; gate illegal moves at call time | Higher KV-cache hit rate, `0%` illegal committed effects, `<= 5%` rejected-move retry turns | If illegal-move retries exceed `10%` of turns on `> 10`-move protocols, switch to Pattern B (`protocol_move` / `codemode`). |
| `T2` | Default regime | `Solo` default; escalate only on §6.4 predicates | Matches/beats MAS on sequential/coupled tasks at `>= 2×` lower token cost | If `Solo` misses wall-clock SLOs or suffers anchoring drops where `Factory`/`Race` wins at acceptable cost/task, lower escalation threshold. |
| `T3` | Compaction order | Masking + offload first; scoped fold second; epoch summary third | Matches solve rate at `~11%` lower cost vs. pure summarization (`arXiv:2508.21433`) | If re-fetch loops inflate total tokens or drop solve rate `> 2 pp`, widen tail window or summarize earlier. |
| `T4` | Consolidation timing | Lazy (free anchors + exit delta + recurrence-triggered pass) | `>= 10×` lower indexing cost on exploratory traces; routed sufficiency `>= 0.75` | If recall lags eager indexing by `> 10 pp` on frequently queried repos, enable eager consolidation on hot scopes. |
| `T5` | Protocol formalism | 2-method real-code `trait Protocol { bind, on }` + `PROTOCOL.md` + BSPL `ac_bindings` (no JSON DSL) | `0` DSL escape hatches, `0` `policy:node_rules` writes for overlay-free sprints, `0` bytes to idle agents | If untrusted non-`Owner` agents ever hold unmediated raw `Store` write tokens needing per-scope server-side payload schemas, add a minimal `Owner`-reviewed `policy:graph_schema` overlay or re-evaluate a scoped schema rule. |
| `T6` | `Factory` locking | `Advisory` + continuous `merge-tree` replay; `Exclusive` only on hot paths | Avoids `~65%` makespan inflation while catching base-drift early | If conflict rework exceeds `25%` of `Factory` spend, tighten to contingent claim admission (`arXiv:2607.21909`). |
| `T7` | `Lab` round-1 visibility | `blinded_until(barrier)` + diverse prompts/models + `derived_from` | Higher diversity; avoids `15–41 pp` simultaneous-revision overshoot | If duplicate dead-end work in round 1 exceeds `30%` of budget, shorten round-1 checkpoint interval before reveal. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 7. Exact Mapping to Impromptu `[HEAD]`, Unified Option B Gaps, and Rollout Slices

### 7.1 Existing Impromptu `[HEAD]` Assets (Reuse, Do Not Rebuild)

<!-- mdformat off -->

| Calculus Concern | Verified `[HEAD]` Symbol / Surface | File(s) | Remaining Delta |
|---|---|---|---|
| **Pure Layer 0 substrate** | `StoreBackend::commit_with_meta`, `CommitOp` (11 variants), `StoreRead` (13 variants), `Precondition::{NodeVersion, EdgeExists, TableVersion}`, `CommitError` (7 variants), `CommitMeta`, `MAX_SNAPSHOT_READS = 64`, `MAX_NODE_PUT_INLINE_BODY_BYTES = 16 * 1024`, `MAX_TAG_LEN = 128`, `MAX_CLIENT_OP_ID_LEN = 128`, `validate_id`, `prune_events_through`, `NodeKind`, `EdgeKind`, `GRAPH_KIND_PATTERN`, `GraphSchemaRegistry`, `ColType`, `TableSpec` | `plugins/store/src/{backend,orm}.rs` | `GAP-01`–`GAP-06` ([`work-calculus.md`](./work-calculus.md)) + `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12` (§7.4). |
| **Declarative policy & scopes** | `DeclarativePolicyEngine`, `CompiledPolicyBundle`, `ALL_POLICY_NODE_IDS` (8 docs), `PolicyRole`, `PolicyProvenance`, `PolicyTenancyMode`, `PartyThresholds`, `ScopeAclRule`, `ScopeAclEntry`, `MAX_SCOPE_INHERITANCE_HOPS = 16`, `OPAQUE_PERMISSION_DENIED`, `eval_scope_access_sync`, `validate_commit_preconditions_opaque`, `RbacNodeRule::{sender_and_assignee_only, assignee_field, read_party, write_party}`, `RbacTableRule::immutable_cols`, `TablePolicyRule::{allowed_ops, non_negative_cols, monotonic_max_cols, require_silent, stamp_now_cols}`, `NodePolicyRule::{max_body_bytes, role_gated_fields, role_gated_tags, monotonic_min_enum, forbid_proto_keys, schema_from_field, json_schema}`, `EdgePolicyRule::{forbid_self_target_owner, check_controller_conflict}`, `StateMachineRule`, `RequireIncomingEdgesRule::collapse_by_controller` | `plugins/store/src/policy/{model,engine,engine_rules,scope_rbac}.rs` | `GAP-03(e)` (unconditional sibling-agent controller check), `GAP-08`, `GAP-09`. |
| **JSON Schema validator** | `validate_schema_definition`, `validate_json_schema`, `resolve_ref` (local `#` only), `RefVisitSet`, `MAX_SCHEMA_DEPTH = 64` | `core/src/rpc/schema.rs` | Reused in `imp pkg validate` / `codegen` with `max_depth <= 16`, `max_eval_steps <= 4_096`, and unsupported-keyword rejection ([`packages.md`](./packages.md) §4.2). |
| **Leases & 2-phase `op_dedupe`** | `LeaseGraphNode`, `LeaseNormalizer`, `LeaseValidator`, `verify_lease_fence`, `reserve_op`, `renew_op`, `complete_op`, `fail_op_unknown`, `op_status`, `OpStatusKind`, `OP_DEDUPE_LEASE_TTL_MS = 60_000`, `OP_DEDUPE_TTL_MS` (7 d), `POST /api/v1/ops/{reserve,renew,complete,fail-unknown}`, `POST /api/v1/leases/{acquire,renew,release}` | `plugins/store/src/policy/lease.rs`, `plugins/store/src/backend.rs`, `plugins/store_http/src/{server,leases_blobs}.rs` | `GAP-04` (`Precondition::LeaseHeld`, `require_lease_prefix`, `silent_renew`). |
| **Ephemeral `emit` ring & HTTP errors** | `POST/GET /api/v1/traces`, `GET /api/v1/traces/stream`, `TraceAppendItem`, `TraceRecord` (`scope_node_id`, `owner_only`), `MAX_TRACE_ENTRY_BYTES = 64 * 1024`, `DEFAULT_TRACE_RING_CAPACITY = 2_000`, `DEFAULT_TRACE_TTL_MS` (24 h), `ErrorCode` | `plugins/store_http/src/{traces,server,config}.rs` | `GAP-11` (trace eviction on `Purge`), `GAP-12` (`CommitDiagnostic` + `RejectionDisposition`). |
| **Durable turns & effect sandwich** | `TurnJournal`, `TurnPhase` (**11** variants: 8 non-terminal + `Done`, `Aborted`, `Failed`; note its doc comment still reads "9-phase"), `ToolReplaySafety::{Safe, Unsafe}`, `validate_for_door`, `ParkReleaseOutcome`, `TurnSignalKind`, `E_EXECUTION_UNKNOWN`, `E_LEASE_LOST`, `DEFAULT_MAX_TURN_CRASH_RESTARTS = 3`, `DEFAULT_TURN_LEASE_TTL_MS = 30_000`, `canonical_json_sha256` | `plugins/turn/src/durable_journal.rs` | `RT-03` (multi-agent `barrier` + hierarchical `Elicit` / `OobUrl`). |
| **Prefix-stable tools, taint & model** | `TurnState::{tainted, preserve_wire_tool_specs, system_prompt, tool_specs, messages}`, `ToolAuthorizer::{filter_tool_names, filter_visible_tool_names, check_call, check_call_dry_run}`, `DefaultTaintAuthorizer`, `cross_store_read_taint_source`, `DoorClass::{Read, TwoWay, OneWay}`, `Model::{complete, complete_cancellable, complete_with_effort}`, `Message`, `ToolCall`, `ModelReply` (`signature`), `StreamDeadline`, `DEFAULT_MAX_STEPS_PER_TURN = 200` | `plugins/turn/src/{tools,config,engine}.rs`, `plugins/turn/src/turn/{state,model}.rs` | `RT-01` (`active_scope` `system[1]` + `PromptCacheMode`), `RT-02` (`hwm: IfcLabel` + `RejectionDisposition` + in-attempt budget). |
| **Typed exit tool, code mode & MCP** | `build_return_output_tool`, `RunOpts::output_schema`, `CodeMode` (`tool_search`, `tool_execute`, `boa_engine = "0.21"`), `EVENT_MCP_TOOLS_CHANGED` | `imp/src/runner.rs`, `plugins/codemode/src/lib.rs`, `plugins/mcp/src/plugin.rs` | `imp/` `Protocol::bind()` tool wiring + `protocol_move` dispatcher (`A4`). |
| **Compaction** | `CompactionStrategy::{StructuredCheckpoint, ObservationalMemory, TokenBudgetEviction, CachePreserving}`, `align_cut_backward`, `tool_pairing_is_valid`, `compact_slice_with_strategy_and_pinned`, `sys_text`, `fixed_floor_bytes`, `PinnedNotes`, `PINNED_OMITTED_SUFFIX`, `MAX_CHECKPOINT_SUMMARY_BYTES = 16 * 1024`, `MAX_COMPACTED_HEAD_BYTES = 32 * 1024`, `EVENT_COMPACTION_DONE` | `plugins/compaction/src/{lib,contract,strategies}.rs` | `RT-01` (epoch-boundary refresh & post-compaction live-state block; leading `system` preservation already works). |
| **Causal trace, UUIDv7 & retention** | `mint_uuid_v7`, `is_uuid_v7`, `ToolDeclDigest`, `SystemCheckpointRecord`, `SystemDeltaRecord`, `CompactionCheckpointRecord`, `ContextEditRecord`, `UiTranscript`, `ModelContext`, `BranchResume`, `extract_branch`, `rewind_tape_turns`, `TapeRetentionConfig` (`7 * 86_400` s, `512 MiB`) | `plugins/tape/src/{context_deltas,branch_ops,retention}.rs` | `RT-04` (cross-agent `Join` refs, `constructed_from`, `ForkHint`, `driver` manifest, `redact` scrub). |
| **KB & offline consolidation** | `plan_dream_consolidation`, `METHOD_KNOWLEDGE_DREAM_CONSOLIDATE`, `DreamObservationKind`, `KB_INDEX_NODE_ID` (`kn-kb-index`), `KB_INDEX_MAX_BYTES = 2048`, `KB_BUDGET_DEFAULT_BYTES = 8 * 1024`, `KB_BUDGET_LEAD_BYTES = 16 * 1024`, `DEFAULT_PROVISIONAL_TTL_MS` (30 d), `OWNER_APPROVED_PROVENANCE_PREFIX`, `KB_CANDIDATE_TAG`, `KB_PAGE_TAGS`, `DREAM_DISMISSED_TAG_PREFIX`, `MIN_LESSON_EVIDENCE_SESSIONS = 2`, `KB_FENCE_OPEN`, `KB_FENCE_CLOSE`, `DECISIONS_DELTA_OPEN`, `HydrationProfile` | `plugins/knowledge/src/{dream,memory}.rs` | `A5` (`ac.rosetta`, child RO default, `8 KiB` split, `idle`/`event`/`overlap` triggers, `no_recurse`, `provenance_roots` dedup, cascade sweeper). |
| **Approvals, proofs & triggers** | `ApprovalPolicy`, `ApprovalRule::{First, Quorum, Majority, Everyone}`, `ApprovalVerdict`, `ApprovalVoteBody`, `ApprovalTallyOutcome`, `approval_vote_node_id`, `compute_effective_eligible`, `evaluate_approval_tally`, `verify_one_way_approval`, `EDGE_DERIVED_FROM`, `ForkSessionRequest`, `ProofReceipt` (re-exported as `VerifyProofReceipt` in `plugins/flywheel/src/lib.rs`), `ProofReceiptStore`, `MAX_PROOF_RECEIPT_MAX_AGE_SECS` (7 d), `CRON_TRIGGER_KIND`, `CRON_TRIGGER_ID_PREFIX` (`cron_trigger:`) | `plugins/store/src/policy/scope_rbac.rs`, `plugins/agents/src/{command_approval,coordinator}.rs`, `plugins/flywheel/src/{proof_receipt,lib}.rs`, `plugins/cron/src/trigger.rs` | `RT-03` (`MpaQuorum` `SingleUser` fail-closed + `OobUrl`; `JsonSchema` derives on `Approval*` if embedded in `TypedNode`), `RT-05` (`max_consecutive_failures` circuit breaker). |
| **Conformance & backends** | `run_conformance`, `run_conformance_with_clock`, `BackendCapabilities`, `MemoryBackend`, `SqliteBackend`, `PostgresBackend`, `plugins/store/verifiers/contract_matrix.toml` | `plugins/store/src/conformance.rs`, `plugins/postgres_store/` | Extend for `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12` in `A1`–`A2`. |

<!-- mdformat on -->

*Two subtle `[HEAD]` notes:* (1) `finalize_merged_ops`
(`plugins/store/src/hooks.rs` `[HEAD]`) stamps `owner = caller` on `PutNode`
(preserving `prev.owner` on updates) and stamps `CommitProvenance` /
`initiating_principal` only on `CommitOp::EmitEvent`, **not** on `Node`—hence
`GAP-08(a)`. (2) `plugins/swarm/policy_overlay_side_chat.json` `[HEAD]` already
uses the `audience:` tag prefix on `message` nodes, so Agentic Calculus uses
`ac_comp:` / `ac_*` prefixes exclusively to stay disjoint.

### 7.2 Namespace Budget, `ac.*` Records, Tables, and Leases

All identifiers fit `validate_id` (`1..=256` bytes, no `://`, no whitespace)
and `MAX_TAG_LEN = 128` `[HEAD]`, and are strictly disjoint from `wc.*`,
`swarm`, `tasks`, `views`, `diff`, and `flywheel`:

<!-- mdformat off -->

| Kind / Table / Lease | ID / PK Format | Max ID Bytes | Sort & `max_body_bytes` | Purpose |
|---|---|---|---|---|
| `ac.protocol` | `ac_proto:sha256:<64-hex>` | `80` | `Record` (`NormativePolicy`), `16_384` B | Immutable, un-interpreted `ProtocolSnapshot` (`PROTOCOL.md` + `Binding` digest; §4.2). |
| `ac.scope` | `ac_scope:<uuidv7>` | `45` | `Record` (`NormativePolicy`), `16_384` B | Immutable scope binding (`parent_scope_id`, `lineage_root_scope_id`, `coordinator`, `protocol_ref`, `agent_bindings`, `deletion_scope`, `initial_visibility`, `context_mode`, `model`, `regime`, `fork_hint`). |
| `ac.scope_state` | `ac_sstate:<uuidv7>` | `46` | `Cursor` (mutable, `forbid_delete`), `4_096` B | Mutable `(scope_id, protocol_ref, coordinator, deletion_scope, last_writer, phase, seal_state, visibility_state, winner_move_id, last_fencing_token, regime_transitions, updated_at_ms)`; `seal_state` (`"false" \| "true"`) and `visibility_state` (`"blinded" \| "open"`) are string enums for `monotonic_min_enum` `[HEAD]`. |
| `ac.move` | `ac_move:<uuidv7>` | `44` | `Record` (`AdvisoryMemory`), `16_384` B | Typed protocol move in an `open` scope (`derived_from <= 32`). |
| `ac.blind_slot` | `ac_blind_slot:<uuidv7>:<0..65535>` | `56` | `Record` (`NormativePolicy`), `2_048` B | Per-worker blinded slot (`owner = coordinator`, `assignee = worker`). |
| `ac.blind_move` | `ac_blind:<uuidv7>` | `45` | `Record` (`AdvisoryMemory`), **`15_360` B** | Blinded move (`owner = worker`, `assignee = coordinator`, `derived_from <= 31`; reserves `1_024` B headroom for `ac.reveal`). |
| `ac.reveal` | `ac_reveal:<uuidv7>` | `46` | `Record` (`AdvisoryMemory`), `16_384` B | Post-barrier public copy of `ac.blind_move` (`derived_from <= 32`). |
| `ac.completion` | `ac_done:<uuidv7>` | `44` | `Record` (`AttestedEvidence`), `16_384` B | Supervisor-stamped terminal handshake (`Succeeded \| Failed \| Cancelled \| BudgetExceeded \| TimedOut \| ProtocolEscalate`, optional `rosetta_draft`). |
| `ac.reclassify` | `ac_reclass:<uuidv7>` | `47` | `Record` (`AttestedEvidence`), `4_096` B | Audited `endorse`, `endorse_schema`, or `declassify` record (§2.3). |
| `ac.rosetta` | `ac_rosetta:<uuidv7>` | `47` | `Record` (`AdvisoryMemory`), **`12_288` B** | `6+1`-anchor KB index node (`8_192` B split target, §5.2). |
| `ac.forget` | `ac_forget:<uuidv7>` | `46` | `Record` (`AdvisoryMemory`), `1_024` B | Value-free agent deletion request (`topic`, `target_id`, `deletion_scope`). |
| `ac.elicit` | `ac_elicit:<uuidv7>` | `46` | `Record` (`NormativePolicy`), `8_192` B | Immutable elicitation request (`HitlConfirm`, `MpaQuorum`, `InputRequired`, `AuthRequired`, `OobUrl`); votes live on separate `approval_vote_node_id` `[HEAD]` nodes. |
| `ac_budgets` (`Table`) | `<scope_uuidv7>` | `36` | `Cursor` (`silent: true`) | Per-scope `(limit_d, spent_d, reserved_d)`, `overage_tokens`, `deadline_ms`, `max_depth`, `reclaimed`, `deletion_scope`, `updated_at_ms`. |
| `ac_members` (`Table`) | `<parent_uuidv7>:<child_uuidv7>` | `73` | `Cursor` (`silent: true`) | Nursery membership set (`status`, `completion_id`, `deletion_scope`, `updated_at_ms`). |
| `ac_bindings` (`Table`) | `<scope_uuidv7>:<sha256(key,param)>` | `101` | `Cursor` (`silent: true`) | Write-once BSPL `out`/`nil` bindings (`append_only` + `reject_overwrite`, `move_id`, `deletion_scope`). |
| `ac_rosetta_index` (`Table`) | `<rosetta_uuidv7>` | `36` | `Cursor` (`silent: true`) | Rebuildable index (`scope_keys`, `outcome`, `superseded_by`, `invalid_at_ms`, `quarantined`, `deletion_scope`, `row_scope`). |
| `ac_redaction_queue` (`Table`) | `<redaction_uuidv7>` | `36` | `Cursor` (`silent: true`) | Two-phase `redact` sweep state (`target_id`, `deletion_scope`, `status: sweeping\|quarantined\|purged\|unhidden`, `start_seq`, `updated_at_ms`). |
| `Lease` namespaces | `lease:ac_scope:<uuidv7>` (`51`), `lease:ac_redact:<64-hex>` (`80`), `lease:ac_dream:<64-hex>` (`79`) | `80` | `Cursor` (`LeaseGraphNode`) | Fenced TTL leases (`[5_000, 300_000]` ms `[HEAD]`). |
| Store index tags | `ac_scope:<uuidv7>` (`45`), `ac_proto:<64-hex>` (`73`), `ac_del:<64>` (`71`), `ac_comp:<48>` (`56`), `ac_state:<32>` (`41`), `ac_vis:blinded\|open` (`14`), `ac_sealed:false\|true` (`15`), `ac_class:*` (`26`), `ac_trust:*` (`27`), `ac_outcome:*` (`23`), `ac_regime:*` (`18`), `ac_gate:hitl\|mpa` (`12`), `ac_reclass_kind:*` (`30`), `ac_lineage:partial` (`18`), `ac_cross_scope_lineage` (`22`), `ac_tombstone` (`12`) | `73` | `<= 128` (`MAX_TAG_LEN`) | Lowercase indexed tags; disjoint from `swarm`'s `audience:`. |

<!-- mdformat on -->

*Edge kinds (9 total, all `require_src_exists`, `require_dst_exists`,
`require_src_new`, `require_dst_prior_or_earlier`, `forbid_delete` under
`GAP-01`/`GAP-02`):* `ac.parent` (occurrence → occurrence; forbids targeting
`ac.rosetta`/`ac.forget`/`wc.tag`), `ac.derived_from` (lineage & `redact`
cascade), `ac.in_scope` (move/reveal/completion/elicit → `ac.scope`),
`ac.in_blind_slot` (`ac.blind_move` → `ac.blind_slot`), `ac.uses_protocol`
(`ac.scope` → `ac.protocol`), `ac.reclassifies` (`ac.reclassify` → source;
`forbid_self_target_owner` + bidirectional `check_controller_conflict`),
`ac.supersedes` (`ac.rosetta` → `ac.rosetta`; `require_caller_owns_dst_or_role:
"admin"` — a consolidator supersedes its own nodes directly, and superseding
another agent's node requires `Admin`+), `ac.reveals` (`ac.reveal` → `ac.blind_move`), and
`ac.decides` (mutually exclusive BSPL `nil` decision edge, guarded via
`forbid_incoming_edge_kind` + `Precondition::NoIncomingEdge`).

### 7.3 Declarative `policy:*` Overlay and `Store` vs. Harness Enforcement Split

Following `plugins/swarm/policy_overlay_side_chat.json` and
`plugins/agents/policy_overlay_durable_turns.json` `[HEAD]`,
`policy_overlay_agentic_calculus.json` `[planned]` installs rules across all
eight `ALL_POLICY_NODE_IDS` documents. Note that `policy:protected_writes` sets
only `enforce_leases: true` and intentionally omits `ac_*` prefixes because
`validate_protected_writes_extras` (`plugins/store/src/policy/engine.rs`
`[HEAD]`) exempts only `STORE_PRINCIPAL` and `PolicyRole::Owner` (not `Admin`).

<!-- mdformat off -->

| Policy Document ID | Agentic Calculus Overlay Rules | Status |
|---|---|---|
| `policy:protected_writes` | `enforce_leases: true` (no `ac_*` prefix lockout of `Admin`). | `[HEAD]` |
| `policy:rbac` | `ac.blind_slot` / `ac_blind_slot:`: `sender_and_assignee_only: true, assignee_field: "worker"`. `ac.blind_move` / `ac_blind:`: `sender_and_assignee_only: true, assignee_field: "coordinator"`. `ac.rosetta`: `min_write_role: admin` combined as `OR` with `allowed_elevation: "kb_writer"` / `allowed_write_principals` (root, consolidator, and authorized writers; matches `work-calculus.md` `GAP-03(a)` `OR` semantics, blocking `Agent`- and `Member`-role delegated children; `write_party: { human: member, agent: agent }` is `AND`ed). `ac.completion`: `allowed_write_principals` (supervisor). `ac.reclassify` (`ac_reclass_kind:declassify`): `write_party: { human: admin, agent: null }`; (`ac_reclass_kind:endorse`): `write_party: { human: member, agent: null }`; (`ac_reclass_kind:endorse_schema`): `allowed_write_principals` (independent sanitizer, keeping `agent: null` intact on human `endorse`). `ac_budgets`: `immutable_cols: [limit_*, deletion_scope]`, `allowed_write_principals` (supervisor). `ac_bindings`: `append_only: true, reject_overwrite: true`. `ac_rosetta_index`: `row_scope_col: "row_scope"`. `ac_redaction_queue`: `write_min_role: admin`. | `[HEAD]` + `GAP-01`, `GAP-03`, `GAP-06`, `GAP-09` |
| `policy:graph_schema` | `DeclarativeNodeSchema` (`deny_unknown_fields: true`, `id_prefix`, `id_regex`, `json_schema`) for all 12 `ac.*` node kinds; `EdgeSchema` `from_kinds`/`to_kinds` for all 9 `ac.*` edge kinds. | `[HEAD]` |
| `policy:table_rules` | All 5 `ac_*` tables: `require_silent: true`, `allowed_columns`, `stamp_now_cols: ["updated_at_ms"]`, `reject_untrusted_provenance: true`. `ac_budgets`: `allowed_ops: [Put, Patch]`, `non_negative_cols: [limit_*, spent_*, reserved_*, overage_tokens, max_depth]`, `reject_stale_monotonic_cols: [spent_*, overage_tokens]`, `reject_increasing_cols: [deadline_ms, max_depth]`, `col_sum_lte_bounds: [([spent_d, reserved_d], limit_d)]`. `ac_members`: `allowed_ops: [Put, Patch]`. `ac_bindings`: `allowed_ops: [Put]`. | `[HEAD]` + `GAP-04`, `GAP-09` |
| `policy:tag_rules` | `TagNamespaceRule` restricting `ac_scope:`, `ac_proto:`, `ac_del:`, `ac_state:`, `ac_vis:`, `ac_sealed:`, `ac_class:`, `ac_trust:`, `ac_outcome:`, `ac_regime:`, `ac_gate:`, `ac_reclass_kind:`, `ac_lineage:` (`max_per_node: 1`, exact `syntax_regex`, `applies_to_kinds`), and `ac_comp:` (`max_per_node: 16`). | `[HEAD]` |
| `policy:node_rules` | All 11 immutable `ac.*` kinds: `create_only: true, forbid_delete: true, immutable_tags: true, forbid_proto_keys: true, stamp_observed_field: "observed"`, plus `max_body_bytes` per §7.2. `ac.move` & `ac.blind_move`: `GAP-08` IFC lattice join over `/derived_from`, and `RequireReferencedNodeRule` (`GAP-03`) matching `protocol_ref` and `deletion_scope` (and `coordinator` on `ac.blind_move`, plus `derived_from[*].deletion_scope == self.deletion_scope` unless tagged `ac_cross_scope_lineage`, via optional `unless_tag`) to `ac_scope`; `ac.move` also requires `ac_sstate.visibility_state == "open"` and `body_field_bindings` for `ac.derived_from` edges. `ac.reveal`: requires `ac_sstate.visibility_state == "open"`, `field_eq_self` matching `/observed/caller == ac_scope.coordinator` and `/scope_id`, `/deletion_scope`, `/payload`, `/original_author == /observed/caller` against `ac_blind`, `body_field_bindings` for same-commit `ac.reveals -> /blind_ref` and `ac.derived_from` edges, `GAP-08` IFC join over `/derived_from` and `/blind_ref` + `inherit_union_set_from_refs` (`derived_from ⊇ blind.derived_from`), and `forbid_incoming_edge_kind: "ac.reveals"` (`NoIncomingEdge`). `ac.scope_state`: `forbid_delete: true`, `require_lease_prefix: { lease_prefix: "lease:ac_scope:", strip_id_prefix: "ac_sstate:", token_field: "last_fencing_token" }`, `monotonic_min_enum: { "visibility_state": ["blinded", "open"], "seal_state": ["false", "true"] }` `[HEAD]` (both required string enums in `json_schema` so neither can regress or be cleared, paired with `GAP-03(b)` `body_field_bindings` to `ac_vis:`/`ac_sealed:`), `field_equals_caller: ["last_writer"]`, `field_eq_self` matching `scope_id`/`protocol_ref`/`coordinator`/`deletion_scope`/`last_writer` to `ac_scope` (`bypass_roles: [admin, owner]` restricted to `cancel` transitions; `select(1)` also writes `ac_bindings` key `(scope_id, "winner")` + `ac.decides` so `winner_move_id` is write-once). `ac.rosetta`: `GAP-08` lattice join over `/lineage/derived_from` (with `default_by_ref_tag` mapping `wc_tag_kind:proof_receipt` → `internal_tool` and `default_by_ref_kind` mapping `wc.entry` → `model_generated`; all other unlabeled refs fail closed to `untrusted_external`); `body_field_bindings` for `ac.derived_from` edges, `/outcome/status == "proven"` → `RequireReferencedNodeRule` on `/outcome/evidence_ref` (`AttestedEvidence`, unexpired, `forbid_incoming_edge_kind: "wc.supersedes_tag"`), and `/lineage/lineage_complete == false` → tag `ac_lineage:partial`; `json_schema` `anyOf` tying `sources_elided == 0 <-> lineage_complete == true` and `sources_elided >= 1 -> trust_class == "untrusted_external"`. `ac.reclassify`: `body_field_bindings` on `/kind` → `ac_reclass_kind:{endorse,endorse_schema,declassify}` + `ac.reclassifies` edge; `field_eq_self` binding `/from_label` to `source_id`'s label; `GAP-08` `when_tag` locks `to_label` via `inherit_{union,intersect}_set_from_refs` on `endorse`/`endorse_schema` and `inherit_max_enum_from_refs` on `declassify`; `json_schema` requires non-null `schema_ref` on `endorse_schema`. | `[HEAD]` + `GAP-01`, `GAP-03`, `GAP-04`, `GAP-08` |
| `policy:edge_rules` | All 9 `ac.*` edges: `require_src_exists`, `require_dst_exists`, `require_src_new`, `require_dst_prior_or_earlier`, `forbid_delete`. `ac.reclassifies`: `forbid_self_target_owner: true, check_controller_conflict: true` (unconditional). `ac.supersedes`: `require_caller_owns_dst_or_role: "admin"`. | `[HEAD]` + `GAP-01`, `GAP-02`, `GAP-03` |
| `policy:state_machine` | `ac.scope_state`: `single_value: true` with `allowed_values` on `ac_vis:` (`["blinded", "open"]`) and `ac_sealed:` (`["false", "true"]`); one-way monotonicity is enforced by `NodePolicyRule::monotonic_min_enum` `[HEAD]` above, and protocol-specific `phase` transitions are enforced by the lease-held `Protocol` implementation in real code. | `[HEAD]` |

<!-- mdformat on -->

**Explicit `Store` vs. harness/coordinator enforcement split** (keeping
`imp state` $O(1)$ and domain-free):

<!-- mdformat off -->

| Property | Enforced in `imp state` (raw `/api/v1/commit`) | Enforced by Harness / Supervisor / `Protocol` |
|---|---|---|
| Immutability, $O(1)$ acyclicity, `max_body_bytes`, `observed` stamp | **Yes** (`GAP-01`, `GAP-02`, `GAP-08`, `[HEAD]`) | Yes |
| `protocol_ref == scope.protocol_ref`, `policy:graph_schema`, one-way `visibility_state`/`seal_state`, coordinator-fenced `ac.scope_state` | **Yes** (`[HEAD]` `monotonic_min_enum`, `GAP-03`, `GAP-04`) | Yes (pre-flight) |
| Protocol-specific move-tool schema, `Binding.tools` stripping, and custom `phase` transitions | Optional `Owner`-approved `policy:graph_schema` overlay for `<ns>.*` | **Yes** (`trait Protocol` code + `ToolAuthorizer`; `Store` token kept outside agent shell) |
| IFC join over *declared* `derived_from` & `UntrustedData` provenance | **Yes** (`GAP-08`) | Yes |
| IFC join over *omitted* reads (session read-set `hwm`) | No (stateless `Store`; see `OD-AC-01`) | **Yes** (`RT-02`; holds `Store` token outside shell) |
| Single-row budget bounds (`spent + reserved <= limit`, `limit` immutable, `deadline_ms` non-increasing) | **Yes** (`GAP-04`, `GAP-09`, `[HEAD]`) | Yes |
| Two-row `split`/`reclaim` conservation & `reclaimed` flip | Supervisor-only via `allowed_write_principals` + `TableVersion` CAS (`OD-AC-03`) | **Yes** (supervisor atomic `commit.cas`) |
| `ac.protocol` snapshot digest `id == sha256(canonical)` & §4.7 protocol contracts | No (`Store` never interprets `ac.protocol`) | **Yes** (`imp/` before `ac.scope` pinning + package `tests/`) |
| BSPL `ac_bindings` uniqueness & `ac.decides` `nil` edge | **Yes** (`GAP-01` `reject_overwrite`, `GAP-03` `NoIncomingEdge`) | **Yes** (pairs `ac_bindings` `TablePut` with `ac.move`, and `(scope_id, "winner")` with `ac_sstate.winner_move_id`) |
| `redact` `Hide`/`Purge`, 1-hop (`<= 64`) sync hide & `cascade_ref_ptrs` scan | **Yes** (`GAP-11`, incl. unrevealed `ac.blind_move` on `StoreBackend`) | **Yes** (multi-hop BFS sweeper, `scope_keys` clear, `sweeping` guard, `Tape` scrub) |

<!-- mdformat on -->

### 7.4 Unified Domain-Free Option B `Store` Gaps (`GAP-01`–`GAP-06`, `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12`)

**Inherited from [`work-calculus.md`](./work-calculus.md) §3.4 (unchanged IDs, not
duplicated here):** `GAP-01` `[P0]` (write-once/no-delete +
`reject_overwrite`), `GAP-02` `[P0]` ($O(1)$ creation-order acyclicity),
`GAP-03` `[P0]` (`allowed_write_principals`, `field_equals_caller`,
`PolicyRole: JsonSchema`, `body_field_bindings`,
`require_caller_owns_dst_or_role`, `RequireReferencedNodeRule` bounded to
`<= 64` refs, `Precondition::NoIncomingEdge`, bidirectional
`check_controller_conflict`), `GAP-04` `[P1]` (`Precondition::LeaseHeld` +
`require_lease_prefix`, `silent_renew`, `require_silent` on `TableDelete`,
`reject_stale_monotonic_cols`), `GAP-05` `[P0]` (partitioned blob ACL/TTL,
pre-`304` `Exists`+expiry check, uniform opaque denial, `DELETE` + sweeper,
`> 16 MiB` signed-URL redirect), and `GAP-06` `[P2]` (`row_scope_col` on
`RbacTableRule` + `POST /api/v1/blobs/missing`).

*`[HEAD]` status update on `GAP-03(e)`:* `check_edge_controller_conflict_async`
(`plugins/store/src/policy/scope_rbac.rs` `[HEAD]`) already checks
`caller.controller == dst.owner`, human-caller `dst.controller == caller`, and
`proposed_by`/`proposed_controller` body fields; however, for two *agent*
callers sharing one controller, it checks `dst.owner`'s controller only when
`dst` carries tag `"approval"` or `"inbox"`. `GAP-03(e)` closes the remaining
delta by making the shared-controller check unconditional (tag-independent)
whenever `check_controller_conflict: true` (or via a generic
`check_shared_controller_all_kinds: bool`). Similarly, `GAP-03(b)`'s
`body_field_bindings` supports binding every element of a string-array pointer
(such as `/lineage/derived_from`) to a same-commit outgoing edge.

**Four new, strictly domain-free, default-off `Store` safety gaps (`GAP-08`,
`GAP-09`, `GAP-11`, `GAP-12`)** (zero `ac.*`/`wc.*` terms, zero `--dialect`,
zero new `Store` primitives). *ID stability note:* former IDs `GAP-07` and
`GAP-10` were removed alongside the JSON protocol DSL in favor of real-code
`trait Protocol { bind, on }` (§4.2) and `[HEAD]`
`NodePolicyRule::monotonic_min_enum`, and are intentionally retired without
reuse so `GAP-08`, `GAP-09`, `GAP-11`, and `GAP-12` keep stable identifiers
across companion specs and rollout slices:

<!-- mdformat off -->

| Gap ID | Priority | Target Crate(s) | Exact `[HEAD]` Limitation | Proposed Generic Enhancement `[planned]` |
|---|---|---|---|---|
| **`GAP-08`** | `[P0]` | `plugins/store` | `finalize_merged_ops` stamps `owner` on `PutNode` and provenance only on `EmitEvent` (not on `Node`). `PolicyProvenance` lacks `JsonSchema`. `NodePolicyRule` has `monotonic_min_enum` (same-node only), with no cross-node lattice-join rule over referenced inputs. | (a) Add `stamp_observed_field: Option<String>` (and `reject_client_observed: bool`) on `NodePolicyRule`, populated in normalization before `validate_node_rules` (zero `Node` column migration): `caller` and `record_time_ms` (`server_now_ms`) from `CommitNormalizeContext`, `provenance`/`initiating_principal` from verified `caller_auth` (never raw client `meta.provenance`; `None` → `UntrustedData`), `controller` via `resolve_principal_controller_async` (`StateFn`), and `is_human` via `is_human_principal`; derive `JsonSchema` on `PolicyProvenance`. (b) Add `inherit_max_enum_from_refs` (optional `default_by_ref_kind` / `default_by_ref_tag` for unlabeled sibling schemas; missing/unknown otherwise fails closed to highest rank), `inherit_union_set_from_refs` (with `max_len` fail-closed, or optional `elided_count_ptr` for non-security sets), and `inherit_intersect_set_from_refs` (`wildcard_token: Option<String>`, `allow_empty_intersection: bool` default `false`), each with optional `when_tag` and per-rule `bypass_via_ref_kind: { kind, required_any_tag }` (requiring caller read-visibility and substituting `to_label` **only** for the single ref matching `source_id`, joining all remaining refs; overlay binds `endorse`/`endorse_schema` to `max_enum` and `declassify` to `union`/`intersect`). Auto-records `Precondition::NodeVersion` on all refs; shares `MAX_SNAPSHOT_READS = 64`. |
| **`GAP-09`** | `[P1]` | `plugins/store` | `TablePolicyRule` has `non_negative_cols` and clamping `monotonic_max_cols`, and `RbacTableRule` has `immutable_cols`, but no non-increasing column rule, no column-pair/sum bound, and no `allowed_write_principals` on `RbacTableRule`. | Add `reject_increasing_cols: Vec<String>` (with `exempt_min_role: Option<PolicyRole>`, default `None`), `col_lte_bounds: Vec<(String, String)>`, and `col_sum_lte_bounds: Vec<(Vec<String>, String)>` (checked `i64` addition, rejecting overflow) on `TablePolicyRule`, evaluated against the **merged** post-patch row on `TablePatch` and auto-recording `Precondition::TableVersion`. Add `allowed_write_principals: Option<BTreeSet<String>>` on `RbacTableRule` (mirroring `GAP-03(a)`). |
| **`GAP-11`** | `[P1]` | `plugins/store`, `plugins/postgres_store`, `plugins/store_http` | `Node` has only `deleted: bool` (which resets `NodeVersion` to `0` and leaves prior inline `node.put` event payloads intact); no two-phase `Hide → Purge`, no reverse-edge quarantine, and no trace-ring eviction on purge. | Add generic `NodeVisibilityState::{Visible, Hidden, Purging, Purged}` and privileged `Admin`/`Owner`/`store` lifecycle transition (`Visible <-> Hidden -> Purging -> Purged`), configured with generic `cascade_edge_kinds: Vec<String>`, `cascade_ref_ptrs: Vec<{ kind, ref_array_ptr, cross_scope_tag? }>` (server-side `StoreBackend` scan for `sender_and_assignee_only` nodes in `deletion_scope` plus `cross_scope_tag`, tracking matched hidden nodes server-side by `redaction_id` and returning counts only—never bodies), `retain_tags: Vec<String>`, and `tombstone_tag: Option<String>`. `Hide` synchronously hides up to `64` 1-hop incoming dependents, rejects new `GAP-03`/`GAP-08` refs to non-`Visible` nodes, and emits value-free `node.redacted`. `Purge` (also purging all still-`Hidden` `cascade_ref_ptrs`-hidden nodes tracked under `redaction_id` server-side, since `Hide` returns counts only) sets `body = {}`, strips non-retained tags, increments `version` (`> 0`), scrubs inline `body`/`title`/`tags` from prior `node.put`/`node.tags_added`/`node.tags_removed` `events` rows (preserving `seq`), deletes owned partitioned blobs (`GAP-05`), and evicts matching `scope_node_id` from `/api/v1/traces` (unifying absent/invisible `scope_node_id` to `403`). Uniform opaque denial for unauthorized callers; typed `Redacted` stub for authorized callers. Propagate via `contract_matrix.toml`. |
| **`GAP-12`** | `[P1]` | `core`, `plugins/store`, `plugins/store_http` | `CommitError::Validation(String)` and `PreconditionFailed(String)` return flat strings with no machine-readable disposition or JSON Pointer; `store_http` maps `PermissionDenied(_)` to opaque `forbidden()` without an explicit `disposition` tag. | Define generic `RejectionDisposition::{Repairable, NeedsElicitation, TerminalDeny}` in `core/` (preserving `INV-AC-01`) and optional `CommitDiagnostic` (§4.6) alongside `CommitError` and `store_http` `ErrorCode` HTTP/RPC error responses. Strictly clear `rule_id`, `target_id`, `ref_id`, `json_pointer`, `expected`, `actual_summary`, and `allowed_next` on opaque `PermissionDenied` / `TerminalDeny` (zero existence oracle, zero bypass hints). |

<!-- mdformat on -->

### 7.5 Client-Side Runtime-Harness Upgrades (`RT-01`–`RT-05`, Outside `imp state`)

<!-- mdformat off -->

| ID | Target Plugin(s) | Enhancement `[planned]` |
|---|---|---|
| **`RT-01`** | `plugins/turn`, `plugins/compaction`, `plugins/models` | Add `TurnState::active_scope: Option<FrozenScopeSlot>` rendered as epoch-frozen `system[1]` (outside `PinnedNotes`, refreshed only at spawn/`EVENT_COMPACTION_DONE`/restart/scope switch), post-compaction deterministic live-state block, constant `tool_choice`, and `PromptCacheMode::{Default, ReadOnlyPrefix, Disable}`. |
| **`RT-02`** | `plugins/turn` | Add monotonic session read-set `hwm: IfcLabel` (using pure `IfcLabel`/`TrustClass` in `core::types`; joining `query`/`actuate` outputs and projected errors into outbound `commit`/`return_output`; setting `tainted = true` on `UntrustedExternal`), `impromptu_core::RejectionDisposition` on `ToolAuthorizer` denials (attaching `gate_kind`/`params_sha256` on `NeedsElicitation`; stripping bypass hints on `TerminalDeny`), sequential `Compensable`/`OneWay` ordering, failed-tool non-grounding, and in-attempt budget cancellation. |
| **`RT-03`** | `plugins/turn`, `plugins/agents` | Add `MpaQuorum` wrapper over `ApprovalPolicy`/`evaluate_approval_tally` (failing closed in `SingleUser`, enforcing `effective_eligible.len() >= k` and `approves >= k` even under `Majority`/`Everyone`, `k >= 2` distinct humans, and `params_sha256`), hierarchical `Elicit` bubble-up, and `OobUrl` isolation outside `ModelContext`. |
| **`RT-04`** | `plugins/tape` | Add cross-agent `Join` source refs, `constructed_from` on `CompactionCheckpointRecord`, `ForkHint` (`Unhinted \| Hinted \| NotApplicable`), per-conversation JSONL run manifest (`driver: conversation \| engine`), and local `Tape` scrub/evict on `node.redacted`. |
| **`RT-05`** | `plugins/cron` | Add `max_consecutive_failures` circuit breaker (default `3`, pausing trigger and emitting a durable alert event) and credential-renewal hook on `cron_trigger:` jobs. |

<!-- mdformat on -->

### 7.6 Rollback-Safe Implementation Slices (`A0`–`A6`)

All slices preserve a running live `imp ui` (default port `7700`) and its
backing `imp state` (alias `imp store`) with zero downtime and zero rewrites of existing `swarm`,
`tasks`, `views`, `diff`, or `flywheel` schemas.

<!-- mdformat off -->

| Slice | Scope & Touched Paths | Depends On | Live `:7700` Impact & Rollback | Verifiable Exit Gate |
|---|---|---|---|---|
| **`A0`** | Aligned with [`packages.md`](./packages.md) `W2`: place pure, zero-I/O `AgentId`, `RejectionDisposition`, `IfcLabel`, `TrustClass`, `RecordClass`, and `is_uuid_v7` (keeping clock/RNG `mint_uuid_v7` outside pure `core/`, in `imp/` / `packages/agent`) in `core/src/types.rs`; place `trait Protocol { bind, on }`, `Binding`, `Event`, `Action`, `ScopeBudget`, `EffectClass`, `VisibilityMode`, and `OperationalProfile` in `core/src/protocol/` (zero imports from `core::state` or `core::agent`); add `MarkdownProtocol` and `ProtocolSnapshot` digest/size helpers in `imp/` (zero `ac.*` constants in `core/`). | None (coordinates with `packages.md` `W2`) | **Zero** (not wired into live binary or `Store`). Rollback: revert slice. | Pure unit/property tests for `T-AC-03` (lattice), `T-AC-08` (budget math), `T-AC-11` (`Protocol` contracts & digest), `T-AC-12` (byte cap), `T-AC-18`, `T-AC-20`; clippy `-D warnings`. |
| **`A1`** | Generic `Store` provenance/IFC/diagnostic gaps `GAP-08` and `GAP-12` (reusing `impromptu_core::RejectionDisposition`) plus server-side SSE `topic=` exact/`<ns>.*` filtering and `since` alias on `GET /api/v1/events` (§4.5) in `plugins/store/` and `plugins/store_http/` (target `packages/store`; all default-off / additive). | `A0`, [`work-calculus.md`](./work-calculus.md) `M1` (`GAP-01`–`GAP-03`) | **Zero behavior change** for existing `policy:*` docs and `since_seq`/`WatchFilter` callers. Rollback: leave new fields unset / revert binary. | `run_conformance` green across `MemoryBackend`, `SqliteBackend`, `PostgresBackend`, `store_http`; `T-AC-01`, `T-AC-02`, `T-AC-03` (Store), `T-AC-10`, `T-AC-11` (Store); `doctor.sh --strict`. |
| **`A2`** | Generic `Store` budget & redaction gaps: `GAP-09`, `GAP-11` in `plugins/store/`, `plugins/postgres_store/`, `plugins/store_http/`, `contract_matrix.toml`, `run_conformance` (sequence `engine_rules.rs` edits with `A1`). | `work-calculus.md` `M1` (`GAP-01`, `GAP-04`) and `M2` (`GAP-05`) | **Zero behavior change** while unconfigured; `GAP-09` may land ahead of `M2` if split. Rollback: revert binary (do not run `Purge` during canary). | `run_conformance` + `run_conformance_with_clock` green; `T-AC-08` (Store budget), `T-AC-15` (Store `Hide`/`Unhide`/`Purge`); `doctor.sh --strict`. |
| **`A3`** | Client-side runtime upgrades `RT-01`–`RT-05` in `plugins/turn/`, `plugins/compaction/`, `plugins/models/`, `plugins/agents/`, `plugins/tape/`, `plugins/cron/` (file-disjoint from `A1`/`A2`). | `A0` | Backward-compatible (`active_scope: None` preserves single `system[0]` behavior). Rollback: revert slice. | `T-AC-04`, `T-AC-05`, `T-AC-06` (harness/MPA; `S2` sibling-agent `GAP-03(e)` verified in `A4` after `M1`), `T-AC-07`, `T-AC-09` green. |
| **`A4`** | `imp/` `Protocol` binder/inbox subscriber (`inbox:<ns>:<agent_id>`) + per-scope lease-held `protocol.on` coordinator loop + `packages/swarm` `SwarmProtocol` (sole default; Solo = Swarm of 1) + `policy_overlay_agentic_calculus.json` + structured `scope` nursery (`ac.protocol` snapshot, `ac.scope`, `ac.scope_state`, `ac_budgets`, `ac_members`, `ac_bindings`, `ac.move`, `ac.blind_slot`, `ac.blind_move`, `ac.reveal`, `ac.completion`, `ac.reclassify`, `ac.elicit`) + Pattern A/B `Binding.tools` wiring. Add `[calculus] mode = "off" \| "shadow" \| "active"` (default `"off"`). | `A0`, `A1`, `A2`, `A3` (`shadow` MAY start on `A0`, `A1`, `A3` before `A2`) | **Additive only:** register `ac.*` schemas before enabling `shadow`; `ac_*` tables use `silent: true`. Rollback: set `[calculus] mode = "off"`. | `T-AC-08`, `T-AC-10`, `T-AC-16`, `T-AC-17` green; 48 h shadow soak on `:7700` with `0` `Store` commit errors and `< 5%` p99 commit-latency regression. |
| **`A5`** | Rosetta Stone KB Index & lazy consolidation in `plugins/knowledge/` (`ac.rosetta`, `ac.forget`, `ac_rosetta_index`, `ac_redaction_queue`, child RO default, `8 KiB` split, triggers, `no_recurse` consolidator, cascade sweeper) + 5-regime Rung-0 `PROTOCOL.md` guidance + `packages/work-calculus` Layer 2 bridge (via `[requires]` and `Store`, zero sibling code imports). | `A4` (plus `work-calculus.md` `M3`–`M5` for file-backed `Factory`/`Race` cutover) | Dual-write `ac.rosetta` alongside existing `kb:*` nodes first; verify recall/ACL parity before flipping reads. Rollback: flip read flag back to legacy `kb:*`. | `T-AC-12`, `T-AC-13`, `T-AC-14`, `T-AC-15` (end-to-end), `T-AC-18`, `T-AC-19` green. |
| **`A6`** | Legacy subtraction & doc cleanup (after 7-day clean soak): retire ad-hoc prompt-only protocol injection, unstructured subagent spawns lacking `ac.scope`, and `A5` dual-write shims; fix stale `imp/src/{spawn,tool}.rs` refs in `specs/workflows.md` and the "9-phase" doc comment on `TurnPhase`. | `A5` | Deletes superseded paths only after `active` mode soak completes. Rollback: revert subtraction slice. | `./verifiers/doctor.sh --strict`, `./verifiers/compile.sh`, `./verifiers/test.sh`, `./verifiers/pre_push_audit.sh --skip-tests`, and `T-AC-20` green. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 8. Adversarial Behavioral Test Matrix, Open Decisions, and Public References

### 8.1 Testing Seams

-   **`S1` (Pure core):** Deterministic unit and property tests over
    `core::protocol`, `core::types` (`IfcLabel`/`TrustClass`), and `trait Protocol` implementations (`given events -> assert actions`; zero I/O, zero `Store`, zero LLM).
-   **`S2` (Raw `Store` & HTTP/SSE):** Adversarial raw `POST /api/v1/commit`,
    `/api/v1/read`, `/api/v1/events`, `/api/v1/traces`, and `/api/v1/ops/*`
    against `MemoryBackend`, `SqliteBackend`, `PostgresBackend`, and
    `store_http` with `policy_overlay_agentic_calculus.json` loaded (bypassing
    client helpers to prove server-side enforcement).
-   **`S3` (Harness & fake `Model`):** `plugins/turn` + `plugins/compaction` +
    `plugins/tape` + `plugins/cron` with a deterministic recording `Model`,
    fake clock, and crash/restart fault injection.
-   **`S4` (Multi-agent & Layer 2 integration):** Concurrent scopes,
    `plugins/knowledge` (target `packages/knowledge`) consolidator/sweeper, and
    `packages/work-calculus` `[planned]` against a live `imp state --http`
    (alias `imp store --http`) instance.

### 8.2 Adversarial Behavioral Test Matrix (`T-AC-01`–`T-AC-20`)

Every test maps symmetrically to `INV-AC-01`–`INV-AC-22` in §2.9 (all 22
invariants covered; all 20 tests mapped; zero orphans).

<!-- mdformat off -->

| Test ID | Adversarial Scenario | Seam | Invariants | Pass Oracle (Exact Behavioral Assertion) |
|---|---|---|---|---|
| `T-AC-01` | **Sort/class boundary, poisoned `Value`, immutability & deep DAG:** Upload untrusted bytes with valid SHA-256; attempt `PutNode` overwrite, `PatchNode`, `AddTags`, `RemoveTags`, `DeleteNode`, and `DeleteEdge` on all 11 immutable `ac.*` kinds (as agent and `Owner`); append `ac.parent` targeting `ac.rosetta`; build a `200`-deep `ac.parent` chain and a same-commit cycle. | `S2` | `INV-AC-02`, `INV-AC-03` | `Value` keeps `UntrustedExternal`; all mutations/deletes and tag-parent/cycle edges fail; `200`-deep chain succeeds in $O(1)$ reads/commit (past depth `64`). |
| `T-AC-02` | **CALM isolation & concurrent revocation TOCTOU:** Agent A reads `ac_sstate` (`phase = p1`) and an unrevoked `ProofReceipt`; concurrently B advances `phase -> p2` (or attaches `wc.supersedes_tag` between policy validation and `commit_with_meta`); A attempts `commit.cas`. | `S2` | `INV-AC-04` | Both stale-phase (*stale-generation*) and revoked-proof (*causal-cascade*) commits fail with `PreconditionFailed` (`NodeVersion` / `NoIncomingEdge`) and zero partial writes. |
| `T-AC-03` | **Provenance spoofing, IFC join, schema round-trip & `reclassify`:** Submit spoofed `observed.caller`/`record_time_ms`; round-trip `UntrustedExternal` + `comp:a` + `audience:["s1","s2"]` through `transform`, `infer`, a typed `Protocol` move, and `return_output` with `comp:b` + `audience:["s3"]`; omit a read tainted node from `derived_from` inside harness; try agent `declassify`, self-`endorse`, `endorse_schema` dropping `compartments`/widening `audience`, `declassify` lowering `trust_class`, multi-ref `[s1_endorsed, s2_untrusted]` with `s1`'s `reclassify_ref`, and `Admin` human `declassify`; test clean `infer` output rank. | `S1`, `S2`, `S3` | `INV-AC-05` | Spoofed `observed` rejected/overwritten; clean `infer` yields `ModelGenerated` (`tainted == false`); tainted round-trip preserves `UntrustedExternal` and `comp:{a,b}`; disjoint `audience` (`[]`) and `> cap` compartments fail closed; harness `hwm` tags omitted-edge write; agent `declassify`, self-`endorse`, axis-confused `ac.reclassify`, and multi-ref laundering fail (`TerminalDeny`); `Admin` `declassify` succeeds with `ac.reclassify`. |
| `T-AC-04` | **Pure `project` & trajectory export:** Project a DAG containing `display_only_title` (with injection text), `OobUrl` secret, `Message.signature`, `ToolCall.signature`, and a `ToolCall`/`ToolResult` pair across a cut; export a 3-child `Race` (`driver: engine`) and a `Revert`-with-hint retry. | `S1`, `S3` | `INV-AC-06`, `INV-AC-12` | Zero I/O in `transform`; `display_only_title` and `OobUrl` absent from `ModelContext`; signatures preserved byte-for-byte; `tool_pairing_is_valid == true`; 3 separate `Tape` streams (zero flattening); `Race` tagged `unhinted`, retry tagged `hinted`. |
| `T-AC-05` | **`infer` replay vs. `actuate` durability & ordering:** Fork `infer` 3-way and replay from journal; issue `OneWay` with `ToolReplaySafety::Safe` (reject); crash mid-`OneWay` after `reserve_op`; replay with changed payload; issue two `Compensable` calls where call 1 is slower than call 2; return a URL inside a failed (`is_error`) tool result. | `S2`, `S3` | `INV-AC-07` | Replayed `infer` makes `0` model calls; `OneWay`+`Safe` rejected; crashed `OneWay` records `Unknown`/`E_EXECUTION_UNKNOWN` with `0` auto-retries; changed payload returns `IdempotencyConflict`; `Compensable` calls execute strictly `1` then `2`; failed-tool URL is not grounded. |
| `T-AC-06` | **`HITL ≠ MPA`, controller conflict & tool stripping:** Present 1-party `HitlConfirm` to `MpaQuorum(k=2)`; run `MpaQuorum` in `SingleUser`; run `MpaQuorum(k=2)` under `Majority`/`Everyone` with `eligible_count = 1`; cast `agent:*` vote; mutate `params_sha256` after 2 votes; have `agent:a2` review/endorse `agent:a1` (both controlled by `human:alice`) on a node *without* `approval`/`inbox` tags; have a read-only reviewer attempt a write tool. | `S2`, `S3` | `INV-AC-08`, `INV-AC-13` | All 7 fail closed (`TerminalDeny`); `2` distinct `human:*` votes in `MultiUser` on exact `params_sha256` succeed; `OobUrl` secret never enters `ModelContext` or `ac.move`; write tool is absent from reviewer's `tools` and denied by `check_call`. |
| `T-AC-07` | **Durable `yield`, `emit` isolation & `cron_trigger` breaker:** Park an agent on `yield(Event ⊕ Timer)`, kill and restart process; force a `commit` containing `EmitEvent` to fail validation; send `500` `emit` calls to `/api/v1/traces`; fail a `cron_trigger` 3 consecutive times. | `S2`, `S3` | `INV-AC-09` | Restarted agent resumes once on `Event` or `Timer`; failed `commit` emits `0` events (no phantom wakeup); `500` `emit` calls produce `0` `Node`s and `0` `events.seq` delta; `cron_trigger` pauses on failure `3`. |
| `T-AC-08` | **Structured nursery, saga `cancel` & linear budget:** Race `spawn` against `seal` (WCP-15); cancel a 2-level tree after `Compensable` `T1`, `T2` and `OneWay` `T3`; test `split` with `i64::MAX` overflow, `TablePatch` raising `spent` above `limit` without sending `limit`, raising `deadline_ms`, `max_depth = 0` spawn, duplicate `reclaim`, and mid-stream token/deadline overrun. | `S1`, `S2`, `S4` | `INV-AC-10`, `INV-AC-11` | `yield(all)` waits for pre-`seal` child and rejects post-`seal` `spawn`; `cancel` leaves `0` orphans, runs `C2` then `C1`, keeps `T3` logged; all illegal budget writes/overflows/double-reclaims fail; mid-stream overrun cancels inside attempt and records `BudgetExceeded`. |
| `T-AC-09` | **4-slot KV-cache prefix & compaction survival:** Run 10 compactions while stuffing `> 64 KiB` into `PinnedNotes`; mutate `ac_sstate.phase` and revoke a tool permission + emit `EVENT_MCP_TOOLS_CHANGED` mid-epoch; submit a `16_385`-byte `ac.protocol` (`ProtocolSnapshot`). | `S3` | `INV-AC-06`, `INV-AC-14`, `INV-AC-15` | `system[1]` survives all 10 compactions verbatim (even as `PinnedNotes` emits `PINNED_OMITTED_SUFFIX`); `tools`, `tool_choice`, `system[0]`, and `system[1]` are byte-identical within each epoch; phase delta appears at `messages` tail; revoked tool fails immediately at `check_call`; `16_385` B protocol fails loud (not truncated). |
| `T-AC-10` | **Transactional-outbox pub/sub, `RejectionDisposition` & `Protocol v2`:** Non-`Owner` lead publishes an overlay-free `ac.protocol` snapshot; worker attempts `ac.move` pointing to `P_evil` (`!= ac_scope.protocol_ref`) and an invisible `ref_id`; subscribe `worker1`, `worker10`, and `worker2` to `GET /api/v1/events?topic=inbox:swarm:<id>&since=last_seq`, emit a direct move to `inbox:swarm:worker10`, restart `worker10` from `last_seq`, and attempt a `33`-recipient direct `inbox:` fan-out; have `worker2` subscribe directly to `topic=inbox:swarm:worker10` and a `Ring2` protocol `evil` return `Action::Emit { topic: "inbox:swarm:lead" }` and an unauthorized `channel:<id>`; trigger `Repairable`, `NeedsElicitation`, and `TerminalDeny`; revise `v1 -> v2` sharing `lineage_root_scope_id` with 1 unchanged and 1 altered committed call. | `S2`, `S3` | `INV-AC-15`, `INV-AC-16` | `0` `policy:node_rules` writes and `0` `CompiledPolicyBundle` invalidations; `P_evil` fails; invisible `ref_id` returns `OPAQUE_PERMISSION_DENIED`; `worker1` and `worker2` receive `0` bytes while `worker10` receives the event once with wake-ref-only payload (no `ac.blind_move` body; replays only missed events on restart); `worker2` on `topic=inbox:swarm:worker10` gets `0` events / `OPAQUE_PERMISSION_DENIED`; `evil`'s cross-namespace `inbox:` and unauthorized `channel:` emits are rejected; `> 32` direct fan-out is rejected/routed to `channel:<id>`; `TerminalDeny` has zero detail/bypass fields; `v2` replays unchanged call (`0` duplicate) and blocks altered call (`IdempotencyConflict`). |
| `T-AC-11` | **`trait Protocol` safety contracts, monotonic latches & BSPL:** Bind an in-memory `Protocol` (zero `Store`) and a multi-protocol agent (`[swarm, tasks]`); submit an `ac.protocol` snapshot with mismatched `id` digest, a gate with `checks_run == 0`, author == oracle/judge binding, and unsorted multi-lease keys; run cyclic repair exhausting `global_repairs = 2`; attempt `visibility_state` `open -> blinded`, `seal_state` `true -> false`, non-coordinator/stale-lease `ac_sstate` write, and concurrent BSPL `nil` `accept`/`reject`. | `S1`, `S2` | `INV-AC-11`, `INV-AC-13`, `INV-AC-17` | `bind()` mints distinct namespaced `AgentId`s with zero tool/topic collision; digest mismatch, vacuous gate, SoD violation, and unsorted lease acquisition fail closed; cyclic repair halts at `2` total repairs across all stages; latch regressions and unauthorized `ac_sstate` writes fail; at most one of `accept`/`reject` commits. |
| `T-AC-12` | **Rosetta `6+1`, gated `proven` & size cap:** Commit `ac.rosetta` with `state_id: None`; commit `outcome = proven` with missing, `AdvisoryMemory`, expired, or revoked `evidence_ref`; attempt to use `ac.rosetta` to satisfy a `wc.label` gate; submit `12_289` B node; grow a topic past `8_192` B. | `S1`, `S2`, `S4` | `INV-AC-02`, `INV-AC-18` | `state_id: None` succeeds; all 4 invalid `proven` writes and the `wc.label` gate attempt fail; `12_289` B rejected (`Repairable`); consolidator splits `> 8_192` B topic into `< 8 KiB` subtopics using incremental `deltas`. |
| `T-AC-13` | **Consolidation failure modes & `sources_elided`:** Consolidate an `UntrustedExternal` note, a `transient` note with `verbatim_quote`, and 5 echoes sharing 1 `provenance_root`; submit `sources_elided = 1` with `trust_class = internal_tool` or missing `ac_lineage:partial`; query after `expires_at_ms` and after `ac.supersedes`. | `S2`, `S4` | `INV-AC-05`, `INV-AC-18`, `INV-AC-19` | Output stays `AdvisoryMemory` + `UntrustedExternal`; `aspect = transient` and `verbatim_quote` retained; 5 echoes count as `1` root (`< MIN_LESSON_EVIDENCE_SESSIONS`); malformed `sources_elided = 1` rejected; expired/superseded nodes excluded from current-rank results. |
| `T-AC-14` | **Child KB read-only & lazy consolidator safety:** Delegated child attempts `ac.rosetta` write via tool and raw `/api/v1/commit` (then returns `rosetta_draft` in `ac.completion`); trigger consolidator via `idle_duration_ms` and `event_count` with `overlap_event_count`; test `NormativePolicy` write, recursive self-trigger, `comp:eval-1` + `private` mixing, and 7-day `Tape` vs. 30-day KB retention. | `S2`, `S4` | `INV-AC-12`, `INV-AC-19` | Child tool & raw write fail (`TerminalDeny`); `rosetta_draft` promoted only by root/consolidator; overlap events do not double-count; consolidator cannot write `NormativePolicy`, triggers `0` recursive passes, excludes `comp:eval-1`/`private` from shared pass, and flags/promotes raw archive past 7 d. |
| `T-AC-15` | **Two-phase cascading `redact` & zero zombie summaries:** Build a 4-hop `ac.derived_from` chain (`raw -> m1 -> r1 -> r2`) plus an `ac_lineage:partial` node and unrevealed same-scope & `ac_cross_scope_lineage` `ac.blind_move` nodes; test `Hide -> Unhide`, then `Hide` (read `r2` mid-sweep and post-sweep) → `Purge`; inspect `events` log, blobs, `/api/v1/traces`, `NodeVersion`, and unauthorized vs. authorized reads; check user-owned core `ac.rosetta` `expires_at_ms`. | `S2`, `S4` | `INV-AC-03`, `INV-AC-20` | `raw` and 1-hop `m1` are blocked immediately on raw `/api/v1/read`; `r2` and `ac_lineage:partial` are suppressed mid-sweep by the `plugins/knowledge` `sweeping` guard and blocked on raw `/api/v1/read` post-sweep; `Purge` scrubs `body`, tags, unrevealed `ac.blind_move`s (via `cascade_ref_ptrs`, zero body leak), `ac_rosetta_index.scope_keys`, prior inline `node.put`/`node.tags_added`/`node.tags_removed` payloads, blobs, and traces; `Node.version` increments (`expected: 0` still fails); unauthorized gets opaque denial, authorized gets value-free `Redacted`; `ac.forget`/`node.redacted` contain zero secret bytes; core memory has `expires_at_ms == None`. |
| `T-AC-16` | **`blinded_until(barrier)` isolation & reveal:** In a 2-worker blinded `Lab`, `worker_2` reads `worker_1`'s `ac_blind`, SSE `node.put`/`edge.put`, and `/api/v1/traces`; `worker_1` tries public `ac.move`, pre- and post-barrier `ac.reveal`, and `coordinator = worker_2`; `C` tries overwriting `ac_blind`, forging `ac.reveal.payload`/`original_author`, omitting `ac.reveals`/`ac.derived_from`, duplicate `ac.reveal`, dropping a `derived_from` entry, and revealing after a source is `Hidden`; then run valid reveal of a `15_360` B `ac_blind`. | `S2`, `S4` | `INV-AC-21` | Every unauthorized read, leak, pre-barrier/non-coordinator/duplicate/edgeless reveal, overwrite, forgery, and redacted-source reveal fails; valid `15_360` B reveal fits `<= 16_384` B, transitions `blinded -> open` irreversibly, and strips `original_author` in `project` when `anonymize_on_project == true`. |
| `T-AC-17` | **`Race` atomic `select(1)` & mid-flight pruning:** Spawn 4 `unhinted` blinded `Race` branches; prune branch 4 mid-flight; race two `select` commits for branches 1 and 2; let branch 3 finish late after winner commit. | `S4` | `INV-AC-04`, `INV-AC-22` | Exactly one winner commits in `ac_sstate.winner_move_id`; late branch 3 cannot overwrite winner; losers are cancelled cleanly and indexed as `rejected_alt`/`failed` `ac.rosetta` entries. |
| `T-AC-18` | **Regime defaults & hysteresis:** Launch unmarked task; feed 3 `InfraError`/`BaselineRed` failures, then 3 shared-premise failures; attempt immediate `Lab -> Factory` re-tighten with unchanged `protocol_ref` inside `cooldown_ms`; trigger 2 pairwise interactions (`Factory -> Solo`); hit `max_regime_transitions = 4`. | `S1`, `S4` | `INV-AC-22` | Default is `Solo`; `InfraError`/`BaselineRed` do not loosen; 3 shared-premise failures spawn a fresh `Clear` `Lab` scope; immediate re-tighten blocked by cooldown; coupled pair collapses to `Solo`; reaching `regime_transitions == 4` blocks a 5th transition and escalates to human. |
| `T-AC-19` | **Layer 2 `work-calculus.md` seam & live `:7700` coexistence:** Run a non-file `Lab` scope and a file-backed `Factory` scope alongside existing `swarm`/`tasks` traffic; inspect `wc.*` writes, `ac_*` table SSE events, tag collisions (incl. `audience:`), and combined referenced-node count per commit. | `S4` | `INV-AC-22` | Non-file `Lab` emits `0` `wc.*` writes; `Factory` satisfies `INV-WC-01`–`INV-WC-22`; `ac_*` tables emit `0` `StoreEvent`s; zero namespace/tag collisions; every commit reads `<= 64` referenced nodes. |
| `T-AC-20` | **Option B purity, kernel purity & OSS audit:** Inspect crate dependency graph, `core/`, `plugins/store/`, `plugins/store_http/`, `imp/`, and `specs/agentic-calculus.md`. | `S2` / CI | `INV-AC-01` | Zero `packages/*` imports in `core`, `impromptu_store`, `impromptu_store_http`, `impromptu_turn` (target depth-1 star: every package depends only on `core/`; `core::protocol`, `core::state`, and `core::agent` have zero cross-imports; `core/` has zero I/O or heavy deps post-`W5`); zero `ac.`/`ac_`/`wc.`/`wc_` literals and zero `--dialect` flags in `core/`, `packages/store`, and `packages/agent`; no `workflow/` crate or JSON protocol DSL in `imp/`; `doctor.sh --strict` and `pre_push_audit.sh` exit `0`. |

<!-- mdformat on -->

### 8.3 Open Decisions for Sign-Off (`OD-AC-01`–`OD-AC-05`)

<!-- mdformat off -->

| ID | Question | Recommended Default (Answer "yes" to accept) |
|---|---|---|
| `OD-AC-01` | Enforce omitted-edge IFC taint in v1 via the runtime harness's session `hwm: IfcLabel` (`RT-02`, keeping the `Store` bearer token outside the agent shell) plus `Store` `GAP-08` declared-edge joins and `ScopeAclEntry` isolation, rather than adding a stateful per-token read-taint ledger inside `imp state`? | **Yes.** Keeps `imp state` reads stateless and fast; revisit only if untrusted agent shells must hold unmediated raw `Store` write tokens. |
| `OD-AC-02` | Restrict package `state/<id>/*.schema.json` and `imp pkg codegen` schemas ([`packages.md`](./packages.md) §4.2) to the bounded `core/src/rpc/schema.rs` `[HEAD]` subset (`max_schema_bytes = 12_288`, `max_depth = 16`, `max_eval_steps = 4_096`, rejecting unsupported keywords), rather than adding a full JSON Schema Draft 2020-12 crate with regex `pattern`? | **Yes.** Zero new crate dependency and zero regex-DoS; add `minLength`/`maxLength` in a small follow-up if package schemas frequently need string-length bounds. |
| `OD-AC-03` | Enforce two-row linear budget `split`/`reclaim` conservation via an `allowed_write_principals`-gated supervisor using `Precondition::TableVersion` CAS + single-row `GAP-09` bounds (`col_sum_lte_bounds`, `reject_increasing_cols`) and `reclaimed`, rather than adding a generic multi-row conservation rule inside `imp state`? | **Yes.** Keeps `TablePolicyRule` strictly single-row and simple while blocking non-supervisor refills, overflows, and double-reclaims. |
| `OD-AC-04` | Keep user-owned core `ac.rosetta` nodes free of a forced default TTL (relying on explicit `redact`), keep `TraceRestricted` hard-capped at `14` days, and promote referenced non-restricted raw `Tape` transcripts (default `7` days at `[HEAD]`) to `TraceStandard` (`30` days) or `TracePinned` when an `ac.rosetta` entry graduates? | **Yes.** Prevents raw drill-down links from expiring 23 days before `DEFAULT_PROVISIONAL_TTL_MS` (30 d) while avoiding surprise deletion of user-owned memory. |
| `OD-AC-05` | Require strict tree-structured `scope` nesting (default root `max_depth = 2`), canonical ascending multi-lease sorting (§4.7), and a mandatory `Timer` + timeout escape on every `yield`, rather than permitting arbitrary cross-scope DAG `await` with a global static wait-for-graph analyzer? | **Yes.** Avoids deep-nesting latency growth and interleaved-session deadlock (Bettini et al. 2008) with minimal complexity; raise `max_depth` explicitly per scope only when justified. |

<!-- mdformat on -->

### 8.4 Public References

All external sources below are public primary sources verified on 2026-12-27
UTC (arXiv API, Crossref API, official specification endpoints, and canonical
bibliographic records). Impromptu-internal references point strictly to sibling
files under `specs/` and open-source crate paths in this repository.

#### arXiv Preprints (70)

- `arXiv:1901.01930` — Joseph M. Hellerstein, Peter Alvaro (2019), *Keeping CALM: When Distributed Consistency is Easy*: <https://arxiv.org/abs/1901.01930>
- `arXiv:1901.08441` — Amit K. Chopra, Samuel H. Christie, Munindar P. Singh (2019), *An Evaluation of Communication Protocol Languages for Engineering Multiagent Systems*: <https://arxiv.org/abs/1901.08441>
- `arXiv:2210.12605` — Shadaj Laddad et al. (2022), *Keep CALM and CRDT On*: <https://arxiv.org/abs/2210.12605>
- `arXiv:2303.11366` — Noah Shinn et al. (2023), *Reflexion: Language Agents with Verbal Reinforcement Learning*: <https://arxiv.org/abs/2303.11366>
- `arXiv:2304.03442` — Joon Sung Park et al. (2023), *Generative Agents: Interactive Simulacra of Human Behavior*: <https://arxiv.org/abs/2304.03442>
- `arXiv:2305.16291` — Guanzhi Wang et al. (2023), *Voyager: An Open-Ended Embodied Agent with Large Language Models*: <https://arxiv.org/abs/2305.16291>
- `arXiv:2307.09702` — Brandon T. Willard, Rémi Louf (2023), *Efficient Guided Generation for Large Language Models*: <https://arxiv.org/abs/2307.09702>
- `arXiv:2309.02427` — Theodore R. Sumers et al. (2023), *Cognitive Architectures for Language Agents*: <https://arxiv.org/abs/2309.02427>
- `arXiv:2310.03714` — Omar Khattab et al. (2023), *DSPy: Compiling Declarative Language Model Calls into Self-Improving Pipelines*: <https://arxiv.org/abs/2310.03714>
- `arXiv:2310.08560` — Charles Packer et al. (2023), *MemGPT: Towards LLMs as Operating Systems*: <https://arxiv.org/abs/2310.08560>
- `arXiv:2312.07104` — Lianmin Zheng et al. (2023), *SGLang: Efficient Execution of Structured Language Model Programs*: <https://arxiv.org/abs/2312.07104>
- `arXiv:2402.01030` — Xingyao Wang et al. (2024), *Executable Code Actions Elicit Better LLM Agents*: <https://arxiv.org/abs/2402.01030>
- `arXiv:2404.16130` — Darren Edge et al. (2024), *From Local to Global: A Graph RAG Approach to Query-Focused Summarization*: <https://arxiv.org/abs/2404.16130>
- `arXiv:2405.15793` — John Yang et al. (2024), *SWE-agent: Agent-Computer Interfaces Enable Automated Software Engineering*: <https://arxiv.org/abs/2405.15793>
- `arXiv:2406.04692` — Junlin Wang et al. (2024), *Mixture-of-Agents Enhances Large Language Model Capabilities*: <https://arxiv.org/abs/2406.04692>
- `arXiv:2407.01489` — Chunqiu Steven Xia et al. (2024), *Agentless: Demystifying LLM-based Software Engineering Agents*: <https://arxiv.org/abs/2407.01489>
- `arXiv:2407.21787` — Bradley Brown et al. (2024), *Large Language Monkeys: Scaling Inference Compute with Repeated Sampling*: <https://arxiv.org/abs/2407.21787>
- `arXiv:2408.02442` — Zhi Rui Tam et al. (2024), *Let Me Speak Freely? A Study on the Impact of Format Restrictions on Performance of Large Language Models*: <https://arxiv.org/abs/2408.02442>
- `arXiv:2408.03314` — Charlie Snell et al. (2024), *Scaling LLM Test-Time Compute Optimally can be More Effective than Scaling Model Parameters*: <https://arxiv.org/abs/2408.03314>
- `arXiv:2408.08435` — Shengran Hu, Cong Lu, Jeff Clune (2024), *Automated Design of Agentic Systems*: <https://arxiv.org/abs/2408.08435>
- `arXiv:2409.07429` — Zora Zhiruo Wang et al. (2024), *Agent Workflow Memory*: <https://arxiv.org/abs/2409.07429>
- `arXiv:2410.10762` — Jiayi Zhang et al. (2024), *Automating Agentic Workflow Generation*: <https://arxiv.org/abs/2410.10762>
- `arXiv:2411.15100` — Yixin Dong et al. (2024), *XGrammar: Flexible and Efficient Structured Generation Engine for Large Language Models*: <https://arxiv.org/abs/2411.15100>
- `arXiv:2501.13956` — Preston Rasmussen et al. (2025), *Zep: A Temporal Knowledge Graph Architecture for Agent Memory*: <https://arxiv.org/abs/2501.13956>
- `arXiv:2502.12110` — Wujiang Xu et al. (2025), *A-MEM: Agentic Memory for LLM Agents*: <https://arxiv.org/abs/2502.12110>
- `arXiv:2503.13657` — Mert Cemri et al. (2025), *Why Do Multi-Agent LLM Systems Fail?*: <https://arxiv.org/abs/2503.13657>
- `arXiv:2503.18813` — Edoardo Debenedetti et al. (2025), *Defeating Prompt Injections by Design*: <https://arxiv.org/abs/2503.18813>
- `arXiv:2504.13171` — Kevin Lin et al. (2025), *Sleep-time Compute (short title)*: <https://arxiv.org/abs/2504.13171>
- `arXiv:2504.19413` — Prateek Chhikara et al. (2025), *Mem0: Building Production-Ready AI Agents with Scalable Long-Term Memory*: <https://arxiv.org/abs/2504.19413>
- `arXiv:2505.06120` — Philippe Laban et al. (2025), *LLMs Get Lost In Multi-Turn Conversation*: <https://arxiv.org/abs/2505.06120>
- `arXiv:2505.23643` — Manuel Costa et al. (2025), *Securing AI Agents with Information-Flow Control*: <https://arxiv.org/abs/2505.23643>
- `arXiv:2508.17536` — Hyeong Kyu Choi, Xiaojin Zhu, Sharon Li (2025), *Debate or Vote: Which Yields Better Decisions in Multi-Agent Large Language Models?*: <https://arxiv.org/abs/2508.17536>
- `arXiv:2508.21433` — Tobias Lindenbauer et al. (2025), *The Complexity Trap: Simple Observation Masking Is as Efficient as LLM Summarization for Agent Context Management*: <https://arxiv.org/abs/2508.21433>
- `arXiv:2510.04618` — Qizheng Zhang et al. (2025), *Agentic Context Engineering: Evolving Contexts for Self-Improving Language Models*: <https://arxiv.org/abs/2510.04618>
- `arXiv:2510.11967` — Weiwei Sun et al. (2025), *Scaling Long-Horizon LLM Agent via Context-Folding*: <https://arxiv.org/abs/2510.11967>
- `arXiv:2510.14312` — Mason Nakamura et al. (2025), *Terrarium: Revisiting the Blackboard for Multi-Agent Safety, Privacy, and Security Studies*: <https://arxiv.org/abs/2510.14312>
- `arXiv:2511.07784` — Haolun Wu, Zhenkun Li, Lingyao Li (2025), *Can LLM Agents Really Debate? A Controlled Study of Multi-Agent Debate in Logical Reasoning*: <https://arxiv.org/abs/2511.07784>
- `arXiv:2512.08296` — Yubin Kim et al. (2025), *Towards a Science of Scaling Agent Systems*: <https://arxiv.org/abs/2512.08296>
- `arXiv:2512.24601` — Alex L. Zhang, Tim Kraska, Omar Khattab (2025), *Recursive Language Models*: <https://arxiv.org/abs/2512.24601>
- `arXiv:2601.12307` — Jiawei Xu et al. (2026), *Rethinking the Value of Multi-Agent Workflow: A Strong Single Agent Baseline*: <https://arxiv.org/abs/2601.12307>
- `arXiv:2601.13295` — Arpandeep Khatua et al. (2026), *CooperBench: Why Coding Agents Cannot be Your Teammates Yet*: <https://arxiv.org/abs/2601.13295>
- `arXiv:2601.19921` — Xiaochen Zhu et al. (2026), *Demystifying Multi-Agent Debate: The Role of Confidence and Diversity*: <https://arxiv.org/abs/2601.19921>
- `arXiv:2602.00428` — Naen Xu et al. (2026), *When Agents "Misremember" Collectively: Exploring the Mandela Effect in LLM-based Multi-Agent Systems*: <https://arxiv.org/abs/2602.00428>
- `arXiv:2602.09435` — Joseph M. Hellerstein (2026), *Complete CALM: A Unified Criterion for Coordination*: <https://arxiv.org/abs/2602.09435>
- `arXiv:2602.20064` — Zac Garby, Andrew D. Gordon, David Sands (2026), *The LLMbda Calculus: AI Agents, Conversations, and Information Flow*: <https://arxiv.org/abs/2602.20064>
- `arXiv:2603.24747` — Andreas Schlapbach (2026), *Formal Semantics for Agentic Tool Protocols: A Process Calculus Approach*: <https://arxiv.org/abs/2603.24747>
- `arXiv:2604.02460` — Dat Tran, Douwe Kiela (2026), *Single-Agent LLMs Outperform Multi-Agent Systems on Multi-Hop Reasoning Under Equal Thinking Token Budgets*: <https://arxiv.org/abs/2604.02460>
- `arXiv:2604.11767` — Qin Liu (2026), *$λ_A$: A Typed Lambda Calculus for LLM Agent Composition*: <https://arxiv.org/abs/2604.11767>
- `arXiv:2605.01704` — Kwan Soo Shin (2026), *The Reasoning Trap: An Information-Theoretic Bound on Closed-System Multi-Step LLM Reasoning*: <https://arxiv.org/abs/2605.01704>
- `arXiv:2605.10698` — Dahlia Shehata, Ming Li (2026), *The Bystander Effect in Multi-Agent Reasoning: Quantifying Cognitive Loafing in Collaborative Interactions*: <https://arxiv.org/abs/2605.10698>
- `arXiv:2606.17182` — Sajjad Khan (2026), *Verified Detection and Prevention of Concurrency Anomalies in Multi-Agent Large Language Model Systems*: <https://arxiv.org/abs/2606.17182>
- `arXiv:2606.24322` — Yedidel Louck (2026), *Securing LLM-Agent Long-Term Memory Against Poisoning: Non-Malleable, Origin-Bound Authority with Machine-Checked Guarantees*: <https://arxiv.org/abs/2606.24322>
- `arXiv:2607.04697` — George Xu, Arjun Subramanian, Nithilan Karthik (2026), *AI Agent Pull Requests on GitHub: Frequency, Structure, and Merge Conflict Rates*: <https://arxiv.org/abs/2607.04697>
- `arXiv:2607.14390` — Frank Guo (2026), *Why Git Is the Memory Solution for the Agentic Development Lifecycle*: <https://arxiv.org/abs/2607.14390>
- `arXiv:2607.21909` — Maxim Nikolaev (2026), *Claim Plane: Enforceable Change Intents and Dynamic Scope for Parallel Coding Agents*: <https://arxiv.org/abs/2607.21909>
- `arXiv:2607.24625` — Arseny Kravchenko et al. (2026), *APPA: Recoverable Information-Flow Control for Real-World LLM Agents*: <https://arxiv.org/abs/2607.24625>
- `arXiv:2607.27964` — Yang Li, Ping Hou, Nobuko Yoshida (2026), *Specification-Guided Synthesis of Deadlock-Free Communication Protocol Refinements with Large Language Models*: <https://arxiv.org/abs/2607.27964>
- `arXiv:2608.01679` — Qiuyang Zhan et al. (2026), *When Memory Becomes Authority: Benchmarking Authority Collapse at the Memory Consolidation Boundary*: <https://arxiv.org/abs/2608.01679>
- `arXiv:2608.23740` — Seonglae Cho, Donghyun Lee (2026), *AgentRoom: Concurrent Multi-Agent Coding in a CRDT-Backed Shared Workspace*: <https://arxiv.org/abs/2608.23740>
- `arXiv:2609.27871` — Varun Pratap Bhardwaj, Garima Singh, Arun Pratap Bhardwaj (2026), *Bounded Loops: Pre-Run Spend Bounds, Proved Termination, and Verified Completion for Agent Harnesses*: <https://arxiv.org/abs/2609.27871>
- `arXiv:2609.36457` — Sugam Panthi et al. (2026), *Memory Consolidation Flattens the Temporal Shape of User Facts*: <https://arxiv.org/abs/2609.36457>
- `arXiv:2610.04779` — Arjun Subramanian, George Xu, Nithilan Karthik (2026), *Asymmetric Repository Lineage Modeling and Verifier-Guided Coordination in Concurrent AI Coding Agents*: <https://arxiv.org/abs/2610.04779>
- `arXiv:2610.37461` — Milad Sikaroudi (2026), *Concordat: Typed Sessions for LLM Agents*: <https://arxiv.org/abs/2610.37461>
- `arXiv:2610.39109` — Bravish Ghosh (2026), *PCM: A Proof-Carrying Message Protocol for Verifiable Multi-Agent Communication*: <https://arxiv.org/abs/2610.39109>
- `arXiv:2611.00729` — Aravinda Kashyap Kabbinamakki Suresh, Peng Gao (2026), *AGENTCAP: Capability-Based Runtime Authorization for Secure LLM Agent Execution*: <https://arxiv.org/abs/2611.00729>
- `arXiv:2611.06967` — Chenyang Jiang, Benyang Pan, Puqu Wu (2026), *Call-Level Revision Contracts for LLM-Authored Workflows*: <https://arxiv.org/abs/2611.06967>
- `arXiv:2611.40368` — Hejian Sang (2026), *Everything Is a Commit: git-harness, a Git-Native Coding Agent Harness*: <https://arxiv.org/abs/2611.40368>
- `arXiv:2612.06884` — Shun Cao (2026), *Diagnosing Coordination Failures in Multi-Agent LLM Systems: Plan Visibility, Revision Timing, and Task-Specific Remedies*: <https://arxiv.org/abs/2612.06884>
- `arXiv:2612.14107` — Aichun Huang et al. (2026), *The Agent Runs in Ring 3: An Operating System Kernel for LLM Agents (AaOS)*: <https://arxiv.org/abs/2612.14107>
- `arXiv:2612.25827` — Nuowei Liu et al. (2026), *Recovering Tool Caches from Mutable Contexts via Projection Steering*: <https://arxiv.org/abs/2612.25827>

#### Peer-Reviewed DOIs (46)

- `10.1006/inco.1994.1093` — A.K. Wright, M. Felleisen (1994), *A Syntactic Approach to Type Soundness*: <https://api.crossref.org/works/10.1006/inco.1994.1093>
- `10.1006/inco.1999.2823` — Nadia Busi, Roberto Gorrieri, Gianluigi Zavattaro (2000), *On the Expressiveness of Linda Coordination Primitives*: <https://api.crossref.org/works/10.1006/inco.1999.2823>
- `10.1006/knac.1993.1008` — Thomas R. Gruber (1993), *A translation approach to portable ontology specifications*: <https://api.crossref.org/works/10.1006/knac.1993.1008>
- `10.1007/3-540-45931-6_24` — Gordon Plotkin, John Power (2002), *Notions of Computation Determine Monads*: <https://api.crossref.org/works/10.1007/3-540-45931-6_24>
- `10.1007/978-3-540-85361-9_33` — Lorenzo Bettini et al. (2008), *Global Progress in Dynamically Interleaved Multiparty Sessions*: <https://api.crossref.org/works/10.1007/978-3-540-85361-9_33>
- `10.1007/978-3-642-00590-9_7` — Gordon Plotkin, Matija Pretnar (2009), *Handlers of Algebraic Effects*: <https://api.crossref.org/works/10.1007/978-3-642-00590-9_7>
- `10.1007/978-3-642-38592-6_5` — Laura Bocchi et al. (2013), *Monitoring Networks through Multiparty Session Types*: <https://api.crossref.org/works/10.1007/978-3-642-38592-6_5>
- `10.1016/0167-6423(91)90036-w` — Matthias Felleisen (1991), *On the expressive power of programming languages*: <https://api.crossref.org/works/10.1016/0167-6423(91)90036-w>
- `10.1016/0890-5401(91)90052-4` — Eugenio Moggi (1991), *Notions of computation and monads*: <https://api.crossref.org/works/10.1016/0890-5401(91)90052-4>
- `10.1016/j.ic.2010.05.002` — Daniele Gorla (2010), *Towards a unified approach to encodability and separation results for process calculi*: <https://api.crossref.org/works/10.1016/j.ic.2010.05.002>
- `10.1016/j.is.2004.02.002` — W.M.P. van der Aalst, A.H.M. ter Hofstede (2005), *YAWL: yet another workflow language*: <https://api.crossref.org/works/10.1016/j.is.2004.02.002>
- `10.1016/j.tcs.2004.10.033` — Ronald Fagin et al. (2005), *Data exchange: semantics and query answering*: <https://api.crossref.org/works/10.1016/j.tcs.2004.10.033>
- `10.1017/s0960129503004043` — CATUSCIA PALAMIDESSI (2003), *Comparing the expressive power of the synchronous and asynchronous π-calculi*: <https://api.crossref.org/works/10.1017/s0960129503004043>
- `10.1023/a:1008716330212` — Frank M. Shipman, Catherine C. Marshall (1999), *Formality Considered Harmful: Experiences, Emerging Themes, and Directions on the Use of Formal Representations in Interactive Systems*: <https://api.crossref.org/works/10.1023/a:1008716330212>
- `10.1023/a:1022883727209` — W.M.P. van der Aalst et al. (2003), *Workflow Patterns*: <https://api.crossref.org/works/10.1023/a:1022883727209>
- `10.1037/0033-295x.102.3.419` — James L. McClelland, Bruce L. McNaughton, Randall C. O'Reilly (1995), *Why there are complementary learning systems in the hippocampus and neocortex: Insights from the successes and failures of connectionist models of learning and memory.*: <https://api.crossref.org/works/10.1037/0033-295x.102.3.419>
- `10.1109/2.735849` — M.P. Singh (1998), *Agent communication languages: rethinking the principles*: <https://api.crossref.org/works/10.1109/2.735849>
- `10.1145/1040305.1040323` — Roberto Bruni, Hernán Melgratti, Ugo Montanari (2005), *Theoretical foundations for compensations in flow composition languages*: <https://api.crossref.org/works/10.1145/1040305.1040323>
- `10.1145/1107499.1107502` — Michael Franklin, Alon Halevy, David Maier (2005), *From databases to dataspaces*: <https://api.crossref.org/works/10.1145/1107499.1107502>
- `10.1145/114005.102808` — Maurice Herlihy (1991), *Wait-free synchronization*: <https://api.crossref.org/works/10.1145/114005.102808>
- `10.1145/1232420.1232424` — J. Nathan Foster et al. (2007), *Combinators for bidirectional tree transformations*: <https://api.crossref.org/works/10.1145/1232420.1232424>
- `10.1145/1328438.1328472` — Kohei Honda, Nobuko Yoshida, Marco Carbone (2008), *Multiparty asynchronous session types*: <https://api.crossref.org/works/10.1145/1328438.1328472>
- `10.1145/1465482.1465560` — Gene M. Amdahl (1967), *Validity of the single processor approach to achieving large scale computing capabilities*: <https://api.crossref.org/works/10.1145/1465482.1465560>
- `10.1145/155183.155225` — Martín Abadi et al. (1993), *A calculus for access control in distributed systems*: <https://api.crossref.org/works/10.1145/155183.155225>
- `10.1145/174666.174668` — Thomas W. Malone, Kevin Crowston (1994), *The interdisciplinary study of coordination*: <https://api.crossref.org/works/10.1145/174666.174668>
- `10.1145/219717.219745` — Douglas B. Lenat (1995), *CYC*: <https://api.crossref.org/works/10.1145/219717.219745>
- `10.1145/2363.2433` — David Gelernter (1985), *Generative communication in Linda*: <https://api.crossref.org/works/10.1145/2363.2433>
- `10.1145/2429069.2429101` — Marco Carbone, Fabrizio Montesi (2013), *Deadlock-freedom-by-design*: <https://api.crossref.org/works/10.1145/2429069.2429101>
- `10.1145/2450142.2450151` — Tom J. Ameloot, Frank Neven, Jan Van Den Bussche (2013), *Relational transducers for declarative networking*: <https://api.crossref.org/works/10.1145/2450142.2450151>
- `10.1145/2628136.2628160` — Tomas Petricek, Dominic Orchard, Alan Mycroft (2014), *Coeffects*: <https://api.crossref.org/works/10.1145/2628136.2628160>
- `10.1145/268998.266669` — Andrew C. Myers, Barbara Liskov (1997), *A decentralized model for information flow control*: <https://api.crossref.org/works/10.1145/268998.266669>
- `10.1145/2827695` — Kohei Honda, Nobuko Yoshida, Marco Carbone (2016), *Multiparty Asynchronous Session Types*: <https://api.crossref.org/works/10.1145/2827695>
- `10.1145/3149.214121` — Michael J. Fischer, Nancy A. Lynch, Michael S. Paterson (1985), *Impossibility of distributed consensus with one faulty process*: <https://api.crossref.org/works/10.1145/3149.214121>
- `10.1145/318898.318921` — Richard Snodgrass, Ilsoo Ahn (1985), *A taxonomy of time databases*: <https://api.crossref.org/works/10.1145/318898.318921>
- `10.1145/319566.319567` — H. T. Kung, John T. Robinson (1981), *On optimistic methods for concurrency control*: <https://api.crossref.org/works/10.1145/319566.319567>
- `10.1145/3290343` — Alceste Scalas, Nobuko Yoshida (2019), *Less is more: multiparty session types revisited*: <https://api.crossref.org/works/10.1145/3290343>
- `10.1145/3341714` — Dominic Orchard, Vilem-Benjamin Liepelt, Harley Eades III (2019), *Quantitative program reasoning with graded modal types*: <https://api.crossref.org/works/10.1145/3341714>
- `10.1145/3428194` — Jonathan Immanuel Brachthäuser, Philipp Schuster, Klaus Ostermann (2020), *Effects as capabilities: effect handlers and lightweight effect polymorphism*: <https://api.crossref.org/works/10.1145/3428194>
- `10.1145/3485510` — Sebastian Burckhardt et al. (2021), *Durable functions: semantics for stateful serverless*: <https://api.crossref.org/works/10.1145/3485510>
- `10.1145/365230.365252` — Jack B. Dennis, Earl C. Van Horn (1966), *Programming semantics for multiprogrammed computations*: <https://api.crossref.org/works/10.1145/365230.365252>
- `10.1145/38713.38742` — Hector Garcia-Molina, Kenneth Salem (1987), *Sagas*: <https://api.crossref.org/works/10.1145/38713.38742>
- `10.1145/63334.63337` — Nicholas Carriero, David Gelernter (1989), *Linda in context*: <https://api.crossref.org/works/10.1145/63334.63337>
- `10.1145/74850.74870` — C. Gray, D. Cheriton (1989), *Leases: an efficient fault-tolerant mechanism for distributed file cache consistency*: <https://api.crossref.org/works/10.1145/74850.74870>
- `10.1177/030631289019003001` — Susan Leigh Star, James R. Griesemer (1989), *Institutional Ecology, 'Translations' and Boundary Objects: Amateurs and Professionals in Berkeley's Museum of Vertebrate Zoology, 1907-39*: <https://api.crossref.org/works/10.1177/030631289019003001>
- `10.2307/2274239` — Carlos E. Alchourrón, Peter Gärdenfors, David Makinson (1985), *On the logic of theory change: Partial meet contraction and revision functions*: <https://api.crossref.org/works/10.2307/2274239>
- `10.7551/mitpress/1086.001.0001` — Gul Agha (1986), *Actors*: <https://api.crossref.org/works/10.7551/mitpress/1086.001.0001>

#### Canonical Reports, Specifications, and RFCs (27)

- Alvaro, P., Conway, N., Hellerstein, J. M., & Marczak, W. R. (2011), *Consistency Analysis in Bloom: a CALM and Collected Approach*, CIDR 2011: <https://www.cidrdb.org/cidr2011/Papers/CIDR11_Paper35.pdf>
- Halevy, A., Rajaraman, A., & Ordille, J. (2006), *Data Integration: The Teenage Years*, VLDB 2006: <https://www.vldb.org/conf/2006/p9-halevy.pdf>
- Hewitt, C., Bishop, P., & Steiger, R. (1973), *A Universal Modular ACTOR Formalism for Artificial Intelligence*, IJCAI 1973: <https://ijcai.org/proceedings/1973/0031.pdf>
- Russell, N., ter Hofstede, A. H. M., van der Aalst, W. M. P., & Mulyar, N. (2006), *Workflow Control-Flow Patterns: A Revised View*, BPM Center Report BPM-06-22: <http://www.workflowpatterns.com/documentation/documents/BPM-06-22.pdf>
- Singh, M. P. (2011), *Information-Driven Interaction-Oriented Programming: BSPL, the Blindingly Simple Protocol Language*, AAMAS 2011: <https://www.csc2.ncsu.edu/faculty/mpsingh/papers/mas/AAMAS-11-IBIOP.pdf>
- Kahn, G. (1974), *The Semantics of a Simple Language for Parallel Programming*, IFIP Congress 1974 *(canonical record; no Crossref DOI; verified bibliographically via OpenAlex API, PDF not fetched)*.
- MCP Specification (2026-07-28): <https://modelcontextprotocol.io/specification/2026-07-28>
- A2A Protocol Specification (v1.0.0): <https://a2a-protocol.org/latest/specification/>
- Anthropic — Prompt Caching: <https://platform.claude.com/docs/en/build-with-claude/prompt-caching>
- Anthropic — Effective Context Engineering for AI Agents: <https://www.anthropic.com/research/effective-context-engineering-for-ai-agents>
- Anthropic — How We Built Our Multi-Agent Research System: <https://www.anthropic.com/research/multi-agent-research-system>
- Anthropic — Building Effective Agents: <https://www.anthropic.com/research/building-effective-agents>
- Anthropic — Advanced Tool Use: <https://www.anthropic.com/research/advanced-tool-use>
- Manus — Context Engineering for AI Agents: <https://manus.im/blog/Context-Engineering-for-AI-Agents-Lessons-from-Building-Manus>
- Cognition — Don't Build Multi-Agents: <https://cognition.com/blog/dont-build-multi-agents>
- Microsoft Research — LazyGraphRAG: <https://www.microsoft.com/en-us/research/blog/lazygraphrag-setting-a-new-standard-for-quality-and-cost/>
- Letta — Memory Blocks: <https://docs.letta.com/v1-sdk/memory/memory-blocks>
- BoundaryML — Schema-Aligned Parsing (SAP): <https://boundaryml.com/blog/schema-aligned-parsing>
- DSPy Documentation: <https://dspy.ai/current/>
- Biscuit Authorization: <https://www.biscuitsec.org/>
- Cedar Policy: <https://cedarpolicy.com/>
- Birgisson et al. (2014) — Macaroons (NDSS 2014): <https://www.ndss-symposium.org/ndss2014/ndss-2014-programme/macaroons-cookies-contextual-caveats-decentralized-authorization-cloud/>
- Kleppmann, M. (2016) — How to Do Distributed Locking: <https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html>
- JSON Schema Draft 2020-12 Core: <https://json-schema.org/draft/2020-12/json-schema-core>
- RFC 6901 (JSON Pointer): <https://www.rfc-editor.org/info/rfc6901/>
- RFC 9562 (UUIDv7): <https://www.rfc-editor.org/info/rfc9562/>
- W3C PROV Repository (mirror; w3.org/TR/prov-dm returned HTTP 403): <https://github.com/w3c/prov>

<!-- enableFinding(LINE_OVER_80) -->
<!-- enableFinding(SNIPPET_EM_DASH) -->
