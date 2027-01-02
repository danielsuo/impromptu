# `impromptu_feedback` (`packages/feedback/`)

Self-contained, open-source-pure Store-backed Feedback plugin (`inproc` +
`impromptu-feedback` NDJSON out-of-process binary) owning the UI feedback
submit/list/status domain. Task triage and promotion from feedback channels
(such as `imp::flywheel`) is owned solely by `packages/flywheel`.

## Architecture

-   **`src/domain.rs`**: Canonical feedback domain schema (`FeedbackStatus`:
    `open | triaged | resolved | archived`), `FeedbackAttachment` / `UiBlob` ID
    & filename sanitization, `decode_image_data_url`, `format_feedback_text`,
    `is_human_feedback`, `FeedbackCounts`, `FeedbackItem`, and `FeedbackEngine`
    CRUD (`submit`, `list`, `get`, `set_status`).
-   **`src/lib.rs`**: Agent-scope `Feedback` (`impl core::Plugin`),
    `PluginBuilder` wiring (`feedback_submit` and `feedback_list` tools,
    `feedback/{submit,list}` JSON-RPC methods, and `turn.start` surfacing), and
    stdio NDJSON server.

## Tools & Groups

-   `feedback` (`scope = "agent"`, `kind = "capability"`): exposes
    `feedback_submit` and `feedback_list`.
- `[[objects]]` (`feedback_items`): tag-backed omnibox object source
  (`tags = ["feedback"]`, `default_enabled = false`).
