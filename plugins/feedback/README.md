# `impromptu_feedback` (`plugins/feedback/`)

Self-contained, open-source-pure Store-backed Feedback plugin (`inproc` +
`impromptu-feedback` NDJSON OOP binary) owning the UI feedback domain and
hooking human-noticed `feedback` nodes into the task flywheel at `P0`
(`priority = 0`).

## Architecture

- **`src/domain.rs`**: Canonical feedback domain schema (`FeedbackStatus`:
  `open | triaged | resolved | archived`), `FeedbackAttachment` / `UiBlob`
  ID & filename sanitization, `decode_image_data_url`, `format_feedback_text`,
  `FeedbackCounts`, `FeedbackItem`, and `FeedbackEngine` CRUD (`submit`,
  `list`, `get`, `set_status`).
- **`src/flywheel.rs`**: Idempotent `P0` task promotion (`task-fb-<id>`,
  `priority = 0`, `source = "human_feedback"`, `promotes` / `addresses` edges,
  propagated attachments/context/scopes), `done`/`resolved` task -> `resolved`
  feedback back-sync, and Store-scope `FeedbackFlywheel` (`store.commit.after`
  emitting `StoreAfterCommit`).
- **`src/lib.rs`**: Agent-scope `Feedback` (`impl core::Plugin`),
  `PluginBuilder` wiring (`feedback_{submit,list,promote,resolve}` tools +
  `feedback/*` JSON-RPC methods + `turn.start` reconciliation), and stdio
  NDJSON server.

## Tools & Groups

- `feedback` (`scope = "agent"`, `kind = "capability"`): exposes
  `feedback_submit`, `feedback_list`, `feedback_promote`, and
  `feedback_resolve`.
- `feedback_flywheel` (`scope = "store"`, `kind = "policy"`): reacts to
  `store.commit.after` to promote open feedback to `P0` tasks and resolve
  feedback when linked tasks complete.
- `[[objects]]` (`feedback_items`): tag-backed omnibox object source
  (`tags = ["feedback"]`, `default_enabled = false`).
