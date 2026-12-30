# Components: Inputs, Actions, Atoms & Sandboxed Frames

Judgment guide for the **21** input, action, atom, safety, and embed `<imp-*>`
components plus **6** companion helper modules in `clients/web/components/`. For exact
attributes, properties, slots, events, and WebMCP commands, read
`clients/web/dist/llms.txt` and `clients/web/dist/custom-elements.json` — never copy raw schemas
here. Pair with [interactions-and-motion.md](../interactions-and-motion.md) and
[settings-and-forms.md](../purposes/settings-and-forms.md).

## 1. Control & Door Selection

- **Action vs. link vs. pill:** Triggering a command -> `<imp-button>`;
  navigating to a URL -> `<a href>`; clickable/removable filter pill ->
  `<imp-chip>`; read-only status/count pill -> `<imp-badge>`.
- **Boolean vs. choice:** Instant-apply setting -> `<imp-switch>`;
  deferred-submit boolean or multi-select -> `<imp-checkbox>`; single/grouped
  option list -> `<imp-select>` (raw `<select>` is banned); 2–5 view modes ->
  `<imp-tabs>`.
- **Text entry:** Single-line field -> `<imp-input>`; multi-line form field ->
  `<imp-textarea>`; view search/filter -> `<imp-filter-box>`; thread reply with
  drafts/`@`/`/`/attachments -> `<imp-composer>`; workspace prompt/palette ->
  `<imp-omnibox>`.
- **Safety doors (`clients/web/core/doors.ts`):** `read` executes directly; `two-way`
  applies at `0 ms` with a morphing `<imp-toast>` (`Undo` when reversible);
  `one-way` gates upfront behind `<imp-confirm-gate>` and fails closed offline
  (`E_OFFLINE_ONE_WAY`).

## 2. Inputs, Actions, Atoms & Embed Components (21)

