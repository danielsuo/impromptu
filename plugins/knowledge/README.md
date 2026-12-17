# `impromptu_knowledge` (`plugins/knowledge/`)

Versioned, OSS-pure knowledge artifact storage and hybrid fuzzy search built
directly on domain-free `impromptu_store::Store` (`default = []`, zero
`rusqlite`, zero sibling plugin imports).

## Storage Schema (`Store` `Node` Parity)

- **Header node**: `id = "kn-XXXXXX"` (or custom `[A-Za-z0-9_-]{1..64}`),
  `tags` containing `"artifact"`, `"kind:<k>"`, `"scope:<scope>"`, and
  normalized user tags, storing `artifact_kind`, `format`, `scope`, `title`,
  `summary`, `artifact_version`, `author`, `tags`, `links`, `blob_id`,
  `user_facing`, `created_ms`, `updated_ms`, and `versions_meta`
  (`ui/src/api_artifacts.rs` parity).
- **Immutable revisions**: Sibling `Node`s (`id = "<id>:vN"`,
  `tags = ["artifact_version", "parent:<id>"]`), committed atomically alongside
  the header via `Store::commit_as` with `Precondition::NodeVersion` CAS and
  capped at the last 20 retained revisions.
- **References**: Tool writes emit `aux://<id>` references and resolve optional
  content-addressed `Store` blobs (`blobs/<sha256>` via `Store::file_read`).

## Hybrid Fuzzy Search (`src/index.rs`)

`KnowledgeIndex` hydrates from `Store` and incrementally syncs via
`Store::events_since`:

- Field-weighted BM25 (`title > tags > summary > body`).
- Character-trigram Jaccard/containment + bounded Damerau-Levenshtein (`<= 2`).
- Exact substring and prefix boosts, `<= 160`-char `**highlighted**` snippets,
  and structured filters (`kind`, `tag`, `scope`, `author`, `since`, `limit`,
  `offset`).

## Dual Transport (`src/lib.rs`, `src/tools.rs`, `src/bin/knowledge.rs`)

- **In-process (`core::Plugin`)**: `Knowledge::new(store, config)` installs
  `knowledge_{create,update,read,search}` and a `turn.start` callback that
  injects active `kind:decision` + `scope:shared` items without duplicating
  already-injected versions across turns (capped at 15 items / 8 KiB).
- **Out-of-process (`plugin.toml`)**: `impromptu-knowledge` serves `core::rpc`
  (`plugin/hello`, `tools/list`, `tools/call`, `event/handle`, `config/reload`,
  `rpc/methods`, `knowledge/{create,update,read,search,delete}`) and connects
  to `Store` via `RpcStoreOpener`.
- **Tests**: `tests/knowledge_test.rs` (CRUD, CAS, pruning, blobs, fuzzy
  search, sync, `turn.start`) and `tests/rpc_contract_test.rs` (`MethodSpec`
  + `plugin.toml` parity and live NDJSON child binary tests).
