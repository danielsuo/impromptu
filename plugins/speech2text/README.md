# `plugins/speech2text/` (`impromptu_speech2text`)

Configurable Speech-to-Text plugin for Impromptu (`imp`), providing:

- **Typed hot-reloadable configuration** (`[plugins.speech2text]` or top-level
  `[speech2text]` fallback): `enabled`, `provider` (`auto`, `web_speech`,
  `gemini`, `openai`, `server`), `language`, `model`, `endpoint`, `api_key_env`,
  `api_key`, `continuous`, `interim_results`, and `max_duration_secs`.
- **Browser streaming dictation (`ui/dictation.ts`, `ui/index.ts`)**:
  - Primary Web Speech API streaming (`continuous`, `interimResults`) with an
    append-only active-span / suppressed-prefix splicer so mid-dictation user
    edits, backspaces, cursor moves, and message sends never clobber edits or
    resurrect deleted text.
  - Synchronous `stopOnSend()` on Send/Enter (`imp-action(submit)` /
    `imp-before-submit`), `Escape`, target switch, or disable so trailing
    `onresult`/`onend` events never leak into a cleared omnibox.
  - Non-focusing dictation across the omnibox and `observeDictationTargets`
    composers: never programmatically focuses text inputs (preventing unneeded
    mobile soft keyboards), blurs any pre-focused input on start while
    preserving active-field identity and caret/selection splice offset, keeps
    keyboard focus on `[data-part="mic"]`, and cancels on `Escape` even when
    the input is unfocused.
  - Pre-result fallback to `MediaRecorder` + `GET /api/transcribe/status` and
    `POST /api/transcribe` (`2 MiB` / `60s` default cap, `audio/*` allowlist).
- **Host-agnostic backend contract (`src/lib.rs`)**: Exposes `TranscribeBackend`
  so OSS hosts (`imp`) use `OssTranscribeBackend` and downstream embeds can
  register an alternative backend without placing provider-specific code in OSS.
