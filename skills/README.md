# Impromptu OSS Skills

Open-source, tool-agnostic agent skills and engineering principle manuals loaded
via `plugins/skills/` (`SKILL.md` discovery) and `skills.json`.

-   `developing-impromptu/`: Unified Impromptu harness & UI feature map, 6
    orthogonal harness primitives, protected directories (`core/`, `imp/`),
    `verify` / `verifiers/` pipeline, and the "Touch X -> Update Y" coupling
    matrix.
-   `developing-impromptu-ui/`: Compositional UI feature map, 3-folder
    `@imp/{theme,core,components}` ES2022 stack, strict layer DAG, state
    ownership, and UI structural invariants.
-   `explain/`: Literal, analogy-free top-down technical explanation skill.
-   `hacking-impromptu/`: Live workspace introspection (`imp inspect`),
    Command Palette (`Cmd+Shift+P`) hacking, declarative UI/workflow seams,
    `/widget_frame`, and external `plugin.toml` authoring guide.
-   `research/`: Primary-source background research skill.
-   `review/`: Adversarial code and architecture review skill grounded in the 24
    engineering principles (`review/references/principles.md`).
-   `specify/`: Design-tree interview-to-spec skill (`GLOSSARY.md`, `docs/adr/`,
    `SPEC.md`).
-   `verify/`: Deterministic verification orchestrator (`doctor`, `compile`,
    `test`, `mutants`, `live`, `final`, `stats`), dedicated project-verifier
    authoring guide, and scaffold `templates/`.
-   `wayfinder/`: Multi-session decision-map planning skill.
-   `references/principles/`: Full individual manuals for all 24 engineering
    principles cited by `review/` and `verify/`.

See also `ui/skills/` for the 6 bundled UI skills (`create-layout`,
`ui-widgets`, `ui-interactions`, `web-ui-design`, `ui-craft`, `ui-animations`)
registered by `impromptu_ui` (`ui/src/api_skills.rs`).
