// Lazy, 100% declarative harness-provider onboarding & API-key update section for Settings.
// Every label, step, URL, prefix, hint, and instruction comes from GET /api/plugins/setup.
import {type BadgeTone, defineBadge, type ImpBadge} from '@imp/components/badge';
import {type ButtonVariant, defineButton, type ImpButton} from '@imp/components/button';
import {type CalloutTone, defineCallout, type ImpCallout} from '@imp/components/callout';
import {defineInput, type ImpInput} from '@imp/components/input';
import {defineStateCard, type ImpStateCard} from '@imp/components/state_card';
import {defineSwitch, type ImpSwitch} from '@imp/components/switch';
import {toast} from '@imp/components/toast';
import {copyText} from '@imp/core/format';
import type {ImpClient} from '@imp/core/host/client';

/** Canonical Settings section ID for harness and model provider onboarding. */
export const PROVIDERS_SECTION_ID = 'providers' as const;

/** Six-state readiness enum reported by `/api/plugins/setup`. */
export type ProviderSetupState =
  | 'ready'
  | 'needs_binary'
  | 'outdated'
  | 'needs_auth'
  | 'needs_secret'
  | 'error';

/** Storage backend where a configured plugin secret resides. */
export type ProviderSecretBackend = 'keychain' | 'vault' | 'environment';
/** Detected authentication source satisfying a provider plugin. */
export type ProviderAuthSource = 'cli_auth' | ProviderSecretBackend;
/** Declarative onboarding walkthrough step category. */
export type ProviderStepKind = 'detect' | 'install' | 'auth' | 'secret' | 'verify';
/** Evaluated completion state of an onboarding walkthrough step. */
export type ProviderStepStatus = 'complete' | 'skipped' | 'action_required' | 'optional' | 'pending';
/** Freshness audit classification for a manifest `last_verified` date. */
export type ProviderFreshnessStatus = 'fresh' | 'stale' | 'future' | 'missing' | 'invalid';
/** UI-facing readiness code rendered on a provider card badge. */
export type ProviderStatusCode = 'off' | 'needs_key' | 'needs_cli' | 'auto_detected' | 'ready' | 'error';

/** Structured outcome code returned by the live setup verify probe. */
export type ProviderVerifyStatus =
  | 'verified'
  | 'key_rejected'
  | 'rate_limited'
  | 'redirect_blocked'
  | 'blocked'
  | 'timeout'
  | 'network_error'
  | 'upstream_error'
  | 'missing_secret'
  | 'invalid_secret_format'
  | 'unauthenticated'
  | 'unavailable'
  | 'unsupported';

/** Read-only install recipe metadata declared for a required CLI binary. */
export interface ProviderRecipeView {
  readonly id: string;
  readonly label?: string;
  readonly command: string;
  readonly docs_url?: string;
  readonly prerequisite_present?: boolean;
}

/** Evaluated status of a single `[[setup.requires_binaries]]` entry. */
export interface ProviderBinaryStatus {
  readonly name: string;
  readonly binary: string;
  readonly optional?: boolean;
  readonly state: ProviderSetupState;
  readonly detected_version?: string;
  readonly min_version?: string;
  readonly docs_url?: string;
  readonly diagnostic?: string;
  readonly install_recipes?: readonly ProviderRecipeView[];
}

/** Evaluated status of a plugin `[setup.auth]` declaration. */
export interface ProviderAuthStatus {
  readonly label?: string;
  readonly authenticated: boolean;
  readonly satisfied_by_secret?: boolean;
  readonly login_cmd?: readonly string[];
  readonly docs_url?: string;
  readonly help?: string;
  readonly diagnostic?: string;
}

/** Declarative live credential validation probe descriptor. */
export interface ProviderValidateSpec {
  readonly kind: 'http_get' | 'auth_probe' | 'rpc';
  readonly url?: string;
  readonly method?: string;
}

/** Write-only metadata and onboarding copy for a declared plugin secret. */
export interface ProviderSecretStatus {
  readonly key: string;
  readonly env_var?: string;
  readonly optional?: boolean;
  readonly present: boolean;
  readonly backend?: ProviderSecretBackend;
  readonly fingerprint?: string;
  readonly grant_required?: boolean;
  readonly shareable_from?: string;
  readonly label?: string;
  readonly description?: string;
  readonly help_url?: string;
  readonly placeholder?: string;
  readonly key_prefix?: string;
  readonly format_hint?: string;
  readonly find_instructions?: string;
  readonly update_instructions?: string;
  readonly validate?: ProviderValidateSpec;
  readonly satisfied_by_auth?: boolean;
  readonly can_override?: boolean;
}

/** Freshness metadata computed from a plugin `last_verified` timestamp. */
export interface ProviderFreshness {
  readonly status: ProviderFreshnessStatus;
  readonly last_verified?: string;
  readonly age_days?: number;
  readonly max_age_days: number;
  readonly stale?: boolean;
}

/** Auto-detected binary and credential readiness summary for smart skipping. */
export interface ProviderAutoDetect {
  readonly already_authenticated: boolean;
  readonly binaries_ready: boolean;
  readonly detected_binaries?: readonly string[];
  readonly sources?: readonly ProviderAuthSource[];
  readonly detected_secret_keys?: readonly string[];
  readonly can_override_key?: boolean;
}

/** Single evaluated onboarding walkthrough step from `/api/plugins/setup`. */
export interface ProviderStepView {
  readonly id: string;
  readonly kind: ProviderStepKind;
  readonly title: string;
  readonly body: string;
  readonly url?: string;
  readonly url_label?: string;
  readonly secret_key?: string;
  readonly optional?: boolean;
  readonly status: ProviderStepStatus;
  readonly can_override?: boolean;
  readonly detail?: string;
}

/** Declarative onboarding payload attached to a plugin setup report. */
export interface ProviderOnboardingReport {
  readonly docs_url?: string;
  readonly update_instructions?: string;
  readonly freshness: ProviderFreshness;
  readonly auto_detected: ProviderAutoDetect;
  readonly steps?: readonly ProviderStepView[];
}

/** Per-plugin readiness and onboarding report from `GET /api/plugins/setup`. */
export interface ProviderSetupReport {
  readonly plugin: string;
  readonly enabled: boolean;
  readonly default_enabled?: boolean;
  readonly is_harness_provider?: boolean;
  readonly has_setup: boolean;
  readonly state: ProviderSetupState;
  readonly badge: string;
  readonly summary: string;
  readonly next_action?: string;
  readonly binaries?: readonly ProviderBinaryStatus[];
  readonly auth?: ProviderAuthStatus;
  readonly secrets?: readonly ProviderSecretStatus[];
  readonly onboarding?: ProviderOnboardingReport;
  readonly checked_at_ms?: number;
}

/** Top-level response returned by `GET /api/plugins/setup`. */
export interface ProviderSetupOverview {
  readonly plugins: readonly ProviderSetupReport[];
  readonly secret_store?: { readonly default_backend?: ProviderSecretBackend };
}

/** Write-only payload for saving or granting a plugin secret. */
export interface ProviderPutSecretRequest {
  readonly key: string;
  readonly value?: string;
  readonly grant_existing?: boolean;
  readonly confirmed?: boolean;
}

/** Response returned after saving a plugin secret (never echoes values). */
export interface ProviderSecretMutationResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly key: string;
  readonly format_warning?: string;
  readonly setup: ProviderSetupReport;
}

/** Receipt returned by `POST /api/plugins/{name}/setup/verify`. */
export interface ProviderVerifyResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly status: ProviderVerifyStatus;
  readonly secret_key?: string;
  readonly http_status?: number;
  readonly latency_ms: number;
  readonly message: string;
  readonly recovery?: string;
  readonly help_url?: string;
  readonly setup?: ProviderSetupReport;
}

