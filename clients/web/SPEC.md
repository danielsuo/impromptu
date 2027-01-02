# Impromptu UI Architecture & Design System Specification (v2)

> **Status:** Normative (`v2`, canonical) · **Scope:** `clients/web/{theme, core, components}`, `clients/web/src/`, `packages/<name>/ui/`, `~/.config/impromptu/ui/`, `imp ui` · **Companion checklists:** `specs/ui-roadmap.md` (engine & migration slices), `specs/workbench.md` (3-plugin MVP Workbench), `specs/visual-style.md` (visual rubric), `specs/instant-local-ui.md` (rendering, caching, prefetching & performance ratchets).

Impromptu's UI engine (`clients/web/`) is a **100% domain-free, zero-dependency, zero-bundler ES2022 + CSS web GUI & operational workbench substrate** shipped inside a single Rust binary, with every domain surface built identically as a plugin or userland widget (`packages/<name>/ui/` = `~/.config/impromptu/ui/`). Ten axioms govern every contract in this document:

1. **Three-folder strict linear DAG:** `clients/web/theme/` → `clients/web/core/` → `clients/web/components/` → `packages/<name>/ui/` & `~/.config/impromptu/ui/`. Zero cycles, zero domain identifiers in `clients/web/`, zero third-party packages, zero JS bundler, standalone-reusable by any application via `createApp({ transport, root })`.
2. **44-token OKLCH multi-theme system + user-owned accessibility:** Every color, border, radius, shadow, font, and easing traces to 44 public `--imp-*` tokens (100% sRGB in-gamut, WCAG 2.2 AA + 1.4.11 + APCA + Machado 2009 CVD verified). Accessibility preferences (`textScale`, `density`, `contrast`, `reducedMotion`) are user-owned orthogonal axes that no theme can overwrite.
3. **Craft, optical delicacy & interruptible motion by construction:** Frequency-tiered motion, origin-aware subtle scale, shared-element glide, velocity-preserving springs, one `presence()` show/hide lifecycle, and a mandatory zero-shift 9-state matrix enforced by static checks, headless Chrome CDP gates, and 2× Retina + 5-frame filmstrip reviews.
4. **Minimal, idiomatic component APIs:** Every `<imp-*>` follows battle-tested industry best practice (Radix / React Aria / Geist / Linear / Observable Plot), native HTML/ARIA attributes first, `<= 5–8` core high-use props on standard controls, and composition over speculative options. The full 122-pattern GUI/dashboard/data-viz/AI/mobile superset ships in 100 lossless canonical components.
5. **Single responder chain across five triggers:** Pointer/touch, keyboard/chords, `<imp-omnibox>`, browser W3C WebMCP, and server `imp ui` calls all flow through `core/dispatch.ts` → headless `core/doors.ts` (`read | two-way | one-way`) → `core/state.ts`.
6. **Two-stage local-first runtime & `0`-RTT warm startup:** Contiguous `seq` event ingestion updates `remote` eagerly and deterministically; a 3-lane rAF scheduler flushes `CLEAN | CHECK | DIRTY` fine-grained signals within `<= 6 ms`/frame. Three explicit state strata (`remote`, durable causal-DAG `pending` outbox with SQLite `op_dedupe`, `local { transient, persisted, url }`) plus partial-cache honesty survive disconnects, restarts, and multi-tab races without losing a keystroke or duplicating a commit.
7. **Flow-first declarative layouts shelving `.tmux`:** Layouts are standard `core/mount.ts` JSON trees (`*.layout.json`) plus sparse per-tier local user deltas — zero-reparenting container-width reflow, Top-Layer anchored overlays, anchored or draggable/resizable floating panes, 3-level orthogonal `pin`, reserved-inset collision avoidance, and 1px hairline direct manipulation.
8. **Universal, TOCTOU-free agent driving:** Every component and widget is inspectable and drivable through a bounded `<= 32`-tool active-scope projection (`ui.inspect`, key-addressed `expectEpoch`-guarded `ui.act`, and focused domain commands) across browser WebMCP and `imp ui {state, tools, call}`, with turn-taint clamping, `E_HUMAN_ACTIVE` protection, atomic agent-batch undo, and human-only `one-way` confirmation.
9. **Concentric sandbox security (`'first-party' | 'sandboxed'`):** Top-level strict CSP; `<imp-frame>` uses `sandbox="allow-scripts"`, `blob:`-free CORS immutable `/assets/<sha16>/ui/*`, dedicated `MessageChannel` transport, host-fixed confirmation, and native + MCP Apps (SEP-1865) parity. Third-party plugins and agent-generated code widgets always execute `'sandboxed'`.
10. **Subtraction over accretion:** Retires `ui/sdk/`, `ui/tmux/`, `clients/web/src/tmux_ui/`, `ui/layouts/*.tmux`, `clients/web/core/workspace/`, `clients/web/core/view_spec.ts`, `ui/widgets/`, `ui/assets/*.ts`, and domain `clients/web/src/api_*.rs` handlers — cutting `clients/web/` frontend code from `~95k` LOC to `~19k` LOC with strictly greater capability and zero parallel codepaths.

---

## 1. Architecture, Strict Three-Folder DAG, Build & Static Gates

### 1.1 Canonical Directory Layout, Import Matrix & Importmap

```text
ui/                                   # 100% domain-free UI engine (0 plugin/app imports, 0 3P deps)
├── SPEC.md                           # Single authoritative UI architecture & design system spec
├── theme/                            # Layer 1 — Styling values & runtime theme engine (@imp/theme)
│   ├── layers.css                    #   @layer reset, tokens, base, components, widgets;
│   ├── reset.css                     #   @layer reset  — box-sizing, margins, form/media defaults
│   ├── scales.css                    #   @layer tokens — private --_scale-* ramps (OKLCH, 4px space, type, springs)
│   ├── tokens.css                    #   @layer tokens — 44 public --imp-* vars + derived vars + [data-contrast="more"]
│   ├── base.css                      #   @layer base   — html/body, typography, :focus-visible, scrollbars, forced-colors
│   ├── themes/                       #   @layer tokens — variable-only html[data-theme="<id>"] files (0 element selectors)
│   │   ├── default.css               #     Calm Operational Workbench (cool slate H=250, light + dark via light-dark())
│   │   ├── warm-paper.css            #     Low-blue warm stone neutral (H=60..84, light + dark)
│   │   └── terminal.css              #     Tight 2px/4px radii, mono-forward high-density telemetry (H=172, light + dark)
│   ├── theme.ts                      #   ~210 LOC validateThemeManifest, registerTheme, setTheme, getResolvedTheme, onThemeChange
│   └── index.ts                      #   @imp/theme barrel
│
├── core/                             # Layer 2 — Strictly headless TS (@imp/core; 0 <imp-*> imports, 0 CSS rules)
│   ├── reactive.ts                   #   ~160 LOC CLEAN|CHECK|DIRTY push-pull signals, effectScope, BoundaryOwner quarantine
│   ├── queue.ts                      #   ~160 LOC 3-lane rAF/idle flush scheduler (P0 input, P1 <=6ms data, P2 idle)
│   ├── state.ts                      #   ~440 LOC eager seq ingest + remote | DAG pending outbox | local {transient,persisted,url}
│   ├── idb.ts                        #   ~190 LOC partitioned IndexedDB boot_snapshot + outbox + leader writer + memory fallback
│   ├── transports/                   #   Pluggable SyncTransport implementations (sole network/bridge I/O seam)
│   │   ├── store.ts                  #     Impromptu Store SSE + POST /api/{read,commit} (exact Node/Edge/Table/CommitOp)
│   │   ├── sse_worker.ts             #     SharedWorker multi-tab SSE mux w/ per-tab tabId + Safari EventSource fallback
│   │   ├── frame.ts                  #     <imp-frame> MessagePort SyncTransport (0 direct network)
│   │   └── memory.ts                 #     Deterministic in-memory SyncTransport (hermetic unit tests & standalone apps)
│   ├── doors.ts                      #   ~180 LOC DoorClass, CapabilityManifest (reads+writes), taint clamp, batch undo, confirm
│   ├── dispatch.ts                   #   ~220 LOC CommandSpec registry, 5-trigger responder chain, E_HUMAN_ACTIVE guard
│   ├── press.ts                      #   ~110 LOC click-commit press + long-press w/ 'mouse'|'touch'|'pen'|'keyboard'|'virtual'
│   ├── gesture.ts                    #   ~280 LOC pointer/wheel drag, swipe, pinch, rubber-band, root PTR, inertia classifier
│   ├── key.ts                        #   ~340 LOC prefix-trie chords, hydra modes, WhenExpr, 4 presets, IME/intl key safety
│   ├── focus.ts                      #   ~250 LOC 7-layer FocusLayer stack, CloseWatcher, roving nav, F6 ring, restore, announce
│   ├── motion.ts                     #   ~310 LOC velocity spring().retarget(), presence(), glide(), reduced-motion, haptics
│   ├── floating.ts                   #   ~150 LOC Top-Layer anchor position, flip, shift, clamp, arrow, --imp-transform-origin
│   ├── virtual.ts                    #   ~170 LOC fixed + Fenwick variable-size 1D windowing + scroll-anchor preservation
│   ├── drivable.ts                   #   ~120 LOC attachDrivable(el, spec) w/ semantic keys + monotonic stateEpoch
│   ├── webmcp/                       #   Universal agent-drivable projection
│   │   ├── registry.ts               #     ~190 LOC <=32-tool active-scope projection + ui.inspect + TOCTOU-free ui.act
│   │   ├── browser.ts                #     ~45 LOC feature-detected W3C WebMCP adapter (isolated leaf)
│   │   └── server.ts                 #     ~130 LOC tabId-routed SSE/HTTP relay w/ reply_nonce <-> `imp ui state|tools|call`
│   ├── mount.ts                      #   ~250 LOC UiDocument/UiPatch -> <imp-*> tree + depth-3 non-Turing BindingExpr
│   ├── layout.ts                     #   ~300 LOC presets, per-tier deltas, 0-reparent collapse, float stack, pin, safe-inset solver
│   ├── widgets.ts                    #   ~170 LOC WidgetManifest, 2-tier WidgetTrust, WidgetContext, BoundaryOwner watchdog
│   ├── format.ts                     #   ~220 LOC SI/IEC/bytes/duration/rate/date/tz formatters + isSafeUrl + copyText/share
│   ├── plot_math.ts                  #   ~420 LOC scales, nice ticks, M4 decimation, quantiles, ring buffer (lazy chunk)
│   ├── sw.ts                         #   ~110 LOC opt-in atomic ui_version Service Worker + instant auth-401/logout wipe
│   └── index.ts                      #   @imp/core barrel
│
├── components/                       # Layer 3 — 100% flat <imp-*> custom elements ONLY (@imp/components)
│   ├── element.ts                    #   ~95 LOC defineComponent(), attribute/prop sync, signal scope, 0-reparent data-slot
│   ├── <name>.{ts,css}               #   Co-located element + @layer components stylesheet (100 canonical tags, acyclic)
│   └── index.ts                      #   v0 boot registration + ensureComponent(tag) lazy loader + generated schema table
│
├── gallery/                          # Dev-only (excluded from prod boot; served on /__gallery in dev/test)
│   ├── harness.{ts,css}              #   4-theme x density x 9-state x RTL x 200% x 0.25x slow-mo/interrupt Motion Lab
│   └── fixtures/<name>.fixture.ts    #   Required Lookbook + Motion Lab fixture per shipped <imp-*>
│
├── src/                              # Thin domain-free Rust host (~2.5k LOC: assets, CSP, /api/{read,commit,events,ui}, auth)
├── scripts/build_frontend.sh         # Offline tsc + boot concat + @layer CSS pack + SHA-256 manifest + CEM/schema/llms.txt
└── tests/                            # Deterministic unit suites + IMP_REQUIRE_CDP=1 Chrome CDP craft/a11y/chaos/perf gates

packages/<name>/ui/                    # Layer 4a — 1P ('first-party') & 3P OOP ('sandboxed') plugin widgets, layouts, themes
~/.config/impromptu/ui/               # Layer 4b — User & agent widgets, layouts, themes, keymap.json (identical schema)
```

**Normative import DAG (every unlisted edge fails both `tsc` project references and `tools/verify/doctor.sh #10a–#10c`):**

| Layer | Permitted Imports | Mechanically Blocked |
|---|---|---|
| `clients/web/theme/*` | *(none)* | `clients/web/core/*`, `clients/web/components/*`, `clients/web/gallery/*`, `packages/*`, `fetch`, `window.__IMP_*` |
| `clients/web/core/*` | `@imp/theme` | `clients/web/components/*` (incl. `createElement('imp-...')`), `clients/web/gallery/*`, `packages/*`, network I/O outside `transports/*` & `sw.ts` |
| `clients/web/components/<x>.ts` | `@imp/theme`, `@imp/core`, acyclic `./<y>` | `packages/*`, `clients/web/gallery/*`, `clients/web/core/transports/*`, `fetch`, `EventSource`, `WebSocket`, `indexedDB`, domain identifiers |
| `clients/web/gallery/*` | `@imp/theme`, `@imp/core`, `@imp/components`, `@imp/core/transports/memory` | `packages/*`, `@imp/core/host/*`, inclusion in production `asset_manifest.json` |
| `packages/<p>/ui/*` | `@imp/theme`, `@imp/core`, `@imp/components`, `@imp/components/*`, `./*` | `packages/<q>/ui/*` (`q != p`), relative `../../../clients/web/*`, raw `fetch`/`EventSource`, `window.__IMP_*` |
| `~/.config/impromptu/ui/*` | `@imp/theme`, `@imp/core`, `@imp/components` (or pure JSON) | `packages/*`, direct network I/O, capabilities outside `WidgetTrust` |

