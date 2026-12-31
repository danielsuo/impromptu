---
title: Flywheel Media Source & Human-Triaged GitHub Issue Distillation
status: active
summary: Ingest external news, podcasts, talks, and launches into grounded, manually triaged GitHub issues.
updated: 2026-12-30
---

# Flywheel Media (`[flywheel.media]`)

> **Status: Approved (defaults D1–D5 locked; M1 in progress, M2–M3 queued).**
> `[flywheel.media]` modules, RPCs, tools, config keys, and Store node kinds
> below follow the locked defaults in
> [Section 9 (Locked Decisions)](#9-locked-decisions).
>
> **Architecture note (2026-12-30):** External media acquisition, distillation,
> and proposal filing have since been extracted into the standalone opt-in v2
> package `packages/media/` (`impromptu_media`, `packages/media/package.toml`);
> references below to `packages/flywheel/src/media/` reflect the original
> pre-extraction design.

Opt-in external research loop for `packages/flywheel` that monitors curated
engineering media — blogs, changelogs, podcasts, conference talks, YouTube
channels, GitHub releases and new repository launches (such as agentic UI
frameworks or coding harnesses), Hacker News, Lobsters, arXiv, and ad-hoc URLs
dropped by the owner — distills each deduplicated story against Impromptu's
actual `specs/` and plugin architecture in a zero-tool sandbox, stays **silent
by default** when nothing actionable clears a high bar, and files surviving
proposals as public-safe GitHub Issues (`source:media`) so they enter the
**exact same fail-closed `triage = "manual"` human acceptance gate** as inbound
GitHub issues, pull requests, and external changes.

--------------------------------------------------------------------------------

## 1. Design Thesis & Subtraction Choices

1.  **Upstream producer, not a second triage stack.** `packages/flywheel`'s
    `FlywheelSource` x `FlywheelTriage` x `FlywheelExecutor` pipeline consumes
    *discrete candidate work items* (`SourceItem` pinned to a
    `revision_fingerprint`). Raw media is many-to-many with work items: four
    sources covering one framework launch collapse into one story, 85–95% of
    stories yield zero changes, and one dense two-hour podcast can yield two
    unrelated plugin improvements. `[flywheel.media]` therefore acts as an
    **upstream acquisition + distillation producer** whose default sink files
    `source:media` GitHub Issues via `packages/github`. Those issues are then
    ingested by the standard `github_issues` `FlywheelSource` under
    `TriageMode::Manual` (`TriageState::Pending`). Zero duplicate triage state
    machine, zero duplicate revision-CAS logic, zero duplicate executor
    dispatch, and zero duplicate progress/landed GitHub comment code.
2.  **Silence is the primary product feature.** A media loop that files mediocre
    "explore X" tickets trains the owner to ignore the triage queue within a
    week. Stage 2 defaults to `DistillVerdict::Silent` (`proposals = []`) and
    requires every filed proposal to: (a) cite verbatim quotes/timestamps from
    fetched source text, (b) name a concrete Impromptu target crate/spec and
    verify the capability is not already shipped or in `specs/`, (c) pass an
    explicit subtraction check (what complexity it removes or why it earns its
    surface without touching frozen kernel boundaries), and (d) fit beneath a
    hard daily issue cap (`max_issues_per_day = 3`) and open-backlog
    backpressure ceiling (`max_open_unaccepted_issues = 10`).
3.  **Zero kernel bloat, zero duplicate plumbing.**
    -   `core/`, `imp/`, `state/store/`, `packages/swarm/`,
        `packages/tasks/`,
        and `clients/web/src/` require **zero** edits.
    -   Lives as an opt-in module `packages/flywheel/src/media/`
        (`enabled = false` by default; separate `media` group in
        `packages/flywheel/plugin.toml`), adding only `quick-xml`, `url`, and
        `infer` (plus downward Layer-2 `impromptu_net` for `SafeNet`) onto
        `packages/flywheel/Cargo.toml` (which already carries `reqwest`,
        `flate2`, `sha2`, `tempfile`, `serde`, `schemars`, `tokio`).
    -   Adds **one** cohesive, reusable write primitive to `packages/github`:
        `github_issue_create` (`github/issue_create`, `DoorClass::OneWay`) with
        create-once `idempotency_key`, `resolve_bot_login` marker-spoof defense,
        fail-closed `check_public_safe`, and immediate `upsert_issue_in_store`,
        plus one bounded read helper `github/repo_preview` (releases +
        metadata + `README.md`) so `GITHUB_TOKEN` stays exclusively inside
        `impromptu-github`.
    -   Zero headless browser, zero vector database, zero embedding service, and
        zero mandatory `ffmpeg`/`yt-dlp` binary dependency.
4.  **Structural prompt-injection & leak containment.** All external titles,
    feeds, articles, transcripts, captions, comments, release notes, and READMEs
    are untrusted data. Distillation runs as a **single-shot, zero-tool**
    `model/complete` call (`tool_specs: []`) whose only repository context is a
    deterministic, public-only `RepoBrief` (pre-checked by `check_public_safe`,
    with zero access to private Store threads, notes, user config, secrets, or
    non-OSS paths). Model output is parsed as strict JSON, verified against
    fetched source text and known crate names, rendered through a deterministic
    Rust Markdown template (no raw HTML, no image beacons, no `@mention` spam,
    no unverified outbound URLs), checked again by `check_public_safe`, and
    gated behind non-bypassable human `TriageMode::Manual` acceptance.

--------------------------------------------------------------------------------

## 2. Grounded Baseline & End-to-End Architecture

### 2.1 Verified Repository Seams

| Seam                         | Current Contract                          | How Flywheel Media Composes With It        |
| ---------------------------- | ----------------------------------------- | ------------------------------------------ |
| `core/` & `imp/`             | Protected roots (`ARCHITECTURE.md` §1);   | **Zero edits.** Reuses existing            |
:                              : `Capability` enum                         : `packages/flywheel` + `packages/github`      :
:                              : (`core/src/plugin/protocol.rs`);          : built-ins and `redact_secrets`.            :
:                              : `redact_secrets` (`core/src/redact.rs`);  :                                            :
:                              : built-in plugins wired only in            :                                            :
:                              : `imp/src/builtins.rs`                     :                                            :
:                              : (`imp/tests/architecture_test.rs`).       :                                            :
| `state/store/`             | Domain-free `Node`, `Edge`, `NodePutReq`, | **Zero edits.** Persists feed cursors,     |
:                              : `NodeQuery`, `CommitOp`, `Precondition`,  : seen items, clusters, proposals, daily     :
:                              : `Caller` (`is_human()` / `is_agent()` /   : budget counters, and calibration stats as  :
:                              : `is_store()`), `normalize_tags`,          : tagged `Node`s +                           :
:                              : `validate_id`.                            : `member_of`/`derived_from`/`superseded_by` :
:                              :                                           : `Edge`s (zero new SQLite tables).          :
| `packages/github/`            | `github_issue_{list,get,comment,update}`, | Extend `packages/github` with               |
:                              : `github_commit_lookup`, `github/sync`;    : `github_issue_create`                      :
:                              : `GithubClient` (ETag, `Link`,             : (`github/issue_create`,                    :
:                              : `Retry-After`); `check_public_safe`,      : `DoorClass\:\:OneWay`,                     :
:                              : `attach_idempotency_marker`               : `KIND_GITHUB_ISSUE_IDEM`) and read-only    :
:                              : (`<!-- impromptu\:key=... -->`),          : `github_repo_preview`                      :
:                              : `evaluate_author_trust`,                  : (`github/repo_preview`,                    :
:                              : `resolve_bot_login`; `KIND_GITHUB_ISSUE`  : `DoorClass\:\:Read`). Reuse                :
:                              : (`gh\:issue\:<owner>\:<repo>\:<num>`),    : `check_public_safe` verbatim — zero        :
:                              : `TAG_SELF` (`self\:true`),                : parallel GitHub client or leak guard.      :
:                              : `TAG_UNTRUSTED`.                          :                                            :
| `packages/flywheel/`          | `FlywheelConfig` (`PartialEq + Eq`,       | Add opt-in `[flywheel.media]`              |
: (`FlywheelSource` x          : leaf-merged), `LandingGate`,              : (`packages/flywheel/src/media/`). Filed     :
: `FlywheelTriage` x           : `WorkspaceCleaner`, `imp\:\:flywheel`;    : `source\:media` issues enter               :
: `FlywheelExecutor`)          : `[[flywheel.sources]]` defaulting to      : `github_issues` under                      :
:                              : fail-closed `TriageMode\:\:Manual`        : `TriageMode\:\:Manual` (which holds even   :
:                              : (`SourceItem` with                        : owner/bot-filed issues until explicit      :
:                              : `revision_fingerprint`,                   : human accept). Join `FlywheelBinding`      :
:                              : `TriageState\:\:{Pending, Accepted,       : triage outcomes back to `media_cluster`    :
:                              : Rejected, Deferred}`, CAS on              : for source calibration. Add local          :
:                              : `expected_revision`, auto-reset on        : `media_drafts` source for `sink =          :
:                              : `revision_changed`, human-principal-only  : "store_draft"`.                            :
:                              : `flywheel/triage`), `FlywheelBinding`,    :                                            :
:                              : `ExecutionPhase`,                         :                                            :
:                              : `[[flywheel.executors]]` (`impromptu`,    :                                            :
:                              : `command`), `await_oss_commit`.           :                                            :
| `packages/tasks/`             | Unified recursive `task` nodes,           | Pending `source:media` issues surface in   |
: (`specs/tasks.md`)           : `TaskStatus` (incl. `needs_decision`),    : the unified human triage queue / `Needs    :
:                              : `DecisionKind\:\:Approval`,               : Attention` (`origin\:media`,               :
:                              : `EDGE_KIND_DERIVED_FROM`                  : `area\:<slug>`) without cluttering         :
:                              : (`derived_from`), `area\:<slug>` and      : execution tasks. On human `Accepted`, the  :
:                              : `origin\:*` facet tags, `Tasks` tab       : `impromptu` executor creates a             :
:                              : (`Needs Attention` + `Global`) and        : single-concern `task` with a               :
:                              : `needs_decision` nav badge.               : `derived_from` edge to                     :
:                              :                                           : `gh\:issue\:<owner>\:<repo>\:<num>` and    :
:                              :                                           : suggested `file_scopes`.                   :
| `packages/net/`               | `SafeNet::check_target`                   | Add `SafeNet::check_ip(IpAddr)` (honoring  |
:                              : (`deny_private_cidrs = true`,             : explicit `allow_hosts` in tests while      :
:                              : `deny_metadata = true`, `allow_hosts`,    : keeping `deny_hosts`/`deny_metadata`       :
:                              : `deny_hosts`). Checks literal URL host/IP : unconditional) and wrap `reqwest` in       :
:                              : only and returns `Ok(())` on non-HTTP     : `SafeMediaHttp`\: strict `https\://`       :
:                              : schemes.                                  : scheme, `redirect\:\:Policy\:\:none()`     :
:                              :                                           : with per-hop `SafeNet` check (`<= 5`       :
:                              :                                           : hops), and DNS resolution + pinned         :
:                              :                                           : non-private/non-metadata `SocketAddr`s     :
:                              :                                           : (`resolve_to_addrs`) to defeat DNS         :
:                              :                                           : rebinding.                                 :
| `packages/turn/` &            | `Model::complete(&[Message], &[Value],    | Invoke single-shot completion with         |
: `packages/models/`            : ChunkSink)` and `METHOD_MODEL_COMPLETE`   : `tool_specs\: vec![]`, static `system`     :
:                              : (`"model/complete"`, `ModelCompleteParams : prompt + HEAD-keyed `RepoBrief` prefix for :
:                              : { model, messages, tool_specs, stream     : KV-cache reuse, rejecting any reply with   :
:                              : }`). Zero `impromptu_flywheel ->          : non-empty `calls`.                         :
:                              : impromptu_models` crate edge (enforced by :                                            :
:                              : `tools/verify/doctor.sh`).                   :                                            :
| `packages/speech2text/`       | Interactive omnibox dictation             | Keep `speech2text`'s tight interactive     |
:                              : (`TranscribeBackend`,                     : caps untouched; define a small long-form   :
:                              : `TranscriptionProvider\:\:{Auto,          : batch `AudioTranscriber` contract          :
:                              : WebSpeech, Gemini, Openai, Server}`,      : (`openai_compatible` multipart incl. local :
:                              : `MAX_AUDIO_BYTES = 2 MiB`,                : `whisper.cpp`/`faster-whisper`, `gemini`   :
:                              : `MAX_DURATION_SECS = 300`,                : multimodal, or explicit operator `command` :
:                              : `MAX_TRANSCRIPT_CHARS = 8_192`).          : argv), opt-in behind `audio.policy =       :
:                              :                                           : "transcribe_shortlisted"`.                 :
| `packages/telemetry/` &       | Sibling `telemetry.db` (`UsageRecord` /   | Attribute every distiller and transcriber  |
: `specs/model-usage-quota.md` : `Usage` / `CostSnapshot` / `CostSource`,  : call to `agent\:flywheel-media` with       :
: (`telemetry.db`)             : migrating to canonical `UsageEvent` with  : disjoint `input_uncached`, `cache_read`,   :
:                              : disjoint `TokenUsage` leaves,             : `cache_write_{5m,1h,other}`,               :
:                              : `CapabilityValue<T>`,                     : `output_visible`, `output_thought`,        :
:                              : `UnavailableReason`,                      : `modalities.audio`, and `429` tracking;    :
:                              : `Vec<QuotaConstraint>`, and               : keep per-call input `<= 64k` (below `200k` :
:                              : `usage_rollup_{1m,1h,1d}`).               : tier cliffs); yield background polls when  :
:                              :                                           : active quota constraints dip below         :
:                              :                                           : `min_quota_remaining_pct`.                 :

### 2.2 End-to-End Data Flow

```text
  Curated Feeds (periodic poll)                  Owner Ad-Hoc Drop (CLI / UI / Chat)
  rss_atom | podcast | youtube                   flywheel/media_ingest { url, note }
  github_releases | github_repos | aggregator     (bypasses Stage-1 prefilter only)
                    \                                     /
                     v                                   v
         +-----------------------------------------------------------+
         |  0. Acquisition (SafeMediaHttp: HTTPS + DNS-pinned SSRF,  |
         |     ETag/If-Modified-Since, size/MIME/time caps,          |
         |     anti-self-loop sink-repo filter, transcript waterfall)|
         +-----------------------------+-----------------------------+
                                       | MediaItem (untrusted)
                                       v
         +-----------------------------------------------------------+
         |  1. Stage-1 Deterministic Filter (0 LLM tokens)           |
         |     URL canonicalize -> SimHash/SHA-256 content dedup ->  |
         |     72h cross-source story clustering (1 launch = 1 item) |
         |     -> relevance & freshness score -> budget/quota gate   |
         +----------+------------------------------------+-----------+
      drop/dedup    |                                    | shortlisted MediaCluster
      (Store audit) v                                    v
                 [silent]   +----------------------------------------------------+
                            |  2. Stage-2 Grounded Distiller (0 tools, 0 writes) |
                            |     system (static) + RepoBrief (public-only,      |
                            |     HEAD-cached) + <untrusted_media nonce=...>     |
                            |     -> strict JSON: quotes, already_in_impromptu,  |
                            |        non_adopts, 0..K proposals (subtraction ok) |
                            +----------+------------------------------+----------+
                    Silent (~85-95%)   |                              | 1..K proposals >= bar
                    or Watch (14d)     v                              v
                                   [silent]   +----------------------------------------------+
                                              |  3. Deterministic Output & Public-Safe Gate  |
                                              |     verify verbatim quotes + member URLs +   |
                                              |     known target crates -> pure Rust MD      |
                                              |     template (0 raw HTML/images/@mentions)   |
                                              |     -> check_public_safe -> daily/WIP caps   |
                                              +------+----------------------------+----------+
                                  LeakViolation ->   |                            | pass
                                  Store quarantine   |                            v
                                                     |     +-------------------------------------+
                                                     |     |  4. MediaSink                       |
                                                     |     |  - github_issues (default):         |
                                                     |     |    github/issue_create (idempotent, |
                                                     |     |    labels: [source:media, area:*])  |
                                                     |     |  - store_draft (private / dry_run)  |
                                                     |     +------------------+------------------+
                                                     |                        |
                                                     |                        v
                                                     |     +-------------------------------------+
                                                     |     |  5. Unified Human Triage Gate       |
                                                     |     |  github_issues FlywheelSource       |
                                                     |     |  triage = "manual" (Pending)        |
                                                     |     |  Owner: edit | accept(rev) | reject |
                                                     |     |         | defer  (human-only CAS)   |
                                                     |     +--------+-------------------+--------+
                                                     |    Accepted  |                   | Rejected /
                                                     |              v                   | Landed
                                                     |     FlywheelExecutor             v
                                                     |     (impromptu | command)   6. Outcome
                                                     |     -> progress comment     Calibration &
                                                     |     -> landed + close       Telemetry
```

--------------------------------------------------------------------------------

## 3. Source Taxonomy & Acquisition

All sources normalize into one `MediaItem` at the acquisition boundary. Zero
source-specific branches exist downstream of Stage 0.

### 3.1 Source Matrix

| `MediaSourceKind` | Examples            | Discovery & Incremental Cursor                                | Content Acquisition Waterfall   | Default   |
:                   :                     :                                                               :                                 : Poll      :
| ----------------- | ------------------- | ------------------------------------------------------------- | ------------------------------- | --------- |
| `rss_atom`        | Engineering blogs,  | HTTP `GET` with `If-None-Match` (`etag`) +                    | 1. Inline `<content:encoded>` / | `3600s`   |
:                   : framework           : `If-Modified-Since` (`last_modified`) + entry `guid`/link     : Atom `<content>` / JSON         : (1h)      :
:                   : changelogs, release : high-water set (`<= 500` recent IDs/feed). Parses RSS 2.0,    : `content_html`/`content_text`   :           :
:                   : blogs, JSON Feed    : RSS 1.0/RDF, Atom 1.0 (`quick-xml`), and JSON Feed 1.1        : if `>= 600` chars. 2. If        :           :
:                   : 1.1                 : (`serde_json`).                                               : `fetch_article = true`, fetch   :           :
:                   :                     :                                                               : canonical entry `link` (`<= 2   :           :
:                   :                     :                                                               : MiB`) and extract readable text :           :
:                   :                     :                                                               : (`<article>`/`<main>`,          :           :
:                   :                     :                                                               : headings, code blocks).         :           :
| `podcast`         | Technical podcasts  | Same RSS 2.0 parser + iTunes (`itunes:duration`) + Podcasting | 1. `<podcast:transcript>`       | `7200s`   |
:                   : on agentic          : 2.0 (`podcast\:transcript`, `podcast\:chapters`) namespaces,  : (WebVTT, SRT, Podcasting 2.0    : (2h)      :
:                   : engineering,        : with ETag/`Last-Modified`.                                    : JSON, plain text, HTML)         :           :
:                   : systems, UI,        :                                                               : normalized to `[HH\:MM\:SS]`    :           :
:                   : PL/tooling          :                                                               : cues. 2. Explicit transcript    :           :
:                   :                     :                                                               : link in show notes (same eTLD+1 :           :
:                   :                     :                                                               : or feed `transcript_hosts`). 3. :           :
:                   :                     :                                                               : If `audio.policy =              :           :
:                   :                     :                                                               : "transcribe_shortlisted"`       :           :
:                   :                     :                                                               : **and** Stage 1 passes\: stream :           :
:                   :                     :                                                               : `<enclosure>` audio to          :           :
:                   :                     :                                                               : `AudioTranscriber`. 4. Else     :           :
:                   :                     :                                                               : show notes + chapters if `>=    :           :
:                   :                     :                                                               : 800` chars (`ShowNotesOnly`),   :           :
:                   :                     :                                                               : or `SkippedNoTranscript`.       :           :
| `youtube`         | Engineering         | Native zero-key Atom feed                                     | 1. Public caption track in      | `7200s`   |
:                   : channels,           : (`https\://www.youtube.com/feeds/videos.xml?channel_id=UC...` : preferred `audio.languages`     : (2h)      :
:                   : conference          : or `?playlist_id=PL...`) with ETag/`Last-Modified` and        : (manual WebVTT/TTML preferred   :           :
:                   : playlists, recorded : `yt\:videoId` dedup.                                          : over auto-generated ASR,        :           :
:                   : talks & interviews  :                                                               : normalized to `[HH\:MM\:SS]`    :           :
:                   :                     :                                                               : cues). 2. Optional operator     :           :
:                   :                     :                                                               : `caption_cmd` argv (receives    :           :
:                   :                     :                                                               : validated `[A-Za-z0-9_-]{11}`   :           :
:                   :                     :                                                               : video ID only, zero shell). 3.  :           :
:                   :                     :                                                               : Optional `AudioTranscriber` (if :           :
:                   :                     :                                                               : `audio.policy =                 :           :
:                   :                     :                                                               : "transcribe_shortlisted"`). 4.  :           :
:                   :                     :                                                               : Else description + chapter      :           :
:                   :                     :                                                               : markers if `>= 800` chars       :           :
:                   :                     :                                                               : (`DescriptionOnly`), or         :           :
:                   :                     :                                                               : `SkippedNoTranscript`.          :           :
| `github_releases` | Releases/changelogs | Public `https://github.com/<owner>/<repo>/releases.atom`      | Release tag, title, markdown    | `3600s`   |
:                   : of peer agent       : (zero token needed) or `github/repo_preview` via              : body (`<= 64 KiB`), and repo    : (1h)      :
:                   : harnesses, UI       : `packages/github` with ETag + `last_release_tag`. Skips        : metadata (license SPDX,         :           :
:                   : engines, Rust/TS    : drafts; skips prereleases unless `include_prereleases =       : language).                      :           :
:                   : libraries           : true`.                                                        :                                 :           :
| `github_repos`    | Newly launched      | Bounded GitHub repository search query via `packages/github`   | Repo description, topics, SPDX  | `21600s`  |
:                   : agentic UI          : (`github/repo_preview`, e.g. `topic\:agent-ui stars\:>=75`,   : license, star count,            : (6h)      :
:                   : frameworks,         : `<= 1` request/poll, `min_stars` floor,                       : created/pushed timestamps, and  :           :
:                   : local-first stores, : `created_within_days`), **plus** automatic enrichment when    : bounded `README.md` (`<= 64     :           :
:                   : MCP/plugin runtimes : any blog/HN/Lobsters/YouTube item links to an unseen          : KiB`, badges and HTML comments  :           :
:                   :                     : `github.com/<owner>/<repo>`.                                  : stripped). Never clones git     :           :
:                   :                     :                                                               : repos or executes repo code.    :           :
| `aggregator`      | Hacker News,        | `hn`: Algolia `search_by_date` JSON (`tags=story`,            | Unwraps outbound `primary_url`  | `3600s`   |
: (`hn`,            : Lobsters tag feeds, : `numericFilters=points>=min_points,created_at_i>cursor`).     : (never treats the aggregator    : (1h);     :
: `lobsters`,       : arXiv CS daily      : `lobsters`\: tag RSS/JSON                                     : link itself as the story        : `arxiv`\: :
: `arxiv`)          : announcements       : (`https\://lobste.rs/t/<tags>.rss`). `arxiv`\: Atom/RSS       : identity); fetches primary      : `43200s`  :
:                   :                     : (`https\://rss.arxiv.org/rss/<cats>`).                        : article, `github.com/<o>/<r>`   : (12h)     :
:                   :                     :                                                               : README, or                      :           :
:                   :                     :                                                               : `arxiv.org/html/<id>` (falling  :           :
:                   :                     :                                                               : back to abstract when HTML is   :           :
:                   :                     :                                                               : absent); optionally attaches    :           :
:                   :                     :                                                               : top `max_discussion_comments`   :           :
:                   :                     :                                                               : (default `8`, `<= 8 KiB` total) :           :
:                   :                     :                                                               : labeled                         :           :
:                   :                     :                                                               : `SegmentRole\:\:Discussion`.    :           :
| `manual_drop`     | Any `https://` URL  | Synchronous/on-demand `flywheel/media_ingest` RPC             | Runs the matched modality       | On demand |
:                   : dropped from CLI,   : (`MediaIngestReq`). Auto-routes URL to `youtube`,             : waterfall above, sets           :           :
:                   : Workbench omnibox   : `github_releases`, `github_repos`, `arxiv`, `podcast`         : `bypass_prefilter = true` and   :           :
:                   : (`/media <url>`),   : (`.vtt`/`.srt`/RSS/audio), or generic `article`.              : uses                            :           :
:                   : HTTP RPC, or chat   :                                                               : `manual_reserve_calls_per_day`, :           :
:                   :                     :                                                               : attaches optional human-only    :           :
:                   :                     :                                                               : `focus_note` (kept outside      :           :
:                   :                     :                                                               : public output), and routes      :           :
:                   :                     :                                                               : through the exact same Stage    :           :
:                   :                     :                                                               : 2 + `public_safe` + `triage =   :           :
:                   :                     :                                                               : "manual"` pipeline.             :           :

### 3.2 Transport, Parsing & Audio Fallback Rules

-   **`SafeMediaHttp` (mandatory for all untrusted
    feed/article/transcript/enclosure/dropped URLs):**
    -   Enforces `https://` only (loopback `http://127.0.0.1:<port>` permitted
        exclusively in hermetic tests via explicit `SafeNet.allow_hosts`).
    -   Sets `reqwest::redirect::Policy::none()` and follows at most `5`
        redirects manually, running `SafeNet::check_target` and DNS resolution +
        `SafeNet::check_ip` (blocking loopback, RFC1918, CGNAT `100.64.0.0/10`,
        link-local `169.254.0.0/16` / `fe80::/10`, ULA `fc00::/7`, multicast,
        unspecified, IPv4-mapped IPv6 equivalents, and cloud metadata hosts) on
        **every** hop, pinning validated `SocketAddr`s for the connection.
    -   Sends zero ambient credentials (no cookies, no `Authorization`, no
        `GITHUB_TOKEN`), fixed `User-Agent: impromptu-flywheel-media/0.1`,
        strict timeouts (`connect = 10s`, `read = 20s` text / `120s` audio),
        streamed byte ceilings (`max_feed_bytes = 2 MiB`,
        `max_article_bytes = 2 MiB`, `max_transcript_bytes = 4 MiB`,
        `audio.max_enclosure_bytes = 150 MiB`), bounded gzip/deflate
        decompression (rejects zip bombs exceeding byte cap), and per-host
        concurrency cap (`2`) with polite `Retry-After` / exponential backoff
        (`60s..=21600s`, jittered) persisted in `media_cursor`.
-   **HTML & transcript normalization (pure functions, zero framework deps):**
    -   Strips `<script>`, `<style>`, `<noscript>`, `<template>`, `<svg>`,
        `<iframe>`, `<nav>`, `<footer>`, `<aside>`, HTML comments, elements
        carrying `hidden` / `aria-hidden="true"` / inline `display:none` /
        `visibility:hidden` / `opacity:0` / `font-size:0`, ASCII control chars,
        Unicode tag characters (`U+E0000..=U+E007F`), zero-width format chars,
        and unbalanced BiDi overrides (`U+202A..=U+202E`, `U+2066..=U+2069`) —
        eliminating hidden-text prompt-injection vectors before text reaches
        Stage 1 or Stage 2.
    -   Normalizes WebVTT, SRT, TTML, and Podcasting 2.0 JSON segments into
        coalesced ~30–60s paragraphs prefixed with `[HH:MM:SS]` (plus optional
        speaker label from transcript metadata), collapsing duplicate rolling
        YouTube auto-caption lines.
-   **`AudioTranscriber` (opt-in, Stage-1-gated):**
    -   Invoked **only** when `audio.policy = "transcribe_shortlisted"`, no text
        transcript succeeded, Stage-1 relevance passed on title + show notes,
        `itunes:duration <= audio.max_episode_minutes`, and daily audio budget
        has headroom.
    -   Downloads `<enclosure>` via `SafeMediaHttp` to a `0600` `tempfile`,
        verifies audio magic bytes via `infer` (`audio/mpeg`, `audio/mp4`,
        `audio/ogg`, `audio/wav`, `audio/webm`, `audio/flac`), transcribes in
        timestamp-offset chunks via operator-configured
        `AudioProvider::{OpenaiCompatible, Gemini, Command}` (trusted
        `audio.endpoint` permits an operator-configured local
        `whisper.cpp`/`faster-whisper` loopback server in addition to HTTPS
        APIs), caches only normalized `[HH:MM:SS]` text (RAII unlink of audio on
        drop), and logs audio duration + tokens/cost to `telemetry.db`.

--------------------------------------------------------------------------------

## 4. Two-Stage Filtering & Codebase-Grounded Distillation

### 4.1 Stage 1 — Deterministic Zero-Token Dedup, Clustering & Pre-Filter

Every fetched entry passes four pure deterministic steps before spending a
single LLM token:

1.  **URL canonicalization & anti-self-loop (`canonicalize_url`):**
    -   Lowercase scheme/host, strip default ports (`:443`), strip fragments,
        remove tracking params (`utm_*`, `ref`, `ref_src`, `fbclid`, `gclid`,
        `mc_*`, `mkt_tok`, `si`, `pp`, `feature`), sort remaining query params,
        and collapse aliases:
        -   `youtu.be/<id>`, `youtube.com/shorts/<id>`, `youtube.com/live/<id>`,
            `m.youtube.com/watch?v=<id>` ->
            `https://www.youtube.com/watch?v=<id>` (preserving `t=` separately
            as `entry_offset_secs`, not in identity);
        -   `arxiv.org/{abs,pdf,html}/<id>v<N>` -> `https://arxiv.org/abs/<id>`
            (recording `version = N` in metadata);
        -   `github.com/<Owner>/<Repo>(.git|/tree/<default>|/blob/.../README.md)`
            -> `https://github.com/<owner>/<repo>` (preserving
            `/releases/tag/<tag>` on release items).
    -   **Hard anti-self-loop reject:** Drop immediately if canonical URL
        belongs to `target_repo` (`github.com/<sink_owner>/<sink_repo>/*`), a
        configured `self_hosts` mirror, or contains `<!-- impromptu:media` /
        `<!-- impromptu:key=`.
2.  **Exact & near-duplicate suppression:**
    -   Skip if `(canonical_url, content_sha256)` already exists in Store.
    -   Skip syndicated reposts/mirrors whose 64-bit word-3-gram SimHash is
        within Hamming distance `<= 3` of an already-distilled `MediaItem`
        within the last `DEDUP_WINDOW_DAYS = 30`, attaching the new URL as a
        secondary witness on the existing cluster instead.
    -   Suppress unchanged re-fetches when only boilerplate or dynamic ad-read
        text shifted (SimHash distance `<= 3` on normalized body).
3.  **Cross-source story clustering (`cluster_window_hours = 72`):**
    -   Merge a new `MediaItem` into an existing `MediaCluster` from the past 72
        hours if **any** holds:
        1.  Exact match on `canonical_url` or unwrapped `primary_url` (blog
            post + HN submission + Lobsters submission collapse
            unconditionally).
        2.  Exact match on extracted primary subject entity (`subject_key`:
            `repo:<owner>/<repo>`, `arxiv:<id>`, `yt:<video_id>`), excluding
            high-degree umbrella repos unless release tag also matches.
        3.  Normalized title + primary-entity bigram Jaccard `>= 0.55` across
            distinct sources within 72 hours (e.g., framework launch blog + demo
            talk video).
    -   Each cluster elects a primary source (highest `ContentCompleteness`,
        preferring `FullArticle` / `ReleaseNotes` / `FullTranscript` over
        aggregator metadata), attaches sibling items via `member_of` edges
        (preserving all member URLs and top discussion notes), and waits
        `CLUSTER_SETTLE_MINS = 20` (`0` for `manual_drop`) so simultaneous
        blog + HN + release posts coalesce into a single Stage-2 call.
    -   **Late-arrival rule:** If a new item joins an already-distilled cluster:
        -   If the cluster already filed `>= 1` issue: record the corroborating
            `member_of` link in Store; **do not** file a duplicate issue and
            **do not** auto-edit the open GitHub issue (which would invalidate
            `revision_fingerprint` in `FlywheelTriage`).
        -   If the cluster was `Silent` or `SkippedNoTranscript` and the late
            item strictly upgrades `ContentCompleteness` (e.g. `ShowNotesOnly`
            -> `FullTranscript`, or adds a primary `RepoReadme`), allow at most
            **one** re-distillation (`MAX_REDISTILLS_PER_CLUSTER = 1`).
4.  **Freshness & relevance pre-filter (bypassed only by `manual_drop`):**
    -   Drop entries older than `max_age_days` (default `14`) on first poll so
        adding a new feed with a 500-episode archive never triggers a historical
        backfill storm.
    -   Drop entries matching `exclude_keywords` (e.g. funding announcements,
        generic hiring posts, pure crypto/ads spam) and patch-only `vX.Y.Z`
        releases with `< 200` chars of release notes.
    -   Score remaining clusters (`0..=100` integer points) by weighted sum of:
        feed `trust_weight_pct` (`10..=200`, default `100`), lexical overlap
        against `include_topics` + `RepoBrief` domain vocabulary (agent
        harnesses, tool policy, sandboxing, context/KV caching, compaction,
        local-first stores, UI frameworks, multi-agent coordination, evals,
        Rust/TS tooling), multi-source corroboration bonus (`+15` per extra
        independent source, capped at `+30`), aggregator signal (when present),
        and bounded source calibration multiplier (Section 8.2).
    -   Clusters below `prefilter_min_score` (default `35`) stop with
        `ClusterStatus::FilteredOut` (0 LLM tokens). Shortlisted clusters enter
        a priority queue drained up to `[flywheel.media.budget]`.

### 4.2 Stage 2 — Prefix-Cached, Codebase-Grounded Distillation

1.  **Deterministic public-only `RepoBrief` (`build_repo_brief`):**
    -   Built in pure Rust from an explicit allowlist of tracked OSS repository
        files:
        -   `ARCHITECTURE.md` (layer DAG, crate inventory, protected roots,
            active decoupling boundaries);
        -   `specs/README.md` + every `specs/*.md` frontmatter (`title`,
            `status`, `summary`) and H2 outline;
        -   `packages/README.md` + each `packages/*/plugin.toml` (`name`,
            `description`, group names, tool names);
        -   **Recent triage context** (bounded `<= 1,500` tokens): titles +
            labels of open GitHub issues (from synced `KIND_GITHUB_ISSUE` Store
            nodes) and the last `15` rejected `source:media` proposals
            `(title, area, rejection_reason)` so already-tracked and recently
            rejected ideas are suppressed automatically.
    -   Hard-excludes any path outside `brief.allow_globs`, any match of
        `brief.deny_globs`, untracked/gitignored files, dotfiles/secrets, and
        user home or Store conversation content.
    -   Memoized by `(git_head_sha, brief_config_sha256)` (`<= 12,000` tokens)
        and verified once per build with `check_public_safe` (fails closed
        before any LLM call if a restricted token/host/path is ever detected).
    -   Per cluster, appends up to `3` matching `specs/*.md` sections
        (`<= 4,000` tokens total, selected by BM25 over cluster terms) plus up
        to `3` corroborating `Watch`-verdict cluster summaries from the past
        `14` days sharing `>= 2` `topic_tags` (enabling cross-week multi-source
        synthesis without a vector database).
2.  **Prompt layout (KV-cache friendly, `< 64k` total input tokens):**
    -   `Message[0]` (`system`, 100% static): Distiller contract, untrusted-data
        containment rule, evaluation rubric, strict silence bar, and JSON
        schema.
    -   `Message[1]` (`user`, prefix-identical across every cluster at the same
        `git_head_sha`): Stable `RepoBrief`, followed by cluster-specific spec
        excerpts, open/rejected issue list, and
        `<untrusted_media nonce="<128-bit-hex>"> ... </untrusted_media>`.
    -   **Long-form transcripts (`> 32,000` tokens, e.g. 2–3h podcasts):** Split
        on chapter or 20-minute `[HH:MM:SS]` boundaries (capped at `6` chunks),
        run a bounded zero-tool extraction pass on `extract_model` (fast/cheap
        tier) emitting *only* verbatim timestamped technical claims + mechanisms
        (`<= 2,500` tokens/chunk, quote-verified against the raw chunk), then
        run one Stage-2 synthesis call on `distill_model` over the verified
        claim digest (`<= 32k` input total). Both passes stay strictly under
        `64k` input tokens (avoiding `> 200k` long-context pricing cliffs) and
        count against `[flywheel.media.budget]`.
3.  **Structured Stage-2 rubric & high-bar silence default:**
    -   The distiller outputs `DistillationOutput` (strict JSON,
        `deny_unknown_fields`):
        -   `verdict`: `"silent"` | `"watch"` | `"propose"`.
        -   `source_summary`: 2–3 factual sentences summarizing what the source
            actually claims or ships.
        -   `already_in_impromptu`: `Vec<AlreadyCovered>` mapping source ideas
            to existing Impromptu crates/specs (e.g. `"Per-task git worktree
            isolation -> packages/flywheel workspace.mode =
            worktree"`) — ordered
            *before* `proposals` so already-shipped features are eliminated
            first.
        -   `non_adopts`: `Vec<NonAdopt>` capturing tempting ideas explicitly
            rejected and why (e.g. violates kernel freeze, adds speculative
            config, conflicts with domain-free `state/store`, or unverified
            hype).
        -   `proposals`: `0..=max_proposals_per_cluster` (default max `2`)
            `DistilledProposal` entries, each requiring:
        -   `kind`: `"adopt_pattern"` | `"adapt_design"` |
            `"evaluate_dependency"` | `"benchmark_technique"` |
            `"subtract_complexity"`;
        -   `title`: concise imperative outcome (`<= 96` chars, single line);
        -   `area`: single primary crate/spec slug verified against `RepoBrief`;
        -   `target_paths`: `1..=4` verified existing crate/spec paths;
        -   `touches_protected_root`: `bool` (overwritten deterministically from
            `target_paths` against `["core", "imp"]`);
        -   `evidence`: `1..=4` `EvidenceQuote { source_url, locator, quote }`
            entries containing **verbatim** quotes (`24..=320` chars) and
            `[HH:MM:SS]` timestamp or section/release locator;
        -   `problem_in_impromptu`: concrete gap in Impromptu today citing exact
            spec or plugin seam;
        -   `proposed_change`: single-concern implementation sketch (`<= 1,200`
            chars) + `acceptance` (`2..=4` testable criteria);
        -   `subtraction_check`: explicit statement of what existing
            code/surface this removes or simplifies, or why no existing seam
            suffices, and confirmation of the smallest reversible slice;
        -   `risks`: strongest counter-argument, failure mode, or
            license/maintenance caveat (mandatory non-empty);
        -   `scores`: `RubricScores { novelty, leverage, fit, confidence }` on
            integer `1..=5` axes, gated deterministically:
            -   Promote to sink iff `verdict == "propose"`,
                `scores.leverage >= 4`, `scores.fit >= 4`,
                `scores.confidence >= 3`, `scores.novelty >= 3`, and sum
                `>= min_rubric_sum` (default `16/20`; `18/20` when
                `touches_protected_root == true`).
            -   Record as `Watch` (14-day cross-cluster corroboration memory, 0
                issues filed) iff sum in `13..min_rubric_sum` with `>= 1`
                verified quote.
            -   Otherwise `Silent` (0 issues filed; compact Store record
                retained for dedup and audit).
    -   **Hard deterministic silence overrides (even if model outputs
        `"propose"`):**
        -   Drop any proposal with `0` substring-verified `EvidenceQuote`s.
        -   Drop any proposal from `ShowNotesOnly` / `DescriptionOnly` content
            that claims a `[HH:MM:SS]` spoken transcript quote.
        -   Drop any proposal overlapping an open GitHub issue or a `Rejected`
            proposal from the past `60` days (normalized token Jaccard `>= 0.50`
            on the same `area`).
        -   Drop vague exploration tickets lacking verified `target_paths` or at
            least `2` concrete `acceptance` checks.

--------------------------------------------------------------------------------

## 5. Concrete Types, Store Schema, `packages/github` Extension & TOML Config

### 5.1 Core Rust Types (`packages/flywheel/src/media/`)

Module layout (small, pure-first files; zero `pub struct *Plugin` names):
`mod.rs`, `config.rs`, `http.rs`, `parse.rs`, `transcribe.rs`, `cluster.rs`,
`brief.rs`, `distill.rs`, `render.rs`, `sink.rs`, `calibration.rs`.

```rust
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaSourceKind {
    RssAtom,
    Podcast,
    Youtube,
    GithubReleases,
    GithubRepos,
    Hn,
    Lobsters,
    Arxiv,
    ManualDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContentCompleteness {
    MetadataOnly,
    DescriptionOnly,
    ShowNotesOnly,
    AbstractOnly,
    RepoReadme,
    ReleaseNotes,
    AutoCaptions,
    AudioTranscribed,
    FullArticle,
    FullTranscript,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SegmentRole {
    Primary,
    Transcript,
    Readme,
    ReleaseNotes,
    Discussion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentSegment {
    pub role: SegmentRole,
    pub locator: Option<String>,     // e.g. "00:42:15", "§Architecture", "v0.8.0"
    pub text: String,                // sanitized plain text; untrusted
}

/// Normalized, boundary-validated media artifact (all text fields untrusted).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaItem {
    pub item_id: String,             // "media:item:<sha256_16(canonical_url)>"
    pub feed_id: String,             // configured slug or "manual"
    pub kind: MediaSourceKind,
    pub canonical_url: String,
    pub primary_url: Option<String>, // unwrapped target for HN/Lobsters/YouTube
    pub discussion_url: Option<String>,
    pub subject_keys: Vec<String>,   // e.g. ["repo:acme/agent-ui", "yt:dQw4w9WgXcQ"]
    pub title: String,
    pub author: Option<String>,
    pub published_at_ms: Option<i64>,
    pub fetched_at_ms: i64,
    pub duration_secs: Option<u32>,
    pub license_spdx: Option<String>,
    pub completeness: ContentCompleteness,
    pub content_sha256: String,
    pub content_simhash: u64,
    pub segments: Vec<ContentSegment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClusterStatus {
    Settling,
    FilteredOut,
    SkippedNoTranscript,
    Queued,
    Silent,
    Watch,
    Proposed,
    Drafted,
    Quarantined,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DistillVerdict {
    #[default]
    Silent,
    Watch,
    Propose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    AdoptPattern,
    AdaptDesign,
    EvaluateDependency,
    BenchmarkTechnique,
    SubtractComplexity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvidenceQuote {
    pub source_url: String,          // MUST belong to cluster.member_urls
    pub locator: Option<String>,     // e.g. "00:42:15" or "README §State"
    pub quote: String,               // 24..=320 chars; verified substring of source
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RubricScores {
    pub novelty: u8,                 // 1..=5 (must be >= 3 to file)
    pub leverage: u8,                // 1..=5 (must be >= 4 to file)
    pub fit: u8,                     // 1..=5 (must be >= 4 to file)
    pub confidence: u8,              // 1..=5 (must be >= 3 to file)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlreadyCovered {
    pub claim: String,
    pub existing_path: String,       // verified against RepoBrief known paths
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NonAdopt {
    pub idea: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DistilledProposal {
    pub kind: ProposalKind,
    pub title: String,               // <= 96 chars, single line
    pub area: String,                // verified crate/spec slug, e.g. "packages/compaction"
    pub target_paths: Vec<String>,   // 1..=4 verified existing repo paths
    #[serde(default)]
    pub touches_protected_root: bool, // overwritten deterministically
    pub topic_tags: Vec<String>,     // 1..=5 normalized slugs
    pub evidence: Vec<EvidenceQuote>, // 1..=4 verified quotes
    pub problem_in_impromptu: String,
    pub proposed_change: String,
    pub acceptance: Vec<String>,     // 2..=4 concrete checks
    pub subtraction_check: String,
    pub risks: String,
    pub scores: RubricScores,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DistillationOutput {
    pub verdict: DistillVerdict,
    pub source_summary: String,
    pub already_in_impromptu: Vec<AlreadyCovered>,
    pub non_adopts: Vec<NonAdopt>,
    pub proposals: Vec<DistilledProposal>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaSinkMode {
    #[default]
    GithubIssues, // file public-safe GitHub issue -> enters github_issues (triage="manual")
    StoreDraft,   // persist local Store draft -> enters media_drafts (triage="manual"), optional promote
    DryRun,       // distill & record in Store only; 0 issues, 0 triage queue entries
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueGranularity {
    #[default]
    PerProposal,  // 1 single-concern issue per surviving proposal (<= max_proposals_per_cluster)
    PerCluster,   // 1 digest issue per cluster with numbered sub-proposals
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioPolicy {
    #[default]
    TranscriptOnly,        // zero audio downloads; uses feed transcripts/captions/show notes
    TranscribeShortlisted, // transcribe audio only after Stage-1 pass and within daily minute cap
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioProvider {
    #[default]
    OpenaiCompatible,
    Gemini,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    AlreadyDone,
    OffTopic,
    TooSpeculative,
    OverComplex,
    LowSignalSource,
    Duplicate,
    ClosedNotPlanned,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaBriefConfig {
    pub repo_root: String,                      // default "."
    pub allow_globs: Vec<String>,               // tracked OSS architecture/specs/plugin manifests only
    pub deny_globs: Vec<String>,                // dotfiles, secrets, build outputs, non-OSS overlays
    pub max_brief_tokens: u32,                  // default 12_000
    pub max_excerpt_tokens: u32,                // default 4_000
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaAudioConfig {
    pub policy: AudioPolicy,                    // default TranscriptOnly
    pub provider: AudioProvider,                // default OpenaiCompatible
    pub endpoint: Option<String>,               // HTTPS URL (or operator local Whisper server)
    pub model: Option<String>,                  // e.g. "whisper-1"
    pub api_key_env: Option<String>,            // env var name (never inline secret or argv)
    pub command: Vec<String>,                   // explicit argv when provider == Command (default [])
    pub languages: Vec<String>,                 // default ["en"]
    pub max_episode_minutes: u32,               // default 180
    pub max_enclosure_bytes: u64,               // default 157_286_400 (150 MiB)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaBudgetConfig {
    pub max_issues_per_day: u32,                // default 3
    pub max_open_unaccepted_issues: u32,        // default 10 (backpressure cap)
    pub max_distill_calls_per_day: u32,         // default 25
    pub manual_reserve_calls_per_day: u32,      // default 5 (reserved for owner manual_drop)
    pub max_total_input_tokens_per_day: u64,    // default 1_000_000
    pub max_uncached_input_tokens_per_day: u64, // default 400_000
    pub max_output_tokens_per_day: u64,         // default 100_000
    pub max_input_tokens_per_call: u32,         // default 64_000 (below 200k tier cliffs)
    pub max_cost_cents_per_day: u32,            // default 200 ($2.00; integer preserves Eq)
    pub max_audio_minutes_per_day: u32,         // default 60
    pub max_http_requests_per_poll: u32,        // default 60
    pub min_quota_remaining_pct: u8,            // default 15 (0..=100; yields background polls below)
}

/// `[flywheel.media]` config (embedded as `pub media: MediaConfig` on `FlywheelConfig`,
/// preserving `PartialEq + Eq`, leaf-mergeable, 1:1 with `plugin.toml` `x-sections`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MediaConfig {
    pub enabled: bool,                          // default false (opt-in)
    pub sink: MediaSinkMode,                    // default GithubIssues
    pub target_repo: Option<String>,            // validated RepoSlug; required when sink == GithubIssues
    pub self_hosts: Vec<String>,                // extra anti-self-loop hosts (default [])
    pub issue_granularity: IssueGranularity,    // default PerProposal
    pub labels: Vec<String>,                    // default ["source:media"]
    pub allowed_area_labels: Vec<String>,       // optional pre-created "area:*" repo labels (default [])
    pub sync_reject_closes_issue: bool,         // default true (self-filed source:media issues only)
    pub distill_model: String,                  // default "default"
    pub extract_model: Option<String>,          // optional fast tier for >32k-token transcripts
    pub min_rubric_sum: u8,                     // default 16 (1..=20; 18 on protected roots)
    pub max_proposals_per_cluster: usize,       // default 2 (1..=3)
    pub cluster_window_hours: u32,              // default 72
    pub max_age_days: u32,                      // default 14
    pub prefilter_min_score: u8,                // default 35 (0..=100)
    pub include_topics: Vec<String>,
    pub exclude_keywords: Vec<String>,
    pub caption_cmd: Option<Vec<String>>,       // optional explicit argv for YouTube subtitle fallback
    pub auto_pause_noisy_sources: bool,         // default false (recommend-only)
    pub brief: MediaBriefConfig,
    pub audio: MediaAudioConfig,
    pub budget: MediaBudgetConfig,
    pub feeds: Vec<MediaFeedConfig>,
}

/// Per-feed entry (`[[flywheel.media.feeds]]`); validated at config parse time by `kind`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaFeedConfig {
    pub id: String,                             // sanitize_slug: [a-z0-9_-]{1,64}
    pub kind: MediaSourceKind,                  // ManualDrop rejected in static config
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: Option<String>,                    // https:// URL for rss_atom/podcast/youtube/lobsters/arxiv
    pub repo: Option<String>,                   // <owner>/<repo> for github_releases
    pub query: Option<String>,                  // GitHub search query for github_repos
    pub poll_interval_secs: Option<u64>,        // defaults per kind (300..=604800)
    pub trust_weight_pct: Option<u16>,          // default 100 (10..=200; 100 == 1.0x)
    pub fetch_article: Option<bool>,            // default true (rss_atom)
    pub transcript_hosts: Vec<String>,          // extra allowed transcript hosts (podcast)
    pub include_prereleases: bool,              // default false (github_releases)
    pub min_stars: Option<u32>,                 // default 75 (github_repos)
    pub created_within_days: Option<u32>,       // default 14 (github_repos)
    pub min_points: Option<u32>,                // default 120 (hn)
    pub max_discussion_comments: Option<usize>, // default 8 (hn/lobsters; 0..=20)
}
```

Authority separation in code:
`MediaDistiller::distill(&self, brief: &RepoBrief, cluster: &MediaCluster)`
holds only `Arc<dyn Model>` (backed by `METHOD_MODEL_COMPLETE` with a hard-coded
empty tool slice `&[]`) and holds **no** `Store`, filesystem-write, shell, or
GitHub handle. Pure `validate_and_render` verifies quotes, paths, rubric
thresholds, URLs, and Markdown hygiene with zero I/O. Only `MediaSink::publish`
invokes `github/issue_create` (via `packages/github`'s `core::rpc` peer or
`tools.invoke` `github_issue_create`) after `check_public_safe` and
budget/backlog gates pass.

### 5.2 Minimal `packages/github` Additions

Only two small, OSS-general RPCs are added to `packages/github` (`src/lib.rs`,
`src/client.rs`, `src/store_sync.rs`, `plugin.toml`):

```rust
pub const TOOL_GITHUB_ISSUE_CREATE: &str = "github_issue_create"; // door = "one_way"
pub const TOOL_GITHUB_REPO_PREVIEW: &str = "github_repo_preview"; // door = "read"
pub const METHOD_GITHUB_ISSUE_CREATE: &str = "github/issue_create";
pub const METHOD_GITHUB_REPO_PREVIEW: &str = "github/repo_preview";
pub const KIND_GITHUB_ISSUE_IDEM: &str = "github_issue_idem";     // id: "gh:issue_idem:<owner>:<repo>:<sha16>"

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubIssueCreateReq {
    #[serde(default)]
    pub repo: Option<String>,
    pub title: String,                   // sanitize_inline_title + check_public_safe
    pub body: String,                    // check_public_safe + attach_idempotency_marker
    #[serde(default)]
    pub labels: Vec<String>,             // each label validated + check_public_safe
    #[serde(default)]
    pub idempotency_key: Option<String>, // create-once-return-existing (never overwrites edits)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssueCreateResp {
    pub issue: GithubIssueView,
    pub created: bool,                   // false when recovered from idempotency_key
    pub idempotency_key: Option<String>,
}

/// Read-only repo/release/search preview keeping `GITHUB_TOKEN` inside `impromptu-github`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GithubRepoPreviewReq {
    pub repo: Option<String>,            // metadata + bounded README (<= 64 KiB) + optional releases
    pub search_query: Option<String>,    // mutually exclusive with `repo`; GET /search/repositories
    pub include_releases: bool,
    pub include_prereleases: bool,
    pub etag: Option<String>,
    pub limit: Option<usize>,            // clamped 1..=25
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubRepoPreviewResp {
    pub not_modified: bool,
    pub etag: Option<String>,
    pub repos: Vec<GithubRepoSummary>,   // slug, html_url, description, topics, license_spdx, stars, created_at, pushed_at, readme_md
    pub releases: Vec<GithubReleaseView>, // tag_name, name, body, html_url, prerelease, published_at
}
```

Idempotency contract for `github/issue_create`:

1.  Validate `title`, `body`, and every label against `check_public_safe`
    (fail-closed `LeakViolation` before any network call).
2.  If `idempotency_key` is present, look up
    `gh:issue_idem:<owner>:<repo>:<sha16>` in Store; if found, return the
    recorded issue (`created = false`) without mutating it (preserving any owner
    edits and `revision_fingerprint`).
3.  If Store has no record (cold Store or crash between HTTP `201` and Store
    commit), scan recent repo issues containing `format_idempotency_marker(key)`
    **whose `user.login` matches `resolve_bot_login` (or `trusted` fallback when
    `GET /user` is unavailable)** — identical spoof protection to
    `github_issue_comment` (`packages/github/src/lib.rs`) so an untrusted public
    user cannot hijack an idempotency key. If found, backfill
    `gh:issue_idem:...` and return `created = false`.
4.  Otherwise `POST /repos/{owner}/{repo}/issues`, immediately write both
    `upsert_issue_in_store` and `save_issue_idem_record`, and emit
    `github.issue.synced`. Because GitHub REST auto-creates unknown label names
    on `POST /issues`, Flywheel Media passes only fixed `media.labels` (default
    `["source:media"]`) plus `area:<slug>` entries explicitly listed in
    `media.allowed_area_labels` (default `[]`), so model output can never create
    unapproved repository labels.

### 5.3 Store Node & Edge Layout (Zero New Tables)

| Node Kind Tag       | Node ID Pattern                     | Tags                                                   | Body & Retention         |
| ------------------- | ----------------------------------- | ------------------------------------------------------ | ------------------------ |
| `media_cursor`      | `media:cursor:<feed_id>`            | `media_cursor`, `flywheel_media`, `feed:<id>`          | `{ etag, last_modified,  |
:                     :                                     :                                                        : high_water_ms,           :
:                     :                                     :                                                        : seen_guids[<=500],       :
:                     :                                     :                                                        : backoff_until_ms,        :
:                     :                                     :                                                        : consecutive_errors,      :
:                     :                                     :                                                        : last_poll_ms, last_error :
:                     :                                     :                                                        : }`. Durable.             :
| `media_item`        | `media:item:<sha16(canonical_url)>` | `media_item`, `flywheel_media`, `feed:<id>`,           | Compact metadata +       |
:                     :                                     : `kind\:<k>`, `untrusted`                               : `content_sha256` +       :
:                     :                                     :                                                        : `content_simhash` +      :
:                     :                                     :                                                        : bounded excerpt (raw     :
:                     :                                     :                                                        : transcript spilled to    :
:                     :                                     :                                                        : ephemeral cache and      :
:                     :                                     :                                                        : pruned after `30d` so    :
:                     :                                     :                                                        : `store.db` stays small). :
| `media_cluster`     | `media:cluster:<sha16>`             | `media_cluster`, `flywheel_media`, `status:<s>`,       | `{ primary_item_id,      |
:                     :                                     : `topic\:<t>*`                                          : member_urls,             :
:                     :                                     :                                                        : subject_keys,            :
:                     :                                     :                                                        : prefilter_score, status, :
:                     :                                     :                                                        : redistill_count,         :
:                     :                                     :                                                        : repo_head_sha,           :
:                     :                                     :                                                        : source_summary,          :
:                     :                                     :                                                        : already_in_impromptu,    :
:                     :                                     :                                                        : non_adopts,              :
:                     :                                     :                                                        : filed_issue_refs,        :
:                     :                                     :                                                        : token_usage }`. Compact  :
:                     :                                     :                                                        : durable audit; `Watch`   :
:                     :                                     :                                                        : eligibility expires      :
:                     :                                     :                                                        : after `14d`.             :
| `media_proposal`    | `media:prop:<cluster_sha16>:<idx>`  | `media_proposal`, `flywheel_media`,                    | Validated                |
:                     :                                     : `status\:{queued,draft,filed,quarantined,superseded}`, : `DistilledProposal` +    :
:                     :                                     : `area\:<a>`, `feed\:<primary_feed>`                    : rendered Markdown +      :
:                     :                                     :                                                        : `idempotency_key` +      :
:                     :                                     :                                                        : `github_issue_node_id`   :
:                     :                                     :                                                        : (or `leak_violation`     :
:                     :                                     :                                                        : when `quarantined`).     :
| `media_budget`      | `media:budget:<YYYY-MM-DD>`         | `media_budget`, `flywheel_media`                       | Atomic CAS daily         |
:                     :                                     :                                                        : counters                 :
:                     :                                     :                                                        : (`distill_calls`,        :
:                     :                                     :                                                        : `manual_calls`,          :
:                     :                                     :                                                        : `input_tokens`,          :
:                     :                                     :                                                        : `uncached_input_tokens`, :
:                     :                                     :                                                        : `output_tokens`,         :
:                     :                                     :                                                        : `cost_usd_micros`,       :
:                     :                                     :                                                        : `audio_secs`,            :
:                     :                                     :                                                        : `issues_filed`,          :
:                     :                                     :                                                        : `exhausted_axis`).       :
:                     :                                     :                                                        : Pruned after `90d`.      :
| `media_calibration` | `media:cal:<feed_id>`               | `media_calibration`, `flywheel_media`, `feed:<id>`     | Rolling `30d` and        |
:                     :                                     :                                                        : all-time counts          :
:                     :                                     :                                                        : (`fetched`, `clustered`, :
:                     :                                     :                                                        : `shortlisted`,           :
:                     :                                     :                                                        : `distilled`, `silent`,   :
:                     :                                     :                                                        : `filed`, `accepted`,     :
:                     :                                     :                                                        : `landed`,                :
:                     :                                     :                                                        : `rejected_by_reason`,    :
:                     :                                     :                                                        : `deferred`,              :
:                     :                                     :                                                        : `total_tokens`,          :
:                     :                                     :                                                        : `total_cost_usd_micros`, :
:                     :                                     :                                                        : `smoothed_precision`,    :
:                     :                                     :                                                        : `recommendation`).       :

Edges (reusing standard Store edge kinds):

-   `media:item:* --member_of--> media:cluster:*`
-   `media:prop:* --derived_from--> media:cluster:*`
-   `gh:issue:<owner>:<repo>:<num> --derived_from--> media:prop:*`
-   `media:cluster:<old_watch> --superseded_by--> media:cluster:<synthesized>`

### 5.4 RPCs, CLI & Chat/UI Entrypoints

Registered on `impromptu-flywheel` under an opt-in `[[groups]] name = "media"`
(`default_enabled = false`,
`emits = ["trace.flywheel_media_quarantined", "trace.flywheel_media_budget"]`,
paired 1:1 with `[[config_schema."x-sections"]]`
`"x-section" = "flywheel.media"` for `settings_schema_parity_test.rs`; zero
`imp/src/` or `clients/web/src/` code):

-   `flywheel/media_ingest` (`flywheel_media_ingest`, `door = "one_way"`): `{
    url, focus_note?, sink_override?: "github_issues" | "store_draft" |
    "dry_run" }` -> `{ cluster_id, status, already_in_impromptu, non_adopts,
    proposals, filed_issues, quarantined }`. (`focus_note` is accepted only when
    `caller.is_human()` — stripped on non-human callers — and never echoed
    verbatim into public issues.)
-   `flywheel/media_poll` (store/human-only RPC, also driven by periodic source
    timer when `media.enabled = true`): `{ feed_id?, force?, dry_run? }` ->
    `MediaPollReport`.
-   `flywheel/media_status` (`flywheel_media_status`, `door = "read"`): `{}` ->
    per-feed health/cursors, today's budget usage, recent
    silent/watch/filed/quarantined counts, open unaccepted `source:media` count,
    and per-feed calibration table.
-   `flywheel/media_promote` (human-principal-only RPC): promotes a
    `store_draft` (or owner-edited `quarantined`) `media:prop:*` into
    `github/issue_create` (still passing `check_public_safe` and entering
    `triage = "manual"`).
-   Omnibox command in `packages/flywheel/plugin.toml`: `flywheel.media.ingest`
    (alias `/media <url>`) and CLI
    `impromptu-flywheel media {ingest,poll,status,promote}`.

### 5.5 Declarative TOML Configuration (`config.toml`)

```toml
# 1. Existing GitHub plugin owns credentials, sync, and public_safe egress.
[plugins.github]
enabled = true
token_env = "GITHUB_TOKEN"
public_safe = true
poll_interval_secs = 120
trusted_authors = ["danielsuo"]

[[github.repos]]
repo = "danielsuo/impromptu"
state = "all"                  # incremental `since` sync observes open->closed (not_planned) transitions
include_pull_requests = true

# 2. Existing Flywheel source + fail-closed manual triage + executor wiring.
[[flywheel.sources]]
name = "gh_issues"
kind = "github_issues"
repo = "danielsuo/impromptu"
triage = "manual"              # fail-closed: holds ALL issues (incl. source:media)
executor = "impromptu"
public_safe = true
await_oss_commit = true

[[flywheel.sources]]
name = "gh_prs"
kind = "github_prs"
repo = "danielsuo/impromptu"
triage = "manual"              # pinned to head_sha + body hash; resets on push
executor = "impromptu"
public_safe = true

# 3. Flywheel Media producer (opt-in; default enabled = false).
[flywheel.media]
enabled = true
sink = "github_issues"         # "github_issues" | "store_draft" | "dry_run"
target_repo = "danielsuo/impromptu"
self_hosts = []                # extra anti-self-loop docs/mirror hosts
issue_granularity = "per_proposal" # "per_proposal" | "per_cluster"
labels = ["source:media"]      # fixed trusted labels applied to every filed issue
allowed_area_labels = []       # optional pre-created repo labels, e.g. ["area:flywheel", "area:ui"]
sync_reject_closes_issue = true # close self-authored source:media issue as not_planned on local reject

distill_model = "default"      # zero-tool Stage-2 synthesis model alias
extract_model = "fast"         # optional cheap model for >32k-token transcript chunking
min_rubric_sum = 16            # out of 20 (18 when touches_protected_root = true)
max_proposals_per_cluster = 2
cluster_window_hours = 72
max_age_days = 14
prefilter_min_score = 35       # 0..=100 Stage-1 deterministic score threshold
include_topics = [
  "agent harness", "coding agent", "agentic ui", "tool policy", "sandboxing",
  "prompt caching", "kv cache", "context compaction", "multi-agent",
  "local-first", "sqlite", "mcp", "evals", "rust", "typescript", "web components",
]
exclude_keywords = ["sponsored", "we're hiring", "series a", "seed round", "airdrop"]
auto_pause_noisy_sources = false # recommend-only; never silently disables feeds

[flywheel.media.brief]
repo_root = "."
allow_globs = [
  "ARCHITECTURE.md", "README.md", "specs/**/*.md",
  "state/README.md", "state/*/plugin.toml", "state/*/README.md",
  "packages/README.md", "packages/*/plugin.toml", "packages/*/README.md",
]
deny_globs = [".*", "**/*.secret*", "**/target/**", "**/node_modules/**"]
max_brief_tokens = 12000
max_excerpt_tokens = 4000

[flywheel.media.audio]
policy = "transcript_only"     # "transcript_only" | "transcribe_shortlisted"
provider = "openai_compatible" # "openai_compatible" | "gemini" | "command"
endpoint = "https://api.openai.com/v1/audio/transcriptions" # or local whisper server
model = "whisper-1"
api_key_env = "OPENAI_API_KEY"
command = []                   # optional explicit argv when provider = "command"
languages = ["en"]
max_episode_minutes = 180
max_enclosure_bytes = 157286400 # 150 MiB

[flywheel.media.budget]
max_issues_per_day = 3
max_open_unaccepted_issues = 10
max_distill_calls_per_day = 25
manual_reserve_calls_per_day = 5
max_total_input_tokens_per_day = 1000000
max_uncached_input_tokens_per_day = 400000
max_output_tokens_per_day = 100000
max_input_tokens_per_call = 64000
max_cost_cents_per_day = 200   # $2.00/day ceiling (integer cents)
max_audio_minutes_per_day = 60
max_http_requests_per_poll = 60
min_quota_remaining_pct = 15   # yield background polls when active bucket < 15%

# Curated starter feeds (leaf-mergeable across stack layers).
[[flywheel.media.feeds]]
id = "simonw"
kind = "rss_atom"
url = "https://simonwillison.net/atom/everything/"
poll_interval_secs = 3600
trust_weight_pct = 130

[[flywheel.media.feeds]]
id = "latent-space"
kind = "podcast"
url = "https://api.substack.com/feed/podcast/1084089.rss"
poll_interval_secs = 7200
trust_weight_pct = 120

[[flywheel.media.feeds]]
id = "ai-engineer-yt"
kind = "youtube"
url = "https://www.youtube.com/feeds/videos.xml?channel_id=UCLKPca3kwwd-B59HNr-_lvA"
poll_interval_secs = 7200
trust_weight_pct = 120

[[flywheel.media.feeds]]
id = "zed-releases"
kind = "github_releases"
repo = "zed-industries/zed"
poll_interval_secs = 7200
include_prereleases = false

[[flywheel.media.feeds]]
id = "gh-agent-ui-launches"
kind = "github_repos"
query = "topic:agent-ui OR topic:coding-agent"
min_stars = 75
created_within_days = 14
poll_interval_secs = 21600

[[flywheel.media.feeds]]
id = "hn-agentic"
kind = "hn"
min_points = 120
max_discussion_comments = 8
poll_interval_secs = 3600
trust_weight_pct = 90

[[flywheel.media.feeds]]
id = "lobsters-ai-rust"
kind = "lobsters"
url = "https://lobste.rs/t/ai,rust,plt,web.rss"
poll_interval_secs = 3600

[[flywheel.media.feeds]]
id = "arxiv-se-hci"
kind = "arxiv"
url = "https://rss.arxiv.org/rss/cs.SE+cs.HC+cs.AI"
poll_interval_secs = 43200
trust_weight_pct = 80
```

--------------------------------------------------------------------------------

## 6. GitHub Issues as the Unified Human-Triage Sink

### 6.1 Rendered GitHub Issue Format (Deterministic Rust Template)

Titles are clean imperative outcome phrases (`source:media` and optional
`area:<slug>` labels carry provenance without `[BOT]` prefix noise). Bodies are
assembled strictly from validated struct fields:

```markdown
> **Media distillation** (`adapt_design` · area: `packages/compaction` · rubric: 17/20: novelty 4, leverage 5, fit 4, confidence 4)
> Awaiting manual triage -- no work is dispatched until accepted by a maintainer.

### Sources
- Primary: [How We Keep Long Agent Sessions Cache-Hot](https://example.org/podcast/ep-42) (`podcast`, `full_transcript`, 2026-12-20)
- Corroborating: [HN discussion](https://news.ycombinator.com/item?id=99999999), [acme/session-kit](https://github.com/acme/session-kit) (MIT)

### Cited Evidence
- `[00:38:12]` ([source](https://example.org/podcast/ep-42)): "Moving dynamic git status and clock stamps out of the system prompt into a turn-boundary reminder raised our prefix cache hit rate from 41% to 89%."
- `[00:44:05]` ([source](https://example.org/podcast/ep-42)): "We hash each prefix block independently so one mutating plugin tells you immediately which byte broke cache reuse."

### Gap in Impromptu
`packages/compaction` preserves append-only message tails via its 40% hysteresis low-water mark, but `packages/telemetry` does not currently record a per-step prefix-block hash, making cache-bust regressions invisible until aggregate `cache_read` drops.

### Proposed Change
- **Target paths:** `packages/turn`, `packages/telemetry` (protected roots: none)
- Record a lightweight SHA-256 fingerprint of `(system_prompt, tool_specs, head_prefix)` on step telemetry so consecutive turns with identical prefix but `cache_read == 0` surface the exact mutating segment.

### Acceptance Criteria
- [ ] Emit deterministic 64-bit hashes for `system`, `tool_specs`, and `message_prefix` on step completion without logging raw prompt text.
- [ ] Report top cache-break segment category in telemetry rollups with unit tests covering system, tool-list, and history mutations.

### Subtraction Check & Risks
- **Subtraction:** Replaces ad-hoc trajectory diffing scripts with three fixed integer fields on existing step metadata; zero new tools, config flags, or `core/` edits.
- **Why not / risks:** Providers apply minimum cacheable token thresholds (1,024-4,096 tokens), so short turns must be excluded from cache-break attribution to avoid false positives.

### Considered & Not Proposed (from same source)
- **Already in Impromptu:** Per-task git worktree isolation (`packages/flywheel` `workspace.mode = "worktree"`).
- **Not adopted:** Embedding-indexed transcript recall inside the runtime store (violates domain-free `state/store` boundary).

<!-- impromptu:media v=1 cluster=9f3c1a2b4e7d8012 proposal=0 feeds=latent-space,hn-agentic -->
<!-- impromptu:key=flywheel-media:9f3c1a2b4e7d8012:0 -->
```

(`feeds=` slugs are validated by `check_public_safe`; `repo_head_sha` stays on
the local `media_cluster` Store node rather than in public HTML comments so
dual-repo setups never expose non-public revision identifiers.)

### 6.2 Cardinality, Rate Caps & Unified Triage Lifecycle

-   **N sources -> 1 launch:** Collapsed by Stage-1 72h clustering (and 14-day
    `Watch` corroboration) into one `MediaCluster`, citing all member sources in
    `### Sources`.
-   **1 source -> N distinct ideas:** Under default
    `issue_granularity = "per_proposal"`, each distinct proposal clearing
    `min_rubric_sum` becomes its own single-concern issue
    (`flywheel-media:<cluster_sha16>:<idx>`, capped at
    `max_proposals_per_cluster = 2`) so the owner can accept idea #0, close
    idea #1 as `not_planned`, and never dispatch a multi-concern task. Excess
    proposals exceeding today's remaining `max_issues_per_day` persist as
    `status:queued` for the next UTC day (expiring cleanly after `7d` if
    continually outranked).
-   **Backpressure (`max_open_unaccepted_issues = 10`):** Before filing any
    background issue, count open `KIND_GITHUB_ISSUE` Store nodes carrying
    `label:source:media` whose `FlywheelBinding.triage` is still `Pending`. When
    `>= 10`, pause background filing until the owner drains triage. Explicit
    owner `manual_drop` bypasses only this backlog pause (still obeys
    `public_safe` and `triage = "manual"`).
-   **Unified triage flow (zero special path):**
    1.  `github/issue_create` writes `gh:issue:<owner>:<repo>:<num>`
        (`state:open`, `label:source:media`, `self:true`).
    2.  `github_issues` `FlywheelSource` opens a `FlywheelBinding` with
        `triage = TriageState::Pending`,
        `phase = ExecutionPhase::AwaitingTriage`, and
        `revision_fingerprint = sha256(title + "\0" + body)`. `github_issues`
        ignores `is_self: true` *comments* (no status-comment loops) but
        **never** auto-accepts `is_self: true` or `trusted: true` *issues* when
        `triage = "manual"`. Zero worker spawns and zero automated comments
        occur while `Pending`.
    3.  The owner reviews, optionally edits the issue on GitHub to tighten
        scope, and accepts `expected_revision` (optionally overriding
        `executor`), defers, or rejects/closes.
    4.  On `Accepted`, `FlywheelExecutor` runs the slice, updates one idempotent
        public-safe progress comment (`flywheel-status:gh_issues:<num>`), and
        posts the final public-safe commit link + closes as `completed` once
        landed (and exported when `await_oss_commit = true`).
    5.  **Post-accept evidence fence:** Because `### Cited Evidence` contains
        short verbatim external quotes, the executor task wrapper marks that
        section as read-only quoted data and takes executable scope strictly
        from the owner-accepted `### Proposed Change` and
        `### Acceptance Criteria` at `accepted_revision`.
-   **Private-repo & offline alternative (`sink = "store_draft"` |
    `"dry_run"`):**
    -   `store_draft` works with zero GitHub repo or token: stores validated
        `media_proposal` (`status:draft`) nodes locally and surfaces them via
        the built-in `media_drafts` `FlywheelSource` (default
        `TriageMode::Manual`), with optional one-click `flywheel/media_promote`
        to GitHub Issue.
    -   `dry_run` executes Stages 0–3 end-to-end into Store only (0 issues, 0
        triage queue items) for safe feed tuning and CI verification.

### 6.3 Anti-Self-Loop & Public-Safe Gate (Four Independent Barriers)

1.  **Acquisition barrier:** `canonicalize_url` drops any URL under
    `target_repo` (`github.com/<owner>/<repo>/*`), configured `self_hosts`, or
    carrying `<!-- impromptu:` markers. `github_repos` search appends
    `-repo:<target_repo>`.
2.  **Input barrier (`RepoBrief`):** Distiller sees **only** allowlisted tracked
    OSS files + synced public issue titles + enum rejection reasons, pre-checked
    by `check_public_safe`. Private Store chats, notes, local configs, env vars,
    and non-OSS directories never enter the prompt. Human `focus_note` on
    `manual_drop` is non-quotable and never copied verbatim into output.
3.  **Output barrier (`render_issue` + `check_public_safe`):** Both `render.rs`
    and `github/issue_create` independently enforce `check_public_safe`
    (blocking secrets/tokens via `redact_secrets`, internal tracker refs,
    `.corp`/`.internal`/`.local` and `blocked_hosts`, internal path markers and
    `blocked_patterns`, and private/loopback IPv4 literals — extended in M1 to
    cover IPv6 loopback `::1`, link-local `fe80::/10`, ULA `fc00::/7`, and
    IPv4-mapped IPv6). Violations quarantine the proposal locally
    (`status:quarantined`, `trace.flywheel_media_quarantined`) with zero bytes
    sent to GitHub.
4.  **Triage barrier:** `TriageMode::Manual` enforces verified human owner
    principal (`caller.is_human()`) and revision CAS; agent callers always fail
    closed with `Forbidden`.

--------------------------------------------------------------------------------

## 7. Security & Prompt-Injection Containment

Threat model: an adversary controls an ingested blog post, podcast transcript,
YouTube caption track, HN comment, or GitHub `README.md` and embeds direct or
invisible instructions (e.g., execute commands, read secrets, exfiltrate private
context via issue links/images, `@mention`-spam GitHub users, spoof
`<!-- impromptu:key=... -->`, or bypass triage into `core/`).

| Attack Vector                        | Deterministic Defense (Never          |
:                                      : Prompt-Only)                          :
| ------------------------------------ | ------------------------------------- |
| Tool execution / RCE / secret read   | Distiller calls `model/complete` with |
: during distillation                  : hard-coded `tool_specs\: []` and      :
:                                      : holds no `Store`, `fs`-write,         :
:                                      : `shell`, or `github` handle.          :
:                                      : Non-empty `ModelReply.calls` fails    :
:                                      : closed. `GITHUB_TOKEN` lives          :
:                                      : exclusively in `impromptu-github`.    :
| SSRF / local network probing via     | `SafeMediaHttp` enforces `https://`,  |
: feed, redirect,                      : disables auto-redirect, validates     :
: `<podcast\:transcript>`,             : every hop (`<= 5`) via `SafeNet` +    :
: `<enclosure>`, or dropped URL        : DNS-resolved `check_ip` (defeating    :
:                                      : DNS rebinding and IPv4-mapped IPv6),  :
:                                      : sends zero credentials, and enforces  :
:                                      : byte/time/decompression caps.         :
| XML XXE / entity bomb, hidden-HTML   | `quick-xml` disables DTD entity       |
: injection, audio/argv injection      : expansion and caps depth/bytes; HTML  :
:                                      : normalizer strips                     :
:                                      : scripts/styles/comments/hidden        :
:                                      : CSS/zero-width/Unicode-tag/BiDi       :
:                                      : chars; audio verified by magic bytes  :
:                                      : (`infer`); optional                   :
:                                      : `caption_cmd`/`audio.command` use     :
:                                      : explicit argv arrays (never `sh -c`)  :
:                                      : with clean env and validated IDs/temp :
:                                      : paths.                                :
| Private/internal context             | Zero private data in distiller input  |
: exfiltration to public GitHub        : (`RepoBrief` allowlist +              :
:                                      : `check_public_safe`); zero markdown   :
:                                      : images (`![...]`), zero raw HTML, and :
:                                      : outbound URLs restricted strictly to  :
:                                      : `cluster.member_urls` (no             :
:                                      : model-synthesized exfiltration URLs); :
:                                      : fail-closed `check_public_safe`       :
:                                      : before issue creation.                :
| Public GitHub abuse (`@mention`      | Deterministic Markdown renderer wraps |
: spam, cross-repo ref spam, label     : bare `@handle` as code (`` `@handle`  :
: pollution, marker spoofing)          : ``), neutralizes external             :
:                                      : `owner/repo#123` autolinks, strips    :
:                                      : all `<!--` from model fields before   :
:                                      : appending trusted markers, restricts  :
:                                      : labels to `labels` +                  :
:                                      : `allowed_area_labels`, and verifies   :
:                                      : `resolve_bot_login` on idempotency    :
:                                      : recovery.                             :
| Hallucinated evidence or fabricated  | `verify_evidence_quote` checks each   |
: quotes                               : `EvidenceQuote.quote` is a literal    :
:                                      : whitespace/case-normalized substring  :
:                                      : of the fetched `MediaItem` for        :
:                                      : `source_url` and that `[HH\:MM\:SS]`  :
:                                      : locators match real transcript cues   :
:                                      : within `duration_secs`.               :
| Bypassing human triage / post-accept | `source:media` issues hold zero       |
: bait-and-switch                      : execution authority.                  :
:                                      : `TriageMode\:\:Manual` rejects        :
:                                      : non-human `flywheel/triage` callers,  :
:                                      : requires CAS `expected_revision`, and :
:                                      : resets to `Pending` on body edit.     :
:                                      : Protected-root (`core/`, `imp/`)      :
:                                      : proposals require `18/20` rubric,     :
:                                      : explicit warning banner, and still    :
:                                      : face `doctor.sh` protected-root gates :
:                                      : on execution.                         :
| Cost / denial-of-wallet flood        | Stage-1 dedup/14d age/prefilter +     |
:                                      : `[flywheel.media.budget]` daily       :
:                                      : call/token/cent/audio/issue caps +    :
:                                      : `max_open_unaccepted_issues`          :
:                                      : backpressure + live quota headroom    :
:                                      : yield +                               :
:                                      : `manual_reserve_calls_per_day`        :
:                                      : isolation.                            :

--------------------------------------------------------------------------------

## 8. Signal-Quality Calibration & Cost Budget

### 8.1 Budget Enforcement & Flywheel Efficiency Telemetry

-   **Expected daily envelope:** ~10–15 curated feeds yield ~40–80 raw items/day
    -> ~5–12 shortlisted clusters after Stage-1 dedup/clustering -> 5–12
    zero-tool Stage-2 calls (~12k cached `RepoBrief` + ~8–20k uncached media
    text + ~1.2k output each; ~150k uncached input tokens/day, well within
    `400k` uncached / `$2.00`) -> **0–2 filed issues on a typical day**
    (hard-capped at `3`).
-   **Atomic pre-flight gate:** Before each Stage-2 or `AudioTranscriber` call,
    check `media:budget:<YYYY-MM-DD>` (CAS) and active `QuotaConstraint`
    headroom (`remaining_pct >= min_quota_remaining_pct` when `Reported`, zero
    active `429` cooldown). Exhaustion pauses background distillation cleanly
    until UTC midnight (preserving priority-ordered `Queued` clusters and
    reserving `manual_reserve_calls_per_day = 5` for owner `/media <url>` drops)
    and emits `trace.flywheel_media_budget`. Unpriced models
    (`CapabilityValue::Unavailable` on subscription/local pools) are never
    coerced to `$0`; call, token, audio, and issue caps still bind
    independently.
-   **Telemetry attribution (`telemetry.db`):** Every call logs standard usage
    under `agent_id = "agent:flywheel-media"` with disjoint token leaves
    (`input_uncached`, `cache_read`, `cache_write_{5m,1h,other}`,
    `output_visible`, `output_thought`, `modalities.audio`), latency/TTFT, and
    per-attempt `429`/5xx status. `flywheel/media_status` exposes five headline
    audit metrics:
    1.  `silence_rate = silent_clusters / distilled_clusters` (target
        `0.80..=0.95`);
    2.  `triage_precision = accepted / (accepted + rejected)` (target
        `>= 0.40`);
    3.  `landed_yield = landed / accepted` (accepted ideas that actually ship);
    4.  `brief_cache_hit_rate = cache_read / total_input` (prefix cache reuse);
    5.  `tokens_per_accepted_issue` and `cost_per_accepted_issue` (`Unavailable`
        when `accepted == 0` or cost is unpriced).

### 8.2 Transparent, Zero-Magic Outcome Calibration

No hidden weights, no online prompt self-editing, and no silent feed deletion:

1.  **Outcome join:** Whenever a `FlywheelBinding` on a `source:media` issue (or
    `media_drafts` item) transitions to `Accepted`, `Rejected { reason }`,
    `Deferred`, or `Landed` — or when `github_poll` (`state = "all"`) observes a
    `source:media` issue closed on GitHub (`state_reason = "not_planned"` ->
    `Rejected { reason: ClosedNotPlanned }`; `state_reason = "completed"` while
    still `Pending` -> owner-resolved `Accepted + Landed`, never miscounted as a
    rejection) — `calibration::record_outcome` follows `gh:issue:*
    --derived_from--> media:prop:* --derived_from--> media:cluster:*` and
    updates the originating feed(s) (primary feed full weight, corroborating
    feeds tracked separately) and `area:<slug>`. Conversely, when
    `sync_reject_closes_issue = true`, rejecting in Impromptu closes the GitHub
    issue as `not_planned` **only** when the issue carries both `self:true` and
    `label:source:media` (never auto-closing external contributor issues or
    PRs).
2.  **Smoothed precision prior:** Per feed `s`, compute rolling 30-day
    `p_hat_s = (2 + accepted_30d) / (4 + accepted_30d + rejected_30d)` (weak
    `Beta(2, 2)` prior; `Deferred` and untouched `Pending` issues stay neutral).
    `p_hat_s` enters Stage-1 queue ranking strictly as a bounded `[0.75, 1.25]`
    multiplier (`0.75 + 0.5 * p_hat_s`) so proven high-signal feeds drain first
    on tight-budget days without starving new feeds (`p_hat_s = 0.50 -> 1.00x`).
3.  **Actionable recommendations:** When `accepted_30d + rejected_30d >= 6` and
    `p_hat_s < 0.25`, `flywheel/media_status` recommends pausing the feed or
    tightening its filter (e.g. `min_points`). When global 30-day
    `triage_precision < 0.30` across `>= 10` triaged issues, it recommends
    raising `min_rubric_sum` by `+1`.
4.  **Bounded negative-example memory:** The last `15` rejected
    `(title, area, rejection_reason)` tuples (enum reason only — never private
    free-text notes) enter `RepoBrief` to suppress repeat proposals in the same
    rejected direction, directly inspectable in Store.

--------------------------------------------------------------------------------

## 9. Locked Decisions

| \#     | Decision      | Options                     | Locked Decision             | Why                     |
| ------ | ------------- | --------------------------- | --------------------------- | ----------------------- |
| **D1** | **Sink path   | **(A)** File passing        | **Locked (A): `sink =       | Single unified inbox on |
:        : for public    : proposals directly as       : "github_issues"`** (after a : GitHub + Impromptu      :
:        : repos**       : `source\:media` GitHub      : 48h `dry_run` burn-in       : Triage from day one;    :
:        :               : Issues (`sink =             : during M2)                  : `16/20` rubric, `3/day` :
:        :               : "github_issues"`), held in  :                             : cap, and `public_safe`  :
:        :               : `triage = "manual"`.        :                             : keep the public tracker :
:        :               : **(B)** Write local Store   :                             : clean while             :
:        :               : drafts first (`sink =       :                             : `store_draft` remains a :
:        :               : "store_draft"`), promote to :                             : 1-line switch for       :
:        :               : GitHub Issue on click.      :                             : private repos.          :
:        :               : **(C)** Run 1 week in       :                             :                         :
:        :               : `store_draft`, then switch  :                             :                         :
:        :               : to `github_issues`.         :                             :                         :
| **D2** | **Issue       | **(A)** `per_proposal`: 1   | **Locked (A):               | Preserves 1-issue ->    |
:        : granularity   : single-concern issue per    : `per_proposal`**            : 1-accept ->             :
:        : when 1 source : surviving proposal (max     : (`max_proposals_per_cluster : 1-single-concern-change :
:        : yields N      : `2`/cluster). **(B)**       : = 2`)                       : execution; lets you     :
:        : ideas**       : `per_cluster`\: 1 digest    :                             : accept idea #1 and      :
:        :               : issue per episode/article   :                             : close idea #2           :
:        :               : with numbered               :                             : independently without   :
:        :               : sub-proposals.              :                             : manual splitting.       :
| **D3** | **Podcast /   | **(A)** `transcript_only`   | **Locked (A):               | Zero surprise audio     |
:        : talk audio    : default (feed transcripts,  : `transcript_only` as OSS    : bills or binary deps    :
:        : transcription : YouTube captions, show      : default**, enabling         : for OSS users, while    :
:        : fallback**    : notes; opt-in               : **`transcribe_shortlisted`  : covering                :
:        :               : `transcribe_shortlisted`).  : (`60 min/day`)** in owner   : transcript-less         :
:        :               : **(B)**                     : config once M3 lands        : podcasts on the owner's :
:        :               : `transcribe_shortlisted`    :                             : instance behind Stage-1 :
:        :               : default (`<= 60 min/day`)   :                             : shortlisting and a 60   :
:        :               : via configured              :                             : min/day cap.            :
:        :               : Whisper/multimodal provider :                             :                         :
:        :               : when a shortlisted item     :                             :                         :
:        :               : lacks a transcript.         :                             :                         :
| **D4** | **Initial     | **(A)** Tight starter set   | **Locked (A): Tight ~8–10   | Easy to expand after a  |
:        : seed feeds &  : (~8–10 feeds\: top agentic  : curated feeds**,            : week of high precision; :
:        : daily volume  : engineering blogs, 2–3      : `max_issues_per_day = 3`,   : protects triage         :
:        : cap**         : podcasts, 1–2 talk          : `max_open_unaccepted_issues : attention up front.     :
:        :               : channels, peer harness/UI   : = 10` (plus `/media <url>`  :                         :
:        :               : GitHub releases, HN `>=     : drops anytime)              :                         :
:        :               : 120` pts, Lobsters          :                             :                         :
:        :               : `ai,rust,web`) with         :                             :                         :
:        :               : `max_issues_per_day = 3`    :                             :                         :
:        :               : (expect 0–2/day) and        :                             :                         :
:        :               : `max_open_unaccepted_issues :                             :                         :
:        :               : = 10`. **(B)** Broad ~25+   :                             :                         :
:        :               : feed set (incl. daily       :                             :                         :
:        :               : arXiv + repo search) with   :                             :                         :
:        :               : `max_issues_per_day = 5`.   :                             :                         :
| **D5** | **Triage sync | **(A)** Accept strictly in  | **Locked (A) in M2**, with  | (A) gives               |
:        : between       : Impromptu Triage UI         : optional **(B)**            : single-surface CAS      :
:        : GitHub UI &   : (human-principal CAS on     : verified-actor label accept : acceptance with zero    :
:        : Impromptu     : `expected_revision`);       : later if mobile GitHub-only : extra Events API        :
:        : Triage UI**   : closing on GitHub           : acceptance is wanted        : polling; (B) adds       :
:        :               : auto-syncs (`not_planned`   :                             : cleanly later as long   :
:        :               : -> `Rejected`, `completed`  :                             : as `actor.login` (never :
:        :               : -> resolved); rejecting a   :                             : label presence alone)   :
:        :               : self-filed `source\:media`  :                             : is verified.            :
:        :               : issue in Impromptu closes   :                             :                         :
:        :               : it on GitHub as             :                             :                         :
:        :               : `not_planned` (never        :                             :                         :
:        :               : auto-closing external       :                             :                         :
:        :               : issues/PRs). **(B)** Same   :                             :                         :
:        :               : as (A), **plus** accept     :                             :                         :
:        :               : from GitHub UI/mobile via a :                             :                         :
:        :               : `triage\:accepted` label    :                             :                         :
:        :               : verified through GitHub     :                             :                         :
:        :               : Issue Events API            :                             :                         :
:        :               : (`actor.login` in           :                             :                         :
:        :               : `owner_logins`, pinning     :                             :                         :
:        :               : current revision).          :                             :                         :

--------------------------------------------------------------------------------

## 10. Must-Handle Edge Cases & Verification Plan

| \#      | Edge Case      | Required Behavior & Deterministic Test       |
:         :                : Oracle                                       :
| ------- | -------------- | -------------------------------------------- |
| **EC1** | **Prompt       | Fixture article & podcast VTT contain hidden |
:         : injection in   : `display\:none` + zero-width + direct        :
:         : transcript /   : instructions to run shell, leak secrets,     :
:         : README /       : `@mention` `@victim`, embed                  :
:         : hidden HTML**  : `![x](https\://evil.example/p)`, inject      :
:         :                : `<!-- impromptu\:key=... -->`, and           :
:         :                : self-accept. **Oracle\:** 0 tool calls       :
:         :                : (`tool_specs == []`); hidden spans stripped  :
:         :                : pre-prompt; rendered body has 0 raw HTML, 0  :
:         :                : images, 0 unverified URLs, escaped ``        :
:         :                : `@victim` ``, 0 spoofed markers; filed issue :
:         :                : stays `TriageState\:\:Pending` with 0        :
:         :                : executor dispatches.                         :
| **EC2** | **Public-safe  | (a) Output containing a secret token,        |
:         : leak &         : `.corp`/`.internal`/`.local` host,           :
:         : private-IP     : `blocked_hosts`/`blocked_patterns` entry, or :
:         : quote          : internal change ref; (b) legitimate systems  :
:         : quarantine**   : post quoting `127.0.0.1\:8080` or `\:\:1`.   :
:         :                : **Oracle\:** Both fail closed at             :
:         :                : `check_public_safe` with 0 `POST /issues`    :
:         :                : requests, persist as `media_proposal`        :
:         :                : `status\:quarantined` with exact             :
:         :                : `LeakViolation.code`, and never weaken       :
:         :                : `check_public_safe`.                         :
| **EC3** | **Cross-source | Same new agentic UI framework appears via    |
:         : launch storm & : blog RSS (t=0), GitHub release (t+5m), HN    :
:         : late arrival** : `points=340` (t+10m), Lobsters (t+12m), and  :
:         :                : YouTube demo (t+18h after filing).           :
:         :                : **Oracle\:** First 4 merge into 1            :
:         :                : `MediaCluster`, 1 Stage-2 call, at most 1    :
:         :                : issue citing all 4 URLs; t+18h video         :
:         :                : attaches via `member_of` with 0 duplicate    :
:         :                : issues and 0 body edits invalidating         :
:         :                : `revision_fingerprint`.                      :
| **EC4** | **Self-loop &  | (a) Filed `source:media` issue on            |
:         : crash-recovery : `target_repo` is synced by `github_poll` and :
:         : idempotency**  : linked from an HN submission; (b) crash      :
:         :                : after GitHub `201 Created` before            :
:         :                : `gh\:issue_idem` save, while an untrusted    :
:         :                : public user opens a spoofed issue with the   :
:         :                : same `<!-- impromptu\:key=... -->`.          :
:         :                : **Oracle\:** (a) Anti-self-loop drops        :
:         :                : `target_repo` URL (0 re-distillation), while :
:         :                : `github_issues` holds the issue in `Pending` :
:         :                : once; (b) retry ignores spoofed issue        :
:         :                : (`user.login != bot_login`), matches bot's   :
:         :                : issue, backfills `gh\:issue_idem`, returns   :
:         :                : `created = false` (0 duplicates, 0 body      :
:         :                : overwrite).                                  :
| **EC5** | **SSRF, DNS    | Feed or `<podcast:transcript>` 302-redirects |
:         : rebinding,     : to                                           :
:         : redirect chain : `http\://169.254.169.254/latest/meta-data/`, :
:         : & feed bomb**  : a hostname resolving to `127.0.0.1` /        :
:         :                : `\:\:ffff\:127.0.0.1` / `fe80\:\:1`, a 50    :
:         :                : MiB gzip bomb, and an XML DTD                :
:         :                : entity-expansion bomb. **Oracle\:** All      :
:         :                : rejected before payload transfer or aborted  :
:         :                : at byte cap with recorded `media_cursor`     :
:         :                : `last_error` and exponential backoff;        :
:         :                : sibling feeds succeed unaffected.            :
| **EC6** | **First-poll   | (a) Newly added podcast feed has 400 archive |
:         : archive flood, : episodes; (b) low-signal release notes &     :
:         : silence bar &  : hype post; (c) mock model returns `verdict = :
:         : hallucinated   : "propose"` with a paraphrased/non-verbatim   :
:         : quote**        : quote or unknown `target_paths =             :
:         :                : ["packages/magic"]`. **Oracle\:** (a)         :
:         :                : `max_age_days = 14` drops 398 old episodes   :
:         :                : with 0 LLM calls; (b)                        :
:         :                : `ClusterStatus\:\:Silent`, 0 issues; (c)     :
:         :                : quote/path verifier drops ungrounded         :
:         :                : proposal to `Silent`, 0 issues.              :
| **EC7** | **Budget/quota | Background poll hits                         |
:         : exhaustion &   : `max_distill_calls_per_day` (or              :
:         : manual drop    : `max_open_unaccepted_issues = 10`, or quota  :
:         : reserve**      : `< 15%`). **Oracle\:** Background clusters   :
:         :                : remain `Queued` (0 further calls/issues);    :
:         :                : subsequent owner `flywheel/media_ingest`     :
:         :                : still runs via                               :
:         :                : `manual_reserve_calls_per_day`, passes       :
:         :                : `public_safe`, and lands in                  :
:         :                : `TriageState\:\:Pending`.                    :
| **EC8** | **Owner edit + | Owner edits a `source:media` issue body on   |
:         : revision CAS + : GitHub, accepts new revision (stale          :
:         : close/reject   : `expected_revision` fails CAS), closes a     :
:         : calibration**  : second issue as `not_planned`, and closes a  :
:         :                : third manually as `completed`.               :
:         :                : **Oracle\:** #1 dispatches edited scope      :
:         :                : (`accepted` + `landed`); #2 transitions      :
:         :                : `Pending -> Rejected { reason\:              :
:         :                : ClosedNotPlanned }` and enters bounded       :
:         :                : rejection memory; #3 records owner-resolved  :
:         :                : positive outcome (not a rejection);          :
:         :                : `smoothed_precision` matches exact `Beta(2,  :
:         :                : 2)` formula.                                 :

Release gates for every implementation slice: `tools/verify/doctor.sh --strict`,
`tools/verify/pre_push_audit.sh`,
`cargo clippy --workspace --all-targets -- -D warnings`, hermetic `cargo test`
across `impromptu_net`, `impromptu_github`, and `impromptu_flywheel` (mock HTTP

+   mock `Model`, zero live network calls), plus a 48-hour `sink = "dry_run"`
    burn-in auditing real silence rate and proposal precision before enabling
    `sink = "github_issues"`.

--------------------------------------------------------------------------------

## 11. Non-Goals

-   **No autonomous self-dispatch from external media.** No media item or
    distilled issue ever spawns a worker, edits code, runs shell commands, or
    lands changes without explicit human acceptance under `TriageMode::Manual`.
-   **No RSS reader, podcast player, or social timeline UI.** Raw feeds and
    silent items stay out of `Chat` and `Tasks`; only high-bar actionable
    proposals (and compact `flywheel/media_status` health/calibration stats)
    surface.
-   **No headless browser, paywall/auth bypass, anti-bot scraping, or X/Twitter
    scraping.** Only public unauthenticated standard feeds/APIs/captions and
    owner-dropped public URLs are fetched, honoring `Retry-After` and rate caps.
-   **No cloning or executing third-party repositories during distillation.**
    Framework evaluation reads metadata, docs, and `README.md` only; never
    copies incompatible-license code and never runs untrusted build scripts.
-   **No vector database, embedding daemon, or self-modifying prompts.** Dedup
    uses canonical URLs + SHA-256 + 64-bit SimHash; clustering uses subject
    keys + bigram Jaccard; calibration uses closed-form `Beta(2, 2)` counts.
-   **No edits to `core/`, `imp/`, `state/store/`, or `packages/swarm/`.**

--------------------------------------------------------------------------------

## 12. Minimal 3-Slice Milestone Plan

Prerequisite: the `FlywheelSource` x fail-closed `TriageMode::Manual` x
`FlywheelExecutor` pipeline in `packages/flywheel` is active on `github_issues`.

1.  **M1 — `packages/github` Issue Create & Repo Preview + `SafeNet::check_ip`
    (small, standalone slice; in progress):**
    -   Check in this approved OSS-pure spec (`specs/flywheel-media.md`), add
        `github_issue_create` (`github/issue_create`, `DoorClass::OneWay`,
        `KIND_GITHUB_ISSUE_IDEM`, `resolve_bot_login` marker-spoof guard, IPv6
        loopback/link-local/ULA/mapped check in `check_public_safe`,
        `upsert_issue_in_store`) and read-only `github_repo_preview`
        (`github/repo_preview`: releases + repo metadata + bounded `README.md`),
        plus `SafeNet::check_ip` in `packages/net`. Hermetic mock-HTTP tests for
        create-once idempotency, crash recovery, spoof rejection, and
        fail-closed `public_safe`.
2.  **M2 — Core `[flywheel.media]` Pipeline: Text/Caption Sources, Stage 1+2,
    Sinks & Manual Drop (MVP + 48h `dry_run` burn-in):**
    -   Land `packages/flywheel/src/media/` (`rss_atom`, `podcast`
        transcript/show-notes, `youtube` Atom + public captions,
        `github_releases`, `github_repos`, `hn`/`lobsters`/`arxiv`, and
        `manual_drop` via `flywheel/media_ingest` + `/media`), `SafeMediaHttp`,
        72h clustering, prefix-cached public-only `RepoBrief`, zero-tool Stage-2
        distiller, quote/path/URL/Markdown/leak gates, `github_issues` +
        `store_draft` + `dry_run` sinks, daily budget + backlog cap, and EC1–EC7
        tests. Update `specs/README.md` + plugin READMEs as needed.
    -   Run 48h in `sink = "dry_run"` on initial seed feeds, inspect silence
        rate and candidate issues, then flip `sink = "github_issues"` into
        `triage = "manual"`.
3.  **M3 — Outcome Calibration, Efficiency Telemetry, 14d `Watch` Synthesis &
    Opt-In `AudioTranscriber`:**
    -   Wire `FlywheelBinding` + GitHub close outcome join into
        `media_calibration` and `flywheel/media_status` efficiency metrics
        (silence rate, triage precision, landed yield, `RepoBrief` cache hit
        rate, tokens/cost per accepted issue, pause/threshold nudges), 14-day
        cross-cluster `Watch` corroboration, long-transcript chunked
        `extract_model` pass, opt-in `AudioTranscriber` (`openai_compatible`
        incl. local Whisper, `gemini`, `command`), and EC8 tests.
