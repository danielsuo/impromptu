# Impromptu OSS Skills

Open-source, tool-agnostic, repo-neutral agent skills and engineering principle
manuals loaded via `plugins/skills/` (`SKILL.md` discovery) and `skills.json`.

-   `create-plugin/`: Idempotent plugin scaffolder (`scripts/scaffold.py`,
    `templates/`) and authoring guide for `asset`, `oop` (`core::rpc` v1 in
    POSIX shell or Rust), and `inproc` (`core::Plugin`) plugins with mandatory
    `tests/` and `verifiers/` (`<dir>/verifiers/verify.sh`), plus optional
    strict-TS widget and bundled skill stubs.
-   `explain/`: Literal, analogy-free top-down technical explanation skill.
-   `hacking-impromptu/`: Live workspace introspection (`imp inspect`), Command
    Palette (`Cmd+Shift+P`) hacking, declarative UI/workflow seams,
    `<imp-frame>` (`/api/frame`), and external `plugin.toml` authoring guide.
-   `research/`: Primary-source background research skill.
-   `review/`: Adversarial code and architecture review skill grounded in the 24
    engineering principles (`review/references/principles.md`).
-   `specify/`: Design-tree interview-to-spec skill (`GLOSSARY.md`,
    `specs/adr/`, `specs/<slug>.md`).
-   `verify/`: Deterministic verification orchestrator (`doctor`, `compile`,
    `test`, `mutants`, `live`, `final`, `stats`), dedicated project-verifier
    authoring guide, and scaffold `templates/`.
-   `wayfinder/`: Multi-session decision-map planning skill.
-   `references/principles/`: Full individual manuals for all 24 engineering
    principles cited by `review/` and `verify/`.

Repo-specific Impromptu development, UI architecture, and self-hosting flywheel
workflows are consolidated into the unified `flywheel` skill inside the
first-party `flywheel` plugin at `plugins/flywheel/skills/flywheel/` (`SKILL.md`
plus `references/`). See also `ui/skills/` for the 8 bundled UI skills
(`create-layout`, `ui-animations`, `ui-construct`, `ui-craft`,
`ui-interactions`, `ui-widgets`, `views`, `web-ui-design`) registered by
`impromptu_ui` (`ui/src/api_skills.rs`).
