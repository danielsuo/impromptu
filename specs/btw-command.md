---
title: Side-Question Slash Command (/btw)
status: draft
summary: Ephemeral or side-thread /btw aside command for omnibox and CLI.
updated: 2026-12-30
---

# Side-Question Slash Command (`/btw`)

`/btw <question>` forks an isolated, read-only side-question thread from the
omnibox without interrupting, steering, or polluting the active conversation,
parent thread, or main channel feed. It works both mid-turn and while the
target standing role is idle.

--------------------------------------------------------------------------------

## 1. Store & HTTP Contract (`packages/swarm`, `clients/web/src`)

-   **Atomic creation:** `POST /api/reply` accepts human-only, schema-hidden
    `side_question: true`, optional deterministic `branch_id`, and validated
    `attachments` (all included in the `client_op_id` / `Idempotency-Key`
    payload hash; rejected on agent `store_reply`). `reply_in_store` commits
    an isolated `branch` node `B` (`isolated: true`, `side_question: true`,
    `read_only: true`, `origin_channel`, `title`, zero new tag prefixes) and
    the prefix-stripped opening `message` `M` (`thread_id = B`,
    `M --replies_to--> node:<B>`, optional `view:<slug>`, `@mentions`,
    `attachments`, no `channel:*` tag) in one transaction.
-   **Parent link & cutoff:** From an open thread or task `T`, `B` links via
    `B --forked_from--> node:<T>` (recording `parent_kind`, `parent_label`,
    and `context_thread_id` for tasks) with an immutable `anchor_cutoff` so
    later posts on `T` never leak into `store_conversation(include_ancestors)`
    or `GET /api/threads/{id}/lineage`. From a channel root or non-Chat view
    without an open detail, `B` is a standalone isolated `branch`.
-   **Isolation & wakes:** `branch` is in `EXCLUDED_CHAT_POST_TAGS`, so `B`
    never appears as a root post in `main` or `#<channel>` feeds. Parent
    messages, reply counts, `waiting:*` tags, and subscribers stay untouched.
    `waiting_on` must be empty on `B`. `WakeRouter` strips `channel:*` scopes
    and routes unmentioned human turns/follow-ups in `B` solely to `B`'s
    `wake_targets` or `origin_channel` responder; `GET /api/feed` exposes
    `child_branches` on thread reads and `GET /api/threads/branches` supports
    `?side_question=true`.

## 2. Cache-Warm Fork & Read-Only Guard

-   **Forced prefix fork:** `RoleForkCoordinator` bypasses
    `ForkSkipReason::TrunkIdle` for side-question branches (and re-forks
    `FORK_FOLLOWUP_SOURCE`, never `FORK_RECOVERY_SOURCE`) when a verified
    checkpoint and fork slot exist, running in parallel while trunk is busy on
    parent `T` (`B != T`) with zero trunk transcript pollution and normal wake
    consumption. Forks receive `IMP_FORK_READ_ONLY=1` and `IMP_HEADLESS=1`.
-   **Fallback:** When no checkpoint, fork slot, or forkable runtime exists,
    the wake falls back to trunk on isolated `B`. Mid-turn fallback wakes are
    deferred as standalone next-turn events instead of `steer` previews.
-   **Byte-stable prefix:** `system_prompt` and `tool_specs` are never altered.
    The `[side-question-boundary]` reminder is appended strictly at the wake
    prompt tail (or `step.start` message tail on fallback turns), instructing
    the agent to answer only the side question and never resume parent work.
-   **Fail-closed tool guard:** On both forks and fallback turns, a
    `priority = i32::MIN` `tool.call` guard (plus `ToolAuthorizer` wrap,
    `step.done` interactive-confirmation pre-abort, and `store_reply` check)
    allows only `DoorClass::Read` tools (excluding `get_input`,
    `request_tool_access`, and `wait` with `commands`) plus `store_reply`
    targeting strictly `thread_id = B` with empty `waiting_on` and no `to`,
    `node_id`, `channel`, or alternate `store`.

## 3. Omnibox & Side-Thread UX

-   **Parsing & non-leak:** Registered via generic `SlashAliasSpec` flags
    (`compose`, `multiline`, `emptyHint`) in `/` autocomplete, available
    mid-turn. Bare or whitespace-only `/btw` keeps focus with
    `"Enter a question after /btw."` and posts nothing. Leading-space ` /btw`
    sends literally. Multiline questions, attachments (including deferred
    uploads), and offline queueing (`swarm.btw.send` with `dependsOn`) are
    supported. Any RPC or validation failure preserves the `/btw …` draft and
    never falls back to posting literal `/btw` into the parent or channel.
-   **Side pane & navigation:** Submitting opens `B` directly in the side
    thread pane titled `Side question` with `Started from …` provenance,
    follow-up replies, and hidden ephemeral fork handles. Closing or `Back`
    restores the parent thread, task, or prior view with its unsent draft and
    scroll intact. Parent threads show a compact reopenable `Side question`
    link (or popover for multiple) using `>= 44x44px` coarse hit targets.