| Component | Use For | Do NOT Use For (Prefer) | Composition Rules & Pitfalls |
| --- | --- | --- | --- |
| `<imp-button>` | Zero-shift button, `icon-only` button, and `1.5s` `copy` button (`COPY_FEEDBACK_MS = 1500`) | Navigation destinations (`<a href>`); toggleable filter pills (`<imp-chip>`) | **Bind `imp-action`, not `click` alone** (and never `imp-click` in `imp.doc@1`) so `Enter`/`Space` and WebMCP stay aligned. Cap `<= 1` `variant="primary"` per card, region, or step. Every `icon-only` button needs `aria-label`. Keep disabled contrast legible. |
| `<imp-input>` | IME-safe single-line input with `clearable` and password reveal | Multi-line text (`<imp-textarea>`); search/filter bars (`<imp-filter-box>`) | Wrap in `<imp-field>` for a visible label. Keep placeholders concise and unclipped at `375px` (especially secret/token hints). Stretch to `100%` inline size on narrow containers. |
| `<imp-textarea>` | IME-safe, `0px`-jump `auto-resize` multi-line form input | Chat/reply threads with `@`/`/`/drafts/attachments (`<imp-composer>`) | Avoid arbitrary short `maxlength` caps on user feedback, notes, or summaries. Preserve unsaved text on validation or RPC errors. |
| `<imp-select>` | Top-Layer themed single/grouped select with typeahead and lazy options | Extra filter row beside `<imp-filter-box>`; raw `<select>` (banned) | Options lazy-mount while closed (prevents huge DOM trees on dense lists). In `imp.doc@1`, suffix param-bound IDs with `*-filter` for `Escape` reset. |
| `<imp-checkbox>` | Multi-select option, `indeterminate` bulk toggle, or deferred-submit boolean | Instant-apply binary setting (`<imp-switch>`) | Meet `>= 44×44px` coarse hit target via the wrapping label/row or hit-slop, never by inflating the painted box glyph. |
| `<imp-switch>` | Immediate-effect binary setting (`role="switch"`, RTL mirror, touch drag) | Multi-item selection (`<imp-checkbox>`); 2-mode view switcher (`<imp-tabs>`) | Keep label and switch on **one** line (`grid-template-columns: minmax(0, 1fr) auto`, `flex-wrap: nowrap`) with a `0 ms` optimistic update and rollback toast on failure. |
| `<imp-field>` | Accessible `label`, `hint`, `error`, and `required` wrapper for form controls | Borrowing unrelated row or card wrappers for inputs | Always prefer a visible `<imp-field label>` over placeholder-only labels. Keep inline `error` text specific and connected via `aria-describedby`. |
| `<imp-form>` | Native and `JsonSchema`-driven form with validation, dirty guard, and reset | Single-line instant search (`<imp-filter-box>`) | Prefer for multi-field CRUD/settings forms needing unified `dirty` state, `validate-on`, and `footer` actions (`<= 1` primary submit CTA). |
| `<imp-filter-box>` | Unified expandable search/filter input, shortcut chips, and 2-stage `Escape` | Adding a second row of standalone `<imp-select>` dropdowns | Cap `<= 1` per view. Use the search icon consistently; dismiss popover on shortcut toggle; re-evaluate when item status changes; never resurrect a dismissed filter on tab return. Pair with `createFilterBoxDisclosure`, `resolveFilterBoxEscape`, and `isFilterBoxActive`. |
| `<imp-composer>` | Multi-line reply composer with drafts, `@`/`/` combobox, and attachments | Plain form fields (`<imp-textarea>`); bespoke per-widget reply boxes | Keep focus/keyboard open on disabled-send tap; dismiss the mobile keyboard on send; never discard unsaved drafts or attachments on error. |
| `<imp-omnibox>` | Unified `0 ms` contextual prompt and Top-Layer virtualized combobox | In-page secondary filter inputs (`<imp-filter-box>`) | Single-line at rest; empty = mic, text = send; adaptive placeholder. Float centered on desktop with `pointer-events: none` flanks (no growing bottom chin). Deduplicate `@` providers. |
| `<imp-chip>` | **Interactive** filter/tag pill (`aria-pressed`, `removable`, focus handoff) | Read-only status/count labels (`<imp-badge>`) | Keep `white-space: nowrap` (no hanging `·` separators). Truncate an inner text span with `title` so long filter values never overflow at `375px`. |
| `<imp-badge>` | Strictly **non-interactive** status/count pill (`tabular-nums`, CVD shape `dot`) | Clickable filters (`<imp-chip>`); nav `%` gauges (`dial_helpers.ts`, `<imp-meter>`) | Painted height **`20-24px` (`<= 24px`)**, never `--imp-touch-min`. Neutral tone for categories, semantic tone only for status. Reserve 2-digit `min-inline-size` for counts; zero emoji icons. |
| `<imp-icon>` | Crisp `1.5px` round-cap/round-join inline SVG registry (`14/16/18px`) | Emoji UI icons or mismatched `1.75px`/`24px` inline SVGs | Set `label` only when semantic; otherwise keep decorative (`aria-hidden="true"`) inside a labeled control. Reuse one identical icon per concept across topbar and rows. |
| `<imp-avatar>` | Lazy/async avatar with deterministic OKLCH initials and shaped presence dot | Decorative icons (`<imp-icon>`) | Pair presence dot with non-color shape. Tie active/idle status strictly to live state, never a 24h-seen window. |
| `<imp-kbd>` | Platform-aware keycap sequence (`⌘⇧⌥⌃` vs. `Ctrl+Alt+Shift`) | Mobile or coarse-pointer surfaces | Hide under `@media (max-width: 767.98px), (any-pointer: coarse)`. Show `Mod+Enter` and `Esc` cues on desktop modals and dialogs. |
| `<imp-confirm-gate>` | Human-only `one-way` confirmation over `<imp-dialog>` (`require-match`, `CONFIRM_GUARD_MS = 350`) | Reversible `two-way` actions (use `0 ms` apply + `Undo` toast) | Use `confirmGate` / `installConfirmGate` (never `window.confirm`). Fails closed offline (`E_OFFLINE_ONE_WAY`). Never wrap inside a second confirm modal. Host-sealed in `UiDocument` (raw tag denied in every `MountMode`). |
| `<imp-error-boundary>` | Per-scope `BoundaryOwner` fault quarantine with recoverable `<imp-state-card>` | Expected HTTP or form validation errors (`<imp-field>`, `<imp-callout>`) | Wrap independent dashboard panels, tabs, and embeds so one `ReactiveCycleError` or render throw never blanks the entire view. |
| `<imp-toast>` | Top-Layer non-stealing stack (`MAX_VISIBLE_TOASTS = 3`), `Undo`, swipe dismiss | Persistent errors/warnings blocking a form (`<imp-callout>`) | Appears at **top** (eyes-top, hands-bottom). Pass `title` + `description` (never both `title` and `message`). Morph working toasts **in place** via `createWorkingToasts` (`DEFAULT_TOAST_DURATION_MS = 6000`); dismiss `durationMs: 0` toasts on unmount or scope switch. |
| `<imp-frame>` | Strict-CSP opaque sandbox (`MessageChannel`, SEP-1865 MCP Apps, `window.impFrame`) | Simple KPI/table/chart views that fit `imp.view@1` or `imp.doc@1` | Cap `<= 8` live embeds across feed + thread. Keep mounted across optimistic ACK. `connect-src 'none'`; denied raw in `UiDocument` (use `imp.frame@1` via `clients/web/src/frame.rs`). Scoped commits require host confirmation. |
| `<imp-canvas-annotator>` | DPR 2D `<canvas>` screenshot markup (`box`, `arrow`, `pen`, `text`, `redact`, `crop`) with undo/redo | General quantitative charts (`<imp-plot>`) | Redaction is irreversible; crop is non-destructive. Keep the tool palette on **one** line on mobile and preserve the full uncropped image with pan/zoom. |

