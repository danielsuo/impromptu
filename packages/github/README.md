# `packages/github` (`impromptu_github`)

Standalone OSS GitHub Issues plugin (`impromptu_github` lib,
`impromptu-github` out-of-process binary, and `plugin.toml` manifest).

## Capabilities

-   **Inbound Sync**: Incrementally polls configured repositories via GitHub
    REST API v3 using `If-None-Match` ETags, `since` cursors, and bounded
    `Link: rel="next"` pagination, persisting cursors and typed Store nodes
    (`github_issue`, `github_comment`, `github_sync_state`,
    `github_comment_idem`, `github_issue_idem`).
- **Provenance Tagging**: Marks every synced issue/comment with `author`,
  `author_association`, `trusted` (`trusted_authors` + `trust_collaborators`),
  and `is_self` (`bot_login` or `<!-- impromptu:... -->`).
-   **Public-Safe Outbound Guard**: When `public_safe = true` (default), blocks
    outbound writes containing secrets (`core::redact`), internal tracker/change
    refs, private/internal hostnames, private IPv4/IPv6 literals, or monorepo
    paths.
- **Secret Loading**: Reads credentials strictly via `token_env` (default
  `GITHUB_TOKEN`) or `0600` `token_file` (never plaintext config or `argv`).
-   **Tools & RPCs**: `github_issue_list`, `github_issue_get`,
    `github_issue_create` (create-once `idempotency_key` + `public_safe`),
    `github_issue_comment` (with `idempotency_key` edit-in-place),
    `github_issue_update`, `github_commit_lookup`, and `github_repo_preview`,
    plus `github/sync`.