/** Typed client contract for provider setup, secrets, verify, and toggle routes. */
export interface ProviderSetupApi {
  listSetup(signal?: AbortSignal): Promise<ProviderSetupOverview>;
  putSecret(plugin: string, req: ProviderPutSecretRequest, signal?: AbortSignal): Promise<ProviderSecretMutationResponse>;
  verifySetup(plugin: string, secretKey?: string, signal?: AbortSignal): Promise<ProviderVerifyResponse>;
  togglePlugin(plugin: string, enabled: boolean, signal?: AbortSignal): Promise<void>;
}

/** Optional display metadata sourced from the Settings snapshot section. */
export interface ProviderMeta {
  readonly title?: string;
  readonly description?: string;
}

/** Configuration passed when mounting the provider onboarding section. */
export interface ProviderOnboardingOptions {
  readonly api: ProviderSetupApi;
  readonly getFilter: () => { readonly query: string; readonly modifiedOnly: boolean; readonly section: string };
  readonly isOffline: () => boolean;
  readonly getMeta?: (plugin: string) => ProviderMeta | null;
  readonly setEnabled: (plugin: string, enabled: boolean) => Promise<boolean>;
  readonly onVisibilityChange?: (visible: boolean) => void;
  readonly signal: AbortSignal;
}

/** Handle controlling a mounted provider onboarding section. */
export interface MountedProviderOnboarding {
  sync(): void;
  refresh(): Promise<void>;
  isVisible(): boolean;
}

/** Computed label, code, and tone for a provider card status badge. */
export interface ProviderStatusBadge {
  readonly code: ProviderStatusCode;
  readonly label: string;
  readonly tone: BadgeTone;
}

/** Non-blocking, zero-echo format hint shown beneath an API-key input. */
export interface KeyFormatFeedback {
  readonly tone: 'neutral' | 'warn' | 'ok';
  readonly text: string;
}

const EXPLICIT_SECTIONS = new Set([
  PROVIDERS_SECTION_ID,
  'provider',
  'agent-runtimes',
  'agent_runtimes',
  'onboarding',
]);
const BROAD_SECTIONS = new Set([
  '',
  ...EXPLICIT_SECTIONS,
  'plugins',
  'models',
  'runtimes',
  'setup',
]);
const SEARCH_TERMS =
  'provider providers harness runtime runtimes api key keys secret secrets onboarding setup verify plugin plugins model models auth credential';

const SOURCE_LABELS: Readonly<Record<ProviderAuthSource, string>> = {
  cli_auth: 'CLI sign-in',
  keychain: 'OS keychain',
  vault: 'encrypted vault',
  environment: 'environment variable',
};

const VERIFY_TITLES: Readonly<Record<ProviderVerifyStatus, readonly [CalloutTone, string]>> = {
  verified: ['success', 'Connection verified'],
  key_rejected: ['danger', 'Key rejected'],
  rate_limited: ['warning', 'Rate limited'],
  redirect_blocked: ['danger', 'Verification blocked'],
  blocked: ['danger', 'Verification blocked'],
  timeout: ['danger', 'Verification timed out'],
  network_error: ['danger', 'Could not reach provider'],
  upstream_error: ['danger', 'Verification failed'],
  missing_secret: ['warning', 'API key required'],
  invalid_secret_format: ['danger', 'Check key format'],
  unauthenticated: ['warning', 'Sign in required'],
  unavailable: ['warning', 'Verification unavailable'],
  unsupported: ['info', 'Manual check'],
};

const STYLES = `@layer widgets{
section.imp-wb-prov{content-visibility:visible;contain-intrinsic-size:none}
.imp-wb-prov[hidden],.imp-wb-prov [hidden]{display:none}
.imp-wb-prov .imp-wb-settings-sec{gap:var(--imp-space-3);content-visibility:visible;contain-intrinsic-size:none}
.imp-wb-prov-list{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-card{display:flex;flex-direction:column;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);min-inline-size:0;overflow:clip}
.imp-wb-prov-card[data-enabled='true']{border-color:var(--imp-border)}
.imp-wb-prov-card[data-status='ready'],.imp-wb-prov-card[data-status='auto_detected']{border-inline-start:3px solid var(--imp-ok)}
.imp-wb-prov-card[data-status='needs_key'],.imp-wb-prov-card[data-status='needs_cli']{border-inline-start:3px solid var(--imp-warn)}
.imp-wb-prov-card[data-status='error']{border-inline-start:3px solid var(--imp-danger)}
.imp-wb-prov-head{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-3);padding:var(--imp-space-3);min-inline-size:0}
.imp-wb-prov-info{display:flex;flex-direction:column;gap:var(--imp-space-0h);flex:1 1 auto;min-inline-size:0}
.imp-wb-prov-title-row{display:flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-1) var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-heading);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-card[data-enabled='false'] .imp-wb-prov-title{color:var(--imp-fg-muted)}
.imp-wb-prov-sub{margin:0;font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-prov-ctrls{display:flex;align-items:center;gap:var(--imp-space-2);flex:0 0 auto}
.imp-wb-prov-guide{display:flex;flex-direction:column;gap:var(--imp-space-3);padding:var(--imp-space-3);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-2);min-inline-size:0}
.imp-wb-prov-steps{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:var(--imp-space-3);min-inline-size:0}
.imp-wb-prov-step{display:grid;grid-template-columns:1.5rem minmax(0,1fr);gap:var(--imp-space-2);align-items:start;min-inline-size:0}
.imp-wb-prov-num{display:inline-flex;align-items:center;justify-content:center;inline-size:1.5rem;block-size:1.5rem;border-radius:var(--imp-radius-sm);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-semibold);font-variant-numeric:tabular-nums}
.imp-wb-prov-step[data-done='true'] .imp-wb-prov-num{background:var(--imp-surface-3);color:var(--imp-on-ok-soft)}
.imp-wb-prov-step-body{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-step-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);line-height:var(--imp-lh-heading);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-copy{margin:0;font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-prov-row{display:flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-row>imp-input{flex:1 1 200px;min-inline-size:0}
.imp-wb-prov-secret{display:flex;flex-direction:column;gap:var(--imp-space-2);padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);min-inline-size:0}
.imp-wb-prov-secret-head{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-key{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-key-muted{color:var(--imp-fg-muted)}
.imp-wb-prov-hint{margin:0;font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-prov-hint[data-tone='warn']{color:var(--imp-on-warn-soft)}
.imp-wb-prov-hint[data-tone='ok']{color:var(--imp-on-ok-soft)}
.imp-wb-prov-link{display:inline-flex;align-items:center;gap:var(--imp-space-1);min-block-size:var(--imp-control-sm);padding-inline:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);color:var(--imp-accent-text);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);text-decoration:none;max-inline-size:100%;box-sizing:border-box;overflow-wrap:anywhere}
.imp-wb-prov-link:hover{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft)}
.imp-wb-prov-link:focus-visible,.imp-wb-prov-text-link:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
.imp-wb-prov-text-link{color:var(--imp-accent-text);font-size:var(--imp-fs-xs);text-decoration:underline;overflow-wrap:anywhere}
.imp-wb-prov-cmd{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-2);padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-xs);background:var(--imp-surface-1);min-inline-size:0}
.imp-wb-prov-cmd>code{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);color:var(--imp-fg);overflow-x:auto;white-space:nowrap;min-inline-size:0;flex:1 1 auto}
.imp-wb-prov-foot{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:var(--imp-space-2);padding-block-start:var(--imp-space-2);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);font-size:var(--imp-fs-2xs);color:var(--imp-fg-subtle);font-variant-numeric:tabular-nums;min-inline-size:0}
.imp-wb-prov-receipt-body{display:flex;flex-direction:column;gap:var(--imp-space-1);min-inline-size:0;font-size:var(--imp-fs-xs);overflow-wrap:anywhere}
@media (max-width:520px){
.imp-wb-prov-head{align-items:flex-start}
.imp-wb-prov-row>imp-input{flex-basis:100%}
.imp-wb-prov-link{min-block-size:var(--imp-touch-min)}
}}`;