## 3. Companion Helper Modules (10)

| Helper Module | Key Exports | Canonical Role & Pitfalls |
| --- | --- | --- |
| `element.ts` | `SLOT_NAMES`, `propToAttr`, `attrToProp`, `emitEvent`, `slotChildren`, `moveChild`, `svgEl`, `syncControlName`, `controlLabel`, `defineComponent` | Shared Light-DOM custom-element base helpers for authoring `clients/web/components/*.ts` (zero Shadow DOM, 0-reparent `data-slot` children, `bubbles: true, composed: true` `imp-*` events, accessible-name sync). |
| `decision_commit.ts` | `buildCanonicalDecisionRespondCommit`, `deriveDecisionDiscussionThreadId`, `formatDecisionDiscussionSeed`, `isCanonicalDecisionStoreNode`, `isLegacyDecisionStoreNode`, `isCosDraftLinkedDecision`, `parseCanonicalDecisionRespondPath`, `isCanonicalNoticeDismissed`, `canonicalSnoozeUntilMs`, `PROTECTED_ROOT_APPROVALS_NODE_ID`, `registerDecisionProtocolVerbs` | Pure, DOM-free direct-Store commit builder and deterministic discussion-thread contract for `<imp-decision-card>` (re-exported by `decision_card.ts`). Mirrors `packages/services/src/decision.rs`; fails closed on `cos.draft`-linked nodes (`E_COS_DRAFT_BYPASS`), stale CAS versions, and conflicting terminal replays. |
| `frame_helpers.ts` | `hasWidgetCap`, `okFrameReadScope`, `okFrameReadSet`, `cleanFrameText`, `sanitizeFrameToolDescription`, `validateFrameSend`, `validateFrameDownload`, `validateFramePresence`, `validateFrameToolSchema`, `filterFrameSyncEvent`, `buildThemeBridgePayload`, `buildMcpHostContext` | `<imp-frame>` capability checks, payload/download/tool-schema validation, scoped sync-event filtering, and theme/MCP host-context bridging. Never bypass read-scope filtering on Store events. |
| `frame_commit.ts` | `DEFAULT_FRAME_COMMIT_OPS`, `isFrameFirstPartyRing`, `isFrameReadOnlyRing`, `resolveEffectiveCommandDoor`, `validateFrameCommit`, `buildFrameConfirmIntent`, `attachHostFrameApproval`, `runFrameCommit` | Scoped `<imp-frame>` commit validation and host-confirmation policy: ring trust, effective door resolution, and host-attached human approval before gated mutations. |
| `omnibox_helpers.ts` | `parseOmniboxMode`, `scoreOmniboxCandidate`, `scoreFuzzyQuery`, `matchOmniboxTrigger`, `groupAndCapOmniboxResults`, `loadTargetDraft`, `saveTargetDraft`, `flushTargetDrafts`, `recordOmniboxFrecency`, `isImeComposing`, `shouldSuppressAutoFocus`, `shouldDismissKeyboardOnSend`, `resolveEnterKeyAction`, `attachSendFocusGuard`, `settleComposerFocusAfterSend`, `syncOmniboxPlaceholder`, `registerDictationTarget` | `<imp-omnibox>` and `<imp-composer>` ranking, per-target draft persistence, frecency, IME/Enter-key policy, send-focus retention/dismissal, adaptive placeholders, and dictation hooks. Always guard submit/shortcuts with `isImeComposing`. |
| `omnibox_markdown.ts` | `isSafeMarkdownUrl`, `matchInlineMarkdownTrigger`, `matchBlockMarkdownTrigger`, `matchFenceOpenLine`, `parseInlineMarkdown`, `parseMarkdownBlocks`, `serializeOmniboxDom`, `renderMarkdownToOmniboxDom`, `attachOmniboxMarkdownEditor` | Live inline/block Markdown auto-formatting inside `<imp-omnibox>` (with Backspace to unformat and safe URL filtering). Keep serialization round-trip clean; never inject raw HTML. |
| `omnibox_search.ts` | `registerPageSearch`, `registerPageSearchHost`, `findPageSearch`, `requestPageSearch`, `parsePageSearchQuery`, `toggleSearchTagQuery`, `matchesSearchTags`, `omniboxDedupKey`, `mergeOmniboxMention`, `isPlainEscape`, `recoverFilterFocus`, `findScopeFilterBox`, `clearScopeFilter`, `createScopeFilterOps`, `extractMentions` | Page-scoped omnibox search, tag-token parsing, `@` mention deduplication, and `Escape` filter-focus recovery. Register one search host per view instead of duplicating global key listeners. |
| `native_intake.ts` | `createNativeActionRouter`, `detectNativeIntakeBridge`, `parseNativeAction`, `parseIntakeDeepLink`, `parseIntakeUrlParams`, `stripIntakeUrlParams`, `readShareItemBlob`, `clearNativeShare`, `isAndroidZoneAOrigin`, `NATIVE_INTAKE_LIMITS` | Standalone lazy (`LAZY_UI_JS`) 1:1 iOS/Android/PWA `ImpNativeIntake` router, boundary parsers, and bounded chunked base64 share reader. Deduplicates queued/dispatched/event actions; call `clearNativeShare` only for native UUID shares. |
| `voice_recorder.ts` | `openVoiceRecorderDialog`, `ensureVoiceRecorderStyles`, `formatRecordingClock`, `pickRecordingMime`, `audioExtensionForMime`, `buildRecordingFilename` | Standalone lazy (`LAZY_UI_JS`, `@layer widgets` `adoptedStyleSheets`) live audio recording `<imp-dialog>` with mic-permission check, `AnalyserNode` `scaleY` meter, Pause/Resume, and retry-safe failed-send retention. Always stops all tracks and revokes blob URLs on close. |
| `share_intake.ts` | `openShareIntakeDialog`, `ensureShareIntakeStyles`, `formatMimeBadge`, `iconForMime` | Standalone lazy (`LAZY_UI_JS`, `@layer widgets` `adoptedStyleSheets`) Share-Sheet Intake and Quick Capture `<imp-dialog>` with lazy chunked raster image previews, MIME badges, destination `radiogroup`, and idempotent `clearShare` on send/cancel. |

