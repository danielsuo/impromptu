# `impromptu_gemini` (`plugins/gemini/`)

Open-source non-native Gemini Developer API plugin (`plugin.toml` +
`impromptu-gemini`, `[gemini]` and `[models.gemini]`) for `impromptu` targeting
`https://generativelanguage.googleapis.com`.

## Layout & Exports (`src/`)

-   `plugin.toml`: External plugin manifest declaring
    `cmd = ["impromptu-gemini"]`, `[[models]]` (`schemes = ["gemini"]`),
    `[[tools]]` (`gemini_discover`), `[[callbacks]]` (`store.event`,
    `models.refresh`), and `emits` (`gemini.discovered`,
    `gemini.usage`).
-   `src/bin/gemini.rs`: Standalone `impromptu-gemini` NDJSON stdio plugin binary.
-   `src/plugin.rs`: `GeminiRuntime`, `run_stdio_plugin`, `run_plugin_io`,
    `gemini_model_decl`, and `gemini_discover_tool_decl` speaking `core::plugin`
    NDJSON (`Hello`, `ModelComplete`, `ModelStreamChunk`, `Cancel`, `ToolCall`,
    `Event`, `Shutdown`).
-   `src/lib.rs`: `GeminiModel` (`impromptu_core::Model`), `GeminiConfig`,
    `GeminiError`, `GeminiQuotaHint`, `GeminiUsage`, `GeminiUsageEvent`,
    `load_gemini_config_from_path`, and `validate_gemini_config`.
-   `src/wire.rs` & `src/retry.rs` (`pub mod wire`, `pub mod retry`): OSS-pure
    Gemini Developer API request builders (`build_gemini_request_body`,
    `sanitize_gemini_schema`), unary/SSE decoders (`decode_gemini_candidate`,
    `decode_gemini_chunk`), shared SSE framing (`SseFrameBuffer`,
    `drain_sse_bytes`, `drain_sse_tail`), `Retry-After` (delta-seconds + HTTP
    date) & bounded jitter retries (`GeminiRetryConfig`), `InvalidFunctionCall`
    corrective retry prompts, and 429 quota metadata extraction.
-   `src/discover.rs`: `discover_gemini_models` (`GET /{version}/models`
    paginated catalog discovery).
-   `tests/gemini_test.rs`: End-to-end NDJSON protocol (`ModelComplete`
    streaming, `Cancel`, `gemini_discover`, `store.event` dedup), `ExecPlugins`
    + `PluginModel` subprocess E2E, thinking config, grounding tools,
    discovery, secret redaction, and config loading tests.

## Configuration

```toml
[models]
default = "gemini/gemini-2.5-flash"

[gemini]
api_key_env = "GEMINI_API_KEY"   # falls back to GEMINI_API_KEY, GOOGLE_API_KEY
api_version = "v1beta"
include_thoughts = true
thinking_budget = 2048
google_search = false
url_context = false
```