const styledDocs = new WeakSet<Document>();

function ensureStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sh = new Ctor();
    sh.replaceSync(STYLES);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh];
    styledDocs.add(doc);
  } catch {
    // Non-browser DOM shims may reject constructable stylesheets.
  }
}

/** Returns a normalized `https://` URL without whitespace or credentials, else null. */
export function safeHttpsUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const s = raw.trim();
  if (!s.startsWith('https://') || /\s/.test(s)) return null;
  try {
    const u = new URL(s);
    return u.protocol === 'https:' && !u.username && !u.password ? u.toString() : null;
  } catch {
    return null;
  }
}

/** Returns true when a setup report belongs in the provider onboarding section. */
export function isProviderReport(r: ProviderSetupReport): boolean {
  return r.has_setup && (r.is_harness_provider === true || r.onboarding !== undefined);
}

/** Formats a human-readable provider card title from metadata or plugin ID. */
export function formatProviderTitle(plugin: string, meta?: ProviderMeta | null): string {
  const t = meta?.title?.trim();
  if (t) return t.replace(/^Enable\s+/i, '') || t;
  return plugin
    .split(/[_-]+/)
    .filter(Boolean)
    .map((w) => (w.length <= 3 ? w.toUpperCase() : w[0]!.toUpperCase() + w.slice(1)))
    .join(' ');
}

/** Formats detected authentication sources into concise plain-English text. */
export function formatAuthSources(sources: readonly ProviderAuthSource[] | undefined): string {
  if (!sources || sources.length === 0) return 'existing credentials';
  const out: string[] = [];
  for (const s of sources) {
    const lbl = SOURCE_LABELS[s];
    if (lbl && !out.includes(lbl)) out.push(lbl);
  }
  return out.length > 0 ? out.join(' + ') : 'existing credentials';
}

/** Maps a setup report to a quiet-when-off readiness badge. */
export function computeProviderStatus(r: ProviderSetupReport): ProviderStatusBadge {
  if (!r.enabled) return { code: 'off', label: 'Off', tone: 'neutral' };
  if (r.state === 'error') return { code: 'error', label: 'Error', tone: 'danger' };
  if (r.state === 'ready') {
    const auto = r.onboarding?.auto_detected;
    const srcs = auto?.sources ?? [];
    const hasStored = srcs.includes('vault') || srcs.includes('keychain');
    if (auto?.already_authenticated && !hasStored && (srcs.includes('cli_auth') || srcs.includes('environment'))) {
      return { code: 'auto_detected', label: 'Auto-detected', tone: 'ok' };
    }
    return { code: 'ready', label: 'Ready', tone: 'ok' };
  }
  if (r.state === 'needs_binary' || r.state === 'outdated') {
    return { code: 'needs_cli', label: r.state === 'outdated' ? 'Update CLI' : 'Needs CLI', tone: 'warn' };
  }
  return { code: 'needs_key', label: 'Needs key', tone: 'warn' };
}

/** Computes advisory format feedback without echoing secret bytes or length. */
export function checkKeyFormatHint(
  secret: Pick<ProviderSecretStatus, 'key' | 'key_prefix' | 'format_hint'>,
  rawValue: string,
): KeyFormatFeedback | null {
  const hint = secret.format_hint?.trim() || '';
  if (!rawValue.trim()) {
    return hint ? { tone: 'neutral', text: hint } : null;
  }
  if (/\s/.test(rawValue)) {
    return {
      tone: 'warn',
      text: `${secret.key} contains whitespace; check for extra spaces or newlines.`,
    };
  }
  if (/^['"]|['"]$/.test(rawValue)) {
    return {
      tone: 'warn',
      text: `${secret.key} looks wrapped in quotes; remove quotes if copied from a config file.`,
    };
  }
  const prefix = secret.key_prefix?.trim();
  if (prefix) {
    if (!rawValue.startsWith(prefix)) {
      return {
        tone: 'warn',
        text: hint
          ? `${secret.key} usually starts with '${prefix}' (${hint}).`
          : `${secret.key} usually starts with '${prefix}'.`,
      };
    }
    return { tone: 'ok', text: `Matches expected '${prefix}' prefix.` };
  }
  return hint ? { tone: 'neutral', text: hint } : null;
}

/** Returns true when a Settings section filter targets a specific plugin ID. */
export function matchesPluginSection(sectionKey: string, plugin: string): boolean {
  const id = plugin.toLowerCase();
  return sectionKey === id || sectionKey === `plugins.${id}` || sectionKey === `plugin:${id}`;
}

/** Filters provider reports by Settings section, modified-only flag, and query. */
export function filterProviders(
  providers: readonly ProviderSetupReport[],
  query: string,
  modifiedOnly: boolean,
  sectionFilter = '',
  getMeta?: (plugin: string) => ProviderMeta | null,
): readonly ProviderSetupReport[] {
  if (modifiedOnly) return [];
  const sec = sectionFilter.trim().toLowerCase();
  const bySec = BROAD_SECTIONS.has(sec)
    ? providers
    : providers.filter((p) => matchesPluginSection(sec, p.plugin));
  const q = query.trim().toLowerCase();
  if (!q || SEARCH_TERMS.includes(q)) return bySec;
  return bySec.filter((p) => {
    const meta = getMeta?.(p.plugin);
    const hay = [
      p.plugin,
      formatProviderTitle(p.plugin, meta),
      meta?.description ?? '',
      p.summary,
      ...(p.secrets ?? []).flatMap((s) => [s.key, s.label ?? '']),
      ...(p.onboarding?.steps ?? []).map((st) => st.title),
    ];
    return hay.some((v) => v.toLowerCase().includes(q));
  });
}

/** Creates `no-store` HTTP callers for provider setup backed by `ImpClient`. */
export function createHttpProviderSetupApi(client: ImpClient): ProviderSetupApi {
  const enc = encodeURIComponent;
  const send = <T>(path: string, method: string, body?: unknown, signal?: AbortSignal): Promise<T> =>
    client.json<T>(path, {
      method,
      cache: 'no-store',
      ...(body !== undefined
        ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }
        : {}),
      ...(signal ? { signal } : {}),
    });
  return {
    listSetup: (sig) => send<ProviderSetupOverview>('/api/plugins/setup', 'GET', undefined, sig),
    putSecret: (p, req, sig) =>
      send<ProviderSecretMutationResponse>(`/api/plugins/${enc(p)}/secrets`, 'PUT', req, sig),
    verifySetup: (p, key, sig) =>
      send<ProviderVerifyResponse>(
        `/api/plugins/${enc(p)}/setup/verify`,
        'POST',
        key ? { secret_key: key } : {},
        sig,
      ),
    async togglePlugin(p, enabled, sig) {
      await send<unknown>(`/api/plugins/${enc(p)}/toggle`, 'POST', { enabled }, sig);
    },
  };
}

function stripLiteral(msg: string, secret?: string): string {
  if (!secret) return msg;
  const trimmed = secret.trim();
  let out = msg.split(secret).join('[REDACTED]');
  if (trimmed && trimmed !== secret) out = out.split(trimmed).join('[REDACTED]');
  return out;
}

function errMsg(err: unknown, secret?: string): string {
  const raw = err instanceof Error && err.message.trim() ? err.message : 'Request failed.';
  return stripLiteral(raw, secret);
}

function mk<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  if (text !== undefined) el.textContent = text;
  return el;
}

