# `packages/slack` (`impromptu_slack`)

Opt-in (`default_enabled = false`), 100% open-source Slack AI App and bot
integration for Impromptu. One Slack app connects directly to your main agent
(`agent:lead` by default), so you can DM `@Impromptu`, use Slack's native AI
Agent/Assistant panel, or `@mention` it in channels and keep every conversation
synced 1:1 with an Impromptu Store thread — without adding every specialist
agent to Slack.

## Features

-   **AI Agent/Assistant panel & DMs:** Handles `assistant_thread_started`,
    `assistant_thread_context_changed`, and `message.im`. Sends starter prompts
    (`assistant.threads.setSuggestedPrompts`), sets a live `"Thinking..."`
    status chip (`assistant.threads.setStatus`), derives a concise title on the
    first message (`assistant.threads.setTitle`), attaches the active viewed
    channel context as Store metadata, and clears the status when the agent
    replies.
-   **Channel `@mention`s & threaded follow-ups:** Maps
    `(team_id, channel_id, thread_ts)` bidirectionally to an Impromptu Store
    thread (persisted under `slack:*` nodes owned by `agent:plugin.slack`).
    Mentioning `@Impromptu` starts or links a thread, adds an optional `:eyes:`
    reaction while working (removed on reply), and wakes `target_agent`.
    Subsequent human replies in that linked Slack thread route to the same Store
    thread without needing another `@mention`; unlinked channel posts are
    ignored.
-   **Markdown → Slack `mrkdwn` & safe chunking:** Converts CommonMark/GFM via
    `pulldown-cmark` (preserving fenced/inline code blocks, converting safe
    links to `<url|label>`, escaping `&`/`<`/`>` to block `<!channel>` /
    `<!everyone>` injection, stripping unsafe link schemes) and splits long
    replies on UTF-8 boundaries within `max_message_chars` (default `3000`),
    closing and reopening fenced code blocks across chunks.
-   **Local-first Socket Mode (default):** Calls `apps.connections.open` with
    `SLACK_APP_TOKEN` (`xapp-...`) and connects outbound over WebSocket — zero
    public URL needed behind NAT. Acknowledges `envelope_id` immediately (within
    Slack's 3s SLA), answers pings, and reconnects with exponential backoff on
    `disconnect` or drop.
-   **Optional Events API HTTP webhook:** For cloud deployments or Tailscale
    Funnel (`transport = "events_api"` or `"both"`). Enforces a 1 MiB body
    limit, constant-time HMAC-SHA256 `X-Slack-Signature` (`v0=<hex>`)
    verification, and `|now - X-Slack-Request-Timestamp| <= 300s` replay
    protection *before* parsing JSON or answering `url_verification`.
-   **Security & loop prevention:** Resolves `bot_user_id` and `team_id` via
    `auth.test` on startup; ignores self, `bot_id`, and `bot_message` /
    `message_changed` / non-message subtypes; deduplicates by both `event_id`
    and `(team_id, channel_id, ts)` (plus durable deterministic Store IDs and
    per-chunk outbound receipts); blocks external-workspace / Slack Connect
    senders by default (`block_external_users = true`); and supports optional
    `allowed_channels` and `allowed_users` allowlists.

## 60-Second Setup (Socket Mode)

1.  Open <https://api.slack.com/apps>, click **Create New App → From a
    manifest**, select your workspace, and paste
    [`manifest.yaml`](manifest.yaml) (also served by the `slack/manifest` RPC).
2.  Under **Basic Information → App-Level Tokens**, click **Generate Token and
    Scopes**, add `connections:write`, and copy the `xapp-...` token.
3.  Under **OAuth & Permissions**, click **Install to Workspace** and copy the
    **Bot User OAuth Token** (`xoxb-...`).
4.  Store both tokens in Impromptu's `SecretStore` (never in `config.toml` or
    command-line arguments):

    ```bash
    imp secret set SLACK_BOT_TOKEN --pkg slack
    imp secret set SLACK_APP_TOKEN --pkg slack
    ```

5.  Enable the plugin in `config.toml`:

    ```toml
    [plugins.slack]
    enabled = true
    grant_manifest = true
    target_agent = "agent:lead"
    # Optional hardening:
    # allowed_channels = ["C0123456789"]
    # allowed_users = ["U0123456789"]
    # block_external_users = true
    ```

6.  Verify setup (`imp pkg setup slack` or the `slack/auth_test` and
    `slack/verify_app_token` RPCs, which check Slack's JSON `ok: true` field so
    HTTP 200 `{"ok": false}` errors never falsely pass), then DM `@Impromptu`
    or invite it to a channel and `@mention` it.

## Optional Events API Webhook (Cloud / Tailscale Funnel)

Store the **Signing Secret** from **Basic Information → App Credentials**, set
`transport = "events_api"` (or `"both"`), expose `events_bind_addr` +
`events_path` over HTTPS (for example via Tailscale Funnel), disable Socket Mode
in Slack if using webhook-only, and set your Slack **Event Subscriptions →
Request URL** to `https://<your-host>/slack/events`:

```bash
imp secret set SLACK_SIGNING_SECRET --pkg slack
```

```toml
[plugins.slack]
enabled = true
grant_manifest = true
transport = "events_api"
events_bind_addr = "127.0.0.1:8787"
events_path = "/slack/events"
```

## RPC Surface

The plugin exposes zero hot model tools (keeping the default agent tool budget
unchanged) and provides typed `core::rpc` methods:

-   `slack/auth_test` — verifies `SLACK_BOT_TOKEN` via `POST auth.test`.
-   `slack/verify_app_token` — verifies `SLACK_APP_TOKEN` via
    `POST apps.connections.open` without returning the signed `wss://` ticket.
-   `slack/status` — returns transport mode, readiness, active workspace/bot
    identity, and last redacted error.
-   `slack/manifest` — returns the bundled `manifest.yaml` text.
-   `slack/send` — posts a Markdown message (converted to `mrkdwn`, redacted,
    and chunked) to an allowed Slack channel and optional `thread_ts`.

## Manifest & API Notes

-   `manifest.yaml` uses `features.agent_view` (required by Slack for new AI
    apps; legacy `features.assistant_view` is deprecated in February 2027) and
    requests only the least-privilege bot scopes: `assistant:write`,
    `app_mentions:read`, `chat:write`, `im:history`, `im:read`, `im:write`,
    `channels:history`, `groups:history`, and `reactions:write`.
-   Status, suggested prompts, and titles use `assistant.threads.*` (supported
    via Slack's compatibility bridge). Token-by-token streaming, file
    attachments, slash commands, multi-workspace OAuth installation, and
    migrating to `agents.sessions.*` are intentionally left for follow-up work.
-   In Cargo builds, the default `wss-tls` feature enables
    `tokio-tungstenite/rustls-tls-native-roots` for `wss://` Socket Mode.
    Non-loopback `http://` and `ws://` URLs are always rejected.
