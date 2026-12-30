---
title: User-Stack Live Prototyping & One-Click Send Patch
status: draft
summary: Live user-stack prototyping and pluggable one-click patch publishing.
updated: 2026-12-30
---

# User-Stack Live Prototyping & One-Click Send Patch (`[flywheel.publish]`)

Design draft for live customization inside a user-scoped `[[stack]]` layer and
one-click, receipt-backed upstream patch publishing through a pluggable
`[flywheel.publish]` contract. It builds on existing `core/src/stack.rs`,
`packages/flywheel/`, and `packages/workspace/` seams with zero `core/` changes.

All new commands, UI controls, `.proto.json` metadata, `PatchBundle` artifacts,
and `[flywheel.publish]` keys below are **proposed**; no runtime code or config
keys ship with this draft.

## 1. Goal & User Experience

Let anyone customize or build a feature live in their own `user` stack layer,
use it immediately in their running instance, and send it upstream in one click
— without manually untangling personal config, picking test targets, capturing
screenshots or video, or writing boilerplate review descriptions.

### End-to-End Flow

1.  **Prototype live:** The user (or their agent) forks an existing unit or
    starts a new one inside a user overlay slot (proposed `proto fork swarm/ui`
    or `proto new my-widget` under the flywheel command surface, or from
    Workbench's Stack view). Edits hot-load into the running user instance; a
    subtle pill shows active local overrides with a one-click toggle to compare
    against the shadowed stock layer.
2.  **Click "Send Patch":** Triggered from the prototype or override row in
    Workbench (downstream overlays may relabel the action, e.g., "Mail
    Changelist"), via `/patch` in the omnibox, or via `patch send <slug>`. The
    user confirms or edits a one-line summary and reviewers (prefilled from
    repository ownership files such as `CODEOWNERS` or configured defaults).
3.  **Run the clean-workspace pipeline:** Flywheel collects only the relevant
    files, scrubs secrets and personal config, applies the diff cleanly onto
    upstream `HEAD` in an ephemeral workspace, runs diff-scoped checks and
    tests, captures before/after screenshots (plus video when interactive or
    animated), and packages a content-addressed `PatchBundle`.
4.  **Publish & close the loop:** The configured adapter sends the patch (OSS:
    pull request or offline `git format-patch` bundle; downstream: upload and
    mail a changelist with structured verification receipts and visual links,
    always requiring normal pre-submit review). Once merged or submitted and
    present in the user's synced base revision, flywheel retires the local
    overlay so a stale shadow never masks future upstream updates.

## 2. Layer 1 — User-Stack Prototype Isolation

`core/src/stack.rs` already resolves ordered `[[stack]]` layers bottom-to-top
(`StackEntry` with `label`, `path`, `base_rev`, and `embedded`; labels validated
by `validate_stack_label` as lowercase ASCII slugs such as `base`/`oss` -> `org`
-> `user`) via `resolve_stack` into `ResolvedStack`. Each `ResolvedPluginUnit`
records `StackProvenance` (`winning_label`, `shadowed_labels`, `cmd_overridden`,
`base_rev`) and `InferredPluginKind::{Manifest, Skill, Theme, Layout}`, while
`merge_config_leaf_keys` merges layer configs leaf-by-leaf. Co-located assets
are discovered via `discover_colocated_panes` (`panes/`, `widgets/`),
`discover_colocated_themes` (`themes/`), and `discover_colocated_windows`
(`windows/`, `layouts/`), standalone `skills/` directories via
`packages/skills/`
(`load_skills_with_roots`), and TypeScript overlays via content-addressed
Node >= 22 `node:module.stripTypeScriptTypes` (`strip_typescript_str`,
`strip_typescript_cached`, `IMPROMPTU_NODE`).

To keep concurrent experiments separate from permanent personal preferences in
`~/.config/impromptu/config.toml`:

-   **Prototype slots:** `~/.config/impromptu/prototypes/<slug>/` (validated
    with `sanitize_slug` in `packages/flywheel/src/config.rs`) mirrors the
    canonical stack layout (`packages/<name>/`, `panes/`, `windows/`, `themes/`,
    `skills/`, plus optional `config.patch.toml`) alongside a `.proto.json`
    manifest:

    ```json
    {
      "slug": "channel-menu-polish",
      "target_layer": "oss",
      "base_rev": "abc1234",
      "forked_files": {
        "packages/swarm/ui/feed.ts": "sha256:..."
      },
      "capture_hints": {
        "paths": ["/?channel=main"],
        "video": false
      }
    }
    ```

-   **Flat `user/` escape hatch:** If a user edits
    `~/.config/impromptu/{plugins,panes,windows,themes,skills}/<unit>` directly
    without creating a slot, `patch collect --unit <unit>` still extracts a
    patch by diffing that unit against the shadowed lower layer recorded in
    `StackProvenance::shadowed_labels` and `base_rev`.

-   **Live deploy tiers by change kind:**

    -   *No-compile units (themes, `.layout.json` panes/windows, skills, UI
        modules/CSS, Node-stripped TS, and out-of-process plugins):* Sub-second
        overlay reload in the running instance via live asset overlays and
        in-place `config/reload` (`METHOD_CONFIG_RELOAD` in
        `core/src/plugin/mod.rs`, controller in `core/src/plugin/reload.rs`),
        with zero kernel rebuild.
    -   *In-process Rust plugin changes:* The prototype slot points at a
        `packages/workspace/`-managed checkout staged onto the user's local dev
        or daily-driver binary, leaving lower-layer pinned policies intact.

-   **Pinned-policy & mutation invariants:** Lower-layer `kind = "policy"`
    groups (`PinnedPolicyGroup`) survive whole-unit capability shadowing and
    remain guarded by `validate_pinned_policies_unmodified` and
    `enforce_stack_mutation_policy` (`PolicyMutationRequest`). Unprivileged
    agents cannot mutate `[[stack]]` (including mounting a new slot), disable or
    weaken pinned policy groups, or spawn unapproved upper-layer executable
    `cmd` plugins (`cmd_overridden` or newly authored `cmd`) without operator
    approval.

## 3. Layer 2 — Scoped Patch Collection & Scrub Gate (`patch collect`)

Collection runs **fail-closed** before testing or publishing:

1.  **Minimal closure extraction:**
    -   Diffs `<slug>` against `forked_files` (or the shadowed `target_layer`
        unit at `base_rev`) to produce `added | modified | deleted` paths
        validated with `validate_rel_path` and mapped back to
        target-layer-relative paths (e.g., `oss` -> repository root, `org` ->
        downstream vendor directory).
    -   Follows local relative imports, `plugin.toml` asset entries, co-located
        tests, and generated frontend outputs (`clients/web/dist/`,
        `packages/*/ui/dist/`,
        `clients/web/dist/asset_manifest.json`, `clients/web/dist/custom-elements.json`,
        `clients/web/dist/llms.txt`) so incomplete patches are not sent.
    -   If a prototype spans both `oss` and `org`, refuses a mixed patch and
        offers an automatic two-patch split (`oss` first, `org` stacked on top).
2.  **Exclusion & hygiene scrub:**
    -   Always strips `.proto.json`, personal `config.toml`, `*.local.*`, auth
        and environment files, `Store` databases, caches, and scratch artifacts.
        Includes `config.patch.toml` defaults only when the user explicitly opts
        them in.
    -   Scans the diff and bundle metadata (reusing `core::redact` in
        `core/src/redact.rs` plus `tools/verify/pre_push_audit.sh` rules) for
        secrets, tokens, and local workstation home-directory paths (e.g., POSIX
        or macOS user home prefixes). When `target_layer = "oss"`, also enforces
        full OSS purity: zero internal hostnames, monorepo paths, personal
        handles, or downstream changelist/issue references.
    -   Blocks edits to protected roots (`core/`, `imp/`), pinned
        `kind = "policy"` groups (`is_pinned_policy_group`), and unapproved
        `cmd_overridden` / new executable `cmd` plugins unless explicitly
        flagged for owner/operator review.
3.  **Clean 3-way rebase check:** Materializes an ephemeral clean checkout at
    current upstream `HEAD` via `workspace_create` (`WorkspaceCreateReq` in
    `packages/workspace/src/backend.rs`, or `prepare_workspace_cmd`) and applies
    the patch with a 3-way merge (`git apply --3way` or `jj`). Conflicts fail
    immediately before spending test time. Note that `workspace_diff` caps
    output at `DEFAULT_DIFF_MAX_BYTES` (256 KiB) for inspection; full
    `patch.diff` serialization must stream the untruncated diff rather than
    silently truncating it.

## 4. Layer 3 — Diff-Scoped Tests & Visual Receipt Capture (`patch verify`)

Verification always runs against the **clean ephemeral workspace** (never the
user's full personal stack) so hidden dependencies on local config or sibling
prototypes fail fast:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Touched surface | Deterministic checks run | Visual receipts |
|---|---|---|
| `clients/web/**`, `packages/*/ui/**`, `themes/`, `panes/`, `windows/` | `tools/verify/doctor.sh --strict`, frontend build/check, fast TS unit tests, targeted CDP tests (zero Rust compile) | Ephemeral server capture at `443x862` and `1440x900` (before/after PNGs) + `0` console/page/HTTP/network/overflow gate |
| Animation, gesture, overlay, transition, streaming UI (or `--video` / recorded flow) | Above + motion and reduced-motion checks | Above + short headless CDP `.mp4` screen capture and keyframe contact sheet |
| `packages/**/*.rs`, `Cargo.toml`, `plugin.toml`, or downstream build manifests | `tools/verify/doctor.sh --strict`, purity audit, touched-package `cargo test` (OSS) or diff-scoped downstream `verify_cmd` | Added automatically when the plugin also ships UI or widgets |
| `skills/**`, `specs/**`, and Markdown-only changes | `tools/verify/doctor.sh --strict`, `tools/verify/pre_push_audit.sh --fast`, Markdown/schema lint | Skipped (recorded explicitly in receipt) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Every receipt is bound to the exact tested `tree_sha256` and `patch.diff` digest
(and sealed inside the outer `bundle_sha256`), keeping skipped checks explicitly
visible (aligning with the planned structured `ProofReceipt` shape:
`checks_run`, `checks_skipped`, `exit_codes`, `door_class`, `touched_paths`,
`undo_ref`, and `tape_seq_range`).

**Capture privacy invariant:** Visual captures default to an ephemeral server
seeded with a clean fixture (or scrubbed snapshot) rather than the user's live
personal `Store`, so private chats, prompts, and tokens never leak into review
screenshots or videos. Users may supply a short declarative interaction script
(click, type, scroll steps) in `capture_hints`, or opt into "record live repro"
behind a mandatory visual preview gate before sending.

## 5. Layer 4 — Content-Addressed `PatchBundle` & `[flywheel.publish]`

Verification emits a self-contained, immutable `PatchBundle` recorded in `Store`
as a `patch` node with content-addressed blob references (`StoredBlob` /
`StoredBlobMeta` under `<state_dir>/blobs/<sha256>`, pointer node
`blob:<sha256>` tagged `blob_ref` in `packages/services/src/blobs.rs`, served at
`GET /api/blobs/{id}` by `clients/web/src/api_blobs.rs`) and mirrored to disk for CLI
adapters:

```text
PatchBundle (bundle_sha256)
├── manifest.json        # target_layer, base_rev, tree_sha256, units, files,
│                        # diffstat, title, summary
├── patch.diff           # untruncated unified diff against base_rev
├── scrub_report.json    # secrets=0, personal_config=0, oss_purity=pass,
│                        # pinned_policy=pass
├── test_receipt.json    # [{cmd, exit_code, duration_ms, passed, failed,
│                        #   skipped, log_url?}]
├── capture_report.json  # viewports, paths, console/page/http/network/overflow
│                        # counts (all 0)
└── media/               # before_*.png, after_*.png, flow.mp4,
                         # contact_sheet.png
```

Because `DEFAULT_MAX_BLOB_BYTES` in `packages/services/src/blobs.rs` is 2 MiB,
larger `.mp4` captures either stay referenced from the on-disk bundle directory
and `upload_artifacts_cmd` URLs or require an explicit per-media size cap and
streaming policy before persisting as `StoredBlob` entries.

### Pluggable `[flywheel.publish]` Configuration

`packages/flywheel/src/config.rs` stays 100% OSS-pure by adding a proposed
`PublishConfig` (`[flywheel.publish]`, `#[serde(default, deny_unknown_fields)]`)
to `FlywheelConfig`, leaf-merged across `[[stack]]` layers via
`FlywheelConfig::from_merged_layers` (`merge_config_leaf_keys`) and validated by
`FlywheelConfig::validate` (non-empty `argv[0]` and zero NUL bytes; callers must
never pass secrets in `argv`) alongside `WorkspaceFlywheelConfig`,
`VerifyConfig` (`fast_cmd`, `test_cmd`), `LandingConfig` (`upload_draft_cmd`,
`submit_cmd`, `verify_submitted_cmd`, `eval_extract_cmd`), `PromotionConfig`,
and `CleanupConfig`:

```toml
[flywheel.publish]
default_target_layer = "oss"
require_clean_scrub = true
require_visual_on_ui = true
require_preview_confirm = true  # false = auto-send once all gates are green
capture_viewports = ["443x862", "1440x900"]

# Optional argv hooks (omit to use defaults; non-empty argv[0] when set):
# prepare_workspace_cmd = ["..."]  # defaults to packages/workspace
# verify_cmd = ["..."]             # falls back to [flywheel.verify]
# capture_cmd = ["..."]            # headless CDP screenshot + video runner
# upload_artifacts_cmd = ["..."]   # optional receipt/media host
# send_cmd = ["..."]               # takes bundle dir -> {id, url, status}
# status_cmd = ["..."]             # polls remote state -> merged/submitted
```

Invoking `send_cmd` is an outbound `DoorClass::OneWay` boundary
(`packages/turn/src/turn/model.rs`): it sends a patch for review and never
silently auto-submits.

### Adapter Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Adapter | Workspace & diff | Verify & media | Publish & review contract |
|---|---|---|---|
| **OSS default (Git / GitHub)** | `GitWorktree` (`packages/workspace/src/git_worktree.rs`); creates a branch and applies `patch.diff` | `[flywheel.verify]` + `capture_cmd`; attaches or uploads receipt media | Opens a PR (e.g., `gh pr create`) with diffstat, verbatim test table, and before/after images or video; writes `{id, url, status}` to the `patch` node |
| **OSS offline / no remote** | `GitWorktree` or `TempDir` (`packages/workspace/src/tempdir.rs`) | Same local checks and ephemeral capture | Exports `patch-bundle.tar.gz` or `git format-patch` plus receipts for manual sharing or email |
| **Downstream changelist-mailing overlay** | Downstream `WorkspaceBackend` (`Workspace::with_backend`) or `prepare_workspace_cmd` synced to `HEAD`; maps `oss` vs. `org` paths into the downstream repository layout | Diff-scoped remote test runner (`verify_cmd`) + fast hygiene audit + ephemeral `capture_cmd` (PNGs + `.mp4`); `upload_artifacts_cmd` publishes media to review-ACL-safe storage (e.g., test-invocation artifact outputs or a shared artifact bucket) | Formats description with summary and structured verification block (commands, exit codes, test-run URL, `0`-error capture receipt, visual links), structurally rejects any review-bypass tag/flag, uploads a snapshot, triggers presubmit, mails the changelist to selected/owner reviewers (comment publishing configurable), and records `{id, url, status: "mailed"}` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Iteration & Post-Submit Cleanup

-   **Review feedback & rebase:** Updating a prototype slot after review re-runs
    `patch collect` and `patch verify` (syncing via `workspace_sync` and
    surfacing conflicts cleanly) and passes the prior change `id` to `send_cmd`
    so the adapter updates the existing PR or changelist snapshot.
-   **Overlay retirement:** `status_cmd` polls open published changes. Once a
    change is merged or submitted and included in the user's synced base stack
    revision, flywheel marks the prototype `landed`, archives or removes
    `prototypes/<slug>/`, cleans ephemeral checkouts via `workspace_gc` and
    `WorkspaceCleaner` (`packages/flywheel/src/cleanup.rs`, honoring
    `CleanupConfig::preserve_dirty`), and posts a one-line receipt in
    `FLYWHEEL_CHANNEL` (`imp::flywheel`, `packages/flywheel/src/channel.rs`). If
    the user kept editing after sending, dirty local deltas are preserved rather
    than deleted.

## 6. Open Design Choices

1.  **Confirmation point:** Should clicking **Send Patch** (a) run collect,
    verify, and capture first, then show a one-click preview sheet with the
    exact diff and thumbnails before calling `send_cmd`, or (b) upload a draft
    immediately and auto-send once every gate is green (pausing only on warnings
    or live-`Store` captures)? *Recommended default:* (a), with an opt-in
    "Auto-send when green" toggle on the confirmation sheet for repeat users.
2.  **Interactive capture scripts:** Auto-capturing modified routes covers
    static UI. For menus, gestures, or transitions, should Workbench add a
    lightweight "Record demo" control (reusing `packages/feedback/`'s capture
    and
    `/api/blobs/{id}` patterns) that saves replayable DOM action steps or a
    user-approved clip into the prototype slot?
3.  **Media hosting & size caps:** For downstream changelist-mailing adapters,
    prefer attaching PNGs and `.mp4` clips as CI/test-invocation artifact
    outputs (zero new infrastructure, automatic retention, inline browser
    viewing) or a dedicated ACL-scoped artifact store with short links? Also set
    duration and byte caps relative to `DEFAULT_MAX_BLOB_BYTES` (2 MiB).
4.  **Native Rust edits in v1 vs. v2:** Scope v1 to no-compile user-stack units
    (UI, panes/windows, themes, skills, Node-stripped TS, and out-of-process
    plugins), then add v2 worktree-backed in-process Rust plugin patches?
5.  **Receipt trust & `LandingGate`:** Should user-generated `PatchBundle`
    receipts remain advisory until re-verified in a clean CI/sandbox environment
    before `LandingGate` (`packages/flywheel/src/landing_gate.rs`) accepts
    `dev_verified`?
6.  **Hook & CLI surface:** Keep `[flywheel.publish]` hooks as `argv` command
    slots (matching `[flywheel.landing]`) or expose a typed plugin/RPC contract
    on `Flywheel` (`packages/flywheel/src/lib.rs`)? Similarly, route CLI actions
    through `plugin.toml` `[[commands]]` / `impromptu-flywheel` RPCs so
    protected `imp/` needs no new subcommand wiring, and define the operator
    approval UX for activating a prototype slot in `[[stack]]`.

## 7. Non-Goals

-   Modifying `core/` or adding vendor-specific VCS, CI, or code-review logic to
    `packages/flywheel/` or `packages/workspace/`.
-   Silent auto-submit or bypassing pre-submit review, `PinnedPolicyGroup`
    enforcement, or protected-root (`core/`, `imp/`) checks.
-   Replacing full multi-task agent workflows or `LandingGate` promotion.