function mkBadge(doc: Document, text: string, tone: BadgeTone, part?: string): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.tone = tone;
  b.variant = 'soft';
  if (part) b.dataset['part'] = part;
  b.textContent = text;
  return b;
}

function mkBtn(
  doc: Document,
  text: string,
  variant: ButtonVariant,
  action: string,
  onClick: () => void,
  disabled = false,
): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  b.size = 'sm';
  b.variant = variant;
  b.disabled = disabled;
  b.dataset['action'] = action;
  b.textContent = text;
  b.addEventListener('click', onClick);
  return b;
}

function mkExtLink(
  doc: Document,
  rawUrl: string | undefined,
  label: string,
  cls = 'imp-wb-prov-link',
  part?: string,
): HTMLAnchorElement | null {
  const href = safeHttpsUrl(rawUrl);
  if (!href) return null;
  const a = mk(doc, 'a', cls, label);
  a.href = href;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  if (part) a.dataset['part'] = part;
  return a;
}

function mkCmdRow(doc: Document, cmd: string, label: string): HTMLElement {
  const row = mk(doc, 'div', 'imp-wb-prov-cmd');
  row.append(
    mk(doc, 'code', undefined, cmd),
    mkBtn(doc, 'Copy', 'ghost', 'copy-command', () => {
      void copyText(cmd).then((ok) => {
        if (ok) toast({ title: `Copied ${label}`, tone: 'info', durationMs: 2200, document: doc });
      });
    }),
  );
  return row;
}

function focusControl(el: HTMLElement | null | undefined): void {
  if (!el) return;
  if (el.tagName === 'IMP-INPUT') {
    const inner = (el as ImpInput).inputElement;
    if (inner) {
      inner.focus();
      return;
    }
  }
  const inner = el.querySelector<HTMLElement>('input, button, a[href], [tabindex="0"]');
  (inner ?? el).focus();
}

function quietSubtitle(r: ProviderSetupReport, meta?: ProviderMeta | null): string {
  const hasCred =
    Boolean(r.onboarding?.auto_detected.already_authenticated) ||
    (r.secrets ?? []).some((s) => s.present);
  if (!r.enabled) {
    if (hasCred) {
      const hasStored = (r.secrets ?? []).some(
        (s) => s.present && (s.backend === 'vault' || s.backend === 'keychain'),
      );
      return hasStored
        ? 'Off \u00b7 saved key kept in vault. Enable to resume.'
        : 'Off \u00b7 existing credentials detected. Enable to use.';
    }
    return 'Off by default \u00b7 enable for guided setup.';
  }
  if (r.state === 'ready' && r.onboarding?.auto_detected.already_authenticated) {
    return `Authenticated via ${formatAuthSources(r.onboarding.auto_detected.sources)}.`;
  }
  return r.summary || meta?.description || '';
}

function isStepSkipped(st: ProviderStepView, alreadyAuth: boolean): boolean {
  if (st.kind === 'detect' || st.kind === 'auth') {
    return alreadyAuth || st.status === 'complete' || st.status === 'skipped';
  }
  if (st.kind === 'install') {
    return st.status === 'complete' || st.status === 'skipped';
  }
  return false;
}

function effectiveSteps(r: ProviderSetupReport): readonly ProviderStepView[] {
  const declared = r.onboarding?.steps;
  if (declared && declared.length > 0) return declared;
  const out: ProviderStepView[] = [];
  if ((r.binaries ?? []).some((b) => b.state !== 'ready')) {
    out.push({ id: 'install', kind: 'install', title: 'Install CLI', body: r.next_action ?? '', status: 'action_required' });
  }
  if (r.auth && !r.auth.authenticated && !r.auth.satisfied_by_secret) {
    out.push({ id: 'auth', kind: 'auth', title: r.auth.label ?? 'Sign in', body: r.auth.help ?? '', status: 'action_required' });
  }
  if ((r.secrets ?? []).length > 0) {
    const done = (r.secrets ?? []).some((s) => s.present || s.satisfied_by_auth);
    out.push({ id: 'secret', kind: 'secret', title: 'Add an API key', body: '', status: done ? 'complete' : 'action_required' });
  }
  out.push({ id: 'verify', kind: 'verify', title: 'Verify connection', body: '', status: 'pending' });
  return out;
}

interface SecretNotice {
  readonly tone: CalloutTone;
  readonly text: string;
  readonly warning?: string;
}

