# Impromptu OSS Skills

Open-source, tool-agnostic, repo-neutral agent skills and engineering principle
manuals loaded via `packages/skills/` (`SKILL.md` discovery) and `skills.json`.

-   `create-package/`: Authoring, `.d.ts` codegen, validation, packing, and
    installation guide for Impromptu six-slot packages (`package.toml`,
    `imp-bundle.toml`, `imp pkg`, `imp pkg install`), plus the validated `race`
    test-fixture package under `create-package/fixtures/race/`.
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
first-party `flywheel` plugin at `packages/flywheel/skills/flywheel/` (`SKILL.md`
plus `references/`). See also `clients/web/skills/` for the 1 bundled UI skill
(`construct-view`) registered by `impromptu_ui` (`clients/web/src/bundled_skills.rs`),
plus the disk-discovered `design-ui` UI and dashboard authoring skill (with
modular
`references/`).
