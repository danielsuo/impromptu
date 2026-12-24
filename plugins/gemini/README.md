# `impromptu_gemini` (`plugins/gemini/`)

Peer Gemini Developer API provider plugin (`impromptu-gemini`, `plugin.toml`,
`[contracts] model_provider = 1`) serving `gemini/*` unary and SSE streaming
completions (`GeminiModel`, `GeminiRuntime`, `GeminiConfig`),
`gemini_discover`, wire codecs, retry/duration parsing, and typed
`impromptu_models::wire::CatalogDelta` usage/quota delta emission.
