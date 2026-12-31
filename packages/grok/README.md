# `impromptu_grok` (`packages/grok/`)

Peer Grok (xAI) API provider plugin (`impromptu-grok`, `plugin.toml`,
`[contracts] model_provider = 1`) serving `grok/*` unary and SSE streaming
OpenAI-compatible `/v1/chat/completions` (`GrokModel`, `GrokRuntime`,
`GrokConfig`), `grok_discover` (`/v1/models`), and typed
`impromptu_core::agent::models_wire::CatalogDelta` emission.