/** Mounts the declarative provider onboarding section into `section`. */
export function mountProviderOnboarding(
  section: HTMLElement,
  opts: ProviderOnboardingOptions,
): MountedProviderOnboarding {
  const doc = section.ownerDocument;
  defineBadge();
  defineButton();
  defineCallout();
  defineInput();
  defineStateCard();
  defineSwitch();
  ensureStyles(doc);

  section.className = 'imp-wb-settings-cat imp-wb-prov';
  section.dataset['category'] = 'plugins';
  section.dataset['part'] = 'provider-onboarding';
  section.dataset['sectionId'] = PROVIDERS_SECTION_ID;
  section.hidden = true;

  const catTitle = mk(doc, 'h2', 'imp-wb-settings-cat-title', 'Providers');
  const sec = mk(doc, 'div', 'imp-wb-settings-sec');
  const head = mk(doc, 'div', 'imp-wb-settings-sec-head imp-wb-devices-head');
  const headText = mk(doc, 'div', 'imp-wb-devices-head-text');
  headText.append(
    mk(doc, 'h3', 'imp-wb-settings-sec-title', 'Harness & Model Providers'),
    mk(
      doc,
      'p',
      'imp-wb-settings-sec-desc',
      'Providers start off by default. Turn one on for guided setup; turning it off keeps saved keys.',
    ),
  );
  const actions = mk(doc, 'div', 'imp-wb-devices-actions');
  const refreshBtn = mkBtn(doc, 'Refresh', 'ghost', 'refresh-providers', () => {
    void refresh();
  });
  actions.append(refreshBtn);
  head.append(headText, actions);

  const loadingEl = mk(doc, 'p', 'imp-wb-devices-loading', 'Loading providers\u2026');
  loadingEl.setAttribute('role', 'status');
  loadingEl.hidden = true;
  const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
  stateCard.dataset['part'] = 'providers-state';
  stateCard.hidden = true;
  const retryBtn = mkBtn(doc, 'Retry', 'secondary', 'retry-providers', () => {
    void refresh();
  });
  stateCard.append(retryBtn);
  const list = mk(doc, 'div', 'imp-wb-prov-list');
  list.dataset['part'] = 'providers-list';
  sec.append(head, loadingEl, stateCard, list);
  section.replaceChildren(catTitle, sec);

  let providers: ProviderSetupReport[] = [];
  let loaded = false;
  let loading = false;
  let loadError: string | null = null;
  let reqGen = 0;
  let fetchAc: AbortController | null = null;
  const expanded = new Set<string>();
  const busyToggle = new Set<string>();
  const busyVerify = new Set<string>();
  const busySave = new Set<string>();
  const openEditors = new Set<string>();
  // Ephemeral in-memory drafts (never persisted or echoed in DOM text/attrs); wiped on verify ok/close/off/abort.
  const drafts = new Map<string, string>();
  const secretNotices = new Map<string, SecretNotice>();
  const cardErrors = new Map<string, string>();
  const receipts = new Map<string, ProviderVerifyResponse>();
  const cardEls = new Map<string, HTMLElement>();

  const sk = (plugin: string, key: string): string => `${plugin}\0${key}`;
  const esc = (s: string): string => s.replace(/["\\]/g, '\\$&');
  const clearPluginDrafts = (plugin: string): void => {
    const pfx = `${plugin}\0`;
    for (const k of [...drafts.keys()]) if (k.startsWith(pfx)) drafts.delete(k);
    for (const k of [...openEditors]) if (k.startsWith(pfx)) openEditors.delete(k);
  };
  const upsertReport = (rep: ProviderSetupReport): void => {
    const i = providers.findIndex((p) => p.plugin === rep.plugin);
    if (i >= 0) providers[i] = rep;
    else if (isProviderReport(rep)) providers.push(rep);
  };
  const sortProviders = (rows: readonly ProviderSetupReport[]): ProviderSetupReport[] =>
    rows
      .filter(isProviderReport)
      .sort((a, b) => (a.plugin < b.plugin ? -1 : a.plugin > b.plugin ? 1 : 0));

  const isEditorOpen = (r: ProviderSetupReport, s: ProviderSecretStatus, count: number): boolean => {
    const id = sk(r.plugin, s.key);
    if (openEditors.has(id)) return true;
    if (s.present || s.satisfied_by_auth) return false;
    return count === 1 || !s.optional;
  };

  const replaceCard = (plugin: string): HTMLElement | null => {
    const rep = providers.find((p) => p.plugin === plugin);
    const old = cardEls.get(plugin);
    if (!rep || !old || !old.isConnected) {
      sync();
      return cardEls.get(plugin) ?? null;
    }
    const next = buildCard(rep);
    old.replaceWith(next);
    cardEls.set(plugin, next);
    return next;
  };

  const handleToggle = async (plugin: string, next: boolean): Promise<void> => {
    if (busyToggle.has(plugin) || opts.signal.aborted) return;
    busyToggle.add(plugin);
    cardErrors.delete(plugin);
    replaceCard(plugin);
    try {
      const ok = await opts.setEnabled(plugin, next);
      if (opts.signal.aborted) return;
      if (!ok) {
        cardErrors.set(plugin, `Could not ${next ? 'enable' : 'disable'} provider.`);
        return;
      }
      const cur = providers.find((p) => p.plugin === plugin);
      if (cur) upsertReport({ ...cur, enabled: next });
      if (next) {
        expanded.add(plugin);
      } else {
        expanded.delete(plugin);
        clearPluginDrafts(plugin);
      }
      try {
        const fresh = await opts.api.listSetup(opts.signal);
        if (!opts.signal.aborted) {
          providers = sortProviders(fresh.plugins ?? []);
        }
      } catch {
        // Keep optimistic enabled state if follow-up refresh fails transiently.
      }
    } catch (err) {
      if (!opts.signal.aborted) cardErrors.set(plugin, errMsg(err));
    } finally {
      busyToggle.delete(plugin);
      if (!opts.signal.aborted) {
        const card = replaceCard(plugin);
        if (next && expanded.has(plugin) && card) {
          const target =
            card.querySelector<HTMLElement>('imp-input[data-secret="1"]') ??
            card.querySelector<HTMLElement>('[data-action="verify-provider"]') ??
            card.querySelector<HTMLElement>('[data-action="toggle-provider-guide"]');
          focusControl(target);
        } else if (card) {
          focusControl(card.querySelector<HTMLElement>('[data-action="toggle-provider"]'));
        }
      }
    }
  };

  const handleSaveSecret = async (
    plugin: string,
    s: ProviderSecretStatus,
    value: string,
    grantExisting = false,
  ): Promise<void> => {
    const id = sk(plugin, s.key);
    if (busySave.has(id) || opts.signal.aborted) return;
    if (!grantExisting && !value.trim()) {
      secretNotices.set(id, { tone: 'warning', text: `Paste a value for ${s.key} before saving.` });
      replaceCard(plugin);
      return;
    }
    if (!grantExisting) drafts.set(id, value);
    busySave.add(id);
    secretNotices.delete(id);
    replaceCard(plugin);
    try {
      const req: ProviderPutSecretRequest = grantExisting
        ? { key: s.key, grant_existing: true, confirmed: true }
        : { key: s.key, value };
      const res = await opts.api.putSecret(plugin, req, opts.signal);
      if (opts.signal.aborted) return;
      if (res.setup) upsertReport(res.setup);
      openEditors.delete(id);
      if (grantExisting || !s.validate) drafts.delete(id);
      receipts.delete(plugin);
      const saved = res.setup?.secrets?.find((x) => x.key === s.key);
      const where = saved?.backend ? SOURCE_LABELS[saved.backend] : 'encrypted vault';
      const warn = res.format_warning ? stripLiteral(res.format_warning, value) : undefined;
      secretNotices.set(id, {
        tone: warn ? 'warning' : 'success',
        text: grantExisting ? `Granted shared ${s.key}.` : `Saved ${s.key} to ${where}.`,
        ...(warn ? { warning: warn } : {}),
      });
    } catch (err) {
      if (!opts.signal.aborted) {
        openEditors.add(id);
        secretNotices.set(id, { tone: 'danger', text: errMsg(err, value) });
      }
    } finally {
      busySave.delete(id);
      if (!opts.signal.aborted) {
        const card = replaceCard(plugin);
        const inp = card?.querySelector<HTMLElement>(`imp-input[data-secret-key="${esc(s.key)}"]`);
        focusControl(inp ?? card?.querySelector<HTMLElement>('[data-action="verify-provider"]'));
      }
    }
  };

  const handleVerify = async (plugin: string, secretKey?: string): Promise<void> => {
    if (busyVerify.has(plugin) || opts.signal.aborted) return;
    const rep = providers.find((p) => p.plugin === plugin);
    if (!rep) return;
    // Snapshot any currently open input value before re-rendering so verify never clears user input.
    const curCard = cardEls.get(plugin);
    if (curCard) {
      for (const inp of curCard.querySelectorAll<ImpInput>('imp-input[data-secret-key]')) {
        const k = inp.dataset['secretKey'];
        if (k && inp.value) drafts.set(sk(plugin, k), inp.value);
      }
    }
    busyVerify.add(plugin);
    replaceCard(plugin);
    const activeSecret = secretKey ? drafts.get(sk(plugin, secretKey)) : undefined;
    try {
      const res = await opts.api.verifySetup(plugin, secretKey, opts.signal);
      if (opts.signal.aborted) return;
      const targetKey = res.secret_key ?? secretKey ?? rep.secrets?.[0]?.key;
      const lit = targetKey ? drafts.get(sk(plugin, targetKey)) : activeSecret;
      const clean: ProviderVerifyResponse = {
        ...res,
        message: stripLiteral(res.message, lit),
        ...(res.recovery ? { recovery: stripLiteral(res.recovery, lit) } : {}),
      };
      receipts.set(plugin, clean);
      if (res.setup) upsertReport(res.setup);
      if (res.ok) {
        if (targetKey) {
          drafts.delete(sk(plugin, targetKey));
          openEditors.delete(sk(plugin, targetKey));
        } else {
          clearPluginDrafts(plugin);
        }
      } else if (
        targetKey &&
        (res.status === 'key_rejected' ||
          res.status === 'invalid_secret_format' ||
          res.status === 'missing_secret' ||
          res.http_status === 400)
      ) {
        openEditors.add(sk(plugin, targetKey));
      }
    } catch (err) {
      if (!opts.signal.aborted) {
        const help =
          (secretKey ? rep.secrets?.find((s) => s.key === secretKey)?.help_url : undefined) ??
          rep.onboarding?.docs_url;
        receipts.set(plugin, {
          ok: false,
          plugin,
          status: 'network_error',
          ...(secretKey ? { secret_key: secretKey } : {}),
          latency_ms: 0,
          message: opts.isOffline()
            ? 'You appear to be offline. Reconnect and try verifying again.'
            : errMsg(err, activeSecret),
          recovery: 'Your saved key and input were kept. Check your connection and retry.',
          ...(help ? { help_url: help } : {}),
        });
      }
    } finally {
      busyVerify.delete(plugin);
      if (!opts.signal.aborted) {
        const card = replaceCard(plugin);
        const rec = receipts.get(plugin);
        const inp =
          rec && !rec.ok && rec.secret_key
            ? card?.querySelector<HTMLElement>(`imp-input[data-secret-key="${esc(rec.secret_key)}"]`)
            : null;
        focusControl(inp ?? card?.querySelector<HTMLElement>('[data-action="verify-provider"]'));
      }
    }
  };

  const buildSecretBox = (
    r: ProviderSetupReport,
    s: ProviderSecretStatus,
    step: ProviderStepView,
    count: number,
  ): HTMLElement => {
    const id = sk(r.plugin, s.key);
    const configured = s.present || Boolean(s.satisfied_by_auth);
    const open = isEditorOpen(r, s, count);
    const saving = busySave.has(id);
    const offline = opts.isOffline();
    const box = mk(doc, 'div', 'imp-wb-prov-secret');
    box.dataset['secretKey'] = s.key;
    box.dataset['part'] = 'provider-secret';

    const sh = mk(doc, 'div', 'imp-wb-prov-secret-head');
    const left = mk(doc, 'div', 'imp-wb-prov-title-row');
    if (s.label && s.label !== s.key) {
      left.append(mk(doc, 'span', 'imp-wb-prov-step-title', s.label));
      left.append(mk(doc, 'span', 'imp-wb-prov-key imp-wb-prov-key-muted', s.key));
    } else {
      left.append(mk(doc, 'span', 'imp-wb-prov-key', s.key));
    }
    if (s.present) {
      const src = s.backend ? SOURCE_LABELS[s.backend] : 'saved';
      left.append(mkBadge(doc, `Saved \u00b7 ${src}`, 'ok', 'secret-status'));
      if (s.fingerprint) left.append(mk(doc, 'span', 'imp-wb-prov-sub', s.fingerprint));
    } else if (s.satisfied_by_auth) {
      left.append(mkBadge(doc, 'Covered by CLI sign-in', 'info', 'secret-status'));
    } else if (s.optional) {
      left.append(mkBadge(doc, 'Optional', 'neutral', 'secret-status'));
    }
    sh.append(left);

    const right = mk(doc, 'div', 'imp-wb-prov-row');
    if (configured && !open) {
      const lbl = s.present ? 'Update key' : 'Update / override API key';
      const upd = mkBtn(doc, lbl, 'outline', 'update-key', () => {
        drafts.delete(id);
        openEditors.add(id);
        const card = replaceCard(r.plugin);
        focusControl(card?.querySelector<HTMLElement>(`imp-input[data-secret-key="${esc(s.key)}"]`));
      }, offline);
      upd.dataset['secretKey'] = s.key;
      right.append(upd);
    } else if (!configured && !open) {
      const add = mkBtn(doc, 'Add key', 'outline', 'add-key', () => {
        openEditors.add(id);
        const card = replaceCard(r.plugin);
        focusControl(card?.querySelector<HTMLElement>(`imp-input[data-secret-key="${esc(s.key)}"]`));
      }, offline);
      add.dataset['secretKey'] = s.key;
      right.append(add);
    }
    if (right.childElementCount > 0) sh.append(right);
    box.append(sh);

    const notice = secretNotices.get(id);
    if (notice) {
      const co = doc.createElement('imp-callout') as ImpCallout;
      co.tone = notice.tone;
      co.dataset['part'] = 'secret-notice';
      const wrap = mk(doc, 'div', 'imp-wb-prov-receipt-body');
      wrap.append(mk(doc, 'span', undefined, notice.text));
      if (notice.warning) {
        const w = mk(doc, 'span', undefined, notice.warning);
        w.dataset['part'] = 'format-warning';
        wrap.append(w);
      }
      co.append(wrap);
      box.append(co);
    }

    if (!open) return box;

    const isUpdate = configured;
    const instr = isUpdate
      ? s.update_instructions || r.onboarding?.update_instructions || s.find_instructions
      : s.find_instructions || step.body || s.description;
    if (instr) {
      const p = mk(doc, 'p', 'imp-wb-prov-copy', instr);
      p.dataset['part'] = isUpdate ? 'update-instructions' : 'find-instructions';
      box.append(p);
    }

    const linkRow = mk(doc, 'div', 'imp-wb-prov-row');
    const consoleUrl = s.help_url ?? step.url ?? r.onboarding?.docs_url;
    const consoleLabel =
      (step.secret_key === s.key ? step.url_label : undefined) ||
      (isUpdate ? 'Manage API keys' : 'Open API key console');
    const link = mkExtLink(doc, consoleUrl, consoleLabel, 'imp-wb-prov-link', 'console-link');
    if (link) linkRow.append(link);
    if (s.grant_required && !s.present) {
      const from = s.shareable_from ? ` from ${s.shareable_from}` : '';
      linkRow.append(
        mkBtn(doc, `Grant shared key${from}`, 'secondary', 'grant-secret', () => {
          void handleSaveSecret(r.plugin, s, '', true);
        }, saving || offline),
      );
    }
    if (linkRow.childElementCount > 0) box.append(linkRow);

    const hintEl = mk(doc, 'p', 'imp-wb-prov-hint');
    hintEl.dataset['part'] = 'format-hint';
    hintEl.setAttribute('aria-live', 'polite');
    const applyHint = (val: string): void => {
      const fb = checkKeyFormatHint(s, val);
      hintEl.hidden = !fb;
      hintEl.textContent = fb?.text ?? '';
      if (fb) hintEl.dataset['tone'] = fb.tone;
      else delete hintEl.dataset['tone'];
    };

    const inp = doc.createElement('imp-input') as ImpInput;
    inp.type = 'password';
    inp.size = 'sm';
    inp.disabled = saving || offline;
    inp.placeholder = s.placeholder || (isUpdate ? 'Paste replacement API key\u2026' : 'Paste API key\u2026');
    inp.dataset['impSecret'] = '1';
    inp.dataset['secret'] = '1';
    inp.dataset['secretKey'] = s.key;
    inp.setAttribute('autocomplete', 'off');
    inp.setAttribute('aria-label', s.label || s.key);
    const initialDraft = drafts.get(id) ?? '';
    if (initialDraft) inp.value = initialDraft;
    applyHint(initialDraft);
    inp.addEventListener('imp-input', () => {
      if (inp.value) drafts.set(id, inp.value);
      else drafts.delete(id);
      applyHint(inp.value);
    });
    inp.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter' && !saving && !offline) {
        ev.preventDefault();
        void handleSaveSecret(r.plugin, s, inp.value);
      }
    });

    const closeEditor = (): void => {
      drafts.delete(id);
      openEditors.delete(id);
      const card = replaceCard(r.plugin);
      const sel = `[data-action="${configured ? 'update-key' : 'add-key'}"][data-secret-key="${esc(s.key)}"]`;
      focusControl(card?.querySelector<HTMLElement>(sel));
    };

    const canClose = configured || (count > 1 && Boolean(s.optional));
    if (canClose) {
      box.addEventListener('keydown', (ev) => {
        if (ev.key === 'Escape') {
          ev.preventDefault();
          ev.stopPropagation();
          closeEditor();
        }
      });
    }

    const row = mk(doc, 'div', 'imp-wb-prov-row');
    const saveBtn = mkBtn(
      doc,
      saving ? 'Saving\u2026' : isUpdate ? 'Save new key' : 'Save key',
      'primary',
      'save-secret',
      () => {
        void handleSaveSecret(r.plugin, s, inp.value);
      },
      saving || offline,
    );
    saveBtn.dataset['secretKey'] = s.key;
    row.append(inp, saveBtn);
    if (canClose) {
      row.append(mkBtn(doc, 'Cancel', 'ghost', 'cancel-secret', closeEditor, saving));
    }
    box.append(row, hintEl);
    return box;
  };

  const buildCard = (r: ProviderSetupReport): HTMLElement => {
    const meta = opts.getMeta?.(r.plugin) ?? null;
    const title = formatProviderTitle(r.plugin, meta);
    const st = computeProviderStatus(r);
    const isOpen = expanded.has(r.plugin);
    const toggling = busyToggle.has(r.plugin);
    const verifying = busyVerify.has(r.plugin);
    const offline = opts.isOffline();
    const guideId = `imp-wb-prov-guide-${r.plugin.replace(/[^a-zA-Z0-9_-]/g, '-')}`;

    const card = mk(doc, 'article', 'imp-wb-prov-card');
    card.dataset['provider'] = r.plugin;
    card.dataset['enabled'] = String(r.enabled);
    card.dataset['status'] = st.code;

    const hd = mk(doc, 'div', 'imp-wb-prov-head');
    const info = mk(doc, 'div', 'imp-wb-prov-info');
    const tr = mk(doc, 'div', 'imp-wb-prov-title-row');
    tr.append(mk(doc, 'h4', 'imp-wb-prov-title', title), mkBadge(doc, st.label, st.tone, 'provider-status'));
    const fr = r.onboarding?.freshness;
    if (fr && (fr.stale || fr.status === 'stale')) {
      const fb = mkBadge(
        doc,
        fr.last_verified ? `Guide stale \u00b7 ${fr.last_verified}` : 'Guide stale',
        'warn',
        'freshness-badge',
      );
      fb.title = `Last verified ${fr.last_verified ?? 'unknown'} (over ${fr.max_age_days} days ago). Check official docs.`;
      tr.append(fb);
    } else if (fr && (fr.status === 'missing' || fr.status === 'invalid')) {
      tr.append(mkBadge(doc, 'Unverified guide', 'neutral', 'freshness-badge'));
    }
    info.append(tr, mk(doc, 'p', 'imp-wb-prov-sub', quietSubtitle(r, meta)));

    const ctrls = mk(doc, 'div', 'imp-wb-prov-ctrls');
    if (r.enabled || isOpen) {
      const gBtn = mkBtn(
        doc,
        isOpen ? 'Hide' : r.state === 'ready' ? 'Manage' : 'Setup',
        'ghost',
        'toggle-provider-guide',
        () => {
          if (expanded.has(r.plugin)) {
            expanded.delete(r.plugin);
            clearPluginDrafts(r.plugin);
          } else {
            expanded.add(r.plugin);
          }
          const next = replaceCard(r.plugin);
          focusControl(next?.querySelector<HTMLElement>('[data-action="toggle-provider-guide"]'));
        },
      );
      gBtn.setAttribute('aria-expanded', String(isOpen));
      gBtn.setAttribute('aria-controls', guideId);
      ctrls.append(gBtn);
    }

    const sw = doc.createElement('imp-switch') as ImpSwitch;
    sw.checked = r.enabled;
    sw.disabled = toggling || offline;
    sw.dataset['action'] = 'toggle-provider';
    sw.dataset['provider'] = r.plugin;
    sw.setAttribute('aria-label', `Enable ${title}`);
    sw.addEventListener('imp-change', () => {
      void handleToggle(r.plugin, sw.checked);
    });
    ctrls.append(sw);
    hd.append(info, ctrls);
    card.append(hd);

    const cErr = cardErrors.get(r.plugin);
    if (cErr && !isOpen) {
      const co = doc.createElement('imp-callout') as ImpCallout;
      co.tone = 'danger';
      co.dataset['part'] = 'provider-error';
      co.append(mk(doc, 'span', undefined, cErr));
      card.append(co);
    }

    if (!isOpen) return card;

    const guide = mk(doc, 'div', 'imp-wb-prov-guide');
    guide.id = guideId;
    guide.dataset['part'] = 'provider-guide';
    guide.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') {
        ev.preventDefault();
        ev.stopPropagation();
        expanded.delete(r.plugin);
        clearPluginDrafts(r.plugin);
        const next = replaceCard(r.plugin);
        focusControl(
          next?.querySelector<HTMLElement>('[data-action="toggle-provider-guide"]') ??
            next?.querySelector<HTMLElement>('[data-action="toggle-provider"]'),
        );
      }
    });

    if (cErr) {
      const co = doc.createElement('imp-callout') as ImpCallout;
      co.tone = 'danger';
      co.dataset['part'] = 'provider-error';
      co.append(mk(doc, 'span', undefined, cErr));
      guide.append(co);
    }

    const auto = r.onboarding?.auto_detected;
    const alreadyAuth = Boolean(auto?.already_authenticated);
    const allSteps = effectiveSteps(r);
    const skipped = allSteps.filter((s) => isStepSkipped(s, alreadyAuth));
    const visibleSteps = allSteps.filter((s) => !isStepSkipped(s, alreadyAuth));

    if (alreadyAuth) {
      const co = doc.createElement('imp-callout') as ImpCallout;
      co.tone = 'success';
      co.dataset['part'] = 'auto-detected-banner';
      const src = formatAuthSources(auto?.sources);
      co.title =
        r.state === 'ready'
          ? `Already authenticated via ${src} \u2014 Ready to use`
          : `Already authenticated via ${src}`;
      const note =
        skipped.length > 0
          ? `Skipped ${skipped.length} completed ${skipped.length === 1 ? 'step' : 'steps'}.`
          : '';
      const extra = auto?.can_override_key ? ' You can update or override the API key below anytime.' : '';
      if (note || extra) co.append(mk(doc, 'span', 'imp-wb-prov-copy', `${note}${extra}`.trim()));
      guide.append(co);
    } else if (skipped.length > 0) {
      const skp = mk(
        doc,
        'p',
        'imp-wb-prov-copy',
        `Skipped ${skipped.length} completed ${skipped.length === 1 ? 'step' : 'steps'}.`,
      );
      skp.dataset['part'] = 'skipped-summary';
      guide.append(skp);
    }

    const ol = mk(doc, 'ol', 'imp-wb-prov-steps');
    const rec = receipts.get(r.plugin);
    let stepNum = 0;
    let renderedVerify = false;

    const appendVerifyBody = (body: HTMLElement, step?: ProviderStepView): void => {
      renderedVerify = true;
      if (step?.body) body.append(mk(doc, 'p', 'imp-wb-prov-copy', step.body));
      const vRow = mk(doc, 'div', 'imp-wb-prov-row');
      const vBtn = mkBtn(
        doc,
        verifying ? 'Verifying\u2026' : 'Verify connection',
        r.state === 'ready' || alreadyAuth ? 'primary' : 'secondary',
        'verify-provider',
        () => {
          void handleVerify(r.plugin);
        },
        verifying || offline,
      );
      if (verifying) vBtn.setAttribute('aria-busy', 'true');
      vRow.append(vBtn);
      body.append(vRow);

      if (rec) {
        const [tone, heading] = VERIFY_TITLES[rec.status] ?? ['danger', 'Verification failed'];
        const co = doc.createElement('imp-callout') as ImpCallout;
        co.tone = tone;
        co.title = heading;
        co.dataset['part'] = 'verify-receipt';
        co.dataset['status'] = rec.status;
        co.setAttribute('role', 'status');
        const rb = mk(doc, 'div', 'imp-wb-prov-receipt-body');
        const latency = rec.latency_ms > 0 ? ` (${rec.latency_ms} ms)` : '';
        rb.append(mk(doc, 'span', undefined, `${rec.message}${latency}`));
        if (rec.recovery) rb.append(mk(doc, 'span', undefined, rec.recovery));
        if (!rec.ok) {
          const hUrl = rec.help_url ?? r.onboarding?.docs_url;
          const hl = mkExtLink(doc, hUrl, 'Open provider console', 'imp-wb-prov-text-link', 'verify-help-link');
          if (hl) rb.append(hl);
        }
        co.append(rb);
        body.append(co);
      }
    };

    for (const step of visibleSteps) {
      stepNum += 1;
      const done =
        step.kind === 'verify'
          ? Boolean(rec?.ok)
          : step.status === 'complete' || step.status === 'skipped';
      const li = mk(doc, 'li', 'imp-wb-prov-step');
      li.dataset['stepId'] = step.id;
      li.dataset['stepKind'] = step.kind;
      li.dataset['done'] = String(done);
      li.append(mk(doc, 'span', 'imp-wb-prov-num', done ? '\u2713' : String(stepNum)));
      const sb = mk(doc, 'div', 'imp-wb-prov-step-body');
      sb.append(mk(doc, 'h5', 'imp-wb-prov-step-title', step.title));

      if (step.kind === 'secret') {
        const all = r.secrets ?? [];
        const targets = step.secret_key ? all.filter((s) => s.key === step.secret_key) : all;
        if (targets.length === 0 && step.body) sb.append(mk(doc, 'p', 'imp-wb-prov-copy', step.body));
        for (const s of targets) sb.append(buildSecretBox(r, s, step, targets.length));
      } else if (step.kind === 'verify') {
        appendVerifyBody(sb, step);
      } else {
        if (step.body) sb.append(mk(doc, 'p', 'imp-wb-prov-copy', step.body));
        if (step.detail) sb.append(mk(doc, 'p', 'imp-wb-prov-copy', step.detail));
        if (step.kind === 'install') {
          for (const b of (r.binaries ?? []).filter((x) => x.state !== 'ready')) {
            const recipe =
              b.install_recipes?.find((rc) => rc.prerequisite_present) ?? b.install_recipes?.[0];
            if (recipe?.command) sb.append(mkCmdRow(doc, recipe.command, `${b.name} install command`));
          }
        } else if (step.kind === 'auth' && r.auth) {
          if (r.auth.login_cmd && r.auth.login_cmd.length > 0) {
            sb.append(mkCmdRow(doc, r.auth.login_cmd.join(' '), 'sign-in command'));
          }
          if (r.auth.help && r.auth.help !== step.body) {
            sb.append(mk(doc, 'p', 'imp-wb-prov-copy', r.auth.help));
          }
        }
        const lnk = mkExtLink(doc, step.url ?? r.onboarding?.docs_url, step.url_label || 'Open documentation');
        if (lnk) sb.append(lnk);
      }
      li.append(sb);
      ol.append(li);
    }

    if (!renderedVerify) {
      stepNum += 1;
      const li = mk(doc, 'li', 'imp-wb-prov-step');
      li.dataset['stepKind'] = 'verify';
      li.dataset['done'] = String(Boolean(rec?.ok));
      li.append(mk(doc, 'span', 'imp-wb-prov-num', rec?.ok ? '\u2713' : String(stepNum)));
      const sb = mk(doc, 'div', 'imp-wb-prov-step-body');
      sb.append(mk(doc, 'h5', 'imp-wb-prov-step-title', 'Verify connection'));
      appendVerifyBody(sb);
      li.append(sb);
      ol.append(li);
    }
    guide.append(ol);

    const foot = mk(doc, 'div', 'imp-wb-prov-foot');
    if (fr?.last_verified) {
      foot.append(mk(doc, 'span', undefined, `Instructions verified ${fr.last_verified}`));
    }
    const docsLink = mkExtLink(doc, r.onboarding?.docs_url, 'Official docs', 'imp-wb-prov-text-link', 'docs-link');
    if (docsLink) foot.append(docsLink);
    if (foot.childElementCount > 0) guide.append(foot);

    card.append(guide);
    return card;
  };

  let lastRenderedIds = '';
  let lastOffline = opts.isOffline();
  let lastAutoSec = '';

  const sync = (force = false): void => {
    const prevVisible = !section.hidden;
    const { query, modifiedOnly, section: secFilter } = opts.getFilter();
    const secKey = secFilter.trim().toLowerCase();
    const explicit = !modifiedOnly && EXPLICIT_SECTIONS.has(secKey);
    const matched = filterProviders(providers, query, modifiedOnly, secFilter, opts.getMeta);
    const visible = matched.length > 0 || (explicit && (!loaded || loading || loadError !== null || providers.length === 0));
    section.hidden = !visible;
    refreshBtn.disabled = loading || opts.isOffline();

    if (visible) {
      if (BROAD_SECTIONS.has(secKey)) {
        lastAutoSec = '';
      } else if (matched.length === 1 && secKey !== lastAutoSec) {
        lastAutoSec = secKey;
        if (matched[0]!.enabled && !expanded.has(matched[0]!.plugin)) {
          expanded.add(matched[0]!.plugin);
          force = true;
        }
      }
      if (loading && !loaded) {
        loadingEl.hidden = false;
        stateCard.hidden = true;
        list.hidden = true;
      } else if (loadError && providers.length === 0) {
        loadingEl.hidden = true;
        stateCard.hidden = false;
        stateCard.kind = opts.isOffline() ? 'offline' : 'error';
        stateCard.title = opts.isOffline() ? 'Offline' : 'Could not load providers';
        stateCard.description = loadError;
        retryBtn.hidden = false;
        list.hidden = true;
      } else if (matched.length === 0) {
        loadingEl.hidden = true;
        stateCard.hidden = false;
        stateCard.kind = 'empty';
        stateCard.title = 'No provider plugins found';
        stateCard.description = 'Install a harness or model provider plugin declaring setup metadata.';
        retryBtn.hidden = true;
        list.hidden = true;
      } else {
        loadingEl.hidden = true;
        stateCard.hidden = true;
        list.hidden = false;
        const ids = matched.map((p) => p.plugin).join('\0');
        const off = opts.isOffline();
        if (force || ids !== lastRenderedIds || off !== lastOffline) {
          lastRenderedIds = ids;
          lastOffline = off;
          cardEls.clear();
          const nodes = matched.map((p) => {
            const c = buildCard(p);
            cardEls.set(p.plugin, c);
            return c;
          });
          list.replaceChildren(...nodes);
        }
      }
    }

    if (prevVisible !== visible) opts.onVisibilityChange?.(visible);
  };

  const refresh = async (): Promise<void> => {
    if (opts.signal.aborted) return;
    if (opts.isOffline()) {
      if (!loaded) loadError = 'Reconnect to load provider setup status.';
      sync();
      return;
    }
    fetchAc?.abort();
    const ac = new AbortController();
    fetchAc = ac;
    const onAbort = (): void => ac.abort();
    opts.signal.addEventListener('abort', onAbort, { once: true });
    const gen = ++reqGen;
    loading = true;
    sync();
    try {
      const res = await opts.api.listSetup(ac.signal);
      if (opts.signal.aborted || gen !== reqGen) return;
      providers = sortProviders(res.plugins ?? []);
      loaded = true;
      loadError = null;
    } catch (err) {
      if (opts.signal.aborted || gen !== reqGen) return;
      loadError = errMsg(err);
      loaded = true;
    } finally {
      opts.signal.removeEventListener('abort', onAbort);
      if (gen === reqGen && !opts.signal.aborted) {
        loading = false;
        sync(true);
      }
    }
  };

  opts.signal.addEventListener(
    'abort',
    () => {
      fetchAc?.abort();
      fetchAc = null;
      drafts.clear();
      openEditors.clear();
      cardEls.clear();
    },
    { once: true },
  );

  sync();
  void refresh();

  return {
    sync: () => sync(false),
    refresh,
    isVisible: () => !section.hidden,
  };
}
