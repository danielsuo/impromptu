# `packages/speech2text/` (`impromptu_speech2text`)

Configurable Speech-to-Text plugin for Impromptu (`imp`), providing:

- **Typed hot-reloadable configuration** (`[plugins.speech2text]` or top-level
  `[speech2text]` fallback): `enabled`, `provider` (`auto`, `web_speech`,
  `gemini`, `openai`, `server`), `language`, `model`, `endpoint`, `api_key_env`,
  `api_key`, `continuous`, `interim_results`, and `max_duration_secs`.
- **Browser streaming dictation (`ui/dictation.ts`, `ui/index.ts`)**:
  - Primary Web Speech API streaming (`continuous`, `interimResults`) with an
    append-only active-span / suppressed-prefix splicer that skips no-op
    confidence-only updates, merges simultaneous final+interim results into a
    single DOM write/`input` dispatch, and keeps overflowing inputs scrolled to
    the live tail without focusing or clobbering user edits.
  - Deliberate stops (`toggle()` / max-duration timer) flush trailing browser
    `onresult` words through `onend` within a bounded settle window (`<= 600ms`,
    cancelled immediately on Send, `Escape`, target switch, conflicting edit,
    or restart), while `stopOnSend()`, `cancel()`, disable, and `destroy()`
    still cut off Web Speech synchronously with zero ghosting.
  - Non-focusing dictation across the omnibox and `observeDictationTargets`
    composers: never programmatically focuses text inputs (preventing unneeded
    mobile soft keyboards), blurs any pre-focused input on start while
    preserving active-field identity and caret/selection splice offset, keeps
    keyboard focus on `[data-part="mic"]`, and cancels on `Escape` even when
    the input is unfocused.
  - Pre-result fallback to `MediaRecorder` + standalone `service:speech2text`
    Capability Server discovery (explicit `serviceUrl` / `serviceDescriptor` or
    Store `POST /api/v1/read` + `/api/auth/exchange` short-lived token exchange
    without forwarding Store credentials cross-origin, with legacy
    `/api/transcribe/*` fallback when in legacy mode);
    transient `network`/`audio-capture` errors fall back for that attempt and
    retry streaming Web Speech next session, while persistent
    `service-not-allowed`/`language-not-supported`/constructor failures remain
    sticky until config changes.
- **Standalone HTTP Capability Server (`src/server.rs`,
  `impromptu-speech2text serve`)**: Zero-Store-DB HTTP server
  (`127.0.0.1:7730` default) exposing `/healthz`, `/readyz`, and
  Bearer-authenticated `/v1/transcribe/status` + `POST /v1/transcribe`
  (constant-time `--auth-token-env` validation, `MAX_AUDIO_BYTES` `413` cap,
  fail-closed media types, strict Bearer-only CORS) plus `service:speech2text`
  `service_descriptor` Store node builders (`impromptu-speech2text descriptor`).
- **Host-agnostic backend contract (`src/lib.rs`)**: Exposes `TranscribeBackend`
  so OSS hosts (`imp`) use `OssTranscribeBackend` and downstream embeds can
  register an alternative backend without placing provider-specific code in OSS.
