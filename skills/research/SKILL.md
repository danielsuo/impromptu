---
name: research
description: Investigate a question against high-trust primary sources and capture the findings as a Markdown file in the repo. Use when the user wants a topic researched, docs or API facts gathered, or reading legwork delegated to a background agent.
---

Spin up a **background agent** to do the research, so you keep working while it
reads. Start it with a fresh context window.

Its job:

1.  Investigate the question against **primary sources** (official docs, source
    code, specs, first-party APIs), not a secondary write-up of them. Follow
    every claim back to the source that owns it.
2.  Write the findings to a single Markdown file, citing each claim's source.
3.  Save it where the repo already keeps such notes; match the existing
    convention, and if there is none, put it somewhere sensible and say where.

## Pre-Synthesis Coverage Checklist (Multi-Artifact / Multi-File Audits)

Before drafting findings for any multi-file, multi-skill, or multi-changelist
audit, build an explicit inventory index and verify every target surface has
been read:

1.  **Cited changelists & commits:** Enumerate every referenced commit, PR, or
    `CL` and inspect each diff's defects, constraints, and follow-up
    prescriptions so none are dropped.
2.  **Sibling `SKILL.md` files:** List the target skills directory and read
    every adjacent sibling `SKILL.md` (plus `references/`) rather than sampling
    a subset.
3.  **Build, license & config surfaces:** Inspect adjacent `BUILD` / package
    manifests (`Cargo.toml`, `package.json`), `LICENSE` files, and companion
    config or instruction files (`instructions.md`, `agents.md`, `skills.json`).
4.  **Clause-to-source mapping:** Map every indexed artifact and prompt
    sub-question to its cited `file:line` source before writing the synthesis.

Before emitting the final response, run a quick completeness check:

-   **Every sub-question:** Verify each explicit and implicit part of the user's
    question is answered (no skipped clauses).
-   **Sibling schemas & variants:** When citing a struct, config, schema, or
    enum, inspect every sibling field/variant so nothing relevant is omitted.
-   **Exact primary names:** Quote exact symbol, theorem, lemma, or equation
    names verbatim from the primary source rather than paraphrasing.