## 4. Authoring & Sandbox Contracts

- **Working-toast lifecycle:** Call `createWorkingToasts(doc, signal)` so
  pending `durationMs: 0` toasts auto-dismiss when the view aborts/unmounts.
  Resolving `two-way` actions move/remove the row at `0 ms` and settle with
  `Undo`; non-resolving actions (such as `Ping lead` or `Retry`) keep the row in
  place and morph inline status + the working toast.
- **Form layout at `375px` and `600px`:** Stack fields with
  `@container (max-inline-size: 40rem)` and decouple coarse touch sizing via
  `@media (any-pointer: coarse)`. Align multi-row key/value maps with CSS
  `subgrid`. Never rely on `placeholder` as the only label, and keep submit
  buttons reachable at `443×511` keyboard-up.
- **Out-of-process `imp.frame@1` blocks:** Mint frames via `POST /api/frame` ->
  single-use `GET /api/frame/{cap}` (`default-src 'none'`, `connect-src 'none'`,
  `sandbox allow-scripts`, per-request CSP nonces, `blob:`-free). Declare
  `[[ui.blocks]]` in `plugin.toml` with explicit `capabilities` and `reads`
  (see `skills/create-package/SKILL.md` and `clients/web/core/transports/frame.ts`).
  Frames link versioned `theme.css` (`--imp-*` tokens) and talk strictly over
  frozen `window.impFrame`.
- **New `<imp-*>` checklist:** Reflect scalar/boolean attrs, pass objects/arrays
  via JS props, emit typed `imp-*` events via `emitEvent`, expose WebMCP
  commands via `attachDrivable` (`clients/web/core/drivable.ts`, `expectEpoch` TOCTOU
  guard), pair `<name>.ts` + `<name>.css` in `@layer components`, and keep
  `clients/web/components/` strictly domain-free.