**Importmap contract** (`<sha16>` = first 16 hex chars of the build's canonical `asset_manifest.json` SHA-256; retires `ui/sdk/` pass-through shims completely):

```json
{
  "imports": {
    "@imp/theme": "/assets/<sha16>/ui/theme/index.js",
    "@imp/core": "/assets/<sha16>/ui/core/index.js",
    "@imp/core/plot-math": "/assets/<sha16>/ui/core/plot_math.js",
    "@imp/core/host/store": "/assets/<sha16>/ui/core/host/store.js",
    "@imp/core/transports/memory": "/assets/<sha16>/ui/core/transports/memory.js",
    "@imp/components": "/assets/<sha16>/ui/components/index.js",
    "@imp/components/": "/assets/<sha16>/ui/components/"
  }
}
```

### 1.2 Zero-Bundler Build, Zero-Waterfall Asset Delivery, Top-Level CSP & Static Gates

1. **Zero-bundler, zero-waterfall build (`clients/web/scripts/build_frontend.sh`):**
   - Runs strict offline `tsc` (`strict: true`, `noUncheckedIndexedAccess: true`, `exactOptionalPropertyTypes: true`, `verbatimModuleSyntax: true`, `target: "ES2022"`, `module: "ES2022"`, `noImplicitOverride: true`) across 3 composite `tsconfig.json` projects (`clients/web/theme`, `clients/web/core`, `clients/web/components`) enforcing the DAG at typecheck time.
   - To eliminate an HTTP/1.1 ESM boot waterfall **without** introducing any third-party bundler or minifier, `clients/web/src/esm_bundle.rs` packs coarse importmap-mapped UI chunks at runtime while `build_frontend.sh` emits `/assets/<sha16>/ui/boot.js` as a deterministic, topologically ordered, exact-namespace ESM facade over canonical `@imp/theme` + boot `@imp/core` (`reactive.js`, `queue.js`) modules (frozen getter namespaces that share one module instance with `esm_bundle.rs` chunks, never leak sibling union exports, avoid duplicate embedded/precached bytes, stay `<link rel="modulepreload">`-hinted, and enforce the `<= 30 KiB` gz critical boot budget over the full transitive closure) and packs `@layer`-ordered `theme.css` (`<= 4 KiB` gz) + `boot.css` (`<= 8 KiB` gz). Non-boot components (`components/<tag>.js` + `components/<tag>.css`), `plot_math.js`, and themes stay individual content-hashed files (with lazy-only components grouped into `@imp/components-extra` + `ui/components-extra.css`) loaded on demand (deduplicated per tag, CSS inserted into `@layer components` before `customElements.define` resolves so first paint is never unstyled).
   - Emits `asset_manifest.json` (`ui_version: "<sha16>"`, per-file SHA-256 + byte/gzip sizes), Custom Elements Manifest v2.1 (`custom-elements.json`), `ui_schema.json` (`schema_version: 2`), and `/llms.txt` (`<= 16 KiB`), all embedded into the single Rust binary with zero runtime filesystem dependency. Because the zero-bundler `tsc` build preserves unmangled identifier names (stripping comments and insignificant whitespace only), `--check` and `doctor.sh #10g` verify byte-for-byte determinism and four hard gzip budgets: `theme.css <= 4 KiB` gz; `boot.css <= 8 KiB` gz and critical boot pack (`index.html` + `theme.css` + `boot.css` + `boot.js` + v0 boot components) `<= 30 KiB` gz; per-module `clients/web/core/dist/**/*.js <= 12 KiB` unmangled-stripped gz; and cumulative 29-module `@imp/core` (incl. lazy non-boot modules; excl. `plot_math.js`, `sw.js`, and test-only `transports/memory.js`) `<= 124 KiB` unmangled-stripped gz; plus `<imp-plot>` + `plot_math` `<= 18 KiB` gz.
2. **Separated immutable asset namespaces & CORS policy (`clients/web/src/asset_pack.rs`):**
   - `/assets/<sha16>/ui/*` serves **only** public, domain-free engine files with `Cache-Control: public, max-age=31536000, immutable`, `Access-Control-Allow-Origin: *`, `Cross-Origin-Resource-Policy: cross-origin`, and `X-Content-Type-Options: nosniff`. Contains zero secrets, zero user data, and zero plugin code — enabling opaque-origin `<imp-frame>` sandboxes to import `@imp/{theme,core,components}` directly from the shared HTTP/bytecode cache without `blob:` URLs (§7.2.6).
   - `/plugin-assets/<plugin>/<sha16>/*` and `/user-assets/<sha16>/*` serve authenticated plugin and userland bundles with `Cache-Control: private, max-age=31536000, immutable`, `Cross-Origin-Resource-Policy: same-origin`, and **no** wildcard CORS header (except per-plugin sandbox assets gated by a single-use frame capability path when a `'sandboxed'` plugin mounts its own `<imp-frame>`).
   - `index.html` serves `Cache-Control: no-cache`, `<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">` (never static `maximum-scale=1` or `user-scalable=no`; on top-level iOS WebKit only, `<imp-shell>` appends `maximum-scale=1` at runtime—paired with iOS Safari's built-in pinch-zoom override and `WKWebViewConfiguration.ignoresViewportScaleLimits = true`—to suppress `<16px` input-focus auto-zoom while keeping canonical `--imp-fs-*` typography and user pinch-zoom up to 5×), and a per-response 128-bit cryptographic CSP nonce.
3. **Top-level document CSP & HTTP hardening (`clients/web/src/server.rs`):**
   - `Content-Security-Policy: default-src 'self'; script-src 'self' 'nonce-<128b>'; style-src 'self' 'nonce-<128b>'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; worker-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'` (zero `'unsafe-inline'`, zero `'unsafe-eval'`, zero `blob:` scripts, zero external origins).
   - Paired with `X-Content-Type-Options: nosniff`, `Referrer-Policy: same-origin` (`no-referrer` on sandboxed frames), `Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()` (`microphone=(self)` on `/` only when the `speech2text` plugin is enabled; sandboxed frames always keep `microphone=()`), `SameSite=Lax; HttpOnly` session cookies (plus `Secure` on TLS), strict `Origin` verification on every mutating endpoint, `GET /api/version` (`{ build_id, asset_manifest_hash, schema_version, min_client_schema }`, `Cache-Control: no-store`), and `GET /sw.js` (`Service-Worker-Allowed: /`, `Cache-Control: no-cache`).
4. **Universal Light-DOM + CSS `@layer` + `@scope` contract (`clients/web/components/element.ts`):**
   - Every `<imp-*>` renders in **Light DOM** (zero Shadow DOM trees): global tokens cascade without piercing hacks, real `<label for>` / `aria-controls` / `aria-describedby` / `aria-activedescendant` IDs work across component boundaries, forms participate natively, and CSS stays inspectable and tiny.
   - **Cascade & isolation invariants:** All rules live inside `@layer reset, tokens, base, components, widgets;` (unlayered CSS is forbidden; `@layer widgets` rules must scope under `[data-widget="<plugin>.*"]` and never target `imp-*` internals, enforced by `#10e`). Component selectors scope strictly via direct-child combinators (`imp-card > [data-slot="header"]`) or CSS `@scope` donut boundaries (`@scope (imp-markdown) to ([data-imp-embed], imp-code-block, imp-card, imp-table, imp-plot, imp-frame)` and `@scope (imp-card) to (imp-card)`) so rich prose styles (`h1..h6`, `p`, `a`, `table`, `ul`, `code`) and nested containers **never** bleed into embedded components.
   - **Zero-reparenting `data-slot` layout:** Named slots (`<div data-slot="header">`, `<div data-slot="actions">`, `<div data-slot="footer">`) are placed via CSS Grid (`grid-template-areas`) and Flexbox `order` on direct children — `defineComponent()` **never** moves caller-supplied children into synthetic wrapper `<div>`s, preserving child DOM identity, focus, selection, and `<imp-frame>` state.
   - **Deterministic element lifecycle (`defineComponent`):** Sets an idempotent upgrade flag, creates one `effectScope` + `AbortController` per active connection, binds every listener/observer/behavior/command to `{ signal }`, handles pre-upgrade property assignment, reflects only primitive/boolean state attributes (`open`, `disabled`, `loading`, `invalid`, `selected`, `data-state`), passes object/array/typed-array data strictly via JS properties (never JSON-serialized into DOM attributes), and aborts cleanly on `disconnectedCallback` (skipping teardown when moved atomically via `Element.prototype.moveBefore()` via `connectedMoveCallback()`).
5. **Deterministic static gate suite (`tools/verify/doctor.sh #10a–#10h`, `< 2 s` total):**
   - `#10a` Folder & file allowlist (`clients/web/` contains only `{SPEC.md, README.md, BUILD, Cargo.toml, theme, core, components, gallery, src, scripts, tests}`; `clients/web/components/` is 100% flat).
   - `#10b` Import DAG + acyclic intra-component graph + `clients/web/gallery/` excluded from prod manifest + zero `packages/` cross-imports.
   - `#10c` Zero domain identifiers in `clients/web/` (allowlisted generic primitives only; zero plugin/product nouns or direct network I/O outside `transports/*` & `sw.ts`).
   - `#10d` Token & style hygiene: zero raw `#hex`/`rgb()`/`hsl()`/`oklch()` outside `scales.css`, `tokens.css` (solely derived endpoint mixes), and `themes/*.css` (incl. `[data-contrast="more"]`); zero raw `z-index`, `box-shadow`, `border-radius` (except `0`/`50%`/`inherit`), `transition-duration`, or `transition: all`; zero inline `style=` literals except dynamic numeric custom properties (`el.style.setProperty('--_x', ...)`).
   - `#10e` Craft CSS rules: zero unlayered rules; zero `!important` outside `@media (forced-colors: active)`, `@media (prefers-reduced-motion: reduce)`, and the single one-frame `html[data-theme-switching] * { transition: none !important; }` rule; zero non-compositor properties in `transition`/`@keyframes` (only `transform`, `translate`, `scale`, `rotate`, `opacity`, `clip-path`, `grid-template-rows`, `grid-template-columns`, `color`, `background-color`, `border-color`, `outline-color`, `stroke-dashoffset`); zero `:hover` outside `@media (hover: hover) and (pointer: fine)`; CSS logical properties enforced (`margin/padding/inset/border-inline|block`, `text-align: start|end`).
   - `#10f` Token math gate: verifies every built-in and `packages/*/ui/themes/*.json` theme for 1:1 `ThemeTokenName` coverage, 100% sRGB `[0, 1]` gamut inclusion, alpha-composited WCAG 2.2 AA/AAA + 1.4.11 + APCA `|Lc|`, Machado 2009 protan/deutan/tritan `ΔE_OK`, and sequential/diverging midpoint monotonicity.
   - `#10g` Bundle budget, zero third-party deps, zero external URLs, zero `eval`/`new Function`/`innerHTML` (outside sanitized `<imp-markdown>` renderer with Trusted-Types-compatible DOM builder), and `0` prefix-shadow/duplicate/browser-sacred chord conflicts across all shipped keymap presets.
   - `#10h` Every shipped `clients/web/components/<name>.ts` has a matching `clients/web/gallery/fixtures/<name>.fixture.ts`, CEM entry, `drivable` spec (if interactive), and valid `imp ui schema --json` projection.

---

## 2. `clients/web/theme/` — 44-Token OKLCH Multi-Theme System & Craft Grammar

### 2.1 Layered Architecture & User-Owned Accessibility Separation

`clients/web/theme/` compiles to `theme.css` (`<= 4 KiB` gz) across three ordered layers: `@layer reset` (`reset.css`) → `@layer tokens` (`scales.css` private `--_scale-*` primitives + `tokens.css` 44 public `--imp-*` tokens, derived tokens, and `html[data-contrast="more"]` modifier + `themes/{default,warm-paper,terminal}.css`) → `@layer base` (`base.css` root typography, `:focus-visible`, `::selection`, `color-scheme` inheritance, scrollbars, `@media (forced-colors: active)`).

- **Private scales (`scales.css`, never referenced outside `clients/web/theme/`):**
  - *4px spacing scale:* `0: 0px`, `0h: 2px`, `1: 4px`, `2: 8px`, `3: 12px`, `4: 16px`, `5: 20px`, `6: 24px`, `8: 32px`, `10: 40px`, `11: 44px`, `12: 48px`, `16: 64px`. Public `--imp-space-{0h,1..16}` multiply by user `--imp-density` (`round(nearest, calc(var(--_scale-space-N) * var(--imp-density)), 1px)`).
  - *Type scale (`14px` body baseline, `11px` hard floor):* `--imp-fs-2xs` (`0.6875rem` / `11px`), `xs` (`0.75rem` / `12px`), `sm` (`0.8125rem` / `13px`), `base` (`0.875rem` / `14px`), `md` (`1rem` / `16px`), `lg` (`1.125rem` / `18px`), `xl` (`clamp(1.125rem, 1rem + 0.45vw, 1.375rem)`), each multiplied by user `--imp-text-scale` and composing with browser `rem` zoom. Weights: `400` body/meta, `500` label/control, `600` heading/KPI/CTA. Line heights: `1.2` heading/KPI, `1.35` control/table, `1.5` prose, `1.45` code. Display tracking `-0.015em` (`>= 18px`), body `0`, `2xs` uppercase labels `+0.04em`.
  - *Minimal z-index scale (anchored overlays & `<dialog>` live in browser Top Layer, needing no z-index):* `--imp-z-{base: 0, raised: 1, sticky: 2, chrome: 10, float: 20, sheet: 30, toast: 40}`.
  - *Spring `linear()` curves:* `--_scale-spring-snappy` (32-stop critically damped `ζ = 1.0`, `<= 0.2%` overshoot) and `--_scale-spring-bouncy` (32-stop taut underdamped `ζ = 0.80`, `1.6%` overshoot, reserved for rubber-band release).
- **User-owned accessibility axes (NOT part of `ThemeManifest`):** `--imp-text-scale` (`[0.85, 2.00]`, default `1`), `--imp-density` (`0.85` compact · `1` default · `1.15` comfortable, clamped `[0.80, 1.25]`), `--imp-motion-scale` (`1` default, `0` under `prefers-reduced-motion: reduce` or user toggle, `4` in gallery `0.25×` slow-mo lab), `data-contrast="normal" | "more"` (synced with `prefers-contrast: more`), and `color-scheme: light | dark` (synced with `prefers-color-scheme`) belong exclusively to `ThemePrefs`. Switching themes **never** alters or overrides a user's font size, density, contrast mode, or motion preference (`validateThemeManifest` rejects them with `E_USER_OWNED_PREF`).

### 2.2 The 44 Public Semantic `--imp-*` Tokens (100% sRGB, WCAG 2.2, APCA & CVD Verified)

Every color literal below lies strictly inside sRGB `[0, 1]` with zero channel clipping and passes all §2.4 gates across `default`, `warm-paper`, `terminal`, and `[data-contrast="more"]` in both `light` and `dark` modes.

| # | Token | Default Light | Default Dark | Semantic Role & Verified Invariant |
|---:|---|---|---|---|
| 1 | `--imp-bg` | `oklch(0.940 0.008 250)` | `oklch(0.145 0.014 250)` | App canvas & recessed split void (`~60%` structural ground) |
| 2 | `--imp-surface-1` | `oklch(0.970 0.005 250)` | `oklch(0.185 0.016 250)` | Quiet bars, rails, sidebars, resting secondary panes (`\|ΔL\| >= 0.030`) |
| 3 | `--imp-surface-2` | `oklch(1.000 0.000 0)` | `oklch(0.225 0.018 250)` | Primary reading plane: main panes, cards, tables, plots |
| 4 | `--imp-surface-3` | `oklch(0.910 0.010 250)` | `oklch(0.268 0.020 250)` | Recessed/tonal controls, inputs, code blocks, wells (`\|ΔL\| >= 0.030` vs `bg`) |
| 5 | `--imp-surface-4` | `oklch(0.880 0.013 250)` | `oklch(0.312 0.022 250)` | Emphasized control fills, active chips, pressed wells (`\|ΔL\| >= 0.030` vs `surface-3`) |
| 6 | `--imp-surface-overlay` | `oklch(1.000 0.000 0)` | `oklch(0.258 0.019 250)` | Floating plane: popovers, menus, tooltips, dialogs, sheets, toasts, floating panes |
| 7 | `--imp-scrim` | `oklch(0.180 0.020 250 / 0.42)` | `oklch(0.060 0.012 250 / 0.64)` | Modal `<dialog>` and sheet backdrop |
| 8 | `--imp-fg` | `oklch(0.205 0.022 250)` | `oklch(0.942 0.010 250)` | Primary ink (`>= 11.0:1` WCAG, `\|Lc\| >= 80` across `bg`, `surface-1..4`, `overlay`, `selected`) |
| 9 | `--imp-fg-muted` | `oklch(0.415 0.020 250)` | `oklch(0.835 0.013 250)` | Secondary labels, meta, timestamps (`\|ΔL\| >= 0.055` vs `fg-subtle`; `>= 5.8:1`, `\|Lc\| >= 65` across `bg..surface-4`, `overlay`) |
| 10 | `--imp-fg-subtle` | `oklch(0.475 0.018 250)` | `oklch(0.780 0.012 250)` | Placeholders & axis/tertiary captions (`>= 4.8:1`, `\|Lc\| >= 60` across `bg..surface-3`, `overlay`; never used on `surface-4`) |
| 11 | `--imp-border` | `oklch(0.815 0.013 250)` | `oklch(0.365 0.022 250)` | Structural dividers: panes, split hairlines, table headers, cards |
| 12 | `--imp-border-strong` | `oklch(0.545 0.018 250)` | `oklch(0.715 0.016 250)` | Opaque WCAG 1.4.11 control boundary: inputs, checkboxes, switches, active rings (`>= 3.2:1`, `\|Lc\| >= 45` on all surfaces) |
| 13 | `--imp-accent` | `oklch(0.485 0.168 258)` | `oklch(0.775 0.112 252)` | Primary CTA fill, active indicator, focus ring (`>= 4.5:1` UI contrast; max 1 solid CTA/pane) |
| 14 | `--imp-accent-fg` | `oklch(0.992 0.003 258)` | `oklch(0.140 0.014 252)` | Ink on solid `--imp-accent` (`>= 5.8:1`, `\|Lc\| >= 65`) |
| 15 | `--imp-accent-text` | `oklch(0.455 0.162 258)` | `oklch(0.795 0.102 252)` | Text-safe accent & link ink (`>= 5.5:1`, `\|Lc\| >= 64` across `bg..surface-3`, `overlay`) |
| 16 | `--imp-ok` | `oklch(0.475 0.128 150)` | `oklch(0.775 0.142 150)` | Healthy, running, synced, positive (always paired w/ icon, shape, or label) |
| 17 | `--imp-warn` | `oklch(0.495 0.105 68)` | `oklch(0.805 0.130 78)` | Degraded, waiting, partial-cache, queued, approaching threshold |
| 18 | `--imp-danger` | `oklch(0.485 0.178 27)` | `oklch(0.765 0.122 25)` | Error, breach, conflict, destructive `one-way` action |
| 19 | `--imp-info` | `oklch(0.475 0.102 236)` | `oklch(0.780 0.108 230)` | Neutral notice, active agent co-driving indicator |
| 20 | `--imp-chart-1` | `oklch(0.420 0.168 264)` | `oklch(0.705 0.157 252)` | Categorical 1 — Sapphire (primary `1..4` decoupled from `ok`/`danger`, `ΔE_OK >= 0.125`) |
| 21 | `--imp-chart-2` | `oklch(0.610 0.112 78)` | `oklch(0.835 0.155 79)` | Categorical 2 — Ochre (staggered `L` + blue/yellow opponent axis vs `#1`) |
| 22 | `--imp-chart-3` | `oklch(0.600 0.090 198)` | `oklch(0.805 0.121 188)` | Categorical 3 — Teal |
| 23 | `--imp-chart-4` | `oklch(0.345 0.115 336)` | `oklch(0.700 0.129 334)` | Categorical 4 — Berry (completes 4-series high-separation CVD primary quartet) |
| 24 | `--imp-chart-5` | `oklch(0.520 0.152 36)` | `oklch(0.745 0.136 32)` | Categorical 5 — Copper (`>= 5` series auto-adds stroke-dash/marker/hatch encoding) |
| 25 | `--imp-chart-6` | `oklch(0.595 0.135 290)` | `oklch(0.805 0.099 282)` | Categorical 6 — Iris |
| 26 | `--imp-chart-7` | `oklch(0.340 0.095 142)` | `oklch(0.915 0.138 146)` | Categorical 7 — Forest / Sage |
| 27 | `--imp-chart-8` | `oklch(0.500 0.020 250)` | `oklch(0.920 0.018 250)` | Categorical 8 — Slate ("other" / reference baseline) |
| 28 | `--imp-chart-seq-low` | `oklch(0.925 0.030 195)` | `oklch(0.275 0.072 278)` | Sequential ramp stop `t = 0.0` (strictly monotonic `L`, 100% sRGB across `[0, 1]`) |
| 29 | `--imp-chart-seq-mid` | `oklch(0.640 0.105 232)` | `oklch(0.590 0.092 206)` | Sequential ramp stop `t = 0.5` (chroma-preserving hue rotation; zero dead gray midpoint) |
| 30 | `--imp-chart-seq-high` | `oklch(0.345 0.145 272)` | `oklch(0.885 0.120 92)` | Sequential ramp stop `t = 1.0` (`\|ΔL\| = 0.580` light / `0.610` dark) |
| 31 | `--imp-chart-div-neg` | `oklch(0.475 0.150 255)` | `oklch(0.735 0.125 252)` | Diverging `t = -1.0` — Sapphire (blue–neutral–copper, CVD `ΔE_OK >= 0.14`) |
| 32 | `--imp-chart-div-pos` | `oklch(0.510 0.142 44)` | `oklch(0.750 0.135 48)` | Diverging `t = +1.0` — Copper (never red–green; symmetric `\|L - L_zero\|`) |
| 33 | `--imp-font-sans` | `ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif` | *(same)* | UI chrome & prose |
| 34 | `--imp-font-mono` | `ui-monospace, SFMono-Regular, Menlo, Consolas, monospace` | *(same)* | Code, IDs, chords, paths, log streams |
| 35 | `--imp-measure` | `68ch` | `68ch` | Optimal prose line length (`45..80ch`) |
| 36 | `--imp-border-width` | `1px` | `1px` | Structural/control stroke width (`1.5px` under `data-contrast="more"`) |
| 37 | `--imp-radius-sm` | `6px` | `6px` | Compact controls, menu items, tooltips (`2px` in `terminal`) |
| 38 | `--imp-radius-md` | `8px` | `8px` | Standard buttons, inputs, chips, segmented items (`2px` in `terminal`) |
| 39 | `--imp-radius-lg` | `12px` | `12px` | Cards, popovers, panels (`4px` in `terminal`; concentric inner `max(0px, r_out - pad)`) |
| 40 | `--imp-shadow-1` | `0 1px 2px oklch(0.20 0.02 250 / 0.05), 0 1px 1px oklch(0.20 0.02 250 / 0.03)` | `0 1px 0 0 var(--imp-edge-highlight) inset, 0 1px 2px oklch(0.04 0.01 250 / 0.30)` | Resting elevated card (light: key+ambient; dark: 1px inner top highlight) |
| 41 | `--imp-shadow-2` | `0 8px 20px -4px oklch(0.18 0.02 250 / 0.12), 0 2px 6px -1px oklch(0.18 0.02 250 / 0.06)` | `0 1px 0 0 var(--imp-edge-highlight) inset, 0 10px 24px -4px oklch(0.02 0 0 / 0.52)` | Popovers, menus, tooltips, which-key, floating panes (paired w/ `1px` `border-subtle`/`border`) |
| 42 | `--imp-shadow-3` | `0 20px 44px -8px oklch(0.16 0.02 250 / 0.18), 0 4px 12px -2px oklch(0.16 0.02 250 / 0.08)` | `0 1px 0 0 var(--imp-edge-highlight) inset, 0 24px 52px -8px oklch(0.00 0 0 / 0.68)` | Modals, sheets, confirm-gate |
| 43 | `--imp-ease-standard` | `cubic-bezier(0.2, 0, 0, 1)` | *(same)* | Everyday enter & micro-state easing (`--imp-ease-exit: cubic-bezier(0.3, 0, 0.8, 0.15)` derived) |
| 44 | `--imp-ease-spring` | `var(--_scale-spring-snappy)` | *(same)* | Spatial critically damped spring (`--imp-ease-bounce` derives from `--_scale-spring-bouncy`) |

**Auto-derived tokens in `tokens.css` (computed via OKLab `color-mix()` & `light-dark()`, never duplicated by theme authors):**

- *Delicate hairlines, highlights & interaction overlays:* `--imp-border-subtle: light-dark(color-mix(in oklab, var(--imp-fg) 8%, transparent), color-mix(in oklab, var(--imp-fg) 10%, transparent))` (blends seamlessly onto any surface without chalkiness), `--imp-edge-highlight: light-dark(oklch(1 0 0 / 0.55), oklch(1 0 0 / 0.07))` (crisp 1px top-edge highlight on dark floating surfaces), `--imp-state-hover` (`5%` / `8%` `--imp-fg`), `--imp-state-press` (`9%` / `13%` `--imp-fg`), `--imp-state-selected` (`9%` / `16%` `--imp-accent` in `--imp-surface-2`), `--imp-accent-hover` (`88%` `--imp-accent` + `12%` `--imp-fg`), `--imp-focus-ring: var(--imp-accent)`, `--imp-selection` (`22%` / `30%` `--imp-accent`).
- *Tonal & solid status containers* for `T ∈ {accent, ok, warn, danger, info}`: `--imp-${T}-soft` (`12%` light / `20%` dark OKLab mix into `--imp-surface-2`), `--imp-on-${T}-soft` (`62%` light / `60%` dark OKLab mix of `--imp-fg` with `--imp-${T}`, `72%`/`70%` under `data-contrast="more"`, verified `>= 4.5:1` & `|Lc| >= 60` on `surface-1..3`, `>= 7.0:1` & `|Lc| >= 75` under `data-contrast="more"`), and `--imp-${T}-fg` (`oklch(0.995 0 0)` light / `oklch(0.120 0.008 250)` dark; `1`/`0` under `data-contrast="more"`).
- *Chart helpers:* `--imp-chart-div-zero: color-mix(in oklab, var(--imp-surface-2) 60%, var(--imp-surface-4))`, `--imp-chart-grid` (`9%`/`11%` `--imp-fg`), `--imp-chart-axis: var(--imp-fg-subtle)`, `--imp-chart-selection` (`18%` `--imp-accent`), `--imp-chart-breach-warn` (`20%` `--imp-warn`), `--imp-chart-breach-danger` (`22%` `--imp-danger`).
- *Radii, timings, controls & insets:* `--imp-radius-xs: max(0px, calc(var(--imp-radius-sm) - 2px))`, `--imp-radius-xl: min(calc(var(--imp-radius-lg) * 1.3334), calc(var(--imp-radius-lg) + 4px))` (preserves `0px` on square themes and yields `16px` at default `12px`), `--imp-radius-full: 9999px`; `--imp-duration-{instant: 0ms, fast: calc(110ms * var(--imp-motion-scale)), normal: calc(150ms * var(--imp-motion-scale)), exit: calc(100ms * var(--imp-motion-scale)), spatial: calc(230ms * var(--imp-motion-scale))}`; `--imp-control-{xs: 24px, sm: 28px, md: 34px, lg: 40px}` (applied as `min-block-size` with `padding-block`, floored at `24px` fine-pointer WCAG 2.5.8 and `44px` under `@media (any-pointer: coarse)` even at compact `density: 0.80` × `textScale: 2.0` so labels never clip; virtualized row line-heights use `round(nearest, ..., 1px)` to prevent subpixel drift), `--imp-touch-min: 44px`; `--imp-inset-{top,right,bottom,left}` (`env(safe-area-inset-*, 0px)`), `--imp-inset-kb: 0px`, and `--imp-reserve-{top,bottom,start,end}: 0px` (managed by `<imp-shell>`, §6.4).
- *Built-in themes (`warm-paper.css`, `terminal.css`) & orthogonal `[data-contrast="more"]` modifier:*
  - `warm-paper`: `bg` `0.936 0.013 78` / `0.150 0.010 65`, `surface-1` `0.966 0.009 80` / `0.190 0.011 65`, `surface-2` `0.996 0.004 84` / `0.230 0.012 65`, `surface-3` `0.906 0.015 76` / `0.272 0.013 65`, `surface-4` `0.876 0.018 75` / `0.315 0.015 65`, `surface-overlay` `0.998 0.001 84` / `0.262 0.013 65`, `fg` `0.210 0.018 60` / `0.938 0.012 78`, `fg-muted` `0.410 0.018 62` / `0.838 0.013 75`, `fg-subtle` `0.470 0.016 64` / `0.782 0.012 75`, `border` `0.810 0.018 74` / `0.370 0.016 65`, `border-strong` `0.540 0.018 68` / `0.718 0.014 65`, `accent` `0.475 0.135 38` / `0.785 0.112 58`, `accent-fg` `0.994 0.003 75` / `0.145 0.010 60`, `accent-text` `0.445 0.128 38` / `0.805 0.102 60`, `ok` `0.470 0.120 150` / `0.775 0.138 150`, `warn` `0.490 0.102 68` / `0.808 0.128 80`, `danger` `0.480 0.172 27` / `0.768 0.118 25`, `info` `0.470 0.100 236` / `0.782 0.105 230` (inherits verified chart ramp).
  - `terminal`: `radius-{sm: 2px, md: 2px, lg: 4px}`, `bg` `0.938 0.006 175` / `0.132 0.008 175`, `surface-1` `0.968 0.004 175` / `0.172 0.009 175`, `surface-2` `0.998 0.001 175` / `0.212 0.010 175`, `surface-3` `0.908 0.008 175` / `0.255 0.011 175`, `surface-4` `0.878 0.010 175` / `0.300 0.012 175`, `surface-overlay` `1.000 0 0` / `0.245 0.011 175`, `fg` `0.195 0.016 180` / `0.940 0.010 170`, `fg-muted` `0.410 0.014 180` / `0.832 0.011 170`, `fg-subtle` `0.470 0.012 180` / `0.776 0.010 170`, `border` `0.805 0.012 175` / `0.355 0.014 175`, `border-strong` `0.540 0.014 175` / `0.710 0.012 175`, `accent` `0.470 0.088 172` / `0.785 0.122 165`, `accent-fg` `0.995 0.002 175` / `0.130 0.010 170`, `accent-text` `0.445 0.084 172` / `0.800 0.118 165`, `ok` `0.470 0.126 150` / `0.780 0.142 150`, `warn` `0.490 0.104 68` / `0.805 0.130 78`, `danger` `0.480 0.175 27` / `0.765 0.120 25`, `info` `0.470 0.100 236` / `0.780 0.108 230`.
  - `html[data-contrast="more"]` (WCAG AAA orthogonal overlay; works over any theme and ships as a 1-click toggle + automatic `prefers-contrast: more` response): sets `--imp-border-width: 1.5px`, `bg` `0.960 0 0` / `0.000 0 0`, `surface-1` `1 0 0` / `0.120 0.004 250`, `surface-2` `1 0 0` / `0.165 0.005 250`, `surface-3` `0.960 0 0` / `0.210 0.006 250`, `surface-4` `0.925 0 0` / `0.255 0.007 250`, `surface-overlay` `1 0 0` / `0.195 0.006 250`, `fg` `0 0 0` / `1 0 0`, `fg-muted` `0.275 0.008 250` / `0.895 0.005 250`, `fg-subtle` `0.355 0.008 250` / `0.862 0.005 250`, `border` `0.455 0.008 250` / `0.785 0.006 250`, `border-strong` `0.360 0.008 250` / `0.795 0.006 250`, `accent` `0.355 0.135 260` / `0.855 0.070 250`, `accent-fg` `1 0 0` / `0 0 0`, `accent-text` `0.335 0.128 260` / `0.865 0.064 250`, `ok` `0.370 0.098 150` / `0.855 0.128 150`, `warn` `0.385 0.078 68` / `0.880 0.115 82`, `danger` `0.380 0.142 27` / `0.855 0.072 25`, `info` `0.365 0.078 236` / `0.860 0.080 228`, `chart-1..8` light `(0.335 0.153 262, 0.415 0.086 75, 0.510 0.086 194, 0.300 0.128 342, 0.345 0.121 30, 0.480 0.131 298, 0.475 0.114 132, 0.400 0.018 250)` / dark `(0.775 0.119 248, 0.785 0.121 93, 0.850 0.138 176, 0.785 0.164 342, 0.865 0.075 42, 0.860 0.071 286, 0.910 0.152 132, 0.960 0.018 250)`, `chart-seq-{low,mid,high}` light `(0.915 0.024 195, 0.585 0.095 232, 0.285 0.120 272)` / dark `(0.295 0.065 278, 0.615 0.088 206, 0.920 0.098 94)`, `chart-div-{neg,pos}` light `(0.395 0.130 255, 0.425 0.118 44)` / dark `(0.805 0.095 252, 0.820 0.098 50)`, plus automatic non-color series encodings on all `<imp-plot>` traces.
- *Windows High Contrast (`@media (forced-colors: active)`):* Maps surfaces to `Canvas`, ink to `CanvasText`, disabled to `GrayText`, borders to `ButtonBorder` (`1.5px`), controls to `ButtonFace`/`ButtonText`, links to `LinkText`, selected/accent to `Highlight`/`HighlightText`, focus ring to `2px solid Highlight`, and keeps `forced-color-adjust: none` strictly on explicit color swatches and `<imp-plot>` series marks (which switch automatically to pattern/dash/marker encoding).

### 2.3 `ThemeManifest` (`theme.json`) & `clients/web/theme/theme.ts`

```ts
// clients/web/theme/theme.ts — 0 imports from ui/core or ui/components
export type ColorSchemePref = 'system' | 'light' | 'dark';
export type ContrastPref = 'system' | 'normal' | 'more';
export type DensityPreset = 'compact' | 'default' | 'comfortable'; // 0.85 | 1.0 | 1.15

/** Exact 44-member literal union matching §2.2 1:1 (verified by doctor.sh #10f). */
export type ThemeTokenName =
  | '--imp-bg' | '--imp-surface-1' | '--imp-surface-2' | '--imp-surface-3'
  | '--imp-surface-4' | '--imp-surface-overlay' | '--imp-scrim'
  | '--imp-fg' | '--imp-fg-muted' | '--imp-fg-subtle'
  | '--imp-border' | '--imp-border-strong'
  | '--imp-accent' | '--imp-accent-fg' | '--imp-accent-text'
  | '--imp-ok' | '--imp-warn' | '--imp-danger' | '--imp-info'
  | '--imp-chart-1' | '--imp-chart-2' | '--imp-chart-3' | '--imp-chart-4'
  | '--imp-chart-5' | '--imp-chart-6' | '--imp-chart-7' | '--imp-chart-8'
  | '--imp-chart-seq-low' | '--imp-chart-seq-mid' | '--imp-chart-seq-high'
  | '--imp-chart-div-neg' | '--imp-chart-div-pos'
  | '--imp-font-sans' | '--imp-font-mono' | '--imp-measure'
  | '--imp-border-width' | '--imp-radius-sm' | '--imp-radius-md' | '--imp-radius-lg'
  | '--imp-shadow-1' | '--imp-shadow-2' | '--imp-shadow-3'
  | '--imp-ease-standard' | '--imp-ease-spring';

export type ThemeColorToken = Exclude<
  ThemeTokenName,
  | `--imp-font-${string}` | '--imp-measure' | '--imp-border-width'
  | `--imp-radius-${string}` | `--imp-shadow-${string}` | `--imp-ease-${string}`
>; // exact 32 color tokens (#1..#32); non-color tokens (#33..#44) = 12

export interface ThemeManifest {
  readonly schemaVersion: 1;
  readonly id: string;                           // /^[a-z][a-z0-9-]{1,31}$/
  readonly title: string;
  readonly description?: string;
  readonly mode: 'both' | 'light' | 'dark';      // 'both' merges sparse overrides on top of default
  readonly light?: Partial<Readonly<Record<ThemeTokenName, string>>>;
  readonly dark?: Partial<Readonly<Record<ThemeTokenName, string>>>;
  readonly shared?: Partial<Readonly<Record<Exclude<ThemeTokenName, ThemeColorToken>, string>>>;
}

/** User-owned preferences — orthogonal to ThemeManifest; persisted in localStorage['imp:theme']. */
export interface ThemePrefs {
  readonly theme: string;                        // default 'default'
  readonly scheme: ColorSchemePref;              // default 'system'
  readonly contrast: ContrastPref;               // default 'system'
  readonly density: number;                      // clamped [0.80, 1.25], default 1
  readonly textScale: number;                    // clamped [0.85, 2.00], default 1
  readonly reducedMotion: 'system' | boolean;    // default 'system'
}

/** Pre-resolved snapshot consumed by Canvas 2D leaves (<imp-plot>, <imp-canvas-annotator>) & <imp-frame>. */
export interface ResolvedTheme {
  readonly id: string;
  readonly revision: number;
  readonly scheme: 'light' | 'dark';
  readonly contrast: 'normal' | 'more';
  readonly density: number;
  readonly textScale: number;
  readonly reducedMotion: boolean;
  readonly forcedColors: boolean;
  readonly colors: Readonly<Record<ThemeColorToken, string>>; // resolved Canvas-ready sRGB/OKLCH strings
  readonly chart: readonly [string, string, string, string, string, string, string, string];
  readonly fontSans: string;
  readonly fontMono: string;
  readonly sampleSequential: (t: number) => string; // t in [0, 1], 3-stop OKLab (low -> mid -> high)
  readonly sampleDiverging: (t: number) => string;  // t in [-1, 1], 3-stop OKLab (neg -> zero -> pos)
}

export interface ThemeDiagnostic {
  readonly path: string;
  readonly code:
    | 'E_UNKNOWN_TOKEN' | 'E_USER_OWNED_PREF' | 'E_SYNTAX' | 'E_UNSAFE_VALUE'
    | 'E_OUT_OF_GAMUT' | 'E_CONTRAST_AA' | 'E_CONTRAST_UI' | 'E_CVD_PAIR'; // var() forbidden in theme.json -> cycles impossible
  readonly severity: 'error' | 'warn';
  readonly message: string;
}

export function validateThemeManifest(
  raw: unknown,
  opts?: { readonly strictContrast?: boolean },  // default true for built-ins, warn-on-custom unless strict
): { readonly ok: true; readonly manifest: ThemeManifest; readonly diagnostics: readonly ThemeDiagnostic[] }
 | { readonly ok: false; readonly diagnostics: readonly ThemeDiagnostic[] };

export function registerTheme(manifest: ThemeManifest): readonly ThemeDiagnostic[];
export function listThemes(): readonly Pick<ThemeManifest, 'id' | 'title' | 'description' | 'mode'>[];
export function setTheme(patch: Partial<ThemePrefs>): ResolvedTheme;
export function getResolvedTheme(): ResolvedTheme;
export function onThemeChange(
  listener: (theme: ResolvedTheme) => void,
  opts?: { readonly signal?: AbortSignal; readonly immediate?: boolean },
): () => void;
```

- **Statically decidable, injection-proof & zero-reflow Canvas resolution:** `validateThemeManifest` (mirrored identically in Rust for `imp ui check` and `host::plugin::ThemeDecl`, max `16 KiB`) restricts `ThemeColorToken` values in `theme.json` to direct `oklch(L C H [/ A])` or `#rrggbb[aa]` literals (no runtime `var()` or nested `color-mix()` — eliminating cycles by construction and making sRGB gamut, WCAG, APCA, and CVD 100% statically verifiable offline), enforces closed grammars on lengths/fonts/shadows/easings, rejects `;`, `{`, `}`, `url(`, `@`, `\`, `/*`, `</`, `expression(`, and installs rules into `@layer tokens` (`html[data-theme="<id>"] { ... }`). `ResolvedTheme.colors` converts validated OKLCH literals directly in ~35 LOC of pure math into `#rrggbb` / `rgba()` strings (zero probe DOM nodes, zero `getComputedStyle` reflow; optional `display-p3` opt-in when `matchMedia('(color-gamut: p3)')` is active).
- **Zero-FOUC boot & `<= 8 ms` single-paint switch:** A 14-line CSP-nonced inline script in `index.html` reads `localStorage['imp:theme']` inside `try/catch` (safe under strict storage blocking) and stamps `data-theme`, `data-contrast`, `style.colorScheme`, `--imp-density`, `--imp-text-scale`, and `--imp-motion-scale` on `<html>` before `<body>` parses. `setTheme` suppresses CSS transitions for one frame via `html[data-theme-switching] * { transition: none !important; }`, resolves color tokens once, notifies `onThemeChange` (coalescing Canvas redraws and pushing `host.theme` to `<imp-frame>`s), and reacts live to all four OS `matchMedia` queries.

### 2.4 Quantitative Color, Contrast & Perceptual Gates (`doctor.sh #10f`)

| Surface / Pair | Standard (`data-contrast="normal"`) | High Contrast (`data-contrast="more"`) |
|---|---|---|
| sRGB gamut inclusion across all 32 color tokens + 21 sequential samples | `0.0 <= r, g, b <= 1.0` (`0` clipping) | `0.0 <= r, g, b <= 1.0` (`0` clipping) |
| `--imp-fg` on `bg`, `surface-1..4`, `surface-overlay`, `state-selected` | WCAG `>= 7.0:1` · APCA `\|Lc\| >= 75` | WCAG `>= 11.0:1` · APCA `\|Lc\| >= 90` |
| `--imp-fg-muted` on `bg`, `surface-1..4`, `surface-overlay` | WCAG `>= 4.5:1` · APCA `\|Lc\| >= 60` | WCAG `>= 7.0:1` · APCA `\|Lc\| >= 75` |
| `--imp-fg-subtle` & `--imp-accent-text` on `bg`, `surface-1..3`, `surface-overlay` | WCAG `>= 4.5:1` · APCA `\|Lc\| >= 60` | WCAG `>= 7.0:1` · APCA `\|Lc\| >= 75` |
| `--imp-accent-fg` on `accent`; `--imp-${T}-fg` on `${T}`; `--imp-on-${T}-soft` on `${T}-soft` (`surface-1..3`) | WCAG `>= 4.5:1` · APCA `\|Lc\| >= 60` | WCAG `>= 7.0:1` · APCA `\|Lc\| >= 75` |
| Non-text UI: `--imp-border-strong`, `--imp-focus-ring`, status icons, `chart-1..8` on `bg`, `surface-1..2` | WCAG `>= 3.0:1` · APCA `\|Lc\| >= 45` | WCAG `>= 4.5:1` · APCA `\|Lc\| >= 60` |
| Surface ladder adjacent steps (`surface-4 < surface-3 < bg < surface-1 < surface-2` light; `bg..surface-4` dark) | OKLCH `\|ΔL\| >= 0.030` | `\|ΔL\| >= 0.035` + `1.5px` opaque border |
| Categorical `chart-1..4` pairwise `ΔE_OK` (normal / Machado 1.0 protan, deutan, tritan) & vs `danger` | `>= 0.17` / `>= 0.095` · vs `danger >= 0.12` | `>= 0.16` / `>= 0.070` + auto dash/marker |
| Categorical `chart-1..8` all 28 pairs `ΔE_OK` (normal / Machado 1.0) | `>= 0.12` / `>= 0.070` + auto dash/marker `>= 5` | `>= 0.10` / `>= 0.055` + auto dash/marker `1..8` |
| 3-stop sequential ramp (`low → mid → high`) & diverging poles (`neg` vs `pos`) | Strictly monotonic `L`, `\|ΔL\| >= 0.55`; div CVD `>= 0.14` | Same + optional contour/hatch ticks |

### 2.5 Five-Part Component Delight, Motion Grammar & Styling Craft System

Passing unit tests and contrast math is a floor, never a finish line. Every surface and `<imp-*>` is held to a five-part craft system:

1. **Frequency-tiered motion law (`clients/web/theme/` + `clients/web/core/motion.ts`; zero freestyle component curves):**
   - *High-frequency / repeat actions (`0 ms` instant):* Keyboard/chord navigation, list/table cursor motion, `<imp-omnibox>` focus/open, focus-ring transitions, tooltip-to-tooltip warm handoff (within `300 ms` of prior close), and live 20 Hz text/cell updates.
   - *Everyday controls (`110–150 ms` `--imp-ease-standard` enter, `80–100 ms` `--imp-ease-exit` exit; never `ease-in` on user input):* Buttons (`scale(0.98)` tactile press, `<= 0.992` on wide rows, instant release), menus, popovers, comboboxes, tooltips (`400 ms` cold open delay), checkboxes, switches, inline disclosures (`grid-template-rows: 0fr → 1fr` + `opacity`). Anchored overlays animate strictly from `transform-origin: var(--imp-transform-origin)` (`scale(0.97) → 1` + `opacity: 0 → 1`, never `scale(0)` or unanchored center zoom).
   - *Spatial surfaces (`--imp-ease-spring` / `spring()` critically damped `ζ = 1.0`, velocity-seeded on gesture release):* Sheets, drawers, dialogs, collapsible split panes, edge-peek sidebars, toast stack reflow, and `glide()` shared-element indicators (active tab underline, segmented control pill, roving highlight). Taut underdamped bounce (`ζ = 0.80`, `<= 1.6%` overshoot) is restricted to scroll rubber-band release.
   - *Universal execution rules:* Strictly compositor-safe properties (§1.2 `#10e`); mandatory mid-flight interruptibility (CSS transitions for discrete toggles, `spring().retarget()` for gestures — reversing at 50% produces zero position or velocity discontinuity); `will-change` applied only while active and cleared on finish; single `presence()` exit-before-unmount lifecycle with initial-boot suppression (§3.4); delayed loading indicators (`120 ms` threshold so sub-`100 ms` operations never flash spinners or skeletons; phase-synced document-timeline shimmer when shown); and first-class `prefers-reduced-motion: reduce` collapsing all spatial travel/scale/bounce to `0` with a `<= 80 ms` pure opacity crossfade (or instant) while preserving semantic state indicators.
2. **Optical & material styling defaults:**
   - *60 / 30 / 10 restraint & material delicacy:* Quiet canvas/surfaces lead; maximum one solid `--imp-accent` CTA per pane or dialog; translucent `--imp-border-subtle` hairlines separate regions without chalkiness while opaque `--imp-border-strong` anchors interactive form controls for crisp WCAG 1.4.11 affordance; light mode establishes depth with dual key+ambient shadows (`shadow-1..3`), dark mode with a crisp `1px` inner top `--imp-edge-highlight` instead of muddy dark halos; nested rounded containers enforce concentric radii (`r_inner = max(0px, r_outer - padding)`).
   - *Optical typography, iconography & zero-shift 9-state matrix:* `font-variant-numeric: tabular-nums lining-nums` on every counter, table number, KPI, badge count, clock, and plot axis; `text-wrap: balance` on headings/empty states and `pretty` on prose; uniform `1.5px`-stroke SVG icons (`currentColor`, `aria-hidden="true"`) optically sized to adjacent cap-height (`14/16/18px`) with optical centroid alignment on directional glyphs; `scrollbar-gutter: stable` on vertical scroll regions. Every interactive `<imp-*>` implements all **9 states** with **`0px` layout shift** between states (loading spinners overlay centered while preserving label inline-size; selected weight changes never shift siblings): `rest · hover (@media (hover: hover) and (pointer: fine)) · press ([data-pressed]) · focus-visible (2px solid --imp-focus-ring, outline-offset: 2px, never clipped by overflow) · selected · disabled (opacity: 0.46, non-interactive; opaque muted tonal fill on disabled filled primary/danger buttons) · loading ([aria-busy="true"]) · invalid ([aria-invalid="true"] + icon + message) · empty`.
3. **Flagship Exemplar Gate before library fan-out:**
   - Before implementing the broader component library, **12 reference exemplars** — `imp-button`, `imp-input`, `imp-select`, `imp-menu`, `imp-popover`, `imp-tooltip`, `imp-dialog`, `imp-sheet`, `imp-tabs`, `imp-toast`, `imp-table`, and `imp-plot` — are built, tuned in `clients/web/gallery/`, and signed off through Tier A + Tier B visual review to lock visual tone, tactile feel, and boilerplate patterns inherited by every remaining component.
4. **Required Lookbook + `0.25×` Slow-Mo / Interrupt Motion Lab (`clients/web/gallery/fixtures/<name>.fixture.ts`):**
   - Dev-only (zero production bundle bytes; enforced by `doctor.sh #10h`). Renders every component's full `variant × size × density × 9-state` matrix across `default`, `warm-paper`, `terminal`, and `data-contrast="more"` (`light` + `dark`), plus `dir="rtl"`, `textScale: 2.0`, `320px`/`390px` mobile width, live Machado CVD preview, a **`0.25×` slow-motion toggle** (`--imp-motion-scale: 4`), and a **rapid-interrupt harness** toggling open/close and state transitions at `25% / 50% / 75%` progress to expose bad origins, border pops, or exit glitches immediately.
5. **Two-tier automated craft gate (blocking component graduation to `ship`):**
   - *Tier A (deterministic static + headless Chrome CDP):* `doctor.sh #10d–#10h` plus live-Chrome assertions across all themes and all 9 states verifying real computed WCAG/APCA contrast, `0.00` state-change CLS (`0px` bounding-box shift on hover/press/select/loading), unclipped `:focus-visible` outlines, subpixel-clean integer alignment on 1× and 2× DPR, `>= 44×44px` hit boxes under `any-pointer: coarse`, `0` frames `> 16.6 ms`, `0` floating/inset collisions, and `C0`-continuous mid-flight reversal (`<= 2px` delta across a `50%` toggle reversal).
   - *Tier B (multimodal visual & motion review):* Captures deterministic **2× Retina theme-matrix contact sheets** plus a **5-frame enter / 50%-interrupt / exit filmstrip** (`t = 0%, 35% enter, 100% open, 50% interrupted reversal, 65% exit` via paused `document.getAnimations()`) and evaluates against the fixed-point visual rubric (`specs/visual-style.md`: spacing rhythm, 60/30/10 hierarchy, concentric radii, hairline/shadow/edge-highlight delicacy, anchor origin, curve smoothness, restraint) — zero open P0/P1 defects required before marking `ship`.

---

## 3. `clients/web/core/` — Input, Chords, Focus, Motion & `presence()`, Dispatch & `doors`

All headless behaviors accept `{ readonly signal: AbortSignal }` and tear down deterministically on abort with zero leaked listeners, observers, timers, or animations.

### 3.1 `press.ts` & `gesture.ts` — Unified Pointer, Touch & Trackpad Behaviors

```ts
// clients/web/core/press.ts
export type InputModality = 'mouse' | 'touch' | 'pen' | 'keyboard' | 'virtual';

export interface PressEvent {
  readonly target: HTMLElement;
  readonly modality: InputModality;            // 'virtual' = AT click (VoiceOver/TalkBack/NVDA detail === 0)
  readonly shiftKey: boolean;
  readonly metaKey: boolean;
  readonly ctrlKey: boolean;
  readonly altKey: boolean;
}

export interface PressOptions {
  readonly signal: AbortSignal;
  readonly disabled?: () => boolean;
  readonly onPress: (ev: PressEvent) => void;
  readonly onLongPress?: (ev: PressEvent) => void; // 500ms coarse, suppressed on slop exit; never blocks contextmenu
  readonly onPressChange?: (pressed: boolean) => void;
}
export function attachPress(el: HTMLElement, opts: PressOptions): void;
```

- **Click-commit press contract (zero ghost or scroll-steal activations):** `pointerdown` (primary button only) records start `(clientX, clientY, pointerId)` and sets `[data-pressed]` (with a `45 ms` touch highlight delay so scroll starts never flicker buttons); exceeding slop (`4px` mouse/pen, `10px` touch), `pointercancel`, `lostpointercapture`, or `scroll` clears `[data-pressed]` and arms suppression; **`onPress` commits on native `click`** (not raw `pointerup`), so OS scroll takeovers, assistive-technology virtual clicks (`detail === 0`, classified `'virtual'`), and native `<button>` `Enter` (on keydown) / `Space` (on keyup, canceled by `Escape`) all work identically without double-firing. Non-button host elements additionally bind `Enter`/`Space` with `preventDefault()` on `Space` to stop page scroll.

```ts
// clients/web/core/gesture.ts
export type GestureAxis = 'x' | 'y' | 'both';
export type GestureRole = 'splitter' | 'sheet' | 'swipe-row' | 'edge-back' | 'ptr' | 'pan-zoom' | 'sortable';

export interface DragFrame {
  readonly phase: 'start' | 'move' | 'end' | 'cancel';
  readonly dx: number; readonly dy: number;     // cumulative px from lock origin (RTL-normalized via inlineDx)
  readonly inlineDx: number;                    // +1 = toward inline-end in both LTR and RTL
  readonly vx: number; readonly vy: number;     // exponentially smoothed velocity in px/ms (last 80ms)
  readonly pointerType: 'mouse' | 'touch' | 'pen';
}

export function attachDrag(el: HTMLElement, opts: {
  readonly signal: AbortSignal;
  readonly role: GestureRole;
  readonly axis: GestureAxis;
  readonly canStart?: (ev: PointerEvent) => boolean;
  readonly onFrame: (f: DragFrame) => void;
}): void;

export function attachPinchPan(el: HTMLElement, opts: {
  readonly signal: AbortSignal;
  readonly minScale?: number; readonly maxScale?: number; // default 0.25..8
  readonly onTransform: (t: { readonly x: number; readonly y: number; readonly scale: number; readonly active: boolean }) => void;
}): void;

export function attachOverscroll(scroller: HTMLElement, opts: {
  readonly signal: AbortSignal;
  readonly axis?: 'y' | 'x';
  readonly pullToRefresh?: { readonly threshold?: number; readonly onRefresh: () => Promise<void> };
}): void;

/** Rubber-band damping (Apple UIScrollView asymptotic curve, c = 0.55): never exceeds dimension d. */
export function rubberBand(offset: number, dimension: number, c?: number): number;
/** Deceleration projection (`d = 0.998/ms`) selecting nearest detent/snap point. */
export function projectSnap(pos: number, velocityPxPerMs: number, detents: readonly number[]): number;
```

- **Compositor-native scrolling + strict gesture arbitration (zero touch fights):**
  1. **Static CSS `touch-action` & `overscroll-behavior` first:** Every surface declares static CSS `touch-action` (`pan-y` vertical scrollers and unbrushed `<imp-plot>` so charts never trap mobile vertical scroll, `pan-x` horizontal scrollers/tabs, `none` split handles, sheet drag handles, sliders, canvas annotators, and `pan-zoom` viewports; `manipulation` on controls; `-webkit-touch-callout: none` scoped strictly to explicit long-press handles, never selectable prose/links) plus `overscroll-behavior: contain` on every `<imp-scroll>`, `<imp-sheet>`, `<imp-drawer>`, `<imp-dialog>`, `<imp-menu>`, and `<imp-table>` so overlay scrolling never chains into background panes or browser swipe-back. Passive listeners are universal default; a non-passive `touchmove` attaches **only** while an overscroll/PTR boundary is armed (`scrollTop <= 0` at `touchstart`) and detaches on `touchend`/`touchcancel`.
  2. **Deterministic conflict matrix (one winner per gesture, locked within `10px` touch / `4px` mouse):**
     - `splitter` / `sheet-handle` / `slider` (`touch-action: none`) > `edge-back` (`inline-start` `16..32px` band; `0..16px` passes straight through to iOS/Android OS system back to prevent double-pop) > 2-finger `pinch-pan` (preempts uncommitted 1-finger drag cleanly) > `swipe-row` (horizontal lock `|dx| > 1.5 * |dy|`) > native `scroll` > `sheet` collapse (`scrollTop === 0` at gesture start + `dy > 0`) > root `ptr` (disabled inside `<imp-sheet>`, `<imp-dialog>`, and `<imp-drawer>`) > `rubber-band` (visual GPU `translate3d`, disabled under `reducedMotion`).
     - Mid-gesture sheet↔inner-scroll handoff is deliberately omitted: dragging the sheet handle always moves the sheet; scrolling inside sheet content scrolls natively when content can scroll and collapses the sheet only when starting at `scrollTop === 0` pulling downward. Sheets with refreshable data expose an explicit header refresh button (`scroll.refresh`).
  3. **Trackpad momentum classifier:** `attachOverscroll` separates direct two-finger wheel contact from post-lift OS momentum decay (monotonically decreasing `|deltaY|` tail within `140 ms` gaps) so residual inertia hitting `scrollTop === 0` never triggers accidental PTR or sheet dismissal.
  4. **Mandatory cleanup & WCAG 2.5.1 / 2.5.7 parity:** Every gesture handles `pointercancel`, `lostpointercapture`, `blur`, and `visibilitychange` identically to cancel (zero stuck capture). Every drag or multipoint gesture has an equal single-pointer and keyboard alternative (splitter: Arrow keys + double-click reset; sheet: detent/close buttons + `Escape`; swipe-row: trailing `…` action button; sortable/board: `Space`+Arrows + `Move to…` menu; `pan-zoom`: `+`/`−`/`Reset` controls + keys; PTR: `scroll.refresh` command).

### 3.2 `key.ts` & Which-Key HUD — Prefix-Trie Chords, Hydra Modes & Four Presets

```ts
// clients/web/core/key.ts
/** Canonical chord grammar: 1..4 space-separated strokes; modifiers ordered `Mod+Ctrl+Alt+Shift+<Key>`.
 *  `Mod` = Meta on macOS/iOS, Ctrl elsewhere. Explicit `Ctrl` is physical Control on all platforms. */
export type ChordString = string;              // e.g. 'Mod+Shift+p', 'Mod+k v', 'g c', 'Escape'

/** Closed boolean expression over registered typed context keys (0 eval; compiled once & cached).
 *  Grammar: expr := or ; or := and ('||' and)* ; and := unary ('&&' unary)* ;
 *  unary := '!' unary | '(' expr ')' | atom ; atom := key (('=='|'!=') lit | 'in' '[' lit,* ']')? */
export type WhenExpr = string;

export type KeymapLayer = 'builtin' | 'preset' | 'plugin' | 'user' | 'hydra';
export type KeymapPresetId = 'minimal' | 'standard' | 'vim' | 'emacs';

export interface KeyBinding {
  readonly chord: ChordString;
  readonly command: string | null;             // `null` in `user` layer explicitly unbinds lower layers
  readonly args?: Readonly<Record<string, unknown>>;
  readonly when?: WhenExpr;
  readonly layer?: KeymapLayer;
}

export interface HydraSpec {
  readonly id: string;                         // e.g. 'layout.resize_mode'
  readonly title: string;                      // announced + shown in which-key HUD (<imp-popover>)
  readonly heads: readonly { readonly key: string; readonly label: string; readonly command: string; readonly args?: Readonly<Record<string, unknown>>; readonly exit?: boolean }[];
  readonly timeoutMs?: number | 'none';        // default 4000; 'none' waits until Escape/Enter
}

export interface ChordContinuation {
  readonly prefix: readonly string[];          // active strokes (or hydra title)
  readonly mode: 'prefix' | 'hydra';
  readonly options: readonly { readonly key: string; readonly label: string; readonly command?: string; readonly isGroup: boolean }[];
}

export interface KeyEngine {
  readonly preset: ReadonlySignal<KeymapPresetId>;          // default 'minimal'
  readonly activeChord: ReadonlySignal<ChordContinuation | null>;
  readonly singleKeyPrefixesEnabled: ReadonlySignal<boolean>; // WCAG 2.1.4 1-switch disable
  readonly chordTimeoutMs: ReadonlySignal<number | 'none'>; // default 1500; 'none' = WCAG 2.2.1 unlimited
  register(bindings: readonly KeyBinding[], opts: { readonly signal: AbortSignal }): readonly KeyConflict[];
  enterHydra(spec: HydraSpec): void;
  /** DOM-subtree-scoped context map; auto-cleans on unmount/abort (walks `data-anchor-owner` across Top-Layer popovers). */
  attachContext(el: HTMLElement, values: Readonly<Record<string, string | number | boolean>>, opts: { readonly signal: AbortSignal }): void;
  setContext(key: ContextKey, value: string | number | boolean): void;
  inspectKey(chord: ChordString): readonly { readonly binding: KeyBinding; readonly active: boolean; readonly shadowedBy?: string }[];
  chordsFor(commandId: string): readonly ChordString[];     // live user-remapped lookup for UI & aria-keyshortcuts
  formatChord(chord: ChordString): string;                  // '⌘⇧P' on macOS, 'Ctrl+Shift+P' on Linux/Win
}
```

**Canonical context keys:** `focus.editable` (`<input>`, `<textarea>`, `[contenteditable]`, `<imp-composer>`, `<imp-editor>`), `focus.capture` (terminal/stream/canvas annotator or active typeahead buffer), `focus.activatable` (`button`, `a[href]`, `summary`, `[role="button"|"menuitem"|"option"|"tab"|"switch"|"checkbox"|"radio"|"slider"]`), `focus.composite` (`grid`, `listbox`, `tree`, `tablist`, `menu`, `toolbar`), `focus.layer` (`FocusLayer`), `text.selected` (`boolean`), `pane.kind`, `pane.count`, `pane.zoomed`, `view.id`, `layout.tier` (`'wide'|'medium'|'compact'|'mobile'`), `overlay.open`, `sync.offline`, `agent.driving`, and `plugin.<id>.<key>`.

**Shipped keymap presets (all 4 domain-free in `clients/web/core/key.ts`, verified to exact `0` prefix-shadow, `0` duplicate, and `0` OS/browser-sacred conflicts per platform by `doctor.sh #10g`):**

| Preset | Default? | Exact Global Bindings |
|---|---|---|
| **`minimal`** | **Yes (v0 default)** | `Mod+Shift+p` → `omnibox.focus` (Workbench binds `workbench.omnibox.focus` `?` browse) · `Mod+p` → `omnibox.focus` (plain input focus without `?`) · `Mod+Shift+f` → `ui.report_issue` *(generic host slot handled by the active feedback widget)* · `Mod+1..9` → `layout.switch_view` `{ slot: 1..9 }` (`when = "!focus.capture && !(focus.layer in ['modal', 'confirm'])"`; Workbench binds `layout.switch_view_1..9` to live `resolvedNav.pinned` order, preserving sacred `Mod+0`) · conditional `Mod+Period` (`⌘.` / `Ctrl+.`) → `agent.stop_driving` *(active **only** while `agent.driving`, avoiding Windows `Ctrl+Shift+Escape` Task Manager)* — (Firefox private-window users may bind `Mod+k Mod+k` in `keymap.json` or select `standard`; unbind `omnibox.focus` to restore native browser Print, or `layout.switch_view` / `layout.switch_view_N` to unbind view slots); all component-local WCAG keys (`Tab`, `Escape`, `Arrow*`, `Enter`, `Space`) always active. |
| **`standard`** | Opt-in | Inherits `minimal` + `F6` / `Shift+F6` (`focus.cycle_region`), `Mod+z` / `Mod+Shift+z` (`ui.undo` / `ui.redo`, **strictly when `!focus.editable`** — native text/editor undo is never intercepted), `Mod+k` leader: `Mod+k Mod+k` (`omnibox.focus`, Firefox-safe alias), `Mod+k \` (`layout.split` horizontal), `Mod+k -` (`layout.split` vertical), `Mod+k h/j/k/l` or `Arrow*` (`layout.focus` left/down/up/right), `Mod+k z` (`layout.zoom`), `Mod+k =` (`layout.equalize`), `Mod+k x` (`layout.close_pane`), `Mod+k p` (`layout.toggle_pin`), `Mod+k d` (`layout.toggle_float`), `Mod+k r` (enters **hydra** `layout.resize_mode`: repeatable `h/j/k/l`/`Arrow*` nudge `24px`, `Shift+*` `96px`, `=` equalize, `Escape`/`Enter` exit; consecutive steps within `600 ms` coalesce into 1 undo entry), `Mod+k t` (`theme.cycle_scheme`), `Mod+k s` (`ui.open_settings`), `Mod+k ?` (`key.show_help`); plus single-key guard `when = "!focus.editable && !focus.capture && !focus.activatable && !focus.composite && !overlay.open"`: `g 1..9` (view slot jumps; plugins register their own `g <letter>` view chords in the `plugin` layer so `key.ts` stays 100% domain-free), `g i` (primary input), and `?` (`key.show_help`). **Zero `Space` leader** (preserves native `Space` / `Shift+Space` page scroll in all reading panes). |
| **`vim`** | Opt-in | Inherits `standard` + `Space w {s,v,h,j,k,l,z,=,c,r,p,d}` window chords (under single-key guard) and pane-local `j`/`k`/`g g`/`Shift+g`/`/` in list/feed/table panes (`g g` coexists cleanly with `g 1..9` and plugin `g <letter>`, zero prefix shadow). |
| **`emacs`** | Opt-in | Inherits `standard` + `Ctrl+x 2` (split vertical), `Ctrl+x 3` (split horizontal), `Ctrl+x 0` (close pane), `Ctrl+x 1` (zoom), `Ctrl+x o` (next pane), `Ctrl+x +` (equalize), `Ctrl+x b` (`omnibox.focus`), **all guarded by `when = "!focus.editable && !focus.capture && !text.selected"`** so Windows/Linux `Ctrl+X` Cut inside editable controls or active text selections is never intercepted — **never** `Ctrl+w` (browser close-tab). |

**Hard keyboard safety invariants:**

- **Zero prefix-shadowing, frozen stroke-1 target & bare-key `one-way` ban:** Registering both `a` (leaf) and `a b` (prefix) with overlapping `when` in the same layer returns `KeyConflict { code: 'E_PREFIX_SHADOW' }` and rejects the conflicting entry; binding any unmodified single-key chord to a `door: 'one-way'` command rejects with `E_BARE_ONE_WAY`. Context and target `paneId` freeze on stroke 1 (never rerouted by mid-chord SSE updates or non-focus-stealing toasts). Any stroke failing continuation cancels the prefix immediately (`0` swallowed typing). `Escape` resolves strictly one level per press (active prefix/hydra → top `CloseWatcher` overlay or omnibox sub-mode → inline edit/selection clear → editable blur; never closes a split pane, and exits zoom via `Mod+k z` or the Zoomed pill).
- **Platform-aware browser/OS sacred blocklist (verified after expanding `Mod` → `Meta` on macOS/iOS and `Mod` → `Ctrl` on Windows/Linux):** `Mod+{c,x,v,a,w,t,n,r,l,q,h,m,+,=,-,0,Tab}`, `Mod+Shift+{t,n,r,i,j,c,Escape}`, `Ctrl+{w,t,n,Tab,Shift+Tab,PageUp,PageDown}`, `Alt+{Tab,F4,Left,Right,Space,Escape}`, `F5`, `F11`, `F12`, and global `Tab`/`Shift+Tab` are rejected per platform with `E_SACRED_SHORTCUT` even in plugin keymaps (sole explicit carve-out: built-in opt-in `emacs` preset's multi-stroke `Ctrl+x <k>` prefix strictly under `!focus.editable && !focus.capture && !text.selected`, preserving native Cut on Windows/Linux and leaving `Mod+{w,t,n,r,l,q,c,v,a}` unconditional).
- **IME, dead-key, `AltGraph` & international layout safety:** Keydown is ignored while `ev.isComposing || ev.keyCode === 229 || ev.key === 'Process' || ev.key === 'Dead'` and for `50 ms` following `compositionend` on committing `Enter`/`Escape`, and `Alt+*` is suppressed when `ev.getModifierState('AltGraph')` or Windows `Ctrl+Alt` is active. Printable chords match logical `ev.key` (normalized lowercase unless `Shift` on letters, while shifted punctuation like `?` or `+` matches `ev.key` directly without double-counting `Shift` — works identically on QWERTY, Dvorak, Colemak, AZERTY, QWERTZ, and JIS); macOS `Alt+<letter>` dead-key output falls back to base letter via cached `navigator.keyboard?.getLayoutMap?.()` or `ev.code` letter.
- **User keymap (`~/.config/impromptu/ui/keymap.json`) & which-key HUD:** Overrides any lower layer, supports `"command": null` unbinding, and validates via `imp ui check` / `key.inspectKey`. The which-key HUD (a Top-Layer `<imp-popover>`, `popover="manual"`, non-focus-stealing, `aria-live="polite"` summary) opens `220 ms` after entering a chord prefix (`0 ms` for hydra modes, `?`, and step `>= 2`), positioned via `<imp-shell>` `safeWorkRect` so it never covers focused inputs.

### 3.3 `focus.ts` — Seven-Layer Focus Stack, `CloseWatcher`, Roving Nav & Live Regions

```ts
// clients/web/core/focus.ts
export type FocusLayer = 'base' | 'pane' | 'float' | 'popover' | 'drawer' | 'modal' | 'confirm';

export interface FocusScopeOptions {
  readonly layer: FocusLayer;
  readonly trap: boolean;                      // true for 'modal', 'confirm', and modal 'drawer'/sheet
  readonly modal: boolean;                     // true marks lower layers `inert`
  readonly initialFocus?: HTMLElement | (() => HTMLElement | null);
  readonly restoreFocus?: boolean;             // default true
  readonly onDismiss?: () => void;             // bound to CloseWatcher (progressive) + Escape
  readonly signal: AbortSignal;
}
export function pushFocusScope(root: HTMLElement, opts: FocusScopeOptions): void;

export function attachRovingFocus(container: HTMLElement, opts: {
  readonly selector: string;
  readonly orientation: 'horizontal' | 'vertical' | 'both' | 'grid';
  readonly loop?: boolean;                     // default true (false for grid)
  readonly typeahead?: boolean;                // default true (500ms printable-char buffer)
  readonly rtlAware?: boolean;                 // default true (flips ArrowLeft/Right under dir="rtl")
  readonly signal: AbortSignal;
}): void;

export function announce(message: string, politeness?: 'polite' | 'assertive'): void;
export function ensureFocusVisible(el: HTMLElement): void; // WCAG 2.4.11 inset-aware scrollIntoView
```

- **Deterministic focus restoration waterfall (never drops to `document.body`):** When a scope closes or a focused row unmounts, `focus.ts` restores in order: (1) exact opener element if connected, visible, and not `inert`/`disabled`; (2) matching `[data-focus-key]` element (or nearest surviving row index in virtualized collections); (3) enclosing `<imp-pane>` focus target; (4) `<imp-shell>` `<main>` landmark (`tabindex="-1"`).
- **Exclusive `confirm` ceiling & `CloseWatcher`:** `<imp-confirm-gate>` sits exclusively at `'confirm'` (`modal: true`, `trap: true`), marking every lower layer — including open modals, drawers, and floating panes — `inert`. Dismissible overlays (`popover`, `drawer`, `sheet`, `modal`) acquire a `CloseWatcher` when supported (falling back to top-of-stack `Escape` listener), cleanly coordinating browser `Escape` and Android predictive back one layer at a time with zero double-close.
- **Landmarks, `F6` cycle, WCAG 2.4.11 & streaming announcements:** `<imp-shell>` renders a first-child skip link (`Skip to main content`) and registers `<header>`, `<nav>`, `<main>`, `<aside>`, floating panes (`role="region"` + `aria-label`), and `<footer>` into the `F6`/`Shift+F6` region ring. `ensureFocusVisible` scrolls focused targets clear of sticky headers and `--imp-reserve-*` floating insets (WCAG 2.4.11). Dual polite/assertive live regions deduplicate and rate-limit (`>= 400 ms` spacing) so rapid updates never spam screen readers; streaming `<imp-feed>`/`<imp-stream>` containers use `role="log"`, `aria-relevant="additions"`, and `aria-busy="true"` while tokens stream (flipping `"false"` on completion).

### 3.4 `motion.ts` — Interruptible Springs, `presence()` Lifecycle & Shared-Element `glide()`

```ts
// clients/web/core/motion.ts
export type SpringPreset = 'snappy' | 'spatial' | 'bouncy'; // zeta = 1.0 (160ms) | 1.0 (230ms) | 0.80 (280ms)

export interface SpringController {
  readonly value: ReadonlySignal<number>;
  readonly velocity: () => number;             // current px/ms (or unit/ms)
  retarget(next: number, opts?: { readonly velocity?: number }): Promise<void>; // C1-continuous, 0 snap
  set(immediate: number): void;
  stop(): void;
}
export function spring(initial: number, opts: {
  readonly preset?: SpringPreset;
  readonly onUpdate?: (value: number) => void;
  readonly signal: AbortSignal;
}): SpringController;

/** Single 4-state show/hide primitive (~40 LOC): 'closed' -> 'entering' -> 'open' -> 'exiting' -> 'closed'. */
export type PresenceState = 'closed' | 'entering' | 'open' | 'exiting';

export function presence(
  el: HTMLElement,
  open: ReadonlySignal<boolean>,
  opts: {
    readonly keepAlive?: boolean;              // true: hidden+inert in place (panes/drawers); false: remove on exit
    readonly mount?: (el: HTMLElement) => void;// inserts el before 'entering' when keepAlive is false
    readonly maxExitMs?: number;               // safety ceiling if animations stall/cancel (default 320)
    readonly onExited?: () => void;
    readonly signal: AbortSignal;
  },
): ReadonlySignal<PresenceState>;

/** Shared-element indicator glide (FLIP delta transform on active tab/segmented/roving pill). */
export function glide(indicator: HTMLElement, toTarget: HTMLElement, opts?: { readonly preset?: SpringPreset }): void;

/** Opt-in coarse-pointer tactile tick (no-op on desktop, unsupported UAs, or reducedMotion). */
export function hapticTick(kind?: 'selection' | 'threshold' | 'confirm'): void;
```

**Four universal `presence()` invariants (used across all four reveal patterns — inline `0fr → 1fr` disclosure, `keepAlive` edge/pane/edge-peek reveal, Top-Layer `@starting-style` overlays & auto-dismiss toasts, and signal/context-driven reveals incl. `mount.ts` `when`):**

1. **Frame-1 exit pass-through:** The instant `open` flips `true → false`, `presence()` stamps `data-state="exiting"`, sets `el.inert = true` and `pointer-events: none` (via `[data-state="exiting"]`), and releases any `FocusScope` immediately — a dying menu, popover, dialog, or collapsing pane can never intercept clicks, trap `Tab`, or remain in WebMCP. It then awaits `Promise.allSettled(el.getAnimations().map(a => a.finished))` bounded by `maxExitMs` (`0 ms` when no animations run), transitions to `data-state="closed"`, and either calls `el.remove()` or applies `hidden` (`keepAlive: true`).
2. **Zero boot circus:** During initial shell hydration and tab/view restoration (`isHydrating === true`), `open === true` stamps `data-state="open"` directly with zero enter transition; only subsequent live transitions pass through `'entering'`.
3. **Glitch-free mid-flight reversal:** Flipping `exiting → open` cancels pending removal/hide, clears `inert`, and transitions to `'open'` from the current interpolated CSS/spring frame; flipping `entering → exiting` reverses immediately from the partial frame.
4. **Auto-dismiss, hover-reveal parity & reduced motion:** Auto-dismiss timers (toasts, transient pills) pause while `:hover` or `:focus-within` and support swipe-dismiss; any hover-revealed affordance (pane grab pill, message actions, copy button) MUST also reveal on `:focus-within` and coarse-pointer tap; under `prefers-reduced-motion: reduce`, `spring()` settles immediately (or fades opacity `<= 80 ms`) while `presence()` preserves the exact same state machine.

### 3.5 `dispatch.ts` & Headless `doors.ts` — Five-Trigger Responder Chain

```text
  1. pointer/touch (press, gesture) ─┐
  2. keyboard/chord (key.ts)        ─┤
  3. omnibox (<imp-omnibox>)        ─┼─▶ dispatch(id, args, opts)
  4. browser WebMCP (modelContext)  ─┤     │ ① resolve innermost responder (target -> ancestors -> pane -> shell -> global)
  5. server CLI/agent (imp ui call) ─┘     │ ② validate args vs JsonSchema, evaluate `when`, check E_HUMAN_ACTIVE
                                           ▼
                                      doors.ts (strictly headless — 0 ui/components imports)
                                           │ ③ clampTaintedManifest + enforce capabilities, manifest.reads & writes
                                           │ ④ read: run | two-way: run + undo/batch | one-way: host ConfirmGate -> run
                                           ▼
                                      state.ts (local | pending outbox w/ clientOpId) ─▶ queue.ts ─▶ signals ─▶ DOM
```

```ts
// clients/web/core/doors.ts
export type DoorClass = 'read' | 'two-way' | 'one-way';

export type Capability =
  | 'ui.read' | 'ui.navigate' | 'ui.select' | 'ui.layout' | 'ui.clipboard'
  | 'state.read' | `state.read:${string}`
  | 'state.write' | `state.write:${string}`
  | 'plugin.action' | `plugin.action:${string}`
  | 'agent.spawn' | 'shell';

export interface CapabilityManifest {
  readonly capabilities: readonly Capability[];
  readonly reads?: readonly string[];          // allowed tag scopes / table names ('*' only for 'first-party')
  readonly writes?: readonly string[];         // allowed tag scopes / table names
  readonly tainted?: boolean;                  // untrusted content or tainted agent turn -> clamped read-only
}

export type CommandSource = 'pointer' | 'keyboard' | 'omnibox' | 'webmcp' | 'server' | 'frame' | 'mount';

/** Host-constructed confirmation payload — external/frame callers can NEVER supply or alter this directly. */
export interface ConfirmIntent {
  readonly commandId: string;
  readonly title: string;
  readonly summary: string;
  readonly target?: string;
  readonly actionLabel: string;                // host CommandSpec verb (<= 24 chars), default 'Confirm'
  readonly tone: 'warn' | 'danger';            // 'danger' places initial focus on Cancel
  readonly capabilities: readonly Capability[];
  readonly details?: readonly { readonly key: string; readonly value: string }[];
  readonly caller: {
    readonly source: CommandSource;
    readonly actorLabel: string;               // e.g. 'You', 'Browser Agent (WebMCP)', 'Agent worker-2', 'Sandbox pane-3'
    readonly paneId: string | null;
    readonly tainted: boolean;
  };
}

/** Write-once sealed at shell boot to <imp-confirm-gate>; second call throws E_CONFIRM_SEALED; unbound returns false. */
export function sealConfirmHandler(handler: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>): void;
export function clampTaintedManifest(m: CapabilityManifest): CapabilityManifest; // keeps ONLY ui.read, state.read[:*]
export function can(cap: Capability, m: CapabilityManifest | null | undefined): boolean;
export function canRead(scope: string, m: CapabilityManifest): boolean;          // checks state.read + manifest.reads
export function canWrite(scope: string, m: CapabilityManifest): boolean;         // checks !tainted + state.write + writes

export interface UndoEntry {
  readonly id: string;
  readonly batchId?: string;                   // groups multi-step agent turn into one atomic undo unit
  readonly commandId: string;
  readonly label: string;
  readonly timestamp: number;
  readonly source: CommandSource;
  readonly expectedVersion?: { readonly key: EntityKey; readonly version: number }; // prevents silent overwrite of newer remote edit
  readonly undo: () => Promise<void> | void;
  readonly redo?: () => Promise<void> | void;
}
// Bounded 50-entry human workspace undo/redo ring + isolated per-turn agent batch buckets (agent turns never evict user undo;
// supports 600ms coalesceKey merge for resize/hydra steps, prunes destroyed scopes/entities, never intercepts native editable undo).

// clients/web/core/dispatch.ts
export interface JsonSchema {
  readonly type?: 'object' | 'array' | 'string' | 'number' | 'integer' | 'boolean' | 'null';
  readonly description?: string;
  readonly properties?: Readonly<Record<string, JsonSchema>>;
  readonly required?: readonly string[];
  readonly enum?: readonly (string | number | boolean)[];
  readonly items?: JsonSchema;
  readonly minimum?: number; readonly maximum?: number;
  readonly maxLength?: number; readonly maxItems?: number;
  readonly additionalProperties?: boolean;
}

export interface CommandContext {
  readonly target: Element | null;
  readonly scope: Element | null;
  readonly paneId: string | null;
  readonly source: CommandSource;
  readonly actorLabel: string;
  readonly batchId?: string;
  readonly manifest: CapabilityManifest;
  readonly signal: AbortSignal;
  readonly clientOpId: string;                 // UUIDv7 idempotency key minted per invocation
}

export interface CommandResult<T = unknown> {
  readonly value: T;
  readonly undo?: () => Promise<void> | void;
  readonly redo?: () => Promise<void> | void;
  readonly expectedVersion?: UndoEntry['expectedVersion'];
  readonly undoToast?: boolean;                // non-blocking 6s <imp-toast> w/ [Undo] (pauses on hover/focus)
  readonly outcome?: 'applied' | 'pending' | 'unknown'; // 'unknown' = 2-phase one-way post-send disconnect
}

export interface CommandSpec<TArgs = Record<string, unknown>, TResult = unknown> {
  readonly id: string;                         // '<domain>.<verb>[_<noun>]', e.g. 'layout.split', 'table.sort'
  readonly title: string;
  readonly description: string;                // <= 200 chars, control-char free
  readonly category?: string;
  readonly icon?: string;
  readonly door: DoorClass;
  readonly capabilities: readonly Capability[];
  readonly argsSchema?: JsonSchema;            // enforced at boundary for webmcp/server/frame/mount (depth <= 5)
  readonly when?: WhenExpr;
  readonly confirm?: (args: TArgs, ctx: CommandContext) => {
    readonly title: string; readonly summary: string; readonly target?: string;
    readonly actionLabel?: string; readonly tone?: 'warn' | 'danger';
    readonly details?: ConfirmIntent['details'];
  };                                           // mandatory when door === 'one-way' (enforced at register time)
  readonly expose?: { readonly omnibox?: boolean; readonly webmcp?: 'direct' | 'inspect' | 'never' };
  readonly run: (args: TArgs, ctx: CommandContext) => Promise<CommandResult<TResult> | TResult> | CommandResult<TResult> | TResult;
}

export type DispatchErrorCode =
  | 'E_NOT_FOUND' | 'E_DISABLED_WHEN' | 'E_INVALID_ARGS' | 'E_CAP_DENIED' | 'E_TAINT_BLOCKED'
  | 'E_STALE_TARGET' | 'E_HUMAN_ACTIVE' | 'E_OFFLINE_ONE_WAY' | 'E_CANCELLED'
  | 'E_CONFIRM_TIMEOUT' | 'E_ABORTED' | 'E_OUTCOME_UNKNOWN' | 'E_HANDLER_FAILED';

export type DispatchResult<T = unknown> =
  | { readonly ok: true; readonly value: T; readonly clientOpId: string; readonly outcome: 'applied' | 'pending' }
  | { readonly ok: false; readonly code: DispatchErrorCode; readonly message: string; readonly clientOpId: string; readonly snapshot?: unknown };
```

- **Unspoofable human-only `<imp-confirm-gate>`:** Renders in a Top-Layer `<dialog>` at `FocusLayer: 'confirm'`, displays caller provenance badge + `commandId` + host-formatted `target`/`details` (never caller-supplied HTML or overridden prompt text), rejects events where `ev.isTrusted !== true`, ignores Enter/Space/click during a `350 ms` post-open anti-clickjack guard (preventing mid-typing accidental confirmation of async agent requests), queues concurrent requests FIFO (1 visible, max 4 queued, `120 s` timeout → `E_CONFIRM_TIMEOUT`), and registers **zero** WebMCP/`dispatch` approval commands. Inline non-blocking agent proposals render via `<imp-confirm-gate variant="inline">` with the same `isTrusted` & provenance rules.
- **Taint rule:** `clampTaintedManifest` strips every write/action/layout/navigate/clipboard/spawn/shell capability — even `ui.navigate` is stripped under taint so prompt-injected content cannot steer a user onto a trap surface before tricking a click; only `ui.read` and permitted `state.read` survive.

---

## 4. `clients/web/core/{reactive,queue,state,idb,transports}` — Local-First Sync, Signals & `0`-RTT Boot

### 4.1 Decoupled Two-Stage Pipeline: Eager Contiguous `seq` Ingestion vs Three-Lane rAF Flush

Data ingestion and DOM rendering are **strictly separated** so UI frame budgeting never drops, reorders, or tears the replicated state prefix:

```text
  Inbound StoreEvent (seq N) ──▶ [Stage 1: Eager Ingest (state.ts)]
                                   • Strictly contiguous `seq === lastSeq + 1` (gap -> hold buffer <= 500ms -> catch-up)
                                   • Applies in O(fields) to `remote` map, marks leaf signals DIRTY (0 DOM reads/writes)
                                   • Advances `remote.lastSeq = N`, retires `pending` entries with `ackSeq <= N`
                                                   │
                                                   ▼
                                 [Stage 2: 3-Lane Scheduler (queue.ts)]
                                   • P0 (input):   discrete user click/key/focus/local edit — flushes same frame (0ms lag)
                                   • P1 (render):  dirty signal effects & UI patches — <= 6.0ms/rAF, fair per-pane round-robin
                                   • P2 (idle):    IDB checkpoint, offscreen prefetch, syntax highlight, cache LRU
                                                   (requestIdleCallback w/ 250ms Safari timer fallback; yields on isInputPending)
```

- **Natural coalescing without lost transitions:** If a record flips `todo → in_progress → done` across `seq 101..103` within one `16.6 ms` frame, Stage 1 applies all three transitions in exact order (`remote.lastSeq = 103`, no stale intermediate state), while Stage 2 evaluates the subscribed DOM effect **once** on the next rAF (`done`) — exact `1` DOM write, `0` dropped events. Bounded P1 overflow promotes starved panes after `3` skipped frames so a 60 Hz plot in Pane A never starves Pane B.

### 4.2 `reactive.ts` — Three-State `CLEAN | CHECK | DIRTY` Push-Pull Signals & `BoundaryOwner`

```ts
// clients/web/core/reactive.ts (~160 LOC)
export interface ReadonlySignal<T> { readonly value: T; peek(): T; }
export interface Signal<T> extends ReadonlySignal<T> { value: T; }

export function signal<T>(initial: T, opts?: { readonly equals?: (a: T, b: T) => boolean }): Signal<T>;
export function computed<T>(fn: () => T, opts?: { readonly equals?: (a: T, b: T) => boolean }): ReadonlySignal<T>;
export function effect(fn: () => void | (() => void), opts?: { readonly signal?: AbortSignal; readonly lane?: 'P0' | 'P1' }): () => void;
export function batch<T>(fn: () => T): T;
export function untrack<T>(fn: () => T): T;

export interface BoundaryOwner {
  readonly id: string;                         // paneId or widget instance id
  onError(err: unknown): void;                 // trips enclosing <imp-error-boundary> & disposes only this owner's scope
}
export function createScope(opts: { readonly signal: AbortSignal; readonly owner?: BoundaryOwner }): {
  run<T>(fn: () => T): T;
  dispose(): void;
};
```

- **Exact three-state invalidation (glitch-free diamonds + early cutoff):** Writing a `Signal` (when `!equals(prev, next)`, default `Object.is`) marks direct subscribers `DIRTY` and transitive downstream nodes `CHECK`, enqueueing affected effects into `queue.ts` (`P0` inside a user gesture, `P1` from remote ingest). Reading a `CHECK` `computed` verifies its upstream sources in dependency order and recomputes **only** if a source actually changed version; if recomputation yields an `equals` value, downstream `CHECK` nodes revert to `CLEAN` without running. Unobserved `computed`s stay lazy (`0` CPU); link-epoch stamps prune unused conditional branches in `O(deps)`.
- **Per-boundary fault & cycle quarantine:** Synchronous `computed` cycles throw `E_SIGNAL_CYCLE`. Effects exceeding `64` self-re-triggers within one flush or throwing an uncaught exception dispose **only** their owning `BoundaryOwner` scope and invoke `owner.onError(err)` (mounting `<imp-error-boundary>` with `[Reload widget | Reset local state | Copy error]`), while every sibling effect in the same P1 flush completes unaffected.

### 4.3 `state.ts`, `StoreTransport` & SQLite `op_dedupe` — Three-Stratum Local-First State

Every piece of UI state belongs to **exactly one** of three strata (never mixed in ad-hoc component globals):

| Stratum | Authority & Lifetime | Contents & Invariants |
|---|---|---|
| **1. `remote`** | Server prefix at `(storeId, storeUid, schemaVersion, lastSeq)`; cached in IDB `boot_snapshot` | Replicated `Node`s (tag-indexed), `Edge`s, and typed ORM `TableRow`s. Mutated **only** by `SyncTransport` snapshots and contiguous `seq` events. |
| **2. `pending`** | Client causal-DAG outbox persisted in IDB until `remote.lastSeq >= ackSeq` (or terminal reject) | `two-way` optimistic ops (UUIDv7 `clientOpId`, `dependsOn`, field-level overlay, auto-rebase, 3-way conflict) + transient `one-way` 2-phase tracker (`inflight → confirmed \| rejected \| unknown`). |
| **3. `local`** | Client-only; 3 sub-scopes | `transient` (memory: hover, open menu, active drag), `persisted` (IDB/localStorage: unsent composer drafts, per-tier layout deltas, prefs, frecency — **never** overwritten by server events), `url` (address-bar query/hash: active view, focus target, filter, time range — shareable & `popstate`-synced). |

```ts
// clients/web/core/state.ts — 100% domain-free; maps 1:1 onto Impromptu Store & generic backends
export type JsonValue = string | number | boolean | null | readonly JsonValue[] | { readonly [k: string]: JsonValue };
export type JsonObject = { readonly [k: string]: JsonValue };
export type SqlScalar = string | number | boolean | null;
export type Handle = `${'human' | 'agent' | 'role' | 'node'}:${string}`;
export type EntityKey = `node:${string}` | `row:${string}:${string}` | `edge:${string}:${string}:${Handle}`;

/** Mirrors Store `Node` (tag-indexed document w/ versioned JSON body). */
export interface NodeRecord {
  readonly id: string;
  readonly tags: readonly string[];            // normalized lowercase, sorted (supports `prefix:value` facets)
  readonly owner: string;
  readonly body: JsonObject;
  readonly version: number;                    // u64 CAS version (safe integer)
  readonly updated_at: number;                 // epoch ms
  readonly deleted?: boolean;
}

export interface EdgeRecord {
  readonly src: string;
  readonly dst: Handle;
  readonly kind: string;                       // '' for untyped link
  readonly created_at: number;
}

/** Mirrors Store ORM `RowData` for typed plugin tables. */
export interface TableRowRecord {
  readonly table: string;
  readonly pk: string | number;
  readonly fields: Readonly<Record<string, SqlScalar>>;
  readonly version?: number;
}

export interface NodeQuerySpec {
  readonly kind: 'nodes';
  readonly owner?: string;
  readonly tags?: readonly string[];           // AND (all required)
  readonly anyTags?: readonly string[];        // OR (at least one)
  readonly excludeTags?: readonly string[];    // NOT
  readonly orderBy?: { readonly field: 'updated_at' | 'id' | `body.${string}`; readonly dir: 'asc' | 'desc' };
  readonly limit?: number;
  readonly cursor?: string;                    // keyset `(sortValue, id)` cursor (0 offset drift on live inserts)
}

export type TableFilter =
  | { readonly op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte' | 'like'; readonly col: string; readonly val: SqlScalar }
  | { readonly op: 'in'; readonly col: string; readonly vals: readonly SqlScalar[] }
  | { readonly op: 'is_null' | 'is_not_null'; readonly col: string };

export interface TableQuerySpec {
  readonly kind: 'table';
  readonly table: string;
  readonly filters?: readonly TableFilter[];
  readonly orderBy?: readonly { readonly col: string; readonly dir: 'asc' | 'desc' }[];
  readonly limit?: number;
  readonly cursor?: string;
}

export type QuerySpec = NodeQuerySpec | TableQuerySpec;

/** Explicit partial-cache honesty: bounded IDB caches NEVER masquerade as complete query results. */
export type QueryCompleteness = 'loading' | 'partial-cache' | 'stale-offline' | 'complete';

export interface QueryResult<T> {
  readonly items: readonly T[];
  readonly completeness: QueryCompleteness;
  readonly totalKnown: number;                 // items.length (shown as `142+` when completeness !== 'complete' || hasMore)
  readonly totalExact: number | null;          // non-null ONLY when server confirmed full count
  readonly hasMore: boolean;
  readonly asOfSeq: number;
  readonly nextCursor: string | null;
  readonly loadMore: () => Promise<void>;
}

/** Exact 1:1 alignment with Store `Precondition` & `CommitOp` (+ additive RFC-7396 `PatchNode`). */
export type Precondition =
  | { readonly NodeVersion: { readonly id: string; readonly expected: number } }
  | { readonly EdgeExists: { readonly src: string; readonly dst: Handle; readonly kind?: string; readonly exists: boolean } }
  | { readonly TableVersion: { readonly table: string; readonly pk: SqlScalar; readonly expected: number } };

export type CommitOp =
  | { readonly PutNode: { readonly id?: string; readonly tags?: readonly string[]; readonly body: JsonObject } }
  | { readonly PatchNode: { readonly id: string; readonly patch: JsonObject } } // RFC-7396 merge-patch (null deletes key)
  | { readonly DeleteNode: { readonly id: string } }
  | { readonly AddTags: { readonly id: string; readonly tags: readonly string[] } }
  | { readonly RemoveTags: { readonly id: string; readonly tags: readonly string[] } }
  | { readonly PutEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } }
  | { readonly DeleteEdge: { readonly src: string; readonly dst: Handle; readonly kind?: string } }
  | { readonly EmitEvent: { readonly kind: string; readonly target: string; readonly payload?: JsonObject } }
  | { readonly TablePut: { readonly table: string; readonly pk: SqlScalar; readonly values: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } }
  | { readonly TablePatch: { readonly table: string; readonly pk: SqlScalar; readonly fields: Readonly<Record<string, SqlScalar>>; readonly silent?: boolean } }
  | { readonly TableDelete: { readonly table: string; readonly pk: SqlScalar; readonly silent?: boolean } };

export type PendingStatus = 'queued' | 'inflight' | 'acked' | 'conflict' | 'failed' | 'unknown';

export interface OutboxEntry {
  readonly clientOpId: string;                 // UUIDv7 — persisted & sent in CommitMeta.client_op_id
  readonly storeId: string;
  readonly door: 'two-way' | 'one-way';
  readonly dependsOn: readonly string[];       // causal parent clientOpIds (blocks dispatch if parent unacked/conflicted)
  readonly preconditions: readonly Precondition[];
  readonly ops: readonly CommitOp[];
  readonly baseSnapshot: Readonly<Record<EntityKey, JsonObject>>; // touched fields at mutation time for 3-way rebase
  readonly status: PendingStatus;
  readonly ackSeq?: number;                    // held in 'acked' overlay until remote.lastSeq >= ackSeq (0 flicker)
  readonly attempts: number;
  readonly createdAt: number;
  readonly conflict?: { readonly serverVersion: number; readonly serverFields: JsonObject; readonly reason: string };
  readonly error?: { readonly kind: 'precondition' | 'idempotency' | 'permission' | 'vetoed' | 'validation' | 'depth' | 'backend'; readonly message: string };
}

export interface SyncStatus {
  readonly storeId: string;
  readonly phase: 'hydrating' | 'live' | 'reconnecting' | 'offline'; // 'reconnecting' masked in UI for first 2,000ms
  readonly lastSeq: number;
  readonly pendingCount: number;
  readonly conflictCount: number;
  readonly unknownCount: number;               // one-way ops whose post-send network outcome needs reconciliation
  readonly uiUpdateAvailable: string | null;   // new ui_version `<sha16>` ready for clean swap
}

export type ResyncReason = 'store_changed' | 'schema_changed' | 'cursor_ahead' | 'gap_exceeded';

export type OpStatusKind = 'pending' | 'committed' | 'rejected' | 'unknown';

export interface SyncTransport {
  connect(cursor: { readonly storeId: string; readonly storeUid: string | null; readonly schemaVersion?: number | null; readonly sinceSeq: number },
          onEvent: (ev: InboundSyncEvent) => void, signal: AbortSignal): void;
  read(storeId: string, query: QuerySpec | { readonly kind: 'node'; readonly id: string } | { readonly kind: 'edges'; readonly nodeId: string; readonly dir: 'out' | 'in' } | { readonly kind: 'tag_counts'; readonly prefix?: string }, signal: AbortSignal): Promise<TransportReadResult>;
  commit(req: { readonly storeId: string; readonly clientOpId: string; readonly preconditions: readonly Precondition[]; readonly ops: readonly CommitOp[] }, signal: AbortSignal): Promise<TransportCommitResult>; // CommitResult includes client_op_id?, deduped?, outcome_truncated?
  probeOp?(storeId: string, clientOpId: string, signal: AbortSignal): Promise<{ readonly status: OpStatusKind | 'not_found'; readonly seq?: number; readonly outcome?: JsonObject; readonly error?: string }>;
}

export interface UiState {
  readonly sync: ReadonlySignal<SyncStatus>;
  node(id: string): ReadonlySignal<NodeRecord | undefined>;                  // effective = remote + pending overlay
  nodeField<T extends JsonValue = JsonValue>(id: string, field: string): ReadonlySignal<T | undefined>; // O(1) leaf signal
  row(table: string, pk: string | number): ReadonlySignal<TableRowRecord | undefined>;
  rowField<T extends SqlScalar = SqlScalar>(table: string, pk: string | number, col: string): ReadonlySignal<T | undefined>;
  edges(nodeId: string, dir?: 'out' | 'in', kind?: string): ReadonlySignal<readonly EdgeRecord[]>;
  query(spec: NodeQuerySpec, opts: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<NodeRecord>>;
  queryTable(spec: TableQuerySpec, opts: { readonly signal: AbortSignal }): ReadonlySignal<QueryResult<TableRowRecord>>;
  mutate(tx: { readonly clientOpId: string; readonly door: 'two-way' | 'one-way'; readonly dependsOn?: readonly string[];
               readonly preconditions?: readonly Precondition[]; readonly ops: readonly CommitOp[] }): Promise<OutboxEntry>;
  resolveConflict(clientOpId: string, choice: 'keep-mine' | 'take-server' | { readonly merged: readonly CommitOp[] }): Promise<void>;
  dismissOp(clientOpId: string): void;                                       // clears 'failed' or verified 'unknown'
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  local<T extends JsonValue>(scope: 'transient' | 'persisted' | 'url', key: string, fallback: T): Signal<T>;
}
```

**End-to-end consistency, conflict & uptime guarantees:**

1. **Transactional SQLite `op_dedupe` (`CommitMeta.client_op_id`):** Store's `commit` path accepts optional `CommitMeta { client_op_id: Option<String>, request_hash: Option<String>, delegated_tags: Vec<String> }` (`client_op_id`: `1..=128` ASCII `[A-Za-z0-9._:-]`, excluding `.` and `..`) and checks/inserts `op_dedupe(caller TEXT NOT NULL, client_op_id TEXT NOT NULL, request_hash TEXT NOT NULL, status TEXT NOT NULL, seq INTEGER, outcome_json TEXT, error TEXT, boot_id TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (caller, client_op_id))` inside the **same** SQLite write transaction (pruning rows older than `7 d` or above `50,000` entries in batches of `256`), echoing `client_op_id` on committed `StoreEvent`s and `CommitResult`. Retrying a timed-out `POST /api/commit` with a matching `request_hash` returns the original `CommitResult` with `deduped: true` and zero duplicate writes; outcomes exceeding `64 KiB` (`OP_DEDUPE_MAX_OUTCOME_BYTES`) compact stored node/event payloads and replay with `outcome_truncated: true` (preserving exact `head_seq` and `client_op_id` so clients re-read full entities at `head_seq` when needed). Reusing a `client_op_id` with a different canonical payload fails closed with `409 Conflict` (`CommitError::IdempotencyConflict`, `code: "E_IDEMPOTENCY_MISMATCH"`). Caller principal normalization remains strictly server-derived (`actor`/`owner` omitted by client, stamped from authenticated session; `untrusted` requests rejected `403`).
2. **Flicker-free `'acked'` hold & causal DAG drain:** On `200 OK` (`CommitResult { head_seq, client_op_id, deduped, outcome_truncated }`), an outbox entry moves `inflight → acked` (`ackSeq = head_seq`) and stays in the optimistic overlay until Stage 1 ingests `remote.lastSeq >= ackSeq`, eliminating read-your-writes flicker when HTTP returns half a RTT ahead of SSE. Dependent entries (`dependsOn: [parentOpId]`) wait if any parent is `queued`/`inflight` and pause (never fire out-of-order) if a parent enters `conflict` or `failed`; client-generated UUIDv7 node IDs make create→link chains deterministic offline without temp-ID rewriting.
3. **Field-level auto-rebase & zero-loss conflict UI:** On `CommitError::PreconditionFailed` for a `PatchNode`, `AddTags`/`RemoveTags`, or `TablePatch`, `state.ts` compares changed fields between `baseSnapshot` and current `remote`: if field-disjoint, it automatically rebases `NodeVersion`/`TableVersion` to the new server version and retries (up to `2` auto-rebases); if overlapping on the same field, it marks `status: 'conflict'` (never silently overwriting either user's or agent's edit) and surfaces a non-blocking `[Keep mine | Take server]` resolver. `IdempotencyConflict`, `PermissionDenied`, `Vetoed`, `Validation`, and `DepthExceeded` transition immediately to `failed` (rollback overlay + actionable toast, never infinite retry); `Backend`/5xx/network errors retry with exponential backoff + full jitter (`250 ms → 30 s`, instant drain on `online` / `visibilitychange`).
4. **Two-phase `at-most-once` `one-way` semantics (`GET /api/ops/{client_op_id}`):** `door: 'one-way'` operations (a) reject immediately with `E_OFFLINE_ONE_WAY` when already offline (never queued silently for stale hours-later execution), (b) never apply fake optimistic state (rendering explicit `pending` busy state instead), and (c) reserve a `boot_id`-leased `pending` row in `op_dedupe` before side effects execute. If transport disconnects **after** bytes were sent, the entry transitions to `status: 'unknown'` (never blind auto-replay): on reconnect, `state.ts` calls `probeOp(storeId, clientOpId)` (`GET /api/ops/{client_op_id}?store_id=<id>`, caller-scoped) returning `status: 'pending' | 'committed' | 'rejected' | 'unknown'` (`404 E_OP_NOT_FOUND` when never received). A `pending` reservation left by a prior `boot_id` (server crash/restart mid-flight) resolves to `status: 'unknown'` (and duplicate retry with that `client_op_id` fails closed with `409 E_OP_UNKNOWN`), keeping `'unknown'` surfaced with explicit `[Check status | Retry with confirmation | Dismiss]` so an irreversible action never fires twice.
5. **Compaction, schema-change, store-switch & server-restart recovery:** `/api/events?store_id=<id>&since=<lastSeq>[&store_uid=<uid>&schema_version=<ver>]` (or multi-store `cursors=<store_id>.<store_uid>.<seq>[@<schema_version>],...`) opens with `event: hello` carrying `{ store_id, store_uid, schema_version, head_seq, events_floor_seq, max_gap, boot_id, ui_version, stores }` (paired with `POST /api/read` `StoreSnapshot { store_uid, schema_version, seq, events_floor_seq, results }` and `x-imp-store-{uid,schema-version,seq,floor-seq}` headers, plus `GET /api/version` `{ build_id, asset_manifest_hash, schema_version, min_client_schema }`). `store_uid` is a persistent per-database identifier initialized in `store_meta` alongside `schema_version` (`>= 1`, incremented on table DDL) and `events_floor_seq` (`>= 0`, advanced on log compaction). Whenever the server emits `event: resync` (`{ store_id, store_uid, schema_version, requested_since, head_seq, events_floor_seq, max_gap, reason }`) with `reason` in `'store_changed'` (`store_uid` mismatch — DB recreated/replaced), `'schema_changed'` (`schema_version` mismatch), `'cursor_ahead'` (`requested_since > head_seq`), or `'gap_exceeded'` (`requested_since < events_floor_seq` or `head_seq - requested_since > max_gap`, default `2,000`), `state.ts` re-fetches active queries via `POST /api/read` and swaps `remote` inside one `batch()` (zero white flash, zero lost `local` drafts, zero lost `pending` ops; `'store_changed'` flags existing `pending` ops for user review rather than replaying against a foreign DB). Switching `store_id` in multi-store mode switches to that store's isolated `(storeId, storeUid)` partition cleanly.

### 4.4 `idb.ts`, Multi-Tab `sse_worker.ts`, `0`-RTT Warm Boot & Atomic `ui_version` SW

- **Partitioned, bounded `idb.ts`:** Database keyed by `imp-ui-v1:<principalHash>:<storeId>`, storing `meta` (`schemaVersion`, `storeUid`, `lastSeq`; schema bump clears cached `entities`/`boot_snapshot` while migrating `outbox` + `local_persisted`), `boot_snapshot` (compact pre-packed record keyed by `viewId`, `<= 128 KiB` target / `<= 512 KiB` cap so deep links never flash the wrong view, single `<= 12 ms` frame-1 read), `entities` (bounded `10,000` records / `<= 25 MiB` two-tier LRU; active subscriptions & outbox refs pinned), `outbox` (never LRU-evicted; entries replaying after `> 7 d` offline re-verify CAS `Precondition` past `op_dedupe` TTL), and `local_persisted` (never LRU-evicted). A single leader tab per `storeId` acquired via `navigator.locks` with `AbortSignal.timeout(5_000)` (preventing frozen-tab deadlocks; fallback `BroadcastChannel` lease) flushes coalesced `P2` checkpoints (`>= 1 s` debounce + `pagehide` flush) and broadcasts outbox mutations to sibling tabs; `QuotaExceededError` prunes `entities` by 50% and retries; blocked/private IDB degrades transparently to in-memory `remote` with a quiet status indicator. Background tabs (`document.hidden`) skip rAF `P1` DOM work (flushing once on `visibilitychange`) while Stage 1 stays fresh for `imp ui state`, and pause idle fallback SSE sockets on iOS Safari to stay under connection caps.
- **Multi-tab `sse_worker.ts` + Safari fallback:** Where `typeof SharedWorker === 'function'`, one worker multiplexes `/api/events` across all same-origin tabs (1 SSE connection for `N` tabs). Each tab registers a unique `tabId` (UUIDv4) + `visible: boolean` + `storeId`; store events fan out to tabs subscribed to that `storeId`, while tab-targeted `ui_drive_req` frames route **exclusively** to the matching `tabId` port (dead ports pruned on `pagehide` or missed `10 s` ping). Where `SharedWorker` is absent (iOS Safari), `store.ts` falls back transparently to per-tab `EventSource` (with background-tab sleep tolerance and instant `visibilitychange` resume) while reusing the same `BroadcastChannel` outbox sync.
- **`0`-RTT warm startup (`<= 50 ms` p95, `CLS = 0.00`) & atomic `ui_version` upgrades:**
  - Immutable `/assets/<sha16>/ui/*` files load from browser disk cache in `0` RTT even without a Service Worker; in parallel, `idb.ts` hydrates `boot_snapshot` + `outbox` + `local_persisted` in a single read, rendering the full interactive workspace with `completeness: 'partial-cache'` before `/api/events` finishes connecting (including while offline).
  - Opt-in `clients/web/core/sw.ts` caches the app-shell HTML + complete `ui_version` manifest atomically so full offline `F5` navigation works with `0` network RTT and **never** mixes chunks across versions: when `hello.ui_version !== currentUiVersion`, the new SW prefetches its manifest in `P2` idle and sets `sync.uiUpdateAvailable` (non-disruptive `Update ready` pill — never force-reloads mid-draft; activates automatically on next idle navigation or when all tabs update). If a lazy `ensureComponent()` ever gets `404` on an evicted version, it surfaces a clean 1-click reload prompt. Any `logout` command or `401 Unauthorized` wipes SW caches, `idb.ts` partitions, and session storage immediately (`<= 100 ms`) across all tabs.

---

## 5. `clients/web/core/webmcp/` & `imp ui` — TOCTOU-Free Universal Agent Surface

### 5.1 `drivable.ts` & `webmcp/registry.ts` — Semantic Keys, `expectEpoch` & `<= 32`-Tool Projection

```ts
// clients/web/core/drivable.ts
export interface DrivableSpec<TState extends JsonObject = JsonObject> {
  readonly kind: string;                         // e.g. 'imp-table', 'imp-plot', 'swarm.feed'
  readonly key?: string | (() => string);        // semantic stable key (e.g. 'pane:feed', 'field:model', 'table:tasks')
  readonly label: string | (() => string);       // human & agent label (defaults to accessible name)
  readonly state: () => TState;                  // pure, synchronous, bounded (<= 4 KiB JSON) snapshot
  readonly tainted?: () => boolean;              // true when surface renders untrusted external content
  readonly commands?: readonly CommandSpec[];    // auto-registered in dispatch.ts under same AbortSignal
  readonly expose?: 'direct' | 'inspect';        // default: 'direct' for shell/widget, 'inspect' for <imp-*> leaves
}

export function attachDrivable<TState extends JsonObject>(
  el: HTMLElement,
  spec: DrivableSpec<TState>,
  opts: { readonly signal: AbortSignal },
): { readonly ref: string; bumpEpoch(): void };

// clients/web/core/webmcp/registry.ts
export interface DrivableNodeSnapshot {
  readonly ref: string;                          // session-unique monotonic instance id (never recycled!)
  readonly key?: string;                         // stable semantic key across re-renders (preferred by agents)
  readonly stateEpoch: number;                   // monotonic revision bumped on target/identity/data change
  readonly kind: string;
  readonly label: string;
  readonly paneId: string | null;
  readonly focused: boolean;
  readonly tainted?: boolean;
  readonly state: JsonObject;
  readonly commands: readonly { readonly id: string; readonly door: DoorClass; readonly description: string; readonly argsSchema?: JsonSchema }[];
  readonly children?: readonly DrivableNodeSnapshot[];
}

export interface UiActArgs {
  readonly ref?: string;                         // exact instance ref from ui.inspect (mutually optional w/ key)
  readonly key?: string;                         // stable semantic key (scoped by paneId if non-unique)
  readonly paneId?: string;
  readonly itemKey?: string;                     // collection item/row key (works even when virtualized off-screen!)
  readonly command: string;
  readonly args?: Record<string, unknown>;
  readonly expectEpoch?: number;                 // mandatory for non-read agent calls -> E_STALE_TARGET on mismatch
  readonly batchId?: string;                     // groups multi-step turn for atomic 1-click Undo
}

export interface ProjectedTool {
  readonly name: string;                         // /^[a-z][a-z0-9_-]{1,63}$/ (canonical dotted id `a.b` maps `.` -> `__`, e.g. `ui__inspect`; collisions rejected w/ E_TOOL_NAME_COLLISION)
  readonly description: string;                  // sanitized, <= 200 chars, suffixed `[door:<d>]`
  readonly inputSchema: JsonSchema;
  readonly annotations: {
    readonly readOnlyHint: boolean;              // door === 'read'
    readonly destructiveHint: boolean;           // door === 'one-way'
    readonly idempotentHint: boolean;            // true only when pure read, idempotent set, or op_dedupe-backed (never blanket true)
    readonly door: DoorClass;
    readonly capabilities: readonly Capability[];
    readonly paneId: string | null;
    readonly source: 'shell' | 'widget' | 'component' | 'frame';
  };
  readonly execute: (input: Record<string, unknown>, caller?: AgentCaller) => Promise<DispatchResult>;
}

export interface WebMcpRegistry {
  readonly tools: ReadonlySignal<readonly ProjectedTool[]>; // guaranteed length <= 32
  inspect(opts?: { readonly paneId?: string; readonly ref?: string; readonly key?: string; readonly depth?: number; readonly maxBytes?: number; readonly cursor?: string }): {
    readonly tabId: string;
    readonly view: string;
    readonly activePaneId: string | null;
    readonly focusLayer: FocusLayer;
    readonly humanActive: boolean;               // true within 3s of human typing or active pointer gesture
    readonly surfaceTainted: boolean;            // OR of visible inspected nodes' tainted() -> marks turn tainted!
    readonly sync: Pick<SyncStatus, 'storeId' | 'phase' | 'lastSeq' | 'pendingCount' | 'conflictCount' | 'unknownCount'>;
    readonly panes: readonly { readonly paneId: string; readonly widget: string; readonly title: string; readonly slot: string; readonly pin?: string; readonly focused: boolean }[];
    readonly tree: readonly DrivableNodeSnapshot[];
    readonly nextCursor?: string;
  };
  act(req: UiActArgs, caller: AgentCaller): Promise<DispatchResult>;
}
```

**Active-scope tool budget, TOCTOU protection & virtualized-row contract:**

1. **Bounded `<= 32` direct tool projection:** (a) `2` always-on meta-tools (`ui.inspect`, capped at `16 KiB` with `nextCursor` drill-down, and `ui.act`); (b) `<= 6` core workspace tools (`layout.switch_view`, `layout.focus`, `layout.split`, `layout.resize`, `layout.zoom`, `ui.undo`); (c) `<= 16` direct commands from the topmost active overlay (never `<imp-confirm-gate>`) or focused pane (including `pane_<frameId>_<tool>` forwarded from `<imp-frame>`, capped at `8` direct/frame); (d) `<= 8` direct commands from visible sibling panes in DOM order. Hidden/collapsed/inert panes (`el.inert === true`, including `'exiting'` presence nodes and inactive keep-alive tabs) project **zero** direct tools.
2. **TOCTOU-free `ref`/`key` + `expectEpoch`:** `ref` IDs use a strictly monotonic counter (never recycled across unmount/remount). Every `two-way` or `one-way` call through `ui.act` checks `expectEpoch === node.stateEpoch` (mandatory from `webmcp`/`server` callers); on mismatch (live stream swapped the target, filter changed, or row mutated), `ui.act` rejects without side effects with `E_STALE_TARGET` and embeds the fresh `DrivableNodeSnapshot` in `result.snapshot` so the agent re-evaluates in 1 round-trip.
3. **Unmounted virtualized rows (zero DOM bloat, 100% reachability):** Virtualized collections (`<imp-table>`, `<imp-list>`, `<imp-tree>`, `<imp-feed>`) do **not** register per-row `DrivableSpec`s or force-mount hidden rows into `ui.inspect`. Instead, the collection itself exposes its visible slice + `{ completeness, totalKnown, totalExact, selection, sort, filter }` and handles `itemKey`-addressed commands (`select`, `activate`, `focus`, `expand`, `edit`, `row_action`) directly against the data key — scrolling the item into the virtual window via `core/virtual.ts` before focusing or activating when visible confirmation is needed.
4. **Co-driving safety (`E_HUMAN_ACTIVE`, batch undo & kill-switch):** If a human typed into an editable control or held a pointer drag within the last `3,000 ms`, non-read agent calls targeting that focused control or calling focus/view-changing commands (`layout.switch_view`, `layout.focus`, `omnibox.focus`) return `E_HUMAN_ACTIVE` instead of stealing cursor/keystrokes (background reads and explicitly user-invoked commands still succeed). Multi-step agent calls carrying the same `batchId` (default: turn ID) collapse into one atomic `Undo agent actions (N)` entry on `doors`' undo ring. While an agent drives the tab, the shell shows a quiet `info` indicator (`Agent · <tool>`) and `Mod+Period` (`⌘.` / `Ctrl+.`) (or clicking the pill) immediately aborts all in-flight agent `AbortSignal`s (`E_ABORTED`) and pauses external driving for that tab.

### 5.2 Isolated Browser W3C WebMCP Leaf (`clients/web/core/webmcp/browser.ts`, `~45` LOC)

- Activates only when `globalThis.isSecureContext === true` and `ui.webmcp.browser !== false`; silent `0`-overhead no-op on non-secure HTTP or browsers without WebMCP (`registry.ts` and `server.ts` remain fully active).
- Isolates all W3C WebMCP draft IDL differences in one leaf file: probes `navigator.modelContext?.registerTool` (with `AbortSignal` or returned unregister handle) and split `window.toolManager?.registerTool` / `document.modelContext`, syncing tool additions/removals differentially on microtask-coalesced changes. No other file in `clients/web/` references `modelContext` or `toolManager`.
- Every browser WebMCP call enters `dispatch` with `source: 'webmcp'`, `actorLabel: 'Browser Agent (WebMCP)'`, and session taint tracking: once a browser-agent session reads a surface with `surfaceTainted === true`, `browser.ts` flips the session's `CapabilityManifest.tainted = true` (filtering mutating tools and rejecting writes with `E_TAINT_BLOCKED`) until the user explicitly clears or navigates cleanly.

### 5.3 Server Relay (`clients/web/shell/webmcp_server.ts`) & `imp ui` CLI

```text
imp ui state  [--pane <id>] [--key <k>|--ref <r>] [--client <tab-id>] [--json]
imp ui tools  [--pane <id>] [--client <tab-id>] [--json]
imp ui call   <tool> [--args '<json>'] [--key <k>|--ref <r>] [--item-key <k>] [--expect-epoch <n>] [--batch <id>] [--client <tab-id>] [--timeout-ms 10000] [--json]
imp ui schema [--section tokens|components|mount|layout|widgets|commands|chords|frame] [--llms] [--json]
imp ui check  [<path>...] [--strict] [--json]
imp ui init-widget <id> [--mode spec|frame] [--dir <path>]
```

- **Per-tab `tab_id` routing (zero ambiguity):** Each browser tab sends a `tab_id` (routed cleanly through `sse_worker.ts` per port) and visibility state via `/api/ui/clients`. When `--client` is omitted, `POST /api/ui/{state,tools,call}` selects the **sole** `visible === true` tab (or sole connected tab); if `0` tabs exist it returns `409 E_NO_ACTIVE_CLIENT` immediately (never hangs); if `>= 2` tabs are simultaneously visible it returns `409 E_AMBIGUOUS_CLIENT` with `[{ tab_id, view, title, last_active_ms }]`.
- **Authenticated taint & `reply_nonce` integrity:** When invoked inside an agent turn, `imp ui` forwards `IMP_TURN_TOKEN` (in HTTP header `Authorization` / `X-Imp-Turn-Token`, never in `argv`); the server looks up authoritative kernel turn provenance + capability manifest, enforces taint server-side (rejecting mutating `call`s with `403 E_TAINT_BLOCKED` before hitting the browser, and marking the kernel turn tainted whenever `ui state` returns `surfaceTainted: true`), mints a correlation `req_id` + single-use 128-bit `reply_nonce` bound to `(req_id, tab_id, principal)`, emits `event: ui_drive_req` solely to `tab_id` (max `8` in-flight/tab), and accepts `POST /api/ui/drive_reply` (`<= 256 KiB`, `10 s` default timeout, `125 s` for `one-way`) only when `(req_id, reply_nonce, principal)` matches in constant time.
- **Single build-generated schema (`imp ui schema --json` v2 + CEM + `/llms.txt`):** Exports all 44 tokens + `ThemeManifest` schema, full Custom Elements Manifest v2.1 for all `<imp-*>` components (props, slots, events, ARIA, drivable state/commands), `UiDocument`/`UiPatch`/`BindingExpr`/`LayoutDelta` schemas, `WidgetManifest`/`CommandSpec`/`KeyBinding` schemas, `<imp-frame>` protocol schema, and a compact `<= 16 KiB` `/llms.txt` reference verified drift-free by `doctor.sh #10h`.

---

## 6. `clients/web/core/mount.ts`, `clients/web/core/layout.ts` & `clients/web/core/floating.ts` — Declarative Trees & Layouts

### 6.1 `mount.ts` — Declarative `UiDocument`, Streaming `UiPatch` & Depth-3 `BindingExpr`

Retires `clients/web/core/view_spec.ts` and `ui/widgets/construction/`. Declarative JSON mounts **any registered `<imp-*>`** (including `<imp-pane widget="...">` in layout mode) with zero second component vocabulary:

```ts
// clients/web/core/mount.ts (~250 LOC; 0 eval, 0 new Function, mirrored in Rust clients/web/src/surface_verify.rs)
export type BindingScope = 'query' | 'node' | 'item' | 'form' | 'param' | 'local' | 'args' | 'event' | 'sync';

export type BindingFn =
  | 'eq' | 'ne' | 'gt' | 'gte' | 'lt' | 'lte' | 'in' | 'and' | 'or' | 'not' | 'if' | 'coalesce' | 'count' | 'get';

export type FormatKind =
  | 'number' | 'compact' | 'si' | 'bytes' | 'iec' | 'percent' | 'rate' | 'duration' | 'date' | 'reltime' | 'missing';

export type BindingExpr =
  | { readonly $ref: `${BindingScope}.${string}`; readonly format?: FormatKind; readonly unit?: string; readonly tz?: string; readonly fallback?: JsonValue }
  | { readonly $fn: BindingFn; readonly args: readonly (JsonValue | BindingExpr)[] }; // max nesting depth 3

export interface TwoWayBinding {
  readonly scope: 'form' | 'param' | 'local';
  readonly key: string;                          // max 4 dotted segments; rejects __proto__/constructor/prototype
  readonly default?: JsonValue;
  readonly debounceMs?: number;                  // default 0 (120ms for URL 'param')
}

export interface ActionBinding {
  readonly command: string;                      // routed via dispatch() + doors (clamped to doc CapabilityManifest)
  readonly args?: Readonly<Record<string, JsonValue | BindingExpr>>;
}

export interface UiNode {
  readonly id: string;                           // /^[a-zA-Z][a-zA-Z0-9_-]{0,63}$/, unique per document
  readonly tag: `imp-${string}`;                 // validated against registered catalog & MountMode allowlist
  readonly slot?: string;                        // stamps data-slot="<slot>" (placed via CSS grid/flex, 0 reparent)
  readonly props?: Readonly<Record<string, JsonValue | BindingExpr>>;
  readonly bind?: TwoWayBinding;
  readonly when?: BindingExpr;                   // animated/gated cleanly through motion.presence()
  readonly each?: { readonly source: BindingExpr; readonly key?: string; readonly template: UiNode }; // cap 200 (else <imp-list>/<imp-table>)
  readonly on?: Readonly<Record<`imp-${string}`, ActionBinding>>;
  readonly skeleton?: boolean;                   // progressive streaming placeholder (cleared on doc.commit or 30s stall timeout)
  readonly children?: readonly UiNode[];         // nested authoring form (mutually exclusive w/ childIds)
  readonly childIds?: readonly string[];         // flat id-adjacency form for progressive LLM JSONL streaming
}

export interface DeclarativeCommand {
  readonly id: string; readonly title: string; readonly description: string;
  readonly door: 'read' | 'two-way' | 'one-way';
  readonly capabilities: readonly Extract<Capability, 'ui.read' | 'ui.navigate' | 'ui.select' | 'state.read' | `state.read:${string}` | 'state.write' | `state.write:${string}`>[]; // never agent.spawn or shell
  readonly argsSchema?: JsonSchema;
  readonly op: CommitOp;                         // field values may contain BindingExpr ($form.*, $args.*)
  readonly confirm?: { readonly title: string; readonly summary: string; readonly tone?: 'warn' | 'danger' };
}

export interface UiDocument {
  readonly schemaVersion: 1;
  readonly id: string;
  readonly title?: string;
  readonly queries?: Readonly<Record<string, QuerySpec>>;  // checked against manifest.reads
  readonly form?: Readonly<Record<string, { readonly default: JsonValue; readonly schema?: JsonSchema }>>;
  readonly params?: Readonly<Record<string, { readonly default: string; readonly url?: boolean }>>;
  readonly commands?: readonly DeclarativeCommand[];       // checked against manifest.writes; auto-exposed to WebMCP
  readonly capabilities?: CapabilityManifest;              // intersected (never widened) w/ caller/host manifest
  readonly root: UiNode | string;
  readonly nodes?: readonly UiNode[];
}

export type UiPatch =
  | { readonly op: 'doc.init'; readonly id: string; readonly title?: string; readonly rootId: string; readonly capabilities?: CapabilityManifest }
  | { readonly op: 'query.set'; readonly name: string; readonly spec: QuerySpec }
  | { readonly op: 'form.set'; readonly key: string; readonly value: JsonValue }
  | { readonly op: 'node.upsert'; readonly node: UiNode }
  | { readonly op: 'node.props'; readonly id: string; readonly props: Readonly<Record<string, JsonValue | BindingExpr | null>> }
  | { readonly op: 'node.children'; readonly id: string; readonly childIds: readonly string[] }
  | { readonly op: 'node.remove'; readonly id: string }
  | { readonly op: 'command.upsert'; readonly command: DeclarativeCommand }
  | { readonly op: 'doc.commit' }
  | { readonly op: 'doc.error'; readonly code: string; readonly message: string; readonly nodeId?: string };

export type MountMode = 'inline' | 'widget' | 'layout';

export function mountDocument(
  container: HTMLElement,
  doc: UiDocument,
  ctx: { readonly state: UiState; readonly manifest: CapabilityManifest; readonly scopeId: string; readonly mode: MountMode; readonly signal: AbortSignal },
): { readonly ok: true; readonly root: HTMLElement; applyPatch(p: UiPatch | readonly UiPatch[]): readonly VerifyDiagnostic[]; snapshot(): UiDocument }
 | { readonly ok: false; readonly diagnostics: readonly VerifyDiagnostic[] };
```

- **Hard validation caps (`mount.ts` = `surface_verify.rs`):** `inline` `<= 32 KiB`, `64` nodes, depth `8`, `4` queries (non-shell `<imp-*>`); `widget` `<= 96 KiB`, `256` nodes, depth `12`, `12` queries (+ `<imp-split>`/`<imp-grid>`); `layout` `<= 256 KiB`, `1,024` nodes, depth `16`, `24` queries (+ `<imp-shell>`/`<imp-pane>`). URL props pass `isSafeUrl` (`https:`, `http:`, `mailto:`, same-origin relative; blocks `javascript:`, `data:text/html`, `vbscript:`, `blob:`). Forward `childIds` park until `node.upsert`; dangling IDs at `doc.commit` fail with `E_DANGLING_CHILD`. Steady-state reactivity consumes **zero LLM tokens**; bespoke computation escapes cleanly to `<imp-frame>` rather than growing `BindingExpr`.

### 6.2 `layout.ts` — Declarative `*.layout.json`, Per-Tier Delta Overrides & Zero-Reparent Reflow

Shelves `ui/tmux/`, `clients/web/src/tmux_ui/`, `ui/layouts/*.tmux`, and `clients/web/core/workspace/`. A layout is a plain `UiDocument` (`mode: 'layout'`) composed of four flow-first primitives — `<imp-shell>`, `<imp-split>`, `<imp-grid>`, `<imp-stack>` (plus `<imp-tabs keep-alive lazy>`, `<imp-pane>`, and `<imp-scroll>`) — paired with a sparse user override delta:

```json
{
  "schemaVersion": 1,
  "id": "workbench.default",
  "title": "Default Workbench",
  "root": {
    "id": "root", "tag": "imp-shell",
    "children": [
      { "id": "nav",  "tag": "imp-pane",  "slot": "topbar", "props": { "widget": "workbench.topbar", "pin": "viewport" } },
      { "id": "chat", "tag": "imp-split", "slot": "main",   "props": {
          "orientation": "horizontal", "sizes": ["220px", "1fr", "360px"],
          "minPx": [180, 360, 300], "collapsible": [true, false, true], "collapsed": [false, false, true],
          "breakpoints": [
            { "belowPx": 1120, "mode": "drawer-trail", "primary": "feed" },
            { "belowPx": 768,  "mode": "nav-stack",    "primary": "channels" }
          ]
        },
        "children": [
          { "id": "channels", "tag": "imp-pane", "props": { "widget": "swarm.channels" } },
          { "id": "feed",     "tag": "imp-pane", "props": { "widget": "swarm.feed" } },
          { "id": "thread",   "tag": "imp-pane", "props": { "widget": "swarm.thread" } }
        ]
      },
      { "id": "omni", "tag": "imp-pane",  "slot": "float",  "props": {
          "widget": "workbench.omnibox", "anchor": "bottom-center", "offset": [0, 16],
          "width": "min(680px, 100% - 32px)", "pin": "global"
        } }
    ]
  }
}
```

```ts
// clients/web/core/layout.ts
export type ViewportTier = 'wide' | 'medium' | 'compact' | 'mobile'; // >=1280 | 1024..1279 | 768..1023 | <768
export type FloatAnchor = 'top-start' | 'top-center' | 'top-end' | 'bottom-start' | 'bottom-center' | 'bottom-end' | 'free';
export type PanePin = 'none' | 'docked' | 'viewport' | 'global';

export interface FloatGeometry {
  readonly anchor: FloatAnchor;
  readonly offset: readonly [number, number];    // inline/block px from safe-area corner/edge
  readonly width: number | string;               // px or bounded CSS min() expression
  readonly height?: number | 'auto';
  readonly minimized?: boolean;                  // collapses to 32px pill while pinned
}

/** Sparse user tweaks persisted per (layoutId, ViewportTier) in state.local.persisted (tab-scoped active view). */
export interface LayoutDelta {
  readonly splitSizes?: Readonly<Record<string, readonly string[]>>;
  readonly collapsed?: Readonly<Record<string, readonly boolean[]>>;
  readonly pinned?: Readonly<Record<string, PanePin>>;
  readonly floatRects?: Readonly<Record<string, FloatGeometry>>;
  readonly pinnedTabs?: Readonly<Record<string, readonly string[]>>;
  readonly zoomedPaneId?: string | null;
}
```

- **Per-tab isolation + shared named presets:** Active view, focused pane, zoom state, and transient agent `layout.*` mutations are **tab-local** (eliminating multi-tab focus/view fights; agent layout edits target only the addressed `tab_id`), while per-tier `LayoutDelta` persists in `state.local.persisted` without overwriting upstream preset updates (`mobile` collapse never mutates `wide` `splitSizes`). Explicit `layout.save_preset` writes a reusable `*.layout.json` to `~/.config/impromptu/ui/layouts/` (or a shared Store layout node) and `layout.reset` clears `LayoutDelta` (`two-way` undoable).
- **Container-width zero-reparenting reflow:** Breakpoints read the `<imp-split>`'s own **container inline-size** (`container-type: inline-size` + `ResizeObserver`), so a widget placed in a `340px` desktop split reflows identically to a phone viewport. Crossing `belowPx` flips only `data-mode="split" | "drawer-trail" | "drawer-lead" | "tabs" | "nav-stack"` + CSS Grid placement + `inert` on off-screen siblings — **zero DOM reparenting** during responsive collapse: composer drafts, caret selection, scroll offsets, Canvas plots, and `<imp-frame>` iframes survive desktop↔tablet↔mobile and virtual-keyboard transitions with zero reset. When the user explicitly tears off or moves a pane between splits, `layout.ts` uses atomic `Element.prototype.moveBefore()` where available and parks `<imp-frame>` hosts via geometric slot sync when unavailable so iframes never reload.
- **Spatial navigation & closed-pane recovery:** `layout.focus { dir: 'left'|'right'|'up'|'down' }` tracks per-axis last-focused overlap rectangles (deterministic bidirectional jumps across asymmetric splits). `layout.zoom` expands the focused pane in place (keeping siblings `keepAlive` + `inert`, showing a subtle `Zoomed` chip). `layout.close_pane` pushes onto a 10-entry closed-pane stack restorable via `ui.undo`.

### 6.3 Direct Manipulation Without Chrome Clutter & Arc-Style Edge-Peek

1. **1px hairline resize everywhere:** `<imp-split>` dividers render as a quiet `1px` `--imp-border` line at rest (zero visual gutter bloat) backed by an invisible `12px` pointer hit zone (`44px` centered touch handle under `any-pointer: coarse`) with `role="separator"`, `aria-orientation`, `aria-valuenow/min/max`, and `tabindex="0"`. Hover/focus highlights the hairline after `80 ms`; drag updates CSS track sizes at 60fps; double-click (or `Enter`) resets default ratio; dragging `>= 48px` past `minPx` on a `collapsible` track springs it shut via `presence(keepAlive: true)`; Arrow keys (`24px`, `Shift+Arrow` `96px`, `Home`/`End` collapse/expand) and `layout.resize_mode` hydra provide 100% keyboard parity. Free-floating PiP panes resize identically from their `8px` edges/corners.
2. **Quiet grab-to-split, swap, tab or float (zero 6-icon pane titlebars):** Panes carry **zero** permanent window-management button bars. Moving the pointer within the top `10px` center of a pane (or `:focus-within` on the pane handle / `Alt`+drag on header / coarse-pointer tap on the subtle handle) reveals a compact `28×4px` grab pill via `presence()`. Dragging onto a target pane's outer `22%` edge shows a translucent `--imp-state-selected` split preview; center drops swap (or stack into `<imp-tabs>`); pulling outside split bounds or clicking float detaches into `<imp-pane slot="float">`; dragging a floating pane to any split edge snaps it back into the split (`12px` threshold). Every action dispatches a `two-way` `layout.*` command (persisted in `LayoutDelta`, undoable, and reachable without dragging via `<imp-menu>` on the handle and `layout.*` commands — WCAG 2.5.7).
3. **Arc-style edge-peek on collapsed sidebars/drawers:** When a leading/trailing split pane is collapsed, dwelling the pointer for `140 ms` on the `8px` viewport/shell inline edge (disabled during active text selection or resize; triggered by edge-toggle button on touch/keyboard) slides the live `keepAlive` pane out as a floating overlay (`spring('spatial')`, `shadow-2`) over `main` without reflowing `main`; moving pointer and focus out dismisses it smoothly, while clicking its `Pin` button (`layout.toggle_pin`) docks it back into the split.

### 6.4 Floating Surfaces (`floating.ts`), Three-Level Orthogonal `pin` & Reserved-Inset Collision Avoidance

```ts
// clients/web/core/floating.ts (~150 LOC)
export type Placement = `${'top' | 'bottom' | 'start' | 'end'}${'' | '-start' | '-end'}`;

export function attachFloating(anchor: HTMLElement, floating: HTMLElement, opts: {
  readonly placement?: Placement;                // default 'bottom-start' (RTL-logical)
  readonly offset?: number;                      // default 6 (px)
  readonly flip?: boolean;                       // default true
  readonly shift?: boolean;                      // default true (8px safe-rect padding)
  readonly matchWidth?: boolean;                 // true for <imp-select> / <imp-combobox>
  readonly arrow?: HTMLElement;
  readonly safeRect?: () => DOMRectReadOnly;     // defaults to enclosing <imp-shell> safeWorkRect
  readonly signal: AbortSignal;
}): { update(): void };
```

- **Two floating mechanisms, zero z-index wars:**
  1. *Top-Layer anchored ephemerals (`floating.ts` + native `popover="manual"`):* Menus, popovers, select/combobox lists, hover cards, tooltips, selection toolbars, and the which-key HUD (`<imp-popover>`). Positioned relative to trigger + `safeWorkRect` (auto-flip, auto-shift, `max-inline-size`/`max-block-size` clamp so tall menus scroll internally rather than clipping), stamping `--imp-transform-origin` at the exact anchor contact point and tracking scroll/resize via `ResizeObserver` + capture scroll listener (progressively using CSS Anchor Positioning when sufficient).
  2. *Ordered shell overlays & `<imp-pane slot="float">`:* Blocking modals and `<imp-confirm-gate>` use native Top-Layer `<dialog>.showModal()`. Non-modal `<imp-pane slot="float">` supports either **anchored docks** (`anchor: 'bottom-center' | 'top-end' | ...` + `offset`, e.g. the floating Omnibox) or **draggable/resizable PiP panels** (`anchor: 'free'`, capped at `<= 3` simultaneous free panels in a deterministic MRU sub-stack inside `--imp-z-float`, always below sheets, toasts, Top-Layer popovers, and `<dialog>`, with `12px` edge snap, 1-click re-dock, keyboard move/resize, and auto-demotion to a `<imp-sheet>` / docked tab whenever `safeWorkRect.width < 640px` or `height < 420px` while preserving saved desktop geometry).
- **One orthogonal `pin` concept across three levels:**
  1. *Pane / drawer pin (`PanePin`):* `'none'` = transient overlay drawer (`Escape` closes, floats over `main`); `'docked'` = pinned into `<imp-split>` track pushing `main`; `'viewport'` = persistent shell chrome slot (`topbar`, `rail`, `bottombar`); `'global'` = floating pane (`<imp-pane slot="float" pin="global">`, e.g. Omnibox) that stays mounted and interactive across view switches (`Chat` ↔ `Quota` ↔ `Agents`).
  2. *Scroll sticky pin:* Sticky section/date headers in `<imp-scroll>`/`<imp-feed>`, sticky header + `pin: 'start' | 'end'` columns in `<imp-table>` (with scroll-driven edge hairline), and live tail `pin="bottom"` on `<imp-scroll>`/`<imp-feed>`/`<imp-stream>` (auto-follows incoming items when within `24px` of bottom; disengages the instant the user scrolls up and reveals a non-overlapping `Jump to latest` pill via `presence()`).
  3. *Tab pin:* `pinned: true` on `<imp-tabs>` items locks the tab at `inline-start` in compact form, hides the close button, and prevents accidental `close` until unpinned.
- **`<imp-shell>` reserved-inset collision solver (zero overlapping bars/floats/toasts/keyboards by construction):**
  - `<imp-shell>` occupies `100dvh` and tracks live `ResizeObserver` rectangles of all `topbar`/`rail`/`bottombar` chrome, anchored `slot="float"` docks (such as the bottom-center Omnibox), OS `env(safe-area-inset-*)`, and virtual keyboard height `--imp-inset-kb` (`visualViewport` delta + `interactive-widget=resizes-content`), publishing `--imp-reserve-{top,bottom,start,end}` and `safeWorkRect: ReadonlySignal<DOMRectReadOnly>`.
  - `<imp-scroll>` bottom padding/scroll-padding, `focus.ensureFocusVisible()` (WCAG 2.4.11), `<imp-toast>` stacks, the which-key HUD (`<imp-popover>`), `<imp-fab>`, `<imp-sheet>` max-height, free-floating PiP pane clamping (guaranteeing 100% of every pane's grab/dock header stays `>= 8px` inside `safeWorkRect` across resize, orientation, `200%` zoom, and keyboard open), and `floating.ts` popovers all consume `safeWorkRect` — a toast, banner, floating dock, or virtual keyboard can **never** cover the Omnibox, a composer submit button, a focused field, or the last message in a stream.

---

## 7. `clients/web/components/` — Minimal Idiomatic Component Library & Flagships

### 7.1 Minimal Idiomatic Component API Law & Universal Contract

UI component libraries are one of the best-studied domains in software engineering (Radix Primitives, React Aria, Geist, Linear, Observable Plot). Every `<imp-*>` obeys six strict minimalism and uniformity rules:

1. **Smallest high-use API surface (`<= 5–8` props on standard components):** Expose only the core props that 95% of real call sites use; drop speculative options, niche alignment enums, and single-caller flags. Compose children and slots (`<imp-button><imp-icon name="plus"></imp-icon>New</imp-button>`) instead of multiplying icon/badge/addon prop variants.
2. **Native HTML & ARIA attributes first:** Reuse standard names and semantics wherever they exist — `value`, `checked`, `open`, `disabled`, `readonly`, `required`, `placeholder`, `name`, `type`, `min`, `max`, `step`, `href`, `aria-label`, `aria-labelledby`, `aria-describedby`. Never invent aliases (`isDisabled`, `isOpen`, `hintText`, `onClickHandler`).
3. **One shared prop & event vocabulary across all 100 components:**
   - *Visual props:* `variant` (`'solid' | 'soft' | 'outline' | 'ghost'`), `size` (`'sm' | 'md' | 'lg'`, default `'md'`; coarse pointer auto-expands hit area to `>= 44×44px` via `::after` or padding without bloating desktop density), `tone` (`'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info'`, default `'neutral'`), `loading` (boolean, zero-shift), `invalid` (boolean, mirrors `aria-invalid="true"`).
   - *Slots (`data-slot`, 0-reparent CSS Grid/Flex):* `leading`, `default` (unslotted children), `trailing`, `header`, `actions`, `footer`, `empty`.
   - *Custom events (`bubbles: true`, `composed: true`, typed `CustomEvent<T>`):* `imp-input` (live keystroke/drag), `imp-change` (committed value), `imp-open-change` (`{ open: boolean }`), `imp-select` (`{ keys: readonly string[] }`), `imp-action` (`{ id: string; itemKey?: string }`), `imp-close`. Controlled and uncontrolled usage both work (`value` prop updates seamlessly; `imp-change` carries `{ value }`).
4. **Universal wiring:** Flat `clients/web/components/<name>.{ts,css}` (zero nested folders, acyclic intra-component imports); 100% `--imp-*` tokens (`0` raw values); all 9 craft states (§2.5); `presence()` for every show/hide; `attachPress`/`attachRovingFocus`/`pushFocusScope`/`attachFloating` from `@imp/core`; `attachDrivable` on every interactive element; CSS logical properties (`dir="rtl"` ready); mandatory `clients/web/gallery/fixtures/<name>.fixture.ts`.
5. **Three release cohorts (governing implementation order in §8.3):**
   - **`E` — 12 Flagship Exemplars (built & Tier A+B certified first):** `imp-button`, `imp-input`, `imp-select`, `imp-menu`, `imp-popover` (+ `imp-tooltip`), `imp-dialog`, `imp-sheet`, `imp-tabs`, `imp-toast`, `imp-table`, `imp-plot`.
   - **`V0` — 36-Component MVP Workbench Core (48 total w/ `E`, built in Phase 2 to power the 3-plugin MVP Workbench):** Adds `imp-shell`, `imp-split`, `imp-pane`, `imp-stack`, `imp-grid`, `imp-scroll`, `imp-toolbar`, `imp-statusbar`, `imp-drawer`, `imp-section`, `imp-badge`, `imp-chip`, `imp-icon`, `imp-avatar`, `imp-kbd`, `imp-omnibox`, `imp-feed`, `imp-message`, `imp-composer`, `imp-markdown`, `imp-code-block`, `imp-field`, `imp-form`, `imp-switch`, `imp-checkbox`, `imp-meter`, `imp-sparkline`, `imp-progress`, `imp-spinner`, `imp-skeleton`, `imp-confirm-gate`, `imp-error-boundary`, `imp-state-card`, `imp-callout`, `imp-frame`, and `imp-canvas-annotator`.
   - **`S` — 52 Lazy Specialist Components (built on demand in Phase 4, loaded via `ensureComponent`):** Zero bytes in boot payload until first referenced.
6. **100 canonical components = 100% of the 122-pattern superset:** 22 redundant or wrapper tags from v1 merge cleanly into canonical components via standard props/composition with zero capability loss (§7.4 ledger).

### 7.2 Flagship Component Contracts (Minimal, Proven APIs)

#### 7.2.1 `<imp-scroll>` (`clients/web/components/scroll.{ts,css}`)

- **Props (8):** `axis?: 'y' | 'x' | 'both'` (default `'y'`), `pin?: 'none' | 'bottom'` (default `'none'`), `bounce?: boolean` (default `true`), `onRefresh?: () => Promise<void>` (enables root PTR when absent from sheets/dialogs; auto-registers `scroll.refresh`), `fade?: boolean` (subtle edge overflow mask), `hasMore?: boolean` (`has-more` attr, default `false`), `loadDir?: 'start' | 'end'` (`load-dir` attr, defaults to `'start'` when `pin="bottom"` else `'end'`), `onLoadMore?: () => void | Promise<void>` (direction-aware progressive page-in with in-flight dedup, `loadingMore` signal, `data-load-state="idle|loading|error|exhausted"`, `imp-load-more` event, and explicit fallback/retry button).
- **Invariants:** 100% native browser scrolling (`touch-action: pan-y`/`pan-x`, passive default, `scrollbar-gutter: stable`, consumes `--imp-reserve-bottom`); `pin="bottom"` auto-follows live tail within `24px` of bottom, unpins instantly on upward user scroll, and reveals a `Jump to latest (N)` pill via `presence()` clear of reserved bottom insets; `has-more` + `onLoadMore` triggers within `64px` of the active edge, preserves the first visible `[data-key]`/child anchor on `'start'` prepends without bumping `unreadCount`, and stays reachable via an explicit button when content does not yet overflow; drivable commands: `scroll.to` (`top | bottom | key`), `scroll.page` (`up | down`), `scroll.refresh`, `scroll.load_more`.

#### 7.2.2 `<imp-plot>` (`clients/web/components/plot.{ts,css}` + lazy `clients/web/core/plot_math.ts`, `<= 18 KiB` gz total)
Zero-dependency Observable-Plot-inspired layered SVG + Canvas 2D chart retiring bespoke chart files:

```ts
// clients/web/components/plot.ts — concise 7-prop surface covering operational telemetry, analytics & scientific plots
export type NumericColumn = readonly number[] | Float32Array | Float64Array;
export type Column = NumericColumn | readonly (string | number | null)[];
export type ScaleType = 'linear' | 'log' | 'symlog' | 'time' | 'band';
export type MarkType = 'line' | 'area' | 'bar' | 'dot' | 'rect' | 'rule' | 'box' | 'text';

export interface PlotMark {
  readonly type: MarkType;
  readonly data: Readonly<Record<string, Column>> | PlotRingBuffer; // columnar (0 object-per-point GC churn)
  readonly x?: string; readonly x2?: string;
  readonly y?: string; readonly y2?: string;     // y + y2 on 'area' draws CI/p50-p99 bands; on 'bar' range/waterfall
  readonly series?: string;                      // maps to --imp-chart-1..8 (+ auto dash/symbol for >=5 or contrast='more')
  readonly fill?: string;                        // data col (sequential/diverging ramp on 'rect' heatmap) or semantic tone
  readonly curve?: 'linear' | 'step' | 'monotone';
  readonly stack?: boolean;
  readonly gapMs?: number;                       // breaks 'line'/'area' across NaN/null & outages > gapMs (never fake-bridges!)
  readonly tone?: 'accent' | 'ok' | 'warn' | 'danger' | 'info' | 'muted'; // explicit status/threshold override
  readonly label?: string;
}

export interface AxisSpec {
  readonly type?: ScaleType;                     // inferred when omitted ('time' for ms timestamps, 'linear' numeric, 'band' string)
  readonly domain?: readonly [number, number] | readonly string[];
  readonly format?: FormatKind;                  // 'si' | 'bytes' | 'iec' | 'duration' | 'percent' | 'rate' | 'date'
  readonly unit?: string;                        // e.g. 'ms', 'req/s', 'GiB'
  readonly label?: string;
  readonly grid?: boolean;
}

export interface PlotProps {
  readonly marks: readonly PlotMark[];
  readonly x?: AxisSpec;
  readonly y?: AxisSpec;                         // optional y2 kept out of v0; compose small multiples instead of dual-axis traps
  readonly color?: { readonly ramp?: 'categorical' | 'sequential' | 'diverging'; readonly domain?: readonly [number, number] };
  readonly tz?: 'local' | 'utc' | string;        // explicit timezone on time axes & tooltip (default 'local')
  readonly syncKey?: string;                     // rAF-coalesced linked crosshair + brush zoom/filter across sibling plots & tables
  readonly brush?: 'none' | 'x' | 'xy';          // fires `imp-select` ({ domain }) + double-click/Escape reset (`two-way` undo)
  readonly legend?: boolean;                     // default true when >1 series (click isolate, Shift+click toggle)
  readonly title?: string;                       // also sets accessible figure caption
}
```

- **Hybrid rendering, per-mark decimation, scale discipline & 20–60 Hz streaming:** Crisp SVG for axes, gridlines, annotations, direct labels, and small static series; automatic DPR-scaled `<canvas>` mark layer above `1,500` line/area vertices, `800` dots, or `400` heatmap `rect`s (`<= 4 ms` for `100k` pts; streaming series lock Canvas from frame 1 so renderer never swaps mid-stream, and freeze cleanly under active pointer hover/scrub). Decimation is strictly mark-specific: sorted `line`/`area` uses exact per-pixel-column 4-tuple **M4** `(first, min, max, last)` (preserving spikes, step edges, and gap boundaries), `dot` scatter uses 2D pixel-grid occupancy/alpha binning (never M4), and `rect` heatmap aggregates bucket cells. Scale math handles `NaN`/`±Infinity` gaps, filters `<= 0` on `log` with an axis badge, supports `symlog` (signed heavy-tail), splits positive/negative stacked bars cleanly around `0`, pads single-point/degenerate domains symmetrically, spaces epoch-ms time ticks safely across DST boundaries, and cycles `chart-1..7` with distinct dash/marker pairs past 7 series while reserving `chart-8` (Slate) strictly for `'other'`/baseline series. `syncKey` separates ephemeral `hover` crosshair (rAF signal, `0` store writes), `zoom` domain, and `filter` brush selection; `ResizeObserver` debounces to rAF inside `min-width/height: 0` containers; stale-while-error preserves last valid render under an inline error pill. `createPlotRingBuffer(capacity)` appends ticks in `O(1)` at `<= 1` redraw/rAF with cached `getResolvedTheme()` colors (`0` `getComputedStyle` in draw loops).
- **Accessibility, partial-cache & WebMCP:** Exposes `role="figure"` with auto-generated trend/extrema summary, keyboard bucket scrubbing (`ArrowLeft/Right`, `Shift+Arrow` jump to min/max/breach, `Escape` clear), 1-click `View as table` / `Copy CSV` disclosure, subtle partial-cache badge when backed by an incomplete `QueryResult`, and `ui.inspect` summary `{ xDomain, yDomain, brush, series: [{ name, count, min, p50, p95, max, last }] }` + commands `plot.zoom`, `plot.reset_zoom`, `plot.toggle_series`, `plot.export_csv`.

#### 7.2.3 `<imp-table>` (`clients/web/components/table.{ts,css}`)

```ts
export interface TableColumn<T = JsonObject> {
  readonly id: string;
  readonly header: string;
  readonly field?: string;                       // default `id`
  readonly width?: number | 'flex';              // px or flex share (minWidth default 64)
  readonly align?: 'start' | 'end';              // auto 'end' + tabular-nums for numeric formats
  readonly format?: FormatKind;
  readonly pin?: 'start' | 'end';                // sticky column w/ scroll edge hairline
  readonly sortable?: boolean;
  readonly editable?: boolean;                   // F2/Enter inline edit -> imp-change (`two-way` undo)
  readonly cell?: (row: T) => HTMLElement | string; // badges, <imp-sparkline>, <imp-meter>, actions
}

export interface TableProps<T = JsonObject> {
  readonly columns: readonly TableColumn<T>[];
  readonly rows: readonly T[] | QueryResult<T>;  // auto-wires completeness footer (`142+ cached` vs `1,204`) & loadMore
  readonly rowKey?: string;                      // default 'id'
  readonly sort?: readonly { readonly id: string; readonly dir: 'asc' | 'desc' }[]; // click sort, Shift+click multi-sort
  readonly selection?: 'none' | 'single' | 'multi';
  readonly selectedKeys?: readonly string[];
  readonly rowHeight?: number;                   // default density-scaled 34px (44px coarse)
}
```

- **Invariants:** Sustains `50k–100k` rows at 60fps via `core/virtual.ts` (plus horizontal column windowing above `24` columns) using CSS Grid rows with explicit WAI-ARIA `role="grid"`/`row`/`columnheader`/`gridcell` (avoiding browser `<table>` sticky/spacer layout traps; plain text cells hold zero wrapper spans; focused and actively inline-edited rows stay pinned in DOM while scrolled off-screen); `aria-rowcount` exact when `totalExact !== null` (`-1` under `partial-cache`/`stale-offline`), 1-based `aria-rowindex`/`aria-colindex`, 3-state `aria-sort` (`asc → desc → none`); explicit muted `—` for `null` and `NaN` badge for invalid numbers (never `0`); pointer + keyboard column resize persisted locally; `Shift+Click`/`Space`/`Mod+a` selection + `Mod+c` TSV copy; and `itemKey`-addressed WebMCP actions (`table.sort`, `table.select`, `table.activate`, `table.focus`, `table.edit`) across mounted and unmounted rows (§5.1).

#### 7.2.4 `<imp-omnibox>` (`clients/web/components/omnibox.{ts,css}`)

- **Props (6):** `value?: string`, `placeholder?: string`, `target?: { readonly id: string; readonly label: string; readonly clearable?: boolean } | null` (contextual send target chip, e.g. open thread → active channel → default Omni), `providers?: readonly OmniboxProvider[]`, `mode?: 'dock' | 'modal'` (default `'dock'` for floating pinned bar, `'modal'` for popup palette), `loading?: boolean`.
- **Unified prompt + command contract:** Opens/focuses in **`0 ms`** on `Mod+p` (plain input focus without `?`, closing any open popup and clearing an open bare `?` browse prompt) and `Mod+Shift+p` (opens `?` browse on empty draft; plus `Mod+k Mod+k` in `standard`). Plain text (including `#`, `:`, `>`, and mid-sentence `?`/`/`) stays quiet with no popup and submits via `imp-action` (`id: 'submit'`) to the current `target` (preserving unsent draft per target in `state.local.persisted`, IME-safe `Enter` send / `Shift+Enter` newline); typing leading single-line `?` (general cross-category search), leading single-line `/` (commands), or inline `@` (mentions, start or after whitespace) opens a Top-Layer virtualized combobox list (`aria-activedescendant`, fuzzy boundary + frecency ranking, live user-remapped `chordsFor(cmd)` pills, `one-way` confirmation badge, auto-indexed `dispatch.ts` commands with `expose.omnibox !== false`, and `AbortSignal`-canceled async providers whose late arrivals append below the highlighted index so the active item never jumps mid-click/Enter).

#### 7.2.5 `<imp-toolbar>` & `<imp-statusbar>` (`clients/web/components/{toolbar,statusbar}.{ts,css}`)

- **`<imp-toolbar>` (3 props: `label`, `gap?`, `overflow?: boolean`):** `role="toolbar"`, single-row horizontal `attachRovingFocus`, automatic `ResizeObserver` trailing `…` `<imp-menu>` overflow on narrow widths, zero wrapping, powers the minimal 5-item workbench topbar and pane action strips.
- **`<imp-statusbar>` (2 props: `items: readonly StatusItem[]`, `compact?: boolean`):** Optional `24px` (`28px` coarse) priority-collapsing landmark footer hosting quiet transient pills (disconnect masked `< 2 s`, `pending`/`conflict`/`unknown` outbox count, `partial-cache`/`offline`, active chord, `Agent · <tool>` + stop, `Update ready`) when present; omitted cleanly when a layout prefers a single topbar.

#### 7.2.6 `<imp-frame>` (`clients/web/components/frame.{ts,css}` — `blob:`-Free CSP Sandbox + MCP Apps SEP-1865)

```ts
// clients/web/components/frame.ts — minimal 7-prop surface mountable in any pane, card, feed message, or artifact
export interface FrameProps {
  readonly title: string;                        // required accessible iframe title (WCAG 4.1.2)
  readonly srcHtml?: string;                     // inline HTML/ESM guest rendered via nonced sandbox bootstrap
  readonly srcModule?: string;                   // ES2022 module importing @imp/{theme,core,components}
  readonly srcUrl?: string;                      // validated plugin sandbox asset or MCP Apps ui:// bundle
  readonly protocol?: 'imp' | 'mcp-apps';        // default 'imp' (auto-detected to 'mcp-apps' for ui:// bundles)
  readonly capabilities?: CapabilityManifest;    // default { capabilities: [], tainted: true } (fail-closed!)
  readonly maxHeight?: number | 'fill';          // default 640 ('fill' inside split pane; minHeight 48, 10 Hz clamp)
}

/** Dedicated MessageChannel (port1 <-> port2) traffic after single nonced host.init handshake.
 *  Note: no `frame.confirm` — frames dispatch declared one-way commands; host constructs ConfirmIntent. */
export type FrameBridgeMsg =
  | { readonly v: 1; readonly type: 'host.theme'; readonly theme: ThemeBridgePayload }
  | { readonly v: 1; readonly type: 'host.sync'; readonly event: InboundSyncEvent }
  | { readonly v: 1; readonly type: 'host.tool_call'; readonly callId: string; readonly name: string; readonly args: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'host.rpc_result'; readonly reqId: string; readonly ok: boolean; readonly data?: unknown; readonly error?: { readonly code: string; readonly message: string } }
  | { readonly v: 1; readonly type: 'frame.ready' }
  | { readonly v: 1; readonly type: 'frame.resize'; readonly height: number }
  | { readonly v: 1; readonly type: 'frame.tools'; readonly tools: readonly FrameToolDecl[]; readonly state?: JsonObject }
  | { readonly v: 1; readonly type: 'frame.tool_result'; readonly callId: string; readonly ok: boolean; readonly value?: unknown; readonly error?: string }
  | { readonly v: 1; readonly type: 'frame.dispatch'; readonly reqId: string; readonly command: string; readonly args?: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'frame.state'; readonly reqId: string; readonly method: 'read' | 'commit' | 'local'; readonly payload: unknown }
  | { readonly v: 1; readonly type: 'frame.escape_focus'; readonly dir: 'prev' | 'next' | 'region' }
  | { readonly v: 1; readonly type: 'frame.error'; readonly detail: string };
```

**Five non-negotiable `<imp-frame>` security & interop invariants:**

1. **Opaque origin + `blob:`-free HTTP-header CSP (closes `about:blank` blob-API recovery permanently):** `<iframe sandbox="allow-scripts" referrerpolicy="no-referrer">` (never `allow-same-origin`, `allow-top-navigation`, or `allow-popups-to-escape-sandbox`), always served from a dedicated `/api/frame/<capability>` document response delivering `Content-Security-Policy` as an **HTTP response header** (so `frame-ancestors <origin>` is enforced by the browser — never `<meta>`-only, and explicit `<origin>` rather than `'self'` across the sandboxed opaque `null` origin). Two strict CSP profiles (`<origin>` = exact host origin; when `srcUrl` mounts a `'sandboxed'` plugin/userland bundle, the server appends **only** that frame's exact single-use `/plugin-assets/<plugin>/<sha16>/<cap>/` or `/user-assets/<sha16>/<cap>/` prefix — with scoped `Access-Control-Allow-Origin: null` — to `script-src`, `style-src`, `img-src`, and `font-src`):
   - `protocol: 'imp'`: `default-src 'none'; script-src 'nonce-<128b>' <origin>/assets/<sha16>/ui/ [<cap-prefix>]; style-src 'nonce-<128b>' <origin>/assets/<sha16>/ui/ [<cap-prefix>]; img-src data: <origin>/assets/<sha16>/ui/ [<cap-prefix>]; font-src data: <origin>/assets/<sha16>/ui/ [<cap-prefix>]; connect-src 'none'; worker-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors <origin>`. Zero `blob:`, zero `'unsafe-inline'`, zero `'unsafe-eval'`; guest imports `@imp/{theme,core,components}` straight from CORS immutable `/assets/<sha16>/ui/*` (sharing one browser bytecode cache across all frames; `@imp/core/host/*` and worker entrypoints omitted, `@imp/core` wired to `transports/frame.ts`) and uses CSSOM / `adoptedStyleSheets` for dynamic styles.
   - `protocol: 'mcp-apps'`: Identical HTTP-header policy plus `style-src-attr 'unsafe-inline'` only (never `style-src-elem`, never `script-src` relaxation) so third-party MCP Apps (SEP-1865 `ui://` bundles, speaking JSON-RPC 2.0 `ui/initialize`, `ui/notifications/host-context-changed`, `tools/call`) emitting inline HTML `style="..."` attributes or `setAttribute('style', ...)` render without breakage while `<style>` element injection remains blocked.
   - **WebRTC, sub-realm & resource-hint egress defense-in-depth (no secrets in `<imp-frame>`):** Because CSP `connect-src 'none'` does not govern WebRTC ICE/STUN/TURN sockets and speculative HTML preload scanners can act on resource hints before scripts run, `/api/frame/{cap}` (and `/imp-frame.html`) also emits `X-DNS-Prefetch-Control: off` alongside `Referrer-Policy: no-referrer` and `Permissions-Policy` (plus `<meta http-equiv="x-dns-prefetch-control" content="off">` in `<head>`; deprecated `prefetch-src` is omitted). Before rendering, `clients/web/src/frame.rs` strips external/non-self `<link>` tags carrying `preconnect`, `dns-prefetch`, `prefetch`, `preload`, `modulepreload`, or `prerender` (case-insensitive, multi-token, entity-decoded across `href` and `imagesrcset`), non-`off` `<meta http-equiv="x-dns-prefetch-control">`, nested `iframe`/`frame`/`fencedframe`/`object`/`embed` tags (closing `about:blank` and `srcdoc` sub-realm recovery), and `<a|area ping>` attributes, while leaving self-origin styles and assets intact. Before any guest module executes, the synchronous nonced `<head>` bootstrap non-configurably shadows `RTCPeerConnection`, `webkitRTCPeerConnection`, `mozRTCPeerConnection`, `RTCIceCandidate`, `RTCSessionDescription`, `RTCIceTransport`, `Worker`, and `SharedWorker` to `undefined`, nulls `contentWindow`/`contentDocument`/`getSVGDocument`, and blocks dynamic external resource hints and nested frames across attribute/property/`relList`, DOM-insertion, inert-document HTML-sink, shadow-root, and `MutationObserver` hooks. Because browser-engine side channels remain defense-in-depth rather than a cryptographic boundary, **never pass secrets, credentials, or bearer tokens into `<imp-frame>`**.
2. **Private `MessageChannel` handshake:** Host validates the single initial `frame.hello` (`ev.source === iframe.contentWindow && ev.origin === 'null' && ev.data.initNonce === expected128b`), replies once transferring `channel.port2` with `{ frameId, theme, capabilities }`, and performs all subsequent `FrameBridgeMsg` exchanges exclusively over `channel.port1` (captured by the nonced bootstrap before guest evaluation and deleted from global scope).
3. **Host-enforced `doors`, `reads`/`writes` & WebMCP projection:** `frame.state` and `frame.dispatch` validate against `props.capabilities` (`canRead`, `canWrite`, `clampTaintedManifest`); `frame.tools` (max `16`/frame, `<= 8` direct, control/bidi/link-stripped `<= 200`-char descriptions, schema depth `<= 5`, host door floor so guest tools cannot downgrade write/external actions to `'read'`) register strictly under `pane_<frameId>_<tool>` (cannot shadow host/plugin tools); `one-way` commands display the **parent's** host-fixed `<imp-confirm-gate>` (wrapping W3C WebMCP `client.requestUserInteraction()` when present) stamped `Sandbox <frameId>`. `frame.escape_focus` allows strictly `prev | next | region` traversal — zero arbitrary synthetic key-bubble into host `key.ts`.
4. **Rate limiting, sizing & fault isolation:** Host enforces a `60 msg/s` (`120` burst) token bucket and `64 KiB`/message cap (violations disconnect port and mount `<imp-error-boundary>` with `[Reload]`), clamps `frame.resize` to `[48, maxHeight]` at `<= 10 Hz`, and stops leaked frames cleanly on disconnect.
5. **Zero keyboard trap & seamless theming:** Bootstrap forwards trusted `F6`/`Shift+F6`, `Mod+Shift+p`, `Mod+Shift+f`, platform-gated `Mod+1..9`, and unhandled `Escape` (`frame.escape_focus`), paired with host-side focus sentinels before/after the iframe so keyboard users always Tab and `F6` past even a hung iframe; `host.theme` syncs all 44 `--imp-*` tokens + `data-contrast` + `color-scheme` + user density/textScale/reducedMotion + SEP-1865 host context in the same frame.

### 7.3 Complete 100-Component Canonical Catalog & 4 Headless Traits

Cohort legend: **`E`** = 12 Flagship Exemplars (certified first) · **`V0`** = MVP Workbench core set · **`S`** = lazy specialist (Phase 4). Every component sits flat in `clients/web/components/` and adheres to §7.1.

#### A. Actions, Inputs, Forms & Pickers (`#1–#26`)

| # | Canonical Tag | Cohort | Minimal Core API & Contract |
|---:|---|:-:|---|
| 1 | `<imp-button>` | **E** | `variant, size, tone, type, loading, disabled, iconOnly?, copy?` — absorbs icon-button & 1.5s checkmark copy-button |
| 2 | `<imp-toggle>` | S | `pressed, variant, size, disabled` — `aria-pressed` two-state button |
| 3 | `<imp-segmented>` | S | `options, value, size, disabled` — single-select segmented control w/ shared-element `glide()` pill |
| 4 | `<imp-fab>` | S | `label, icon, extended?, disabled` — safe-inset floating action; compose w/ `<imp-menu>` for speed dial |
| 5 | `<imp-link>` | S | `href, external?, underline?` — `--imp-accent-text`, `isSafeUrl`, `rel="noopener noreferrer"` |
| 6 | `<imp-input>` | **E** | `type ('text'|'search'|'email'|'url'|'password'|'tel'), value, placeholder, clearable?, invalid, disabled, readonly` (password reveal + search clear built in) |
| 7 | `<imp-number-input>` | S | `value, min, max, step, format?, invalid, disabled` — `tabular-nums`, stepper + Arrow/Page keys |
| 8 | `<imp-textarea>` | S | `value, placeholder, rows, autoResize?, maxRows?, invalid, disabled` — auto-grow w/o layout jump |
| 9 | `<imp-code-input>` | S | `length, value, mask?, invalid, disabled` — OTP / verification segments w/ paste split & backspace nav |
| 10 | `<imp-editor>` | S | `value, format ('markdown'|'code'), language?, placeholder, readonly` — lazy rich/code editor w/ native undo |
| 11 | `<imp-checkbox>` | V0 | `checked, indeterminate?, value, disabled, invalid` — native `<input type="checkbox">` + custom vector check |
| 12 | `<imp-radio-group>` | S | `options, value, name, orientation?, disabled, invalid` — roving radio group |
| 13 | `<imp-switch>` | V0 | `checked, size?, disabled` — `role="switch"`, crisp `120ms` thumb translation + touch drag |
| 14 | `<imp-slider>` | S | `value (number | [number,number]), min, max, step, disabled` — single & dual-thumb range (`touch-action: none`) |
| 15 | `<imp-select>` | **E** | `options, value, placeholder?, size, invalid, disabled` — Top-Layer anchored single select w/ typeahead |
| 16 | `<imp-combobox>` | S | `options, value, multiple?, query, placeholder?, loading?, creatable?, disabled` — searchable + async + multi-select + entity-picker mode |
| 17 | `<imp-tag-input>` | S | `values, placeholder?, suggestions?, max?, disabled` — inline `<imp-chip removable>` token entry |
| 18 | `<imp-filter-bar>` | S | `facets, value, query?, clearable?` — structured `field op value` filter chips + search |
| 19 | `<imp-date-picker>` | S | `value (string | [string,string]), mode ('date'|'time'|'datetime'|'range'), min?, max?, tz?, disabled` — ISO-8601 + presets (`15m..30d`) |
| 20 | `<imp-calendar>` | S | `value, min?, max?, mode ('single'|'range'), locale?` — lazy `Intl.DateTimeFormat` month grid (WAI-ARIA grid) |
| 21 | `<imp-color-picker>` | S | `value, format ('oklch'|'hex'), alpha?, swatches?, disabled` — lazy OKLCH 2D plane + hue/alpha + contrast readout |
| 22 | `<imp-dropzone>` | S | `accept?, multiple?, maxBytes?, disabled` — file picker + drag-drop + clipboard paste + progress/remove list |
| 23 | `<imp-rating>` | S | `value, max?, readonly?, mode ('thumbs'|'stars')` — feedback & eval scoring |
| 24 | `<imp-field>` | V0 | `label, hint?, error?, required?` — automatic `<label for>`, `aria-describedby`, `aria-invalid` wiring |
| 25 | `<imp-form>` | V0 | `schema?, values?, disabled?` — native + `JsonSchema`-driven form layout, validation, dirty guard (powers unified Settings) |
| 26 | `<imp-command-deck>` | S | `items, columns?, editable?` — lazy macro/action key grid dispatching through `core/dispatch` |

#### B. Typography, Display, Status, Feedback & Navigation (`#27–#49`)

| # | Canonical Tag | Cohort | Minimal Core API & Contract |
|---:|---|:-:|---|
| 27 | `<imp-markdown>` | V0 | `src, streaming?, allowEmbeds?` — single sanitized GFM renderer (`@scope` donut, `isSafeUrl`, code blocks, mounts inline `<imp-frame>`/docs) |
| 28 | `<imp-kbd>` | V0 | `chord` — platform-formatted keycap pills via `key.formatChord` |
| 29 | `<imp-icon>` | V0 | `name, size?, label?` — uniform `1.5px`-stroke inline SVG registry (`aria-hidden` unless `label` set) |
| 30 | `<imp-avatar>` | V0 | `src?, name, size?, status?` — image w/ deterministic OKLCH initials fallback + optional presence indicator; stack via `<imp-stack>` |
| 31 | `<imp-badge>` | V0 | `tone, variant ('soft'|'solid'|'outline'|'dot'), size?` — strictly non-interactive status/count pill & dot (`tabular-nums`) |
| 32 | `<imp-chip>` | V0 | `selected?, removable?, tone?, size?, disabled` — interactive filter/tag/suggestion/causal pill (distinct from `<imp-badge>`) |
| 33 | `<imp-divider>` | S | `orientation?, label?` — `1px` `--imp-border-subtle` hairline separator |
| 34 | `<imp-image>` | S | `src, alt, aspect?, lightbox?` — lazy-decoded media w/ zoom `<imp-dialog>` & fallback |
| 35 | `<imp-audio>` | S | `src, title?, duration?` — compact themed audio/voice-note player & waveform scrub |
| 36 | `<imp-video>` | S | `src, poster?, captions?, title` — accessible themed video/screencast player |
| 37 | `<imp-callout>` | V0 | `tone, title?, dismissible?` — unified inline alert & top notice banner w/ icon + optional `actions` slot |
| 38 | `<imp-toast>` | **E** | `toast({ title, description?, tone?, action?, durationMs? })` — safe-inset stack (`<= 3` visible), hover/focus pause, swipe dismiss, undo button |
| 39 | `<imp-progress>` | V0 | `value?, max?, label, tone?` — determinate & indeterminate linear bar |
| 40 | `<imp-meter>` | V0 | `value, min?, max?, warnAt?, dangerAt?, label, format?` — threshold/quota gauge (`role="meter"`, `tabular-nums`) |
| 41 | `<imp-spinner>` | V0 | `size?, label?` — `120ms`-delayed activity indicator (clean stepped fade under `reducedMotion`) |
| 42 | `<imp-skeleton>` | V0 | `variant ('text'|'rect'|'circle'), lines?` — `120ms`-delayed phase-synced shimmer (static pulse under `reducedMotion`) |
| 43 | `<imp-state-card>` | V0 | `kind ('empty'|'error'|'offline'), title, description?, icon?` + `actions` slot — unified empty/error/offline panel |
| 44 | `<imp-error-boundary>` | V0 | `title?, error, onRetry?, onReset?` — per-widget `BoundaryOwner` fault container |
| 45 | `<imp-breadcrumb>` | S | `items, maxVisible?` — `<nav aria-label="Breadcrumb">` w/ middle overflow `<imp-menu>` & `aria-current="page"` |
| 46 | `<imp-pagination>` | S | `hasPrev, hasNext, page?, totalPages?, completeness?` — cursor-first + page-number navigation |
| 47 | `<imp-stepper>` | S | `steps, current, orientation?, interactive?` — multi-step workflow progress |
| 48 | `<imp-nav-list>` | S | `items, activeId, collapsible?` — hierarchical sidebar/channel navigation w/ unread counts & roving focus |
| 49 | `<imp-toc>` | S | `target, items?` — scroll-spy document outline anchored to `<imp-scroll>` |

#### C. Data-Viz, Telemetry, Code, Developer & Agentic Surfaces (`#50–#70`)

| # | Canonical Tag | Cohort | Minimal Core API & Contract |
|---:|---|:-:|---|
| 50 | `<imp-kpi>` | S | `label, value, format?, unit?, delta?, deltaLabel?, polarity ('up-good'|'up-bad'|'neutral'), completeness?` + `sparkline` slot — single stat card |
| 51 | `<imp-sparkline>` | V0 | `values (NumericColumn), kind ('line'|'area'|'bar'), baseline ('auto'|'zero'), tone?, threshold?` — inline micro-chart (`<= 80` LOC, 0 axes) |
| 52 | `<imp-plot>` | **E** | §7.2.2 — layered SVG+Canvas 2D chart (`line, area, bar, dot, rect, rule, box, text`), M4 decimation, ring buffer, `syncKey`, brush, CVD encodings |
| 53 | `<imp-gauge>` | S | `value, max?, warnAt?, dangerAt?, label, unit?` — compact radial/arc utilization dial (lazy) |
| 54 | `<imp-funnel>` | S | `stages ({ label, value }[]), format?` — ordered conversion/pipeline drop-off bars (lazy) |
| 55 | `<imp-sankey>` | S | `nodes, links, format?` — directed flow/attribution diagram w/ keyboard node/edge traversal (lazy) |
| 56 | `<imp-treemap>` | S | `root, mode ('treemap'|'icicle'|'flame'), format?` — squarified hierarchy & profiler flamegraph w/ click-to-zoom + breadcrumb (lazy) |
| 57 | `<imp-graph>` | S | `nodes, edges, layout ('dag'|'force'), selectedId?` — interactive DAG/dependency graph atop `gesture.attachPinchPan` + keyboard traversal (lazy) |
| 58 | `<imp-code-block>` | V0 | `code, language?, lineNumbers?, highlightLines?, wrap?` — P2 worker highlight, `<imp-button copy>`, virtualized `> 500` lines |
| 59 | `<imp-diff-view>` | S | `diff, mode ('unified'|'split'), wrap?` — lazy virtualized diff w/ intraline highlights & `+`/`-` non-color markers |
| 60 | `<imp-stream>` | S | `lines, follow?, filter?, wrap?` — virtualized 50k-line log/terminal ring buffer, safe SGR ANSI→token classes, `pin="bottom"`, `role="log"` |
| 61 | `<imp-kv>` | S | `items ({ key, value, copy?, mono? }[]), columns?` — semantic `<dl>` metadata grid |
| 62 | `<imp-emoji-picker>` | S | `recent?, onSelect` — lazy virtualized emoji/symbol grid + search |
| 63 | `<imp-message>` | V0 | `author, timestamp, status?, pending?, tainted?` + `default`/`attachments`/`actions` slots — chat & thread entry |
| 64 | `<imp-composer>` | V0 | `value, placeholder?, target?, mentions?, attachments?, loading?, disabled` — local-persisted draft, `@`/`/` `<imp-combobox>`, `<imp-dropzone>`, IME-safe |
| 65 | `<imp-reasoning>` | S | `steps, streaming?, durationMs?, open?` — collapsible thinking trace w/ auto-collapse on completion |
| 66 | `<imp-tool-card>` | S | `name, status, door?, durationMs?, input?, output?, open?` — structured tool invocation + result disclosure |
| 67 | `<imp-confirm-gate>` | V0 | `intent, variant ('modal'|'inline')` — §3.5 sealed human-only `isTrusted` `one-way` modal (`350ms` guard) & inline agent proposal bar |
| 68 | `<imp-plan>` | S | `steps ({ label, status: 'done'|'active'|'todo' }[]), title?` — step checklist + `<imp-progress>` summary |
| 69 | `<imp-citations>` | S | `sources ({ id, title, href?, snippet? }[])` — inline `[n]` reference chip + `<imp-popover>` source preview & shelf |
| 70 | `<imp-questionnaire>` | S | `questions, values?, submitLabel?` — structured multi-question HITL decision card over `<imp-form>` |

#### D. Layout, Containers, Collections, Overlays, Mobile & Sandbox (`#71–#100`) + Headless Traits (`T1–T4`)

| # | Canonical Tag | Cohort | Minimal Core API & Contract |
|---:|---|:-:|---|
| 71 | `<imp-shell>` | V0 | §6.2/§6.4 — `100dvh` workspace root, `topbar/rail/main/drawer/bottombar/float` slots, skip link, `F6` ring, `safeWorkRect` & `--imp-reserve-*` |
| 72 | `<imp-split>` | V0 | §6.2/§6.3 — `orientation, sizes, minPx?, collapsible?, collapsed?, breakpoints?` — 1px hairline resize, 0-reparent reflow, zoom, edge-peek |
| 73 | `<imp-pane>` | V0 | §6.2–§6.4 — `widget?, label, pin?, anchor?, offset?, width?, height?` — hosts widget/children in split or `slot="float"` (anchored or PiP), quiet grab pill |
| 74 | `<imp-stack>` | V0 | `direction ('row'|'column'), gap?, align?, justify?, wrap?` — 1D flex layout primitive |
| 75 | `<imp-grid>` | V0 | `columns?, minColWidth?, gap?` (children: `data-col-span`, `data-row-span`) — 2D responsive dashboard grid |
| 76 | `<imp-surface>` | S | `level (1|2|3|4), padding?, radius?, aspect?` — tonal container & container-query root |
| 77 | `<imp-scroll>` | V0 | §7.2.1 — native 60fps scroll, `pin="bottom"`, root `onRefresh`, direction-aware `has-more`/`load-dir`/`onLoadMore`, safe-inset aware |
| 78 | `<imp-toolbar>` | V0 | §7.2.5 — single-row roving toolbar w/ auto overflow menu |
| 79 | `<imp-statusbar>` | V0 | §7.2.5 — compact priority-slotted workspace status footer |
| 80 | `<imp-card>` | S | `interactive?, padding?` + `header/actions/default/footer` slots (`@scope` isolated, 0-reparent grid areas) |
| 81 | `<imp-section>` | V0 | `title, open?, group?, lazy?` — `0fr → 1fr` `presence()` disclosure; shared `group` name gives single-open accordion |
| 82 | `<imp-tabs>` | **E** | `tabs ({ id, label, icon?, closable?, pinned? }[]), value, variant ('line'|'pill'), keepAlive?, lazy?` — roving + `glide()` indicator + tab pin |
| 83 | `<imp-list>` | S | `items, itemKey?, selection?, selectedKeys?, renderItem` — keyed + virtualized 1D list w/ roving focus & `itemKey` WebMCP |
| 84 | `<imp-row>` | S | `title, subtitle?, selected?, interactive?, disabled` + `leading/trailing` slots — uniform dense list/menu/settings row |
| 85 | `<imp-feed>` | V0 | `items, pin?, hasMore?, onLoadOlder?, onRefresh?, streaming?` — variable-height virtualized stream over `<imp-scroll pin="bottom">`, unread divider, `role="log"` |
| 86 | `<imp-table>` | **E** | §7.2.3 — virtualized 50k–100k row data grid, pinned cols, multi-sort, resize, selection, inline edit, `QueryCompleteness`, `itemKey` WebMCP |
| 87 | `<imp-tree>` | S | `nodes, expandedIds?, selectedId?, lazyLoad?` — virtualized WAI-ARIA `tree` (`Arrow*`, `*`, typeahead, RTL-mirrored) |
| 88 | `<imp-board>` | S | `columns, cards, onMove` — virtualized kanban lanes, pointer + keyboard (`Space`+`Arrow*`) + `Move to…` menu, FLIP, `two-way` undo |
| 89 | `<imp-timeline>` | S | `events ({ id, time, title, tone?, detail? }[])` — chronological audit/event spine w/ expandable payloads |
| 90 | `<imp-dialog>` | **E** | `open, title, description?, size ('sm'|'md'|'lg')` — native Top-Layer `<dialog>`, `FocusLayer: 'modal'`, `CloseWatcher`, `presence()` |
| 91 | `<imp-drawer>` | V0 | `open, side ('start'|'end'), title, width?, pin ('none'|'docked')` — `keepAlive` slide panel, drag-dismiss, 1-click pin into split |
| 92 | `<imp-popover>` | **E** | `open, anchor, placement?, trigger ('click'|'hover'), modal?` — Top-Layer `floating.ts`, `--imp-transform-origin` `scale(0.97→1)`, hover safe-triangle |
| 93 | `<imp-tooltip>` | **E** | `text, chord?, placement?` — Top-Layer non-interactive hint (`400ms` cold, `0ms` warm handoff, `Escape` dismiss, optional `<imp-kbd>`) |
| 94 | `<imp-canvas-annotator>` | V0 | `src, tool ('box'|'arrow'|'pen'|'text'|'redact'|'crop'), color?` — domain-free DPR 2D screenshot/image markup canvas w/ undo & `onThemeChange` (lazy) |
| 95 | `<imp-menu>` | **E** | `items (action|checkbox|radio|submenu|separator), anchor?, contextPoint?` — unified dropdown + context menu + typeahead + live chords |
| 96 | `<imp-omnibox>` | V0 | §7.2.4 — `0ms` unified contextual Omni input + `?` search / `/` command / `@` mention palette |
| 97 | `<imp-nav-bar>` | S | `items, value, placement ('top'|'rail'|'bottom'), compact?` — responsive app bar, `56px` tablet rail, or mobile thumb-zone bottom bar (hides when `inset-kb > 0`) |
| 98 | `<imp-nav-stack>` | S | `stack, onPop` — mobile hierarchical push/pop views, `16..32px` RTL-aware edge swipe-back, `CloseWatcher`/`popstate`, `keepAlive` |
| 99 | `<imp-sheet>` | **E** | `open, detents (e.g. [0.5, 0.92]), activeDetent?, title, dismissible?` — velocity `projectSnap`, handle drag, 0 PTR conflict (§3.1), keyboard resize/close |
| 100 | `<imp-frame>` | V0 | §7.2.6 — `blob:`-free CORS immutable CSP sandbox + `MessageChannel` + theme sync + WebMCP + MCP Apps (SEP-1865) |

**Four cross-cutting headless traits (`T1–T4`, composed everywhere, 0 wrapper tags):** `T1` Press & state layers (`press.ts` + `--imp-state-*` + 9-state matrix) · `T2` Focus ring, chords, `CloseWatcher` & roving nav (`focus.ts` + `key.ts`) · `T3` Interruptible motion, `presence()`, `glide()` & opt-in haptics (`motion.ts`) · `T4` Safe-area, virtual-keyboard & reserved-inset geometry (`--imp-inset-*` + `--imp-reserve-*` + `safeWorkRect`).

### 7.4 Non-Lossy 122 → 100 Component Consolidation Ledger (100% Superset Coverage)

Every capability in v1's 122-entry GUI/dashboard/data-viz/AI/mobile inventory maps losslessly onto the 100 canonical tags above (saving `~3,600` LOC and `22` redundant APIs):

| # | Retired / Merged Surface (v1) | Canonical v2 Target | Why Zero Capability Is Lost |
|---:|---|---|---|
| 1 | `imp-icon-button` & `imp-copy-button` | `<imp-button iconOnly>` / `<imp-button copy>` (#1) | Identical states/tokens; `iconOnly` requires `aria-label`; `copy` runs `format.copyText` + 1.5s check morph |
| 2 | `imp-button-group` & `imp-split-button` | `<imp-toolbar>` (#78) / `<imp-stack>` (#74) + `<imp-menu>` (#95) | Eliminates wrapper; roving focus & attached triggers compose directly |
| 3 | `imp-password-input` & `imp-search-bar` | `<imp-input type="password" \| "search" clearable>` (#6) | Native `type` + built-in reveal/clear toggle |
| 4 | `imp-range-slider` | `<imp-slider value={[min, max]}>` (#14) | Single vs tuple `value` shares 95% of track/thumb/ARIA logic |
| 5 | `imp-multi-select` & `imp-entity-picker` | `<imp-combobox multiple>` + custom option row (#16) | One virtualized async combobox handles single, multi, and grouped model/agent picking |
| 6 | `imp-time-picker` & `imp-wheel-picker` | `<imp-date-picker mode="time" \| "datetime">` (#19) | Native coarse-pointer OS picker + crisp keyboard input beats custom scroll drums |
| 7 | `imp-dot` | `<imp-badge variant="dot">` (#31) | 4-line CSS variant; interactive pills split cleanly into `<imp-chip>` (#32) |
| 8 | `imp-avatar-group` | `<imp-stack direction="row">` + `<imp-avatar>` (#30) | Pure CSS negative-margin overlap + `+N` `<imp-badge>` |
| 9 | `imp-banner` / `imp-alert` split | `<imp-callout>` (#37) | Single component covers inline & top-of-pane notices |
| 10 | `imp-empty-state` & `imp-error-state` | `<imp-state-card kind="empty" \| "error" \| "offline">` (#43) | Identical icon + title + description + actions anatomy |
| 11 | `imp-kpi-row` | `<imp-grid minColWidth="180px">` (#75) + `<imp-kpi>` (#50) | Zero wrapper needed; container-responsive grid handles 1–6 cards |
| 12 | Separate `line/bar/scatter/hist/box/heatmap/candlestick/radar/parallel` tags (9 v1 rows) | `<imp-plot>` (#52) `marks` (`line, area, bar, dot, rect, rule, box, text`) | One 8-mark grammar covers time-series, stacked/grouped bars, scatter, histogram, box/CI, log-heatmap, range/OHLC, SLO bands & event pins |
| 13 | `imp-geo` & `imp-diagram` | Plugin widget in `<imp-frame>` (#100) or `<imp-graph>` (#57) | Heavy GIS projections & diagram DSLs stay out of core `clients/web/` bundle |
| 14 | `imp-trace-view` | `<imp-section>` (#81) + `<imp-code-block>` (#58) + `<imp-badge>` (#31) | Direct 3-tag composition with clickable frame links |
| 15 | `imp-proposal-bar` | `<imp-confirm-gate variant="inline">` (#67) | Shares identical `doors` provenance & `isTrusted` safety invariants |
| 16 | `imp-suggestions` | `<imp-stack wrap>` (#74) + `<imp-chip>` (#32) | 1-line composition; zero bespoke tag |
| 17 | `imp-accordion` | `<imp-section group="...">` (#81) | Matches native `<details name="...">` exclusive-disclosure pattern |
| 18 | `imp-carousel` | `<imp-scroll axis="x">` (#77) + CSS `scroll-snap-type` | Native 60fps snap scrolling w/ prev/next `<imp-button>` |
| 19 | `imp-hover-card`, `imp-coachmark`, `imp-selection-toolbar`, `imp-which-key` | `<imp-popover>` (#92) (`trigger="hover"`, selection anchor, chord HUD) | All four are non-modal Top-Layer `floating.ts` surfaces with identical positioning/presence |
| 20 | `imp-app-bar`, `imp-nav-rail`, `imp-bottom-nav` (3 v1 tags) | `<imp-nav-bar placement="top" \| "rail" \| "bottom">` (#97) | Single data model adapts cleanly across desktop/tablet/mobile tiers |
| 21 | `imp-swipe-row`, `imp-sortable`, `imp-section-list`, `imp-pan-zoom`, `imp-fab-menu` | `<imp-row swipeActions>` (#84), `<imp-list reorderable>` (#83), `gesture.attachPinchPan`, `<imp-fab>`+`<imp-menu>` | Behaviors live in `core/gesture.ts` and augment canonical list/row/fab w/o wrapper tags |
| 22 | `imp-share` | `core/format.ts` `shareOrCopy()` + `ui.share` command | Pure 12-line action (`navigator.share` → clipboard fallback), not a visual element |
| 23 | `imp-otp-input` & `imp-tree-select` | `<imp-input inputmode="numeric" autocomplete="one-time-code" maxlength>` (#6); `<imp-popover>` (#92) + `<imp-tree>` (#87) | Native single-input OTP beats fragmented boxes for paste/AT; tree-select composes directly in 4 lines |
| 24 | `imp-text`, `imp-format`, `imp-highlight` & `imp-progress-ring` | Native `<h1>..<h6>/<p>/<span>/<time>/<mark>` (`base.css`) + `core/format.ts`; `<imp-spinner>` (#41) / `<imp-gauge>` (#53) | Semantic HTML + `format.ts` eliminates wrapper tags (Seat 1 cut); radial determinate uses `<imp-gauge>` |
| 25 | `imp-lightbox` & `imp-image-compare` | `<imp-image lightbox>` (#34) + `<imp-dialog>` (#90); `<imp-slider>` (#14) overlay or plugin `<imp-frame>` (#100) | Built-in `lightbox` prop covers zoom preview; A/B wipe is a 15-line clip-path slider composition |
| 26 | `imp-rich-editor` & `imp-qr` | `<imp-editor>` (#10) + `<imp-markdown>` (#27) (or plugin `<imp-frame>` #100) | Markdown source+preview covers core authoring without WYSIWYG bloat; QR encoder lives in plugin/frame when needed |

---

## 8. Plugin & Userland Contract, Parallel Execution Plan, Gates & Panel Ledger

### 8.1 Two-Tier `WidgetTrust`, `WidgetManifest` & Domain Extraction (`packages/<name>/ui/` = `~/.config/impromptu/ui/`)

A **component** (`clients/web/components/`) is domain-free (`props/slots → DOM + events`). A **widget** binds domain state (`UiState`), capabilities (`CapabilityManifest`), and domain `CommandSpec`s (automatically projected to chords, `<imp-omnibox>`, browser WebMCP, and `imp ui`) to a tree of `<imp-*>` components. Built-in plugins (`packages/<name>/ui/`), out-of-process plugins (`plugin.toml` `[[widgets]]` / `host::plugin::{WidgetDecl, CommandDecl, ThemeDecl}`, evolved backward-compatibly with optional `#[serde(default)]` `capabilities` defaulting to fail-closed `'sandboxed'`), and zero-build user/agent extensions (`~/.config/impromptu/ui/{widgets,layouts,themes}/` — plain `.json` and standard ES2022 `.js` modules work directly with zero `tsc` step, scaffolded via `imp ui init-widget`) share one manifest schema with **strictly two trust tiers** matching actual browser origin boundaries:

```ts
// clients/web/core/widgets.ts
/** Exactly 2 trust tiers (no middle 'granted-plugin' same-origin tier):
 *  - 'first-party': compiled-in 1P plugins only -> may run mode 'module' (same-origin ESM) or 'spec' or 'frame'.
 *  - 'sandboxed':   ALL 3P/OOP plugins, userland/agent code widgets & MCP Apps -> ONLY 'spec' (scriptless mount.ts) or 'frame' (opaque <imp-frame>). */
export type WidgetTrust = 'first-party' | 'sandboxed';
export type WidgetMode = 'spec' | 'module' | 'frame';

export interface WidgetManifest {
  readonly schemaVersion: 1;
  readonly kind: string;                         // '<plugin>.<name>', e.g. 'workbench.topbar', 'swarm.feed', 'models.quota'
  readonly title: string;
  readonly description?: string;
  readonly icon?: string;
  readonly mode: WidgetMode;                     // 'module' rejected w/ E_TRUST_DENIED when trust === 'sandboxed'
  readonly entry?: string;                       // relative path under /plugin-assets/<plugin>/<sha16>/ or /user-assets/<sha16>/
  readonly spec?: UiDocument;                    // inline or loaded *.widget.json when mode === 'spec'
  readonly capabilities: CapabilityManifest;     // enforced on ctx.state, ctx.dispatch, mount.ts & <imp-frame>
  readonly paramsSchema?: JsonSchema;            // typed widget instance params from <imp-pane props>
}

export interface WidgetContext {
  readonly paneId: string;
  readonly params: ReadonlySignal<JsonObject>;
  readonly state: UiState;                       // capability-wrapped (enforces manifest.reads & manifest.writes!)
  readonly theme: ReadonlySignal<ResolvedTheme>;
  readonly owner: BoundaryOwner;                 // isolates reactive/async errors to this pane's <imp-error-boundary>
  readonly signal: AbortSignal;                  // aborted on pane unmount/reload
  registerCommand<A, R>(spec: CommandSpec<A, R>): void;
  dispatch<R = unknown>(command: string, args?: Record<string, unknown>): Promise<DispatchResult<R>>;
}

export type WidgetFactory = (root: HTMLElement, ctx: WidgetContext) => void | Promise<void>;
```

**Complete extraction of domain widgets & domain Rust routes out of `clients/web/`:**

| Current `clients/web/` / Plugin Surface | Target Owner | Notes |
|---|---|---|
| `ui/widgets/bar`, `settings`, `onboarding`, `feedback` trigger, `pet` agent badge, `plugin_graph`, `ui/layouts/*.tmux`, `ui/presets/*.view.json`, `clients/web/src/api_{config,onboarding,windows,ops,inspect,blobs}.rs` | **`packages/workbench/ui/`** | Minimal 5-item `workbench.topbar` (`Chat · Quota · Agents · Feedback · Settings`), global floating `workbench.omnibox`, `workbench.feedback` (screenshot + `<imp-canvas-annotator>`), `workbench.settings` (rolls up core `imp` + all loaded plugins' config schemas showing effective value vs plugin default + reset, writing sparse overrides to user `config.toml`), `workbench.agents` (lightweight active-agent view + pixel companion indicator), `workbench.inspector` (lazy), and default `*.layout.json` presets |
| `ui/widgets/observatory`, `clients/web/src/{api_observatory,models_widget,usage_backfill}.rs` | **`packages/models/ui/`** *(+ `packages/telemetry/ui/`)* | `models.quota` (unified provider/model + slot/pool quota & usage `<imp-plot>` / `<imp-table>` + live topbar danger state) and `telemetry.overview` |
| `ui/widgets/{slack,board,inbox,feed,timeline,branches}`, `clients/web/src/api_{feed,threads,inbox,presence}.rs` | **`packages/swarm/ui/`** | `swarm.channels` (Omni + `#channel` list), `swarm.feed` (`<imp-feed>` + `<imp-message>`), `swarm.thread` (collapsible/pinnable thread pane, hidden until opened), plus Phase 4 `swarm.{board,inbox}` |
| `ui/widgets/{store,node_detail}`, `clients/web/src/api_tags.rs` | **`state/store/ui/`** | `store.{explorer,detail,graph}` composing `<imp-table>`, `<imp-kv>`, `<imp-graph>`, `<imp-chip>` |
| `ui/widgets/aux`, `clients/web/src/api_artifacts.rs` | **`packages/knowledge/ui/`** | `knowledge.viewer` composing `<imp-markdown>`, `<imp-plot>`, `<imp-table>`, `<imp-frame>`, `<imp-toc>` |
| `plugins/agent/assets/` | **`plugins/agent/ui/`** | `agent.{session,trajectory}` composing `<imp-feed>`, `<imp-reasoning>`, `<imp-tool-card>`, `<imp-plan>`, `<imp-diff-view>` |
| `packages/skills/assets/`, `clients/web/src/api_skills.rs` | **`packages/skills/ui/`** | `skills.manager` (declarative `mode: 'spec'` `<imp-table>` + `<imp-markdown>` + `<imp-switch>`) |
| `packages/tape/assets/` | **`packages/tape/ui/`** | `tape.timeline` (`<imp-timeline>` + `<imp-diff-view>`) |
| `ui/widgets/feedback` triage, `clients/web/src/api_{feedback,friction}.rs` | **`packages/feedback/ui/`** | Full triage queue & friction views (core `<imp-canvas-annotator>` stays domain-free in `clients/web/components/`) |
| `ui/widgets/gallery` | **`clients/web/gallery/` (dev-only)** | Lookbook + `0.25×` Slow-Mo/Interrupt Motion Lab + CDP craft harness; excluded from production bundle |
| `ui/sdk/`, `ui/tmux/`, `clients/web/src/tmux_ui/`, `clients/web/core/{workspace,view_spec}`, `ui/widgets/construction`, `ui/assets/*.ts` | **Deleted (`0` LOC)** | Replaced by `clients/web/{theme,core,components}` and remaining thin domain-free `clients/web/src/` (`assets, server, auth, api (store/ui-drive/plugins), sse, surface_verify, hot_reload`) |

### 8.2 MVP Workbench Sequencing Alignment (`specs/workbench.md`)

Engine and product are sequenced cleanly so `clients/web/` stays 100% domain-free and immediately proves itself on the real daily workspace (detailed product contract in `specs/workbench.md`, not duplicated here):

1. **Build `clients/web/{theme, core, components}` first (Phases 1–2):** Land the 44-token theme engine, full headless `clients/web/core/`, the 12 Tier-A/B-certified Flagship Exemplars, and the V0 core components (plus `clients/web/gallery/` and CDP craft gates) with zero plugin imports.
2. **Ship the minimal 3-plugin MVP Workbench next (Phase 3):** One crisp `workbench.default` layout (§6.2) over **`workbench` · `models` · `swarm`** — 5-item topbar (`Chat`, `Quota` with live danger badge, `Agents` with pixel companion + active count, `Feedback`, `Settings`), default land on `Chat` with collapsible `Channels` + `Feed` + closed-until-opened `Thread` pane, globally pinned bottom-center contextual `Omnibox` (`open thread` → `active #channel` → `Omni`, plus `/` commands), `minimal` default keymap (strictly `Mod+Shift+F` and `Mod+Shift+P`), 1px hairline direct resize/drag/pin/edge-peek, and unified schema-rollup `Settings` writing sparse user `config.toml` overrides — retiring the legacy 21-button topbar, 6-icon pane headers, and `.tmux` shell in one clean cutover.
3. **Expand remaining 1P plugins & specialist components on demand (Phase 4):** Migrate `store`, `knowledge`, `agent`, `skills`, `tape`, `feedback` triage, extract remaining domain `clients/web/src/api_*.rs` files, add lazy `S`-cohort components as consumers need them, and enable the opt-in atomic `ui_version` offline SW.

### 8.3 Parallel-Ready Implementation Plan (`M0–M9`, Up to 4 Disjoint Workers per Phase)

Every milestone is structured into **up to 4 file-disjoint lanes (`A–D`)** with clean interface seams so parallel workers never collide, each verifiable independently via `build_frontend.sh --check`, `doctor.sh --strict`, and scoped tests:

- **Phase 1 — `clients/web/theme/` & Headless `clients/web/core/` (`M0–M2`, 0 component imports):**
  - **`M0` (Lane A — Theme & Build/Gates):** `clients/web/theme/{layers,reset,scales,tokens,base,themes/{default,warm-paper,terminal},theme,index}`, `clients/web/scripts/build_frontend.sh` (3-project `tsc`, `boot.js` pack, SHA-256 `asset_manifest.json`, CORS `/assets/<sha16>/ui/*` + `/plugin-assets/`, top-level CSP), `doctor.sh #10a–#10g` (incl. `#10f` sRGB/WCAG/APCA/CVD verifier), and `compat.css` bridge.
  - **`M1a` (Lane B — Signals, Input, Motion/`presence`, Floating & Virtual):** `clients/web/core/{reactive,press,gesture,motion,floating,virtual,format}.ts` + deterministic unit suites (diamond glitch, `BoundaryOwner` quarantine, click-commit/'virtual' press, gesture matrix, `spring().retarget()`, `presence()` 4-state + reversal, safe-rect floating, Fenwick virtualizer).
  - **`M1b` (Lane C — Chords, Focus/`CloseWatcher`, Headless `doors`, Dispatch & Drivable):** `clients/web/core/{key,focus,doors,dispatch,drivable}.ts` + unit suites (4 presets `0` prefix shadows, hydra mode, IME/`229`/intl keys, native `Mod+z` passthrough, 7-layer focus + restore waterfall, sealed `doors`, `reads`/`writes`, taint clamp, `E_HUMAN_ACTIVE`, batch undo, `expectEpoch`).
  - **`M2` (Lane D — Local-First Sync, Store `op_dedupe`, WebMCP, Mount, Layout & Widgets):** `clients/web/core/{queue,state,idb,transports/{store,sse_worker,frame,memory},webmcp/{registry,browser,server},mount,layout,widgets}.ts` + Store `CommitMeta.client_op_id` SQLite `op_dedupe` (`outcome_truncated`, `GET /api/ops/{client_op_id}`), `PatchNode`, `store_uid` + `events_floor_seq` + `resync` (`store_changed | schema_changed | cursor_ahead | gap_exceeded`), `clients/web/src/{api_ui_drive,surface_verify}.rs`, and `imp ui {state,tools,call,schema,check,init-widget}` + chaos/rebase/2-phase-`one-way`/TOCTOU tests.
- **Phase 2 — `clients/web/components/`, Exemplar Gate & Craft Harness (`M3–M4`, 4 disjoint lanes):**
  - **`M3` (Exemplar Gate + `clients/web/gallery/` + CDP Craft Harness):** Lane A: `element.ts`, `clients/web/gallery/harness.{ts,css}`, Tier-A CDP craft runner, `button, input, field, form, checkbox, switch`; Lane B: `select, menu, popover, tooltip, dialog, sheet, drawer, toast`; Lane C: `tabs, table` (50k–100k virtualized + `QueryCompleteness` + `itemKey` WebMCP); Lane D: `plot` + `clients/web/core/plot_math.ts` (8 marks, M4 decimation, ring buffer, `syncKey`, brush, CVD) + `sparkline, meter, progress, spinner, skeleton`. **Gate:** Tier A + Tier B 2× Retina & 5-frame filmstrip sign-off on all 12 exemplars before `M4`.
  - **`M4` (Remaining V0 Components & `<imp-frame>` Sandbox):** Lane A: `shell, split, pane, stack, grid, scroll, toolbar, statusbar, section` (0-reparent reflow, 1px hairline resize/grab, edge-peek, 3-level `pin`, `safeWorkRect` collision suite); Lane B: `omnibox, feed, message, composer`; Lane C: `markdown, code-block, badge, chip, icon, avatar, kbd, callout, state-card, error-boundary, confirm-gate`; Lane D: `frame` (`blob:`-free CORS `/assets/<sha16>/ui/*`, `MessageChannel`, 2-profile CSP, SEP-1865 MCP Apps, focus escape) + `canvas-annotator` + CEM/`/llms.txt` generation (`doctor.sh #10h`).
- **Phase 3 — Minimal 3-Plugin MVP Workbench & Legacy Shell Deletion (`M5–M6`, aligned w/ `specs/workbench.md`):**
  - **`M5` (3-Plugin MVP Parallel Build):** Lane A: `packages/workbench/ui/` (`topbar`, `omnibox`, `settings` TOML rollup, `agents` indicator, `default.layout.json`, `minimal` 2-shortcut wiring); Lane B: `packages/workbench/ui/feedback` + `packages/feedback/` endpoint extraction; Lane C: `packages/models/ui/` (`models.quota` + topbar danger badge + endpoint extraction); Lane D: `packages/swarm/ui/` (`channels`, `feed`, collapsible/pinnable `thread` + endpoint extraction).
  - **`M6` (Cutover & Subtraction):** Flip default route to `workbench.default`, delete `ui/sdk/`, `ui/tmux/`, `clients/web/src/tmux_ui/`, `ui/layouts/*.tmux`, `clients/web/core/{workspace,view_spec}`, `ui/widgets/{bar,slack,observatory,settings,onboarding,gallery,construction,pet}`, `ui/assets/*.ts`, and `compat.css`; verify full CDP e2e + WebMCP + mobile + offline/chaos gates.
- **Phase 4 — Remaining 1P Plugins, Specialist Components, Offline SW & Final Certification (`M7–M9`):**
    -   **`M7`:** Parallel migration of
        `packages/{store,knowledge,agent,skills,tape,feedback}/ui/` + remaining
        `swarm.{board,inbox}` & `workbench.inspector`; extract all remaining
        domain `clients/web/src/api_*.rs` out of `clients/web/src/`; delete `ui/widgets/`
        completely; turn on zero-exception `doctor.sh #10a–#10h`.
    -   **`M8`:** Lazy `S`-cohort components (`editor, diff-view, stream,
        combobox, filter-bar, date-picker, calendar, color-picker, dropzone,
        graph, treemap, sankey, funnel, gauge, tree, board, timeline, nav-bar,
        nav-stack, command-deck`, remaining display/AI leaves) — each with
        fixture + Tier A/B craft pass — plus opt-in atomic `ui_version`
        `clients/web/core/sw.ts`.
    -   **`M9`:** 24h-equivalent multi-tab soak & chaos certification, 100% WCAG
        2.2 AA / `data-contrast="more"` AAA / `forced-colors` / RTL / `200%`
        zoom / mobile+VK audit, security penetration suite (`<imp-frame>`,
        taint, `reply_nonce`, `expectEpoch`, `ConfirmGate`), and final sync of
        `clients/web/README.md`, `specs/visual-style.md`, and
        `packages/flywheel/skills/flywheel/`.

### 8.4 Consolidated Quantitative Acceptance Gates

| Category | Metric | Hard Gate | Enforcement |
|---|---|---|---|
| **Size & Purity** | Critical boot (`index.html` + `theme.css` + `boot.css` + `boot.js` + V0 boot) / `boot.css` | `<= 30 KiB` gz (`<= 4` requests cold, `0` RTT warm) / `<= 8 KiB` gz | `build_frontend.sh --check` + `#10g` |
| | `theme.css` / `boot.css` / per-module `@imp/core` / cumulative 29-module `@imp/core` (incl. lazy; excl. `plot_math`, `sw`, `transports/memory`) / `<imp-plot>` + `plot_math` | `<= 4 KiB` / `<= 8 KiB` / `<= 12 KiB` stripped-gz / `<= 124 KiB` unmangled-stripped gz / `<= 18 KiB` gz | `doctor.sh #10g` |
| | 3P deps, bundlers, external URLs, domain symbols in `clients/web/`, prod `gallery` bytes | Exact `0` | `doctor.sh #10a–#10c,#10g` |
| **Boot & 60fps** | Warm `F5` interactive paint (incl. server offline) / Cold localhost / Cold 4G | `<= 50 ms` (IDB `<= 12 ms`) / `<= 150 ms` / `<= 400 ms` p95; `CLS = 0.00` | CDP perf gate |
| | Scroll, split/sheet drag, `50k–100k` `<imp-table>`, 20 Hz `<imp-plot>` | Frame p95 `<= 16.6 ms` (`P1` budget `<= 6.0 ms`, `0` layout keyframes) | CDP trace gate |
| | `<imp-omnibox>` focus, chord dispatch / `two-way` echo / `<imp-plot>` 100k draw / theme switch | `0 ms` / `<= 16 ms` / `<= 4 ms` (hover `<= 1 ms`) / `<= 8 ms` (1 paint) | Unit + CDP perf |
| | Single field delta in 10k-entity cache (`nodeField`/`rowField` → DOM) | `<= 0.2 ms`, exact `1` DOM mutation | Unit mutation test |
| **Craft & Layout** | 9-state matrix shift, mid-flight 50% reversal delta, floating/inset overlaps | `0px` state shift, `<= 2px` reversal delta, `0` overlap collisions | `#10e,#10h` + Tier A/B CDP |
| | Container-width reflow (`wide ↔ mobile` + VK open) | `0` DOM reparents, `0` lost drafts/focus/scroll, `0` `<imp-frame>` reloads | CDP layout gate |
| **Sync & Soak** | Offline / `503` / timeout retry / server restart / compaction / multi-tab race | `0` lost drafts/ops, `0` duplicate commits (`op_dedupe`), `0` blind `one-way` replays, `0` fake exact counts | Multi-tab chaos CDP |
| | Soak (`1,000` view switches + `100k` events + `500` `<imp-frame>` mounts) | Post-GC heap growth `<= 5 MiB`, `0` leaked listeners/ports/tools | CDP heap gate |
| **Color & A11y** | sRGB gamut, WCAG 2.2 AA/AAA + 1.4.11, APCA `\|Lc\|`, Machado CVD, seq monotonicity | `100%` pass across all built-in themes & `data-contrast="more"` (§2.4) | `doctor.sh #10f` + CDP |
| | WCAG 2.2 AA (`1.4.4/10/11/12`, `2.1.1/2/4`, `2.2.1`, `2.4.7/11`, `2.5.1/7/8`, `4.1.2`), `any-pointer: coarse`, RTL, `forced-colors` | `100%` pass (`>= 44×44px` coarse hit boxes, `0` `< 11px` text, `0` traps, `0` prefix shadows, `0` IME misfires) | Unit + CDP a11y matrix |
| **Agent & Security** | Direct WebMCP tools / stale-epoch writes / `E_HUMAN_ACTIVE` hijacks / tainted writes / agent `ConfirmGate` approvals / `blob:` or `'unsafe-eval'` CSP | `<= 32` / `0` / `0` / `0` / `0` / `0` (strict top-level + `<imp-frame>` CSP, `MessageChannel`, `reply_nonce`, 2-tier `WidgetTrust`) | Security + WebMCP CDP |

### 8.5 Locked `Q1–Q10` Architectural Rulings

| ID | Ruling Locked into Normative v2 Text |
|---|---|
| **`Q1`** | **Universal Light DOM retained** (§1.2): paired with `@layer reset..widgets`, CSS `@scope` donut boundaries on `<imp-markdown>`/`<imp-card>`, and 0-reparent CSS Grid/Flex `data-slot` placement — zero Shadow-DOM ARIA/form breakage and zero prose style bleed. |
| **`Q2`** | **52 → 44 public semantic tokens + user-owned a11y separation** (§2.1–§2.3): added `--imp-surface-overlay`, opaque `--imp-border-strong`, `--imp-accent-text` (covers link ink), `--imp-chart-seq-mid` (3-stop hue-rotating ramp), and `--imp-border-width`; moved `textScale`, `density`, `motionScale`, and orthogonal `[data-contrast="more"]` out of `ThemeManifest` into user-owned `ThemePrefs`; auto-derived `--imp-state-*`, `--imp-focus-ring`, `--imp-border-subtle`, `--imp-chart-grid/div-zero`, `--imp-radius-xs/xl`, and status soft/on-soft pairs. |
| **`Q3`** | **`Space` dropped from `minimal` & `standard`; `minimal` (3 shortcuts) is default** (§3.2): default binds only `Mod+Shift+P`, `Mod+P`, and `Mod+Shift+F`; opt-in `standard` uses `Mod+k *` + toggleable `g *` (keeping `Space` for page-down); `Space w *` lives exclusively in opt-in `vim`. |
| **`Q4`** | **Sheet drag wins inside `<imp-sheet>`; PTR restricted to root/pane scrollers** (§3.1): zero mid-gesture sheet↔scroll handoff; sheets expose an explicit header refresh action (`scroll.refresh`). |
| **`Q5`** | **8-mark `<imp-plot>` with per-mark Canvas crossover (`1,500` line / `800` dot / `400` rect), M4 decimation & `PlotRingBuffer`** (§7.2.2): preserves spikes, NaN/`gapMs` outage gaps, log-heatmaps, SLO/event `rule`s, explicit `tz`/units, and rAF-coalesced `syncKey` brush cross-filtering within `<= 18 KiB` gz. |
| **`Q6`** | **Tab-local active layout/view + per-tier `LayoutDelta` + explicit saved `*.layout.json` presets** (§6.2): agent `layout.*` calls affect only the targeted `tab_id` (gated by `E_HUMAN_ACTIVE`); saving a preset shares cleanly without multi-tab cursor fights. |
| **`Q7`** | **Cohesive `packages/workbench/ui/`, dev-only `clients/web/gallery/` split out** (§1.1, §8.1): `gallery` ships zero production bytes while owning required component Lookbook + `0.25×` Motion Lab fixtures; `workbench` stays razor-lean (`topbar, omnibox, feedback, settings, agents`, lazy `inspector`). |
| **`Q8`** | **First-class `QueryCompleteness` (`loading | partial-cache | stale-offline | complete`) + keyset cursors** (§4.3, §7.2.2–§7.2.3): `totalExact` is `null` unless server-verified; tables emit `aria-rowcount="-1"` and `142+ (cached)` footers; KPIs/plots surface subtle cache indicators until live sync completes. |
| **`Q9`** | **Two-tier `<= 32` direct projection + `key`/`itemKey` + `expectEpoch` `ui.act`** (§5.1): monotonic non-recycled `ref`s, stable semantic `key`s, mandatory `expectEpoch` (`E_STALE_TARGET` + fresh snapshot on mismatch), and collection-level `itemKey` actions addressing off-screen virtualized rows with zero DOM bloat. |
| **`Q10`** | **Depth-3 non-Turing `BindingExpr` + 2-profile `blob:`-free `<imp-frame>` CSP** (§6.1, §7.2.6): added pure `in/and/or/if/get` (custom compute uses `<imp-frame>`); `protocol: 'imp'` drops `'unsafe-inline'` completely (nonced + CORS `/assets/` + CSSOM), while `protocol: 'mcp-apps'` allows only `style-src-attr 'unsafe-inline'` for third-party SEP-1865 compatibility. |

### 8.6 Six-Seat Expert Panel Disposition & Cross-Seat Trade-Off Ledger

All P0 and P1 findings and subtractions across the 6 independent review domains are resolved in normative sections above:

| Panel Domain | Key Findings & Subtractions Resolved in v2 | Where |
|---|---|---|
| **1. Design Systems & Multi-Theme** | Fixed all sRGB out-of-gamut literals (`0` clipping across all 8 theme×scheme matrices); fixed `fg-subtle` on `surface-3` inputs & soft-status WCAG+APCA; replaced translucent `border-strong` with opaque WCAG 1.4.11 token while preserving delicate `--imp-border-subtle` hairlines; added `--imp-surface-overlay`, `--imp-accent-text`, `--imp-border-width`; trimmed `52 → 44` public tokens; extracted user-owned `textScale` (`..2.0`), `density`, `motionScale`, and orthogonal `[data-contrast="more"]` modifier out of `ThemeManifest`; hardened `validateThemeManifest` (var-cycle, `E_USER_OWNED_PREF`, contrast/gamut) & zero-FOUC flash-free switching; added `@scope` donuts + 0-reparent CSS Grid/Flex `data-slot`s; separated `<imp-badge>` vs `<imp-chip>`; consolidated `122 → 100` lossless tags + §2.5 5-part craft system. | §1.2, §2.1–§2.5, §7.1, §7.3–§7.4 |
| **2. Workbench UX, Chords & Tiling** | Enforced zero prefix-shadowing across all 4 presets (`minimal, standard, vim, emacs`); dropped `Space` from default/standard & banned browser-sacred chords (`Mod+W/T/N/R/L/Q/Tab`, `Ctrl+W`); protected native `Mod+Z` text undo when `focus.editable`; added `Mod+k r` hydra resize mode; fixed IME `isComposing`/`229`/`Dead` + `50ms` post-composition guard & logical international `ev.key` + macOS `Alt` fallback; added 7-layer focus stack, `F6` landmark ring & deterministic 4-step restore waterfall; unified contextual `<imp-omnibox>` (`0ms`, `/` commands, `AbortSignal` cancel); added directional overlap memory, `keepAlive` zoom, undoable pane close, 1px hairline resize, quiet grab-to-split/swap/float, and Arc-style edge-peek. | §3.2, §3.3, §6.2–§6.3, §7.2.4 |
| **3. Dashboard, Data-Viz & Telemetry** | Re-solved `chart-1..8` (staggered `L` + opponent axes, primary `1..4` decoupled from `danger`, verified across Machado 1.0 protan/deutan/tritan + auto dash/marker `>= 5` & `contrast="more"`), 3-stop hue-rotating monotonic sequential ramp (`chart-seq-mid`, 0 dead midpoint, 100% sRGB), and blue–neutral–copper diverging ramp; streamlined `<imp-plot>` (`<= 18 KiB` gz, 8 marks, `linear/log/symlog/time/band` scales, M4 spike-preserving decimation dropping LTTB, `Float32/64Array` + `PlotRingBuffer`, NaN/`gapMs` gaps, `tz`/SI/IEC/duration/rate units, `syncKey` crosshair/brush cross-filter, keyboard scrub + table view); hardened `50k–100k` `<imp-table>` (`null`/`NaN` honesty, pinned cols, TSV export) & `QueryCompleteness` across tables/plots/KPIs. | §2.2, §2.4, §4.3, §7.2.2–§7.2.3 |
| **4. Local-First Sync, Queue, Signals & Boot** | Decoupled eager contiguous `seq` Stage-1 ingestion from 3-lane rAF Stage-2 DOM flush (starvation-proof P1 `<= 6ms`, Safari P2 fallback); specified exact `CLEAN \| CHECK \| DIRTY` signals + `BoundaryOwner` per-widget cycle/error quarantine; fixed all 6 `StoreTransport` mismatches (exact tag-indexed `Node`, `Edge`/`Handle`, ORM `TableRow`/`TableFilter`, `Precondition`, `CommitOp` + `PatchNode`, `CommitResult.head_seq`/`outcome_truncated`/`CommitError`, `store_id`/`store_uid`/`events_floor_seq`/`resync`); added transactional SQLite `op_dedupe` (`CommitMeta.client_op_id`), causal `dependsOn` DAG outbox, flicker-free `'acked'` hold until `lastSeq >= ackSeq`, disjoint field auto-rebase + 3-way conflict UI, and 2-phase `at-most-once` `'unknown'` `one-way` semantics (`probeOp` via `GET /api/ops/{client_op_id}`); eliminated ESM boot waterfall via deterministic zero-bundler `boot.js` pack; added partitioned leader-elected `idb.ts`, Safari `SharedWorker` fallback, atomic `ui_version` SW, and `<= 100ms` logout/`401` wipe. | §1.2, §4.1–§4.4 |
| **5. Mobile, Touch, Motion & A11y** | Enforced static CSS `touch-action` + boundary-armed-only non-passive `touchmove`, trackpad inertia tail filter, click-commit `press.ts` w/ `'virtual'` AT modality, dropped mid-gesture sheet↔scroll handoff, guarded `0..16px` OS edge-back; enforced 0-reparent CSS-mode container-width collapse (+ `moveBefore` / iframe parking); wired streaming `role="log"` + `aria-busy`; added velocity-preserving `spring().retarget()`, ~40-LOC `presence()` (`inert` frame 1, `getAnimations()` + safety ceiling, boot suppression, mid-flight reversal), `glide()`, `CloseWatcher`, native Top-Layer `popover="manual"` + `<dialog>`, `any-pointer: coarse` `44×44px`, `interactive-widget=resizes-content` + `visualViewport` `--imp-inset-kb`, WCAG 2.1.4/2.2.1/2.4.11/2.5.7/2.5.8/1.4.12, and 100% logical RTL. | §1.2, §2.5, §3.1, §3.3–§3.4, §6.2, §6.4 |
| **6. Agentic UI, WebMCP, Sandbox & Plugins** | Added monotonic `ref`, stable `key`/`itemKey`, and mandatory `expectEpoch` (`E_STALE_TARGET` + fresh snapshot); unified taint propagation (`surfaceTainted`, strict read-only `clampTaintedManifest` dropping `ui.navigate`), `IMP_TURN_TOKEN`, constant-time `reply_nonce`, and per-tab `tab_id` through `sse_worker.ts` (`409 E_AMBIGUOUS_CLIENT`); added `E_HUMAN_ACTIVE`, atomic `batchId` undo & `Mod+Period` (`⌘.` / `Ctrl+.`) kill-switch; enforced `sealConfirmHandler`, host-fixed `ConfirmIntent` (`350ms` guard, dropped `frame.confirm`) & `manifest.reads`/`writes`; added top-level CSP, `/plugin-assets/` separation, `blob:`-free CORS `/assets/<sha16>/ui/*` + `MessageChannel` + 2-profile CSP `<imp-frame>`; simplified to 2-tier `'first-party' \| 'sandboxed'` `WidgetTrust`; cut `a2ui.ts` & dev-split `clients/web/gallery/`; extracted domain `clients/web/src/api_*.rs` & aligned `M0–M9` for 4-worker parallel execution + MVP Workbench. | §1.1–§1.2, §3.5, §5.1–§5.3, §6.1, §7.2.6, §8.1–§8.3 |

**Explicit cross-seat trade-off reconciliations:**

1. *Token trim (Seat 1: 42) vs multi-stop chart & contrast tokens (Seat 3):* Settled at **44** — applied every Seat 1 deletion and user-owned a11y extraction while keeping explicit `--imp-chart-seq-mid` (prevents desaturated sequential midpoint) and `--imp-border-width` (`1.5px` high-contrast strokes), deriving `--imp-chart-div-zero`/`grid`/`axis` automatically.
2. *`<imp-frame>` strict `adoptedStyleSheets` (Seat 1) vs legacy MCP Apps compatibility (Seat 6):* Two-profile CSP on `protocol` — `'imp'` forbids all `'unsafe-inline'`; `'mcp-apps'` adds solely `style-src-attr 'unsafe-inline'` (keeping `style-src-elem` and `script-src` locked and `blob:`-free).
3. *Unmounted virtualized rows (Seat 5 DOM/a11y budget vs Seat 6 agent reachability):* Zero per-row `DrivableSpec` bloat; collections accept `itemKey` on `ui.act` and scroll/resolve directly against backing data via `core/virtual.ts`.
4. *Rich workbench chords (Seat 2) vs minimal 2-shortcut v0 default (MVP Workbench):* Full prefix-trie + hydra engine ships in `core/key.ts`, with **`minimal`** (`Mod+Shift+P`, `Mod+Shift+F`) as default and conflict-free `standard` (`Mod+k *`, `g *`), `vim` (`Space w *`), and `emacs` (`Ctrl+x *`) one setting away.
5. *Service Worker complexity (Seat 4) vs `0`-RTT offline refresh:* Immutable `/assets/<sha16>/ui/*` + `idb.ts` `boot_snapshot` deliver `0`-RTT warm subresources from `M2` with zero SW dependency; compact atomic-`ui_version` `sw.ts` lands opt-in in `M8` strictly for full offline navigation and coordinated multi-tab version rollover.
