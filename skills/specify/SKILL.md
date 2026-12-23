---
name: specify
description: >-
  Interactive interview-to-spec skill combining a relentless round-by-round
  design-tree interview (maintaining GLOSSARY.md and specs/adr/ ADRs) with
  seam identification and structured specs/<slug>.md synthesis. Use when
  the user says "specify", "/specify", "grill", "grill me", "/grill",
  "interview to spec", "to-spec", "write a spec", or "turn this into a spec".
tags:
  - grill
  - to-spec
---

# Specify (Interview to Spec)

Turn an idea, plan, or design into a crisp, production-ready specification
(`specs/<slug>.md`, or `SPEC.md` when a repository has no `specs/` directory) by
running a relentless design-tree interview first, capturing domain language
(`GLOSSARY.md`) and lightweight ADRs (`specs/adr/`), identifying testing seams,
and synthesizing the settled spec.

If the design interview has already converged in the current conversation—or the
user explicitly asks to skip interviewing (`"to-spec"`,
`"write a spec from this"`)—go straight to **Phase 2: Seam Identification & Spec
Synthesis**.

--------------------------------------------------------------------------------

## Phase 1: Design-Tree Interview

Model the problem space as a **design tree**: every foundational decision
branches into downstream technical decisions. Work the tree in **rounds**.

### Round-by-Round Protocol

1.  **Compute the frontier**: Collect every open decision whose prerequisites
    are already settled—questions you can ask *now* without guessing prior
    answers. Ask the whole frontier in one round, numbered with recommended
    answers, then wait for the user's reply:

```markdown
❓ **Q1** - **<question title>**: <question body, explaining the trade-off and choices>

➡️ <your recommended answer>

---

❓ **Q2** - **<question title>**: <question body, explaining the trade-off and choices>

➡️ <your recommended answer>
```

2.  **Phrasing rule**: Word each question so that answering `"yes"` or `"agree"`
    accepts your recommended answer.
3.  **Look up facts yourself**: Finding environmental facts (codebase, schemas,
    configs, APIs) is your job, never the user's. Inspect files or dispatch a
    read-only subagent rather than asking the user.
4.  **Converge**: Recompute the frontier after each reply until the frontier is
    empty, nothing is silently assumed, and the user confirms shared
    understanding.

### Active Domain Modeling & `GLOSSARY.md`

Challenge ambiguous or overloaded terms immediately against `GLOSSARY.md` and
the implementation, stress-test with edge-case scenarios, and update
`GLOSSARY.md` inline as terms settle (use `src/<context>/GLOSSARY.md` when
`GLOSSARY-MAP.md` exists; otherwise root `GLOSSARY.md`):

```markdown
# {Context Name}

{One or two sentences describing what this context is and why it exists.}

## Language

**Order**:
A customer's confirmed request to purchase goods or services.
_Avoid_: Purchase, transaction
```

### Lightweight ADRs (`specs/adr/0001-<slug>.md`)

Create `specs/adr/` lazily only when **all three** gates hold:

1.  **Hard to reverse** (database choice, protocol contract, storage layout).
2.  **Surprising without context** (future readers would ask *"why was it built
    this way?"*).
3.  **Result of a real trade-off** among viable alternatives.

```markdown
# {Short Title of Decision}

{1-3 sentences: context, decision, and why.}

## Considered Options (Optional)
- Option A: {Summary and why rejected}
- Option B: {Summary and why chosen}

## Consequences (Optional)
- {Non-obvious downstream implications}
```

Number sequentially (`0001-slug.md`, `0002-slug.md`, ...) from the highest
existing file.

--------------------------------------------------------------------------------

## Phase 2: Seam Identification & Spec Synthesis

Once decisions are settled (do NOT re-interview):

1.  **Explore the codebase**: Ground implementation details in current modules,
    existing ADRs, and `GLOSSARY.md` vocabulary.
2.  **Identify testing seams**:
    -   Prefer existing seams over new ones.
    -   Use the highest seam possible and the fewest seams across the codebase
        (ideally one).
    -   Confirm with the user that these seams match expectations.
3.  **Write `specs/<slug>.md`** (kebab-case; add or update the matching row
    under its lifecycle section in `specs/README.md` when present, or fall back
    to `SPEC.md` only when the repository has no `specs/` directory):

```markdown
---
title: <Feature / Component Name>
status: draft
summary: One-line description of scope and outcome.
updated: YYYY-MM-DD
---

# Specification: <Feature / Component Name>

## Problem Statement
The problem that the user or system is facing, from the user's perspective.

## Solution
The high-level technical solution to the problem, from the user's perspective.

## User Stories
1. As an <actor>, I want a <feature>, so that <benefit>

## Implementation Decisions
- Modules to build, extend, or modify
- Module interfaces, schemas, data structures, and API/protocol contracts
- Technical clarifications, architectural tradeoffs, and behavioral interactions

Note: Do NOT include volatile code snippets or line numbers unless an invariant data structure, reducer, or state machine encodes a decision more precisely than prose.

## Testing Decisions
- External behavioral assertions (never assert on private implementation details)
- Target seams, test boundaries, prior art patterns, and verification commands/stages

## Out of Scope
Explicit non-goals excluded from this milestone.

## Further Notes
Operational, rollout, or follow-up considerations.
```
