// Lazy, 100% declarative dual-track harness-provider onboarding (CLI sign-in + API key) for Settings.
// Every label, step, URL, prefix, hint, command, and instruction comes from GET /api/plugins/setup.
import {type BadgeTone, defineBadge, type ImpBadge} from '@imp/components/badge';
import {type ButtonVariant, defineButton, type ImpButton} from '@imp/components/button';
import {type CalloutTone, defineCallout, type ImpCallout} from '@imp/components/callout';
import {confirmGate, defineConfirmGate} from '@imp/components/confirm_gate';
import {defineInput, type ImpInput} from '@imp/components/input';
import {defineStateCard, type ImpStateCard} from '@imp/components/state_card';
import {defineSwitch, type ImpSwitch} from '@imp/components/switch';
import {createWorkingToasts, toast} from '@imp/components/toast';
import {copyText} from '@imp/core/format';
import type {ImpClient} from '@imp/core/host/client';
import {LOADING_DELAY_MS} from '@imp/core/motion';

/** Canonical Settings section ID for harness and model provider onboarding. */
export const PROVIDERS_SECTION_ID = 'providers' as const;
/** Offline error code surfaced when OneWay mutations are attempted offline. */
export const PROVIDER_OFFLINE_CODE = 'E_OFFLINE_ONE_WAY' as const;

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
/** Declared credential-selection preference (`[plugins.<id>].credential_mode`). */
export type ProviderCredentialMode = 'auto' | 'cli_login' | 'api_key' | 'subscription' | 'enterprise';
/** Effective runtime authentication track selected for a provider plugin. */
export type ProviderEffectiveAccess = 'cli_login' | 'api_key' | 'unconfigured';
/** Target track selector for `POST /api/plugins/{name}/setup/verify`. */
export type ProviderVerifyTarget = 'auth' | 'secret' | 'both';
/** Access track attached to a single verification check receipt. */
export type ProviderVerifyTrack = 'cli' | 'api';
/** Closed action set for `POST /api/plugins/{name}/setup/auth`. */
export type ProviderAuthAction = 'login' | 'device_login' | 'logout' | 'cancel';
/** Lifecycle state of a managed CLI authentication subprocess session. */
export type ProviderAuthSessionState =
  | 'running'
  | 'awaiting_user'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'timed_out';
/** Declarative onboarding walkthrough step category. */
export type ProviderStepKind = 'detect' | 'install' | 'auth' | 'secret' | 'verify';
/** Evaluated completion state of an onboarding walkthrough step. */
export type ProviderStepStatus = 'complete' | 'skipped' | 'action_required' | 'optional' | 'pending';
/** Freshness audit classification for a manifest `last_verified` date. */
export type ProviderFreshnessStatus = 'fresh' | 'stale' | 'future' | 'missing' | 'invalid';
/** UI-facing readiness code rendered on a provider card badge. */
export type ProviderStatusCode =
  | 'off'
  | 'needs_key'
  | 'needs_auth'
  | 'needs_cli'
  | 'cli_ready'
  | 'api_ready'
  | 'both_ready'
  | 'auto_detected'
  | 'ready'
  | 'error';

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
  readonly any_of?: string;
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
  readonly device_login_cmd?: readonly string[];
  readonly logout_cmd?: readonly string[];
  readonly satisfies_secrets?: readonly string[];
  readonly docs_url?: string;
  readonly help?: string;
  readonly diagnostic?: string;
}

/** Structured readiness projection for a plugin's CLI-login (`[setup.auth]`) track. */
export interface ProviderCliAccess {
  readonly declared: boolean;
  readonly authenticated: boolean;
  readonly label?: string;
  readonly login_cmd?: readonly string[];
  readonly device_login_cmd?: readonly string[];
  readonly logout_cmd?: readonly string[];
  readonly has_login?: boolean;
  readonly has_device_login?: boolean;
  readonly has_logout?: boolean;
  readonly device_auth_recommended?: boolean;
  readonly docs_url?: string;
  readonly help?: string;
  readonly diagnostic?: string;
}

/** Structured readiness projection for a plugin's API-key (`[[setup.secrets]]`) track. */
export interface ProviderApiAccess {
  readonly declared: boolean;
  readonly configured: boolean;
  readonly configured_keys?: readonly string[];
  readonly backends?: readonly ProviderSecretBackend[];
  readonly has_stored_key?: boolean;
  readonly has_env_key?: boolean;
  readonly ungranted_shareable_keys?: readonly string[];
  readonly shareable_from?: Readonly<Record<string, string>>;
}

/** Normalized dual-track CLI-login vs API-key projection for rendering. */
export interface ProviderDualTrackView {
  readonly cli_access: ProviderCliAccess;
  readonly api_access: ProviderApiAccess;
  readonly both_configured: boolean;
  readonly credential_mode: ProviderCredentialMode;
  readonly effective_access: ProviderEffectiveAccess;
  readonly precedence_note?: string;
}

/** Per-preset CLI summary derived declaratively from multi-preset binary/help metadata. */
export interface ProviderPresetCliRow {
  readonly name: string;
  readonly binary: string;
  readonly installed: boolean;
  readonly version?: string;
  readonly command?: string;
}

/** Sanitized device-code / OAuth browser challenge surfaced from CLI login output. */
export interface ProviderAuthChallenge {
  readonly verification_url?: string;
  readonly user_code?: string;
}

/** Plaintext-free status snapshot of a CLI login/device-login/logout session. */
export interface ProviderAuthSessionView {
  readonly session_id: string;
  readonly plugin: string;
  readonly action: ProviderAuthAction;
  readonly effective_action: ProviderAuthAction;
  readonly state: ProviderAuthSessionState;
  readonly command: string;
  readonly started_at_ms: number;
  readonly updated_at_ms: number;
  readonly finished_at_ms?: number;
  readonly expires_at_ms: number;
  readonly exit_code?: number;
  readonly challenge?: ProviderAuthChallenge;
  readonly output_lines?: readonly string[];
  readonly message?: string;
  readonly guidance?: string;
}

/** Request body for `POST /api/plugins/{name}/setup/auth`. */
export interface ProviderAuthRequest {
  readonly action: ProviderAuthAction;
  readonly confirmed: boolean;
  readonly session_id?: string;
  readonly headless?: boolean;
}

/** Response payload for `POST|GET|DELETE /api/plugins/{name}/setup/auth`. */
export interface ProviderAuthResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly session?: ProviderAuthSessionView;
  readonly message?: string;
  readonly guidance?: string;
  readonly setup?: ProviderSetupReport;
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

/** Auto-detected binary and credential readiness summary. */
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
  readonly require_any_binary?: boolean;
  readonly binaries?: readonly ProviderBinaryStatus[];
  readonly auth?: ProviderAuthStatus;
  readonly secrets?: readonly ProviderSecretStatus[];
  readonly cli_access?: ProviderCliAccess;
  readonly api_access?: ProviderApiAccess;
  readonly both_configured?: boolean;
  readonly credential_mode?: ProviderCredentialMode;
  readonly effective_access?: ProviderEffectiveAccess;
  readonly precedence_note?: string;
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
  readonly global?: boolean;
  readonly grant_existing?: boolean;
  readonly confirmed?: boolean;
}

/** Response returned after saving or deleting a plugin secret (never echoes values). */
export interface ProviderSecretMutationResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly key: string;
  readonly deleted?: boolean;
  readonly format_warning?: string;
  readonly setup: ProviderSetupReport;
}

/** Single per-track check entry inside a `ProviderVerifyResponse`. */
export interface ProviderVerifyCheck {
  readonly ok: boolean;
  readonly status: ProviderVerifyStatus;
  readonly track?: ProviderVerifyTrack;
  readonly kind?: 'http_get' | 'auth_probe' | 'rpc';
  readonly secret_key?: string;
  readonly backend?: ProviderSecretBackend;
  readonly http_status?: number;
  readonly latency_ms: number;
  readonly message: string;
  readonly recovery?: string;
  readonly help_url?: string;
}

/** Receipt returned by `POST /api/plugins/{name}/setup/verify`. */
export interface ProviderVerifyResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly status: ProviderVerifyStatus;
  readonly target?: ProviderVerifyTarget;
  readonly secret_key?: string;
  readonly http_status?: number;
  readonly latency_ms: number;
  readonly message: string;
  readonly recovery?: string;
  readonly help_url?: string;
  readonly checks?: readonly ProviderVerifyCheck[];
  readonly setup?: ProviderSetupReport;
}

/** Optional verify selector accepted by `ProviderSetupApi.verifySetup`. */
export interface ProviderVerifyOptions {
  readonly secretKey?: string;
  readonly target?: ProviderVerifyTarget;
}

/** Typed client contract for provider setup, CLI auth, secrets, verify, mode, and toggle routes. */
export interface ProviderSetupApi {
  listSetup(signal?: AbortSignal, opts?: { readonly refresh?: boolean }): Promise<ProviderSetupOverview>;
  putSecret(plugin: string, req: ProviderPutSecretRequest, signal?: AbortSignal): Promise<ProviderSecretMutationResponse>;
  deleteSecret?(plugin: string, key: string, signal?: AbortSignal): Promise<ProviderSecretMutationResponse>;
  startAuth?(plugin: string, req: ProviderAuthRequest, signal?: AbortSignal): Promise<ProviderAuthResponse>;
  getAuthStatus?(
    plugin: string,
    signal?: AbortSignal,
    opts?: { readonly refresh?: boolean },
  ): Promise<ProviderAuthResponse>;
  cancelAuth?(plugin: string, sessionId?: string, signal?: AbortSignal): Promise<ProviderAuthResponse>;
  verifySetup(
    plugin: string,
    secretKeyOrOpts?: string | ProviderVerifyOptions,
    signal?: AbortSignal,
  ): Promise<ProviderVerifyResponse>;
  setCredentialMode?(plugin: string, mode: ProviderCredentialMode, signal?: AbortSignal): Promise<void>;
  togglePlugin(plugin: string, enabled: boolean, signal?: AbortSignal): Promise<void>;
}

/** Partitioned, redacted cache slot backing frame-0 provider onboarding SWR. */
export interface ProviderSetupCache {
  peek(): unknown;
  save(overview: ProviderSetupOverview): void;
  clear(status?: number): void;
}

/** Optional display metadata sourced from the Settings snapshot section. */
export interface ProviderMeta {
  readonly title?: string;
  readonly description?: string;
}

/** Summary counts reported to a host disclosure header. */
export interface ProviderOnboardingSummary {
  readonly total: number;
  readonly enabled: number;
  readonly matched: number;
  readonly loaded: boolean;
}

/** Configuration passed when mounting the provider onboarding section. */
export interface ProviderOnboardingOptions {
  readonly api: ProviderSetupApi;
  readonly cache?: ProviderSetupCache;
  readonly getFilter: () => { readonly query: string; readonly modifiedOnly: boolean; readonly section: string };
  readonly isOffline: () => boolean;
  readonly getMeta?: (plugin: string) => ProviderMeta | null;
  readonly setEnabled: (plugin: string, enabled: boolean) => Promise<boolean>;
  readonly setCredentialMode?: (plugin: string, mode: ProviderCredentialMode) => Promise<boolean>;
  readonly onVisibilityChange?: (visible: boolean) => void;
  readonly container?: HTMLElement;
  readonly isExpanded?: () => boolean;
  readonly onSummaryChange?: (summary: ProviderOnboardingSummary) => void;
  readonly signal: AbortSignal;
}

/** Handle controlling a mounted provider onboarding section. */
export interface MountedProviderOnboarding {
  sync(): void;
  refresh(opts?: { readonly force?: boolean }): Promise<void>;
  reset(): void;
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

type Kid = Node | null | undefined | false | '';
type Ds = Readonly<Record<string, string>>;
type Notice = { readonly tone: CalloutTone; readonly text: string; readonly extra?: string };
type Rec = Record<string, unknown>;
type ToastTone = 'ok' | 'warn' | 'danger' | 'info';

const mkSet = (s: string): Set<string> => new Set(s.split(' '));
const EXPLICIT_SECTIONS = mkSet(`${PROVIDERS_SECTION_ID} provider agent-runtimes agent_runtimes onboarding`);
const BROAD_SECTIONS = new Set(['', ...EXPLICIT_SECTIONS, ...mkSet('plugins models runtimes setup')]);
const SEARCH_TERMS = 'providers harness runtimes api keys secrets onboarding setup verify plugins models auth credential';
const SETUP_STATES = mkSet('ready needs_binary outdated needs_auth needs_secret error');
const SECRET_BACKENDS = mkSet('keychain vault environment');
const AUTH_SOURCES = new Set(['cli_auth', ...SECRET_BACKENDS]);
const CREDENTIAL_MODES = mkSet('auto cli_login api_key subscription enterprise');
const EFFECTIVE_ACCESSES = mkSet('cli_login api_key unconfigured');
const STEP_KINDS = mkSet('detect install auth secret verify');
const STEP_STATUSES = mkSet('complete skipped action_required optional pending');
const FRESH_STATUSES = mkSet('fresh stale future missing invalid');
const VALIDATE_KINDS = mkSet('http_get auth_probe rpc');
const CMD_KEYS = ['login_cmd', 'device_login_cmd', 'logout_cmd'] as const;
const REOPEN_STATUSES = mkSet('key_rejected invalid_secret_format missing_secret');
const READY_CODES = mkSet('cli_ready api_ready both_ready');

const P = 'imp-wb-prov-';
const CLI_LOGIN = 'cli_login';
const API_KEY = 'api_key';
const UNCONF = 'unconfigured';
const ENV = 'environment';
const DEV_LOGIN = 'device_login';
const VERIFYING = 'Verifying\u2026';
const V_FAIL: readonly [CalloutTone, string] = ['danger', 'Verification failed'];
const V_BLOCK: readonly [CalloutTone, string] = ['danger', 'Verification blocked'];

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
  redirect_blocked: V_BLOCK,
  blocked: V_BLOCK,
  timeout: ['danger', 'Verification timed out'],
  network_error: ['danger', 'Could not reach provider'],
  upstream_error: V_FAIL,
  missing_secret: ['warning', 'API key required'],
  invalid_secret_format: ['danger', 'Check key format'],
  unauthenticated: ['warning', 'Sign in required'],
  unavailable: ['warning', 'Verification unavailable'],
  unsupported: ['info', 'Manual check'],
};

const STATE_BADGES: Partial<Record<ProviderSetupState, readonly [ProviderStatusCode, string, BadgeTone]>> = {
  error: ['error', 'Error', 'danger'],
  needs_binary: ['needs_cli', 'Needs CLI', 'warn'],
  outdated: ['needs_cli', 'Update CLI', 'warn'],
  needs_auth: ['needs_auth', 'Needs sign-in', 'warn'],
  needs_secret: ['needs_key', 'Needs API key', 'warn'],
};

const MODE_OPTIONS: ReadonlyArray<readonly [ProviderCredentialMode, string]> = [
  ['auto', 'Auto'],
  [CLI_LOGIN, 'CLI login'],
  [API_KEY, 'API key'],
];

const STYLES = `@layer widgets{
section.imp-wb-prov,.imp-wb-prov .imp-wb-settings-sec{content-visibility:visible;contain-intrinsic-size:none}
.imp-wb-prov[hidden],.imp-wb-prov [hidden]{display:none}
.imp-wb-prov .imp-wb-settings-sec,.imp-wb-prov-guide{gap:var(--imp-space-3)}
.imp-wb-prov-col,.imp-wb-prov-card,.imp-wb-prov-guide,.imp-wb-prov-box,.imp-wb-prov-track,.imp-wb-prov-challenge,.imp-wb-prov-secret,.imp-wb-prov-preset,.imp-wb-prov-checks,.imp-wb-prov-rb{display:flex;flex-direction:column;min-inline-size:0;gap:var(--imp-space-2)}
.imp-wb-prov-card{gap:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);overflow:clip}
.imp-wb-prov-card[data-enabled='true']{border-color:var(--imp-border)}
.imp-wb-prov-card:is([data-status='ready'],[data-status='auto_detected']){border-inline-start:3px solid var(--imp-ok)}
.imp-wb-prov-card:is([data-status='needs_key'],[data-status='needs_auth'],[data-status='needs_cli']){border-inline-start:3px solid var(--imp-warn)}
.imp-wb-prov-card[data-status='error']{border-inline-start:3px solid var(--imp-danger)}
.imp-wb-prov-head,.imp-wb-prov-row,.imp-wb-prov-tr,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-cmd,.imp-wb-prov-foot,.imp-wb-prov-ctrls{display:flex;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-row,.imp-wb-prov-tr,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-foot{flex-wrap:wrap}
.imp-wb-prov-head,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-cmd,.imp-wb-prov-foot{justify-content:space-between}
.imp-wb-prov-head{gap:var(--imp-space-3);padding:var(--imp-space-3)}
.imp-wb-prov-info{gap:var(--imp-space-0h);flex:1 1 auto}
.imp-wb-prov-tr{row-gap:var(--imp-space-1)}
.imp-wb-prov-ctrls{flex:0 0 auto}
.imp-wb-prov-title,.imp-wb-prov-step-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-heading);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-step-title{font-weight:var(--imp-fw-medium)}
.imp-wb-prov-sub,.imp-wb-prov-copy,.imp-wb-prov-hint{margin:0;font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-prov-hint[data-tone='warn']{color:var(--imp-on-warn-soft)}
.imp-wb-prov-hint[data-tone='ok']{color:var(--imp-on-ok-soft)}
.imp-wb-prov-guide{padding:var(--imp-space-3);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-2)}
.imp-wb-prov-box,.imp-wb-prov-track,.imp-wb-prov-challenge,.imp-wb-prov-secret,.imp-wb-prov-preset,.imp-wb-prov-cmd,.imp-wb-prov-seg{border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1)}
.imp-wb-prov-box,.imp-wb-prov-challenge,.imp-wb-prov-secret{padding:var(--imp-space-2) var(--imp-space-3)}
.imp-wb-prov-track{padding:var(--imp-space-3)}
.imp-wb-prov-track[data-active='true']{border-color:var(--imp-ok)}
.imp-wb-prov-secret,.imp-wb-prov-preset,.imp-wb-prov-cmd,.imp-wb-prov-seg{background:var(--imp-surface-2)}
.imp-wb-prov-challenge{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft)}
.imp-wb-prov-preset,.imp-wb-prov-cmd,.imp-wb-prov-code{border-radius:var(--imp-radius-xs)}
.imp-wb-prov-preset{gap:var(--imp-space-1);padding:var(--imp-space-2)}
.imp-wb-prov-cmd,.imp-wb-prov-code{padding:var(--imp-space-1) var(--imp-space-2)}
.imp-wb-prov-tracks{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,18rem),1fr));gap:var(--imp-space-3);min-inline-size:0}
.imp-wb-prov-seg{display:inline-flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-0h);padding:var(--imp-space-0h);max-inline-size:100%}
.imp-wb-prov-seg-btn{appearance:none;border:0;background:transparent;color:var(--imp-fg-muted);font-family:inherit;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);min-block-size:var(--imp-control-xs);padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-xs);cursor:pointer;white-space:nowrap;touch-action:manipulation}
.imp-wb-prov-seg-btn[aria-pressed='true']{background:var(--imp-surface-1);color:var(--imp-fg);box-shadow:var(--imp-shadow-1)}
.imp-wb-prov-seg-btn:disabled{opacity:.46;cursor:not-allowed}
.imp-wb-prov-key,.imp-wb-prov-code,.imp-wb-prov-cmd>code{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-card[data-enabled='false'] .imp-wb-prov-title,.imp-wb-prov-key-muted{color:var(--imp-fg-muted)}
.imp-wb-prov-code{font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);letter-spacing:.06em;background:var(--imp-surface-1);border:var(--imp-border-width) solid var(--imp-border)}
.imp-wb-prov-cmd>code{overflow-x:auto;overscroll-behavior-x:contain;-webkit-overflow-scrolling:touch;white-space:nowrap;min-inline-size:0;flex:1 1 auto}
.imp-wb-prov-row>imp-input{flex:1 1 200px;min-inline-size:0}
.imp-wb-prov-link,.imp-wb-prov-tlink{display:inline-flex;align-items:center;color:var(--imp-accent-text);font-size:var(--imp-fs-xs);overflow-wrap:anywhere}
.imp-wb-prov-track>.imp-wb-prov-link,.imp-wb-prov-box>.imp-wb-prov-link{align-self:flex-start}
.imp-wb-prov-link{gap:var(--imp-space-1);min-block-size:var(--imp-control-sm);padding-inline:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);font-weight:var(--imp-fw-medium);text-decoration:none;max-inline-size:100%;box-sizing:border-box}
.imp-wb-prov-link:hover{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft)}
.imp-wb-prov-tlink{text-decoration:underline}
.imp-wb-prov-seg-btn:focus-visible,.imp-wb-prov-link:focus-visible,.imp-wb-prov-tlink:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
.imp-wb-prov-checks,.imp-wb-prov-rb,.imp-wb-prov-g1{gap:var(--imp-space-1)}
.imp-wb-prov-checks{list-style:none;margin:var(--imp-space-1) 0 0;padding:0}
.imp-wb-prov-rb{font-size:var(--imp-fs-xs);overflow-wrap:anywhere}
.imp-wb-prov-foot{padding-block-start:var(--imp-space-2);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);font-size:var(--imp-fs-2xs);color:var(--imp-fg-subtle);font-variant-numeric:tabular-nums}
@media (any-pointer:coarse),(max-width:520px){
.imp-wb-prov-head{align-items:flex-start}
.imp-wb-prov-row>imp-input{flex-basis:100%}
.imp-wb-prov-link,.imp-wb-prov-tlink,.imp-wb-prov-seg-btn,.imp-wb-prov imp-button{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-prov imp-input{min-block-size:var(--imp-touch-min)}
}}`;

const styledDocs = new WeakSet<Document>();
const isStored = (b?: string): boolean => b === 'vault' || b === 'keychain';
const normMode = (m?: ProviderCredentialMode): ProviderCredentialMode => (m === 'subscription' ? CLI_LOGIN : m ?? 'auto');
const isActive = (s?: ProviderAuthSessionView | null): s is ProviderAuthSessionView & { readonly state: 'running' | 'awaiting_user' } =>
  s?.state === 'running' || s?.state === 'awaiting_user';
const isObj = (v: unknown): v is Rec => !!v && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const nonEmpty = (v: unknown): v is string => isStr(v) && !!v;
const isBool = (v: unknown): v is boolean => typeof v === 'boolean';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const inSet = (v: unknown, s: Set<string>): v is string => isStr(v) && s.has(v);
const pick = (src: Rec, dst: Rec, keys: string, pred: (v: unknown) => boolean): void => {
  for (const k of keys.split(' ')) if (pred(src[k])) dst[k] = src[k];
};
const pickUrl = (src: Rec, dst: Rec, k: string): void => {
  const u = isStr(src[k]) ? safeHttpsUrl(src[k]) : null;
  if (u) dst[k] = u;
};
const pickArrs = (src: Rec, dst: Rec, keys: readonly string[], allow?: Set<string>): void => {
  for (const k of keys) {
    const v = src[k];
    if (Array.isArray(v)) dst[k] = v.filter((x): x is string => isStr(x) && (!allow || allow.has(x)));
  }
};
const mapObj = <T>(raw: unknown, fn: (o: Rec) => T | null): T[] | undefined => {
  if (!Array.isArray(raw)) return;
  const out: T[] = [];
  for (const x of raw) { const y = isObj(x) ? fn(x) : null; if (y) out.push(y); }
  return out;
};

/** Returns a normalized `https://` URL without whitespace or credentials, else null. */
export function safeHttpsUrl(raw: string | null | undefined): string | null {
  const s = raw?.trim() ?? '';
  if (!s.startsWith('https://') || /\s/.test(s)) return null;
  try {
    const u = new URL(s);
    return u.protocol === 'https:' && !u.username && !u.password ? u.toString() : null;
  } catch { return null; }
}

/** Returns true when a setup report belongs in the provider onboarding section. */
export const isProviderReport = (r: ProviderSetupReport): boolean =>
  r.has_setup && (r.is_harness_provider === true || r.onboarding !== undefined);

/** Formats a human-readable provider card title from metadata or plugin ID. */
export function formatProviderTitle(plugin: string, meta?: ProviderMeta | null): string {
  const t = meta?.title?.trim();
  return t
    ? t.replace(/^Enable\s+/i, '') || t
    : plugin.split(/[_-]+/).filter(Boolean).map((w) => (w.length <= 3 ? w.toUpperCase() : w[0]!.toUpperCase() + w.slice(1))).join(' ');
}

/** Formats detected authentication sources into concise plain-English text. */
export function formatAuthSources(sources: readonly ProviderAuthSource[] | undefined): string {
  const out = [...new Set((sources ?? []).map((s) => SOURCE_LABELS[s]).filter(Boolean))];
  return out.length ? out.join(' + ') : 'existing credentials';
}

/** Normalizes dual-track CLI-login vs API-key state from a setup report. */
export function resolveDualTrack(r: ProviderSetupReport): ProviderDualTrackView {
  const ca = r.cli_access, a = r.auth, cs = ca ?? a;
  const hl = ca?.has_login ?? !!cs?.login_cmd?.length;
  const hd = ca?.has_device_login ?? !!cs?.device_login_cmd?.length;
  const ho = ca?.has_logout ?? !!cs?.logout_cmd?.length;
  let cli: ProviderCliAccess;
  if (ca) {
    cli = { ...ca, has_login: hl, has_device_login: hd, has_logout: ho };
  } else {
    const co: Rec = { declared: !!a, authenticated: !!a?.authenticated, has_login: hl, has_device_login: hd, has_logout: ho, device_auth_recommended: hd && !hl };
    if (a) {
      pick(a as unknown as Rec, co, 'label docs_url help diagnostic', nonEmpty);
      for (const k of CMD_KEYS) if (a[k]?.length) co[k] = a[k];
    }
    cli = co as unknown as ProviderCliAccess;
  }
  const aa = r.api_access, secs = r.secrets ?? [], pres = secs.filter((s) => s.present);
  const be = aa ? aa.backends ?? [] : [...new Set(pres.flatMap((s) => (s.backend ? [s.backend] : [])))];
  const hs = aa?.has_stored_key ?? be.some(isStored), he = aa?.has_env_key ?? be.includes(ENV);
  const api: ProviderApiAccess = aa
    ? { ...aa, has_stored_key: hs, has_env_key: he }
    : {
        declared: secs.length > 0, configured: pres.length > 0, configured_keys: pres.map((s) => s.key),
        backends: be, has_stored_key: hs, has_env_key: he,
        ungranted_shareable_keys: secs.filter((s) => !s.present && (s.grant_required || s.shareable_from)).map((s) => s.key),
        shareable_from: Object.fromEntries(secs.flatMap((s) => (!s.present && s.shareable_from ? [[s.key, s.shareable_from]] : []))),
      };
  const mode = r.credential_mode ?? 'auto', nm = normMode(mode), cOk = cli.authenticated, aOk = api.configured;
  const eff: ProviderEffectiveAccess = r.effective_access ?? (
    nm === CLI_LOGIN ? (cOk ? CLI_LOGIN : UNCONF)
    : nm === API_KEY ? (aOk ? API_KEY : UNCONF)
    : hs ? API_KEY : cOk ? CLI_LOGIN : he || aOk ? API_KEY : UNCONF
  );
  return {
    cli_access: cli, api_access: api, both_configured: r.both_configured ?? (cOk && aOk),
    credential_mode: mode, effective_access: eff,
    ...(r.precedence_note ? { precedence_note: r.precedence_note } : {}),
  };
}

/** Extracts per-preset CLI rows for multi-preset providers from binary & help metadata. */
export function extractPresetCliRows(r: ProviderSetupReport): readonly ProviderPresetCliRow[] {
  const bins = r.binaries ?? [], cli = resolveDualTrack(r).cli_access;
  if (bins.length < 2 || cli.has_login || cli.has_device_login) return [];
  const txt = [cli.help, r.auth?.help, ...(r.onboarding?.steps ?? []).map((s) => (s.kind === 'auth' ? s.body : ''))].join(' ');
  const cmds = new Map<string, string>();
  for (const m of txt.matchAll(/`([^`]+)`/g)) {
    const raw = m[1]?.trim() ?? '', prog = raw.split(/\s+/)[0] ?? '';
    if (prog && !cmds.has(prog) && !raw.includes('=')) cmds.set(prog, raw);
  }
  return bins.map((b) => {
    const command = cmds.get(b.binary);
    return { name: b.name, binary: b.binary, installed: b.state === 'ready', ...(b.detected_version ? { version: b.detected_version } : {}), ...(command ? { command } : {}) };
  });
}

/** Maps a setup report to a quiet-when-off dual-track readiness badge. */
export function computeProviderStatus(r: ProviderSetupReport): ProviderStatusBadge {
  if (!r.enabled) return { code: 'off', label: 'Off', tone: 'neutral' };
  const sb = STATE_BADGES[r.state];
  if (sb) return { code: sb[0], label: sb[1], tone: sb[2] };
  const d = resolveDualTrack(r), ok = (code: ProviderStatusCode, label: string): ProviderStatusBadge => ({ code, label, tone: 'ok' });
  if (d.both_configured) return ok('both_ready', 'CLI + API ready');
  if (d.cli_access.authenticated) return ok('cli_ready', 'CLI signed in');
  if (d.api_access.configured) return ok('api_ready', d.api_access.has_stored_key ? 'API key saved' : 'API key (env)');
  const ad = r.onboarding?.auto_detected, srcs = ad?.sources ?? [];
  return ad?.already_authenticated && !srcs.some(isStored) && (srcs.includes('cli_auth') || srcs.includes(ENV))
    ? ok('auto_detected', 'Auto-detected')
    : ok('ready', 'Ready');
}

/** Computes advisory format feedback without echoing secret bytes or length. */
export function checkKeyFormatHint(
  secret: Pick<ProviderSecretStatus, 'key' | 'key_prefix' | 'format_hint'>,
  raw: string,
): KeyFormatFeedback | null {
  const hint = secret.format_hint?.trim() || '', pfx = secret.key_prefix?.trim(), k = secret.key;
  const base = hint ? { tone: 'neutral' as const, text: hint } : null;
  if (!raw.trim()) return base;
  if (/\s/.test(raw)) return { tone: 'warn', text: `${k} contains whitespace; remove extra spaces or newlines.` };
  if (/^['"]|['"]$/.test(raw)) return { tone: 'warn', text: `${k} looks wrapped in quotes; remove surrounding quotes.` };
  if (!pfx) return base;
  return raw.startsWith(pfx)
    ? { tone: 'ok', text: `Matches expected '${pfx}' prefix.` }
    : { tone: 'warn', text: `${k} usually starts with '${pfx}'${hint ? ` (${hint})` : ''}.` };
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
  const sec = sectionFilter.trim().toLowerCase(), q = query.trim().toLowerCase();
  const list = BROAD_SECTIONS.has(sec) ? providers : providers.filter((p) => matchesPluginSection(sec, p.plugin));
  if (!q || SEARCH_TERMS.includes(q)) return list;
  return list.filter((p) => {
    const m = getMeta?.(p.plugin);
    return [
      p.plugin, formatProviderTitle(p.plugin, m), m?.description ?? '', p.summary,
      ...(p.secrets ?? []).flatMap((s) => [s.key, s.label ?? '']),
      ...(p.onboarding?.steps ?? []).map((s) => s.title),
    ].some((v) => v.toLowerCase().includes(q));
  });
}

function sanitizeProviderReport(raw: unknown): ProviderSetupReport | null {
  if (!isObj(raw) || !nonEmpty(raw['plugin']) || !isBool(raw['enabled']) || raw['has_setup'] !== true || !inSet(raw['state'], SETUP_STATES) || !isStr(raw['badge']) || !isStr(raw['summary'])) return null;
  const out: Rec = { has_setup: true };
  pick(raw, out, 'plugin state badge summary next_action precedence_note', isStr);
  pick(raw, out, 'enabled default_enabled is_harness_provider require_any_binary both_configured', isBool);
  if (inSet(raw['credential_mode'], CREDENTIAL_MODES)) out['credential_mode'] = raw['credential_mode'];
  if (inSet(raw['effective_access'], EFFECTIVE_ACCESSES)) out['effective_access'] = raw['effective_access'];

  const bins = mapObj(raw['binaries'], (b) => {
    if (!isStr(b['name']) || !nonEmpty(b['binary']) || !inSet(b['state'], SETUP_STATES)) return null;
    const o: Rec = {};
    pick(b, o, 'name binary state any_of detected_version min_version', isStr);
    pick(b, o, 'optional', isBool);
    pickUrl(b, o, 'docs_url');
    const recs = mapObj(b['install_recipes'], (rc) => {
      if (!nonEmpty(rc['id']) || !nonEmpty(rc['command'])) return null;
      const ro: Rec = {};
      pick(rc, ro, 'id command label', isStr);
      pick(rc, ro, 'prerequisite_present', isBool);
      pickUrl(rc, ro, 'docs_url');
      return ro;
    });
    if (recs) o['install_recipes'] = recs;
    return o;
  });
  if (bins) out['binaries'] = bins;

  const cleanAuth = (src: unknown, bools: string, arrs: readonly string[], needDecl = false): Rec | null => {
    if (!isObj(src) || !isBool(src['authenticated']) || (needDecl && !isBool(src['declared']))) return null;
    const o: Rec = {};
    pick(src, o, 'label help', isStr);
    pick(src, o, bools, isBool);
    pickArrs(src, o, arrs);
    pickUrl(src, o, 'docs_url');
    return o;
  };
  const ao = cleanAuth(raw['auth'], 'authenticated satisfied_by_secret', [...CMD_KEYS, 'satisfies_secrets']);
  if (ao) out['auth'] = ao;
  const cao = cleanAuth(raw['cli_access'], 'declared authenticated has_login has_device_login has_logout device_auth_recommended', CMD_KEYS, true);
  if (cao) out['cli_access'] = cao;

  const aa = raw['api_access'];
  if (isObj(aa) && isBool(aa['declared']) && isBool(aa['configured'])) {
    const o: Rec = {};
    pick(aa, o, 'declared configured has_stored_key has_env_key', isBool);
    pickArrs(aa, o, ['configured_keys', 'ungranted_shareable_keys']);
    pickArrs(aa, o, ['backends'], SECRET_BACKENDS);
    if (isObj(aa['shareable_from'])) {
      const sf = Object.entries(aa['shareable_from']).filter(([, v]) => isStr(v));
      if (sf.length) o['shareable_from'] = Object.fromEntries(sf);
    }
    out['api_access'] = o;
  }

  const secs = mapObj(raw['secrets'], (s) => {
    if (!nonEmpty(s['key']) || !isBool(s['present'])) return null;
    const o: Rec = {};
    pick(s, o, 'key env_var fingerprint shareable_from label description placeholder key_prefix format_hint find_instructions update_instructions', isStr);
    pick(s, o, 'present optional grant_required satisfied_by_auth can_override', isBool);
    if (inSet(s['backend'], SECRET_BACKENDS)) o['backend'] = s['backend'];
    pickUrl(s, o, 'help_url');
    const v = s['validate'];
    if (isObj(v) && inSet(v['kind'], VALIDATE_KINDS)) {
      const vo: Rec = {};
      pick(v, vo, 'kind method', isStr);
      pickUrl(v, vo, 'url');
      o['validate'] = vo;
    }
    return o;
  });
  if (secs) out['secrets'] = secs;

  const ob = raw['onboarding'];
  if (isObj(ob)) {
    const fr = ob['freshness'], ad = ob['auto_detected'];
    if (isObj(fr) && isObj(ad) && inSet(fr['status'], FRESH_STATUSES) && isNum(fr['max_age_days']) && isBool(ad['already_authenticated']) && isBool(ad['binaries_ready'])) {
      const fo: Rec = {}, ado: Rec = {}, obo: Rec = { freshness: fo, auto_detected: ado };
      pick(fr, fo, 'status last_verified', isStr);
      pick(fr, fo, 'stale', isBool);
      pick(fr, fo, 'max_age_days age_days', isNum);
      pick(ad, ado, 'already_authenticated binaries_ready can_override_key', isBool);
      pickArrs(ad, ado, ['detected_binaries', 'detected_secret_keys']);
      pickArrs(ad, ado, ['sources'], AUTH_SOURCES);
      pickUrl(ob, obo, 'docs_url');
      pick(ob, obo, 'update_instructions', isStr);
      const steps = mapObj(ob['steps'], (st) => {
        if (!nonEmpty(st['id']) || !inSet(st['kind'], STEP_KINDS) || !isStr(st['title']) || !isStr(st['body']) || !inSet(st['status'], STEP_STATUSES)) return null;
        const so: Rec = {};
        pick(st, so, 'id kind title body status url_label secret_key detail', isStr);
        pick(st, so, 'optional can_override', isBool);
        pickUrl(st, so, 'url');
        return so;
      });
      if (steps) obo['steps'] = steps;
      out['onboarding'] = obo;
    }
  }

  const rep = out as unknown as ProviderSetupReport;
  return isProviderReport(rep) ? rep : null;
}

/** Allowlist-sanitizes a provider setup overview for client caching (zero secrets, diagnostics, or local paths). */
export function sanitizeProviderSetupForCache(raw: unknown): ProviderSetupOverview | null {
  if (!isObj(raw)) return null;
  const plugins = mapObj(raw['plugins'], sanitizeProviderReport);
  if (!plugins) return null;
  const ss = raw['secret_store'], be = isObj(ss) ? ss['default_backend'] : null;
  return { plugins, ...(inSet(be, SECRET_BACKENDS) ? { secret_store: { default_backend: be as ProviderSecretBackend } } : {}) };
}

/** Creates HTTP callers for provider setup backed by `ImpClient` (`no-cache` GET, `no-store` refresh/mutations). */
export function createHttpProviderSetupApi(client: ImpClient): ProviderSetupApi {
  const enc = encodeURIComponent, pp = (p: string, t: string): string => `/api/plugins/${enc(p)}${t}`;
  const send = <T>(path: string, method: string, body?: unknown, signal?: AbortSignal, cache: RequestCache = 'no-store'): Promise<T> =>
    client.json<T>(path, {
      method, cache,
      ...(body !== undefined ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}),
      ...(signal ? { signal } : {}),
    });
  return {
    listSetup: (s, o) => send(`/api/plugins/setup${o?.refresh ? '?refresh=1' : ''}`, 'GET', undefined, s, o?.refresh ? 'no-store' : 'no-cache'),
    putSecret: (p, req, s) => send(pp(p, '/secrets'), 'PUT', req, s),
    deleteSecret: (p, k, s) => send(pp(p, `/secrets?key=${enc(k)}`), 'DELETE', undefined, s),
    startAuth: (p, req, s) => send(pp(p, '/setup/auth'), 'POST', req, s),
    getAuthStatus: (p, s, o) => send(pp(p, `/setup/auth${o?.refresh ? '?refresh=1' : ''}`), 'GET', undefined, s),
    cancelAuth: (p, sid, s) => send(pp(p, '/setup/auth/cancel'), 'POST', { confirmed: true, ...(sid ? { session_id: sid } : {}) }, s),
    verifySetup: (p, o, s) => send(pp(p, '/setup/verify'), 'POST', isStr(o)
      ? (o ? { secret_key: o } : {})
      : { ...(o?.target ? { target: o.target } : {}), ...(o?.secretKey ? { secret_key: o.secretKey } : {}) }, s),
    async setCredentialMode(p, mode, s) {
      const baseHash = (await send<{ readonly file?: { readonly baseHash?: string } }>('/api/settings?view=values', 'GET', undefined, s)).file?.baseHash;
      if (!baseHash) throw new Error('Settings baseHash unavailable.');
      const res = await send<{ readonly ok?: boolean; readonly error?: string }>('/api/settings', 'PATCH', {
        clientOpId: `prov-mode-${p}-${Date.now().toString(36)}`, baseHash,
        ops: [{ op: 'set', path: `plugins.${p}.credential_mode`, value: mode }],
      }, s);
      if (res.ok === false) throw new Error(res.error || 'Could not update credential mode.');
    },
    async togglePlugin(p, enabled, s) { await send(pp(p, '/toggle'), 'POST', { enabled }, s); },
  };
}

const errStatus = (e: unknown): number => {
  const s = (e as { status?: unknown } | null)?.status;
  return typeof s === 'number' ? s : 0;
};
const stripLit = (msg: string, sec?: string): string => {
  if (!sec) return msg;
  const t = sec.trim(), out = msg.split(sec).join('[REDACTED]');
  return t && t !== sec ? out.split(t).join('[REDACTED]') : out;
};
const errMsg = (e: unknown, sec?: string): string =>
  stripLit(e instanceof Error && e.message.trim() ? e.message : 'Request failed.', sec);
const trackLabel = (a: ProviderEffectiveAccess): string =>
  a === CLI_LOGIN ? 'CLI login (subscription)' : a === API_KEY ? 'API key (metered)' : 'none active';
const sortProviders = (rows: readonly ProviderSetupReport[]): ProviderSetupReport[] =>
  rows.filter(isProviderReport).sort((a, b) => (a.plugin < b.plugin ? -1 : a.plugin > b.plugin ? 1 : 0));
const delPfx = (col: { keys(): Iterable<string>; delete(k: string): boolean }, pfx: string): void => {
  for (const k of [...col.keys()]) if (k.startsWith(pfx)) col.delete(k);
};
const onEsc = (el: HTMLElement, fn: () => void): void => {
  el.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape' && !ev.isComposing) { ev.preventDefault(); ev.stopPropagation(); fn(); }
  });
};
const focusFirst = (root: HTMLElement | null | undefined, ...sels: string[]): void => {
  if (!root) return;
  for (const s of sels) {
    const el = s ? root.querySelector<HTMLElement>(s) : null;
    if (el) {
      const inp = el.tagName === 'IMP-INPUT' ? (el as ImpInput).inputElement : null;
      (inp ?? el.querySelector<HTMLElement>('input, button, a[href], [tabindex="0"]') ?? el).focus();
      return;
    }
  }
};

function quietSubtitle(r: ProviderSetupReport, d: ProviderDualTrackView, meta?: ProviderMeta | null): string {
  const { cli_access: c, api_access: a, effective_access: eff } = d, ad = r.onboarding?.auto_detected;
  if (!r.enabled) {
    return c.authenticated || a.configured || ad?.already_authenticated
      ? (a.has_stored_key ? 'Off \u00b7 saved key kept in vault. Enable to resume.' : 'Off \u00b7 existing credentials detected. Enable to use.')
      : 'Off by default \u00b7 enable for guided setup.';
  }
  if (r.state === 'ready') {
    if (d.both_configured) {
      return `CLI + API ready \u00b7 active: ${trackLabel(eff)}${a.has_env_key && !a.has_stored_key && eff === CLI_LOGIN ? ' \u00b7 ambient env overridden' : ''}.`;
    }
    if (c.authenticated) {
      return eff === UNCONF ? 'CLI signed in \u00b7 API key mode selected (no key set).' : `Active: ${trackLabel(CLI_LOGIN)}.${a.declared ? ' API key optional.' : ''}`;
    }
    if (a.configured) {
      const src = a.has_stored_key ? 'saved in vault/keychain' : 'ambient env key';
      return eff === UNCONF ? `API key (${src}) \u00b7 CLI login mode selected (not signed in).` : `Active: API key (${src}).${c.declared ? ' CLI sign-in also available.' : ''}`;
    }
    if (ad?.already_authenticated) return `Authenticated via ${formatAuthSources(ad.sources)}.`;
  }
  return r.summary || meta?.description || '';
}

/** Mounts the declarative dual-track provider onboarding section into `section`. */
export function mountProviderOnboarding(
  section: HTMLElement,
  opts: ProviderOnboardingOptions,
): MountedProviderOnboarding {
  const doc = section.ownerDocument, { api, signal: sig, isOffline, cache } = opts;
  defineBadge(); defineButton(); defineCallout(); defineConfirmGate(); defineInput(); defineStateCard(); defineSwitch();
  if (!styledDocs.has(doc)) {
    const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
    if (Ctor && Array.isArray(doc.adoptedStyleSheets)) {
      try {
        const sh = new Ctor(); sh.replaceSync(STYLES);
        doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh]; styledDocs.add(doc);
      } catch { /* non-browser DOM shim */ }
    }
  }
  const toasts = createWorkingToasts(doc, sig);
  const h = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string, ds?: Ds, ...kids: Kid[]): HTMLElementTagNameMap[K] => {
    const el = doc.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined) el.textContent = text;
    if (ds) Object.assign(el.dataset, ds);
    for (const k of kids) if (k) el.append(k);
    return el;
  };
  const div = (cls: string, ...kids: Kid[]): HTMLDivElement => h('div', cls, undefined, undefined, ...kids);
  const pdiv = (cls: string, ds: Ds, ...kids: Kid[]): HTMLDivElement => h('div', P + cls, undefined, ds, ...kids);
  const span = (t: string, part?: string): HTMLSpanElement => h('span', undefined, t, part ? { part } : undefined);
  const copy = (t: string, part?: string): HTMLParagraphElement => h('p', P + 'copy', t, part ? { part } : undefined);
  const badge = (text: string, tone: BadgeTone, part?: string): ImpBadge => {
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.tone = tone; b.variant = 'soft'; b.textContent = text;
    if (part) b.dataset['part'] = part;
    return b;
  };
  const btn = (text: string, variant: ButtonVariant, action: string, fn: () => void, dis = false, ds?: Ds): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm'; b.variant = variant; b.disabled = dis; b.textContent = text;
    Object.assign(b.dataset, { action, ...ds });
    b.addEventListener('click', fn);
    return b;
  };
  const link = (raw: string | undefined, label: string, cls = 'link', part?: string): HTMLAnchorElement | null => {
    const href = safeHttpsUrl(raw);
    if (!href) return null;
    const a = h('a', P + cls, label, part ? { part } : undefined);
    a.href = href; a.target = '_blank'; a.rel = 'noopener noreferrer';
    return a;
  };
  const callout = (tone: CalloutTone, ds: Ds, kids: Kid[], title?: string): ImpCallout => {
    const co = doc.createElement('imp-callout') as ImpCallout;
    co.tone = tone; if (title) co.title = title;
    Object.assign(co.dataset, ds);
    co.append(div(P + 'rb', ...kids));
    return co;
  };
  const copyBtn = (val: string, label: string, txt: string, variant: ButtonVariant, action: string): ImpButton =>
    btn(txt, variant, action, () => {
      void copyText(val).then((ok) => { if (ok) toast({ title: `Copied ${label}`, tone: 'info', durationMs: 2200, document: doc }); });
    });
  const cmdRow = (cmd: string, label: string): HTMLElement =>
    div(P + 'cmd', h('code', undefined, cmd), copyBtn(cmd, label, 'Copy', 'ghost', 'copy-command'));

  section.className = 'imp-wb-settings-cat imp-wb-prov';
  delete section.dataset['category'];
  Object.assign(section.dataset, { part: 'provider-onboarding', sectionId: PROVIDERS_SECTION_ID });
  if (!opts.container) section.hidden = true;

  const refreshBtn = btn('Refresh', 'ghost', 'refresh-providers', () => { void refresh({ force: true }); });
  const loadingEl = h('p', 'imp-wb-devices-loading', 'Loading providers\u2026');
  loadingEl.setAttribute('role', 'status');
  loadingEl.hidden = true;
  const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
  stateCard.dataset['part'] = 'providers-state';
  stateCard.hidden = true;
  const retryBtn = btn('Retry', 'secondary', 'retry-providers', () => { void refresh(); });
  stateCard.append(retryBtn);
  const list = pdiv('col', { part: 'providers-list' });
  const sec = div(
    'imp-wb-settings-sec',
    div(
      'imp-wb-settings-sec-head imp-wb-devices-head',
      div('imp-wb-devices-head-text', h('h3', 'imp-wb-settings-sec-title', 'Harness & Model Providers'), h('p', 'imp-wb-settings-sec-desc', 'Providers start off by default. Turn one on for guided setup; turning it off keeps saved keys.')),
      div('imp-wb-devices-actions', refreshBtn),
    ),
    loadingEl, stateCard, list,
  );
  if (opts.container) opts.container.replaceChildren(sec);
  else section.replaceChildren(h('h2', 'imp-wb-settings-cat-title', 'Providers'), sec);

  let providers: ProviderSetupReport[] = [], storeMeta: ProviderSetupOverview['secret_store'];
  let loaded = false, loading = false, loadingShown = false, loadError: string | null = null;
  let loadingTimer: ReturnType<typeof setTimeout> | null = null, fetchAc: AbortController | null = null;
  let reqGen = 0, resetGen = 0, lastAutoSec = '', lastMatched = 0, lastSumKey = '';
  const expanded = new Set<string>(), openEditors = new Set<string>();
  const busy = new Map<string, string>(), modeOv = new Map<string, ProviderCredentialMode>();
  // Ephemeral in-memory drafts & login challenges (never persisted to cache/storage/URL).
  const drafts = new Map<string, string>(), authSess = new Map<string, ProviderAuthSessionView>();
  const authPolls = new Map<string, ReturnType<typeof setTimeout>>();
  const authNotices = new Map<string, Notice>(), secNotices = new Map<string, Notice>();
  const cardErrors = new Map<string, string>(), receipts = new Map<string, ProviderVerifyResponse>();
  const cardEls = new Map<string, HTMLElement>(), cardSigs = new Map<string, string>();
  const ephemeral = [openEditors, drafts, authSess, authNotices, modeOv, secNotices, receipts, cardEls, cardSigs];

  const sk = (p: string, k: string): string => `${p}\0${k}`;
  const esc = (s: string): string => s.replace(/["\\]/g, '\\$&');
  const inpSel = (k: string): string => `imp-input[data-secret-key="${esc(k)}"]`;
  const actSel = (a: string): string => `[data-action="${a}"]`;
  const findRep = (p: string): ProviderSetupReport | undefined => providers.find((x) => x.plugin === p);
  const stopLoadTimer = (): void => {
    if (loadingTimer !== null) { clearTimeout(loadingTimer); loadingTimer = null; }
    loadingShown = false;
  };
  const cancelFetch = (): number => { fetchAc?.abort(); fetchAc = null; loading = false; return ++reqGen; };
  const stopPoll = (p?: string): void => {
    if (p) { const t = authPolls.get(p); if (t !== undefined) { clearTimeout(t); authPolls.delete(p); } return; }
    for (const t of authPolls.values()) clearTimeout(t);
    authPolls.clear();
  };
  const cancelRemote = (p: string, sid: string): void => {
    if (!isOffline() && api.cancelAuth) void api.cancelAuth(p, sid, sig).catch(() => {});
  };
  const wipeAuth = (p: string, remote = false): void => {
    const cur = authSess.get(p);
    stopPoll(p); authSess.delete(p);
    if (remote && isActive(cur)) cancelRemote(p, cur.session_id);
  };
  const scrubDraft = (p: string, k?: string): void => {
    if (k !== undefined) drafts.delete(sk(p, k)); else delPfx(drafts, `${p}\0`);
    for (const inp of cardEls.get(p)?.querySelectorAll<ImpInput>('imp-input[data-secret-key]') ?? []) {
      if (k === undefined || inp.dataset['secretKey'] === k) inp.value = '';
    }
  };
  const clearPlugin = (p: string): void => { scrubDraft(p); delPfx(openEditors, `${p}\0`); wipeAuth(p, true); };
  const captureDrafts = (p: string, card: HTMLElement): void => {
    for (const inp of card.querySelectorAll<ImpInput>('imp-input[data-secret-key]')) {
      const k = inp.dataset['secretKey'];
      if (k) { if (inp.value) drafts.set(sk(p, k), inp.value); else drafts.delete(sk(p, k)); }
    }
  };
  const persist = (): void => {
    if (!cache || sig.aborted) return;
    const clean = sanitizeProviderSetupForCache({ plugins: providers, ...(storeMeta ? { secret_store: storeMeta } : {}) });
    if (clean) cache.save(clean);
  };
  const setOverview = (ov: ProviderSetupOverview): void => {
    providers = sortProviders(ov.plugins ?? []); storeMeta = ov.secret_store; persist();
  };
  const upsert = (rep: ProviderSetupReport): void => {
    const i = providers.findIndex((p) => p.plugin === rep.plugin);
    if (i >= 0) providers[i] = rep; else if (isProviderReport(rep)) providers.push(rep);
  };
  const applySetup = (setup?: ProviderSetupReport): void => {
    cancelFetch(); refreshBtn.disabled = isOffline();
    if (setup) { upsert(setup); persist(); } else cache?.clear();
  };
  const applyOrReload = async (setup?: ProviderSetupReport): Promise<void> => {
    if (setup) { applySetup(setup); return; }
    const rg = resetGen, fresh = await api.listSetup(sig, { refresh: true }).catch(() => null);
    if (!sig.aborted && rg === resetGen && fresh) setOverview(fresh);
  };
  const effRep = (r: ProviderSetupReport): ProviderSetupReport => {
    const ov = modeOv.get(r.plugin);
    if (!ov || ov === r.credential_mode) return r;
    const { effective_access: _e, precedence_note: _n, ...rest } = r;
    const next = { ...rest, credential_mode: ov };
    return { ...next, effective_access: resolveDualTrack(next).effective_access };
  };
  const cardSig = (r: ProviderSetupReport, off: boolean): string => {
    const p = r.plugin, pfx = `${p}\0`, m = opts.getMeta?.(p), rec = receipts.get(p), s = authSess.get(p);
    return JSON.stringify([
      sanitizeProviderReport(r) ?? { ...r, checked_at_ms: 0 },
      modeOv.get(p), m?.title, m?.description, off, expanded.has(p),
      [...busy].filter(([k]) => k.slice(2) === p || k.slice(2).startsWith(pfx)),
      [...openEditors].filter((k) => k.startsWith(pfx)),
      [...secNotices].filter(([k]) => k.startsWith(pfx)),
      authNotices.get(p), cardErrors.get(p),
      s && [s.session_id, s.state, s.effective_action, s.challenge?.verification_url, s.challenge?.user_code, s.message, s.guidance],
      rec && [rec.ok, rec.status, rec.target, rec.secret_key, rec.http_status, rec.latency_ms, rec.message, rec.recovery, rec.help_url, rec.checks],
    ]);
  };
  const replaceCard = (p: string): HTMLElement | null => {
    const rep = findRep(p), old = cardEls.get(p);
    if (!rep || !old || !old.isConnected) { sync(); return cardEls.get(p) ?? null; }
    captureDrafts(p, old);
    const next = buildCard(rep);
    old.replaceWith(next);
    cardEls.set(p, next);
    cardSigs.set(p, cardSig(rep, isOffline()));
    return next;
  };
  const rejectOff = (label: string): boolean => {
    if (!isOffline()) return false;
    toasts.emit({ title: `${label} unavailable offline`, description: `${PROVIDER_OFFLINE_CODE}: reconnect to continue.`, tone: 'warn', durationMs: 3600 });
    return true;
  };
  const askConfirm = (title: string, description: string, confirmLabel: string, tone: 'warn' | 'danger'): Promise<boolean> =>
    rejectOff(confirmLabel) ? Promise.resolve(false) : confirmGate({
      title, description, confirmLabel, cancelLabel: 'Cancel', tone,
      reversibility: 'one-way', requireTrusted: true, signal: sig, host: doc.body ?? section,
    });
  const setGuideOpen = (p: string, open: boolean): void => {
    if (open) expanded.add(p); else { expanded.delete(p); clearPlugin(p); }
    focusFirst(replaceCard(p), actSel('toggle-provider-guide'), actSel('toggle-provider'));
  };
  const runOp = async (
    p: string, bk: string, bv: string, working: string,
    work: (dead: () => boolean) => Promise<readonly [string, ToastTone] | null>,
    onErr: (err: unknown) => readonly [string, ToastTone],
    after: (card: HTMLElement | null) => void,
  ): Promise<void> => {
    const rg = resetGen, dead = (): boolean => sig.aborted || rg !== resetGen;
    busy.set(bk, bv); replaceCard(p);
    const wt = toasts.open(working);
    try {
      const out = await work(dead);
      if (!out || dead()) toasts.dismiss(wt);
      else toasts.settle(wt, { title: out[0], tone: out[1], durationMs: out[1] === 'ok' || out[1] === 'info' ? 3200 : 4500 });
    } catch (err) {
      if (dead()) toasts.dismiss(wt);
      else { const [title, tone] = onErr(err); toasts.settle(wt, { title, tone, durationMs: 4500 }); }
    } finally {
      if (rg === resetGen) { busy.delete(bk); if (!sig.aborted) after(replaceCard(p)); }
    }
  };

  const handleToggle = async (p: string, next: boolean): Promise<void> => {
    const bk = `t:${p}`;
    if (busy.has(bk) || sig.aborted) return;
    busy.set(bk, '1'); cardErrors.delete(p); replaceCard(p);
    try {
      const ok = await opts.setEnabled(p, next);
      if (sig.aborted) return;
      if (!ok) { cardErrors.set(p, `Could not ${next ? 'enable' : 'disable'} provider.`); return; }
      const gen = cancelFetch(), cur = findRep(p);
      refreshBtn.disabled = isOffline();
      if (cur) { upsert({ ...cur, enabled: next }); persist(); }
      if (next) expanded.add(p); else { expanded.delete(p); clearPlugin(p); }
      try {
        const fresh = await api.listSetup(sig);
        if (!sig.aborted && gen === reqGen) { loaded = true; loadError = null; setOverview(fresh); }
      } catch (err) {
        const st = errStatus(err);
        if (!sig.aborted && gen === reqGen && (st === 401 || st === 403)) cache?.clear(st);
      }
    } catch (err) {
      if (!sig.aborted) cardErrors.set(p, errMsg(err));
    } finally {
      busy.delete(bk);
      if (!sig.aborted) {
        const card = replaceCard(p); emitSummary();
        if (next && expanded.has(p)) focusFirst(card, 'imp-input[data-secret="1"]', actSel('verify-provider'), actSel('toggle-provider-guide'));
        else focusFirst(card, actSel('toggle-provider'));
      }
    }
  };

  const handleSaveSecret = async (p: string, s: ProviderSecretStatus, val: string, grant = false): Promise<void> => {
    const k = s.key, id = sk(p, k), bk = `s:${id}`, rg = resetGen;
    if (busy.has(bk) || sig.aborted || rejectOff(grant ? 'Share key' : 'Save key')) return;
    if (grant) {
      const from = s.shareable_from ? ` from ${s.shareable_from}` : '';
      if (!(await askConfirm(`Share ${k}${from}?`, `Grant ${p} access to shared global ${k}${from}.`, 'Share key', 'warn')) || sig.aborted || rg !== resetGen) return;
    } else if (!val.trim()) {
      secNotices.set(id, { tone: 'warning', text: `Paste a value for ${k} before saving.` });
      replaceCard(p); return;
    } else drafts.set(id, val);
    secNotices.delete(id);
    await runOp(p, bk, '1', `${grant ? 'Sharing' : 'Saving'} ${k}\u2026`, async (dead) => {
      const res = await api.putSecret(p, grant ? { key: k, grant_existing: true, confirmed: true } : { key: k, value: val }, sig);
      if (dead()) return null;
      applySetup(res.setup); openEditors.delete(id);
      if (grant || !s.validate) scrubDraft(p, k);
      receipts.delete(p);
      const be = res.setup?.secrets?.find((x) => x.key === k)?.backend;
      const warn = res.format_warning ? stripLit(res.format_warning, val) : undefined;
      const text = grant ? `Granted shared ${k}.` : `Saved ${k} to ${be ? SOURCE_LABELS[be] : 'encrypted vault'}.`;
      secNotices.set(id, { tone: warn ? 'warning' : 'success', text, ...(warn ? { extra: warn } : {}) });
      return [text, warn ? 'warn' : 'ok'];
    }, (err) => {
      if (!grant) openEditors.add(id);
      const msg = errMsg(err, val);
      secNotices.set(id, { tone: 'danger', text: msg });
      return [msg, 'danger'];
    }, (card) => focusFirst(card, inpSel(k), actSel('verify-api'), actSel('verify-provider')));
  };

  const handleDeleteSecret = async (p: string, k: string): Promise<void> => {
    const id = sk(p, k), bk = `d:${id}`, rg = resetGen;
    if (busy.has(bk) || busy.has(`s:${id}`) || sig.aborted || !api.deleteSecret) return;
    if (!(await askConfirm(`Delete ${k} for ${p}?`, `Removes stored ${k}. Active CLI sign-in stays intact.`, 'Delete key', 'danger')) || sig.aborted || rg !== resetGen) return;
    secNotices.delete(id);
    await runOp(p, bk, '1', `Deleting ${k}\u2026`, async (dead) => {
      const res = await api.deleteSecret!(p, k, sig);
      if (dead()) return null;
      await applyOrReload(res.setup);
      if (dead()) return null;
      scrubDraft(p, k); openEditors.delete(id); receipts.delete(p);
      secNotices.set(id, { tone: 'info', text: `Deleted ${k}. CLI sign-in unchanged.` });
      return [`Deleted ${k}`, 'ok'];
    }, (err) => {
      const msg = errMsg(err); secNotices.set(id, { tone: 'danger', text: msg }); return [msg, 'danger'];
    }, (card) => focusFirst(card, `${actSel('add-key')}[data-secret-key="${esc(k)}"]`, actSel('toggle-provider-guide')));
  };

  const schedulePoll = (p: string, sid: string): void => {
    stopPoll(p);
    if (!sig.aborted && api.getAuthStatus) authPolls.set(p, setTimeout(() => { authPolls.delete(p); void pollAuth(p, sid); }, 1200));
  };

  const pollAuth = async (p: string, sid: string): Promise<void> => {
    const cur = authSess.get(p);
    if (sig.aborted || !api.getAuthStatus || cur?.session_id !== sid || !isActive(cur)) return;
    if (isOffline()) { schedulePoll(p, sid); return; }
    try {
      // Omit ?refresh=1 on active polls; backend auto-refreshes setup once terminal.
      const res = await api.getAuthStatus(p, sig);
      if (sig.aborted || authSess.get(p)?.session_id !== sid) return;
      const sess = res.session;
      if (isActive(sess)) { authSess.set(p, sess); sync(); schedulePoll(p, sid); return; }
      const rg = resetGen;
      wipeAuth(p);
      await applyOrReload(res.setup);
      if (sig.aborted || rg !== resetGen) return;
      const rep = res.setup ?? findRep(p), st = sess?.state, g = sess?.guidance ?? res.guidance;
      if (st === 'completed' || (!sess && res.ok && rep && resolveDualTrack(rep).cli_access.authenticated)) {
        authNotices.set(p, { tone: 'success', text: sess?.message || res.message || 'CLI sign-in completed.' });
        toasts.emit({ title: `${p}: Signed in`, tone: 'ok', durationMs: 3200 });
      } else if (st === 'cancelled') {
        authNotices.set(p, { tone: 'info', text: sess?.message || 'CLI sign-in cancelled.' });
      } else {
        authNotices.set(p, { tone: 'danger', text: sess?.message || res.message || `CLI sign-in ${st === 'timed_out' ? 'timed out' : 'failed'}.`, ...(g ? { extra: g } : {}) });
      }
      sync();
    } catch (err) {
      if (sig.aborted) return;
      const st = errStatus(err);
      if (st === 401 || st === 403) { cache?.clear(st); reset(); return; }
      if (authSess.get(p)?.session_id === sid) schedulePoll(p, sid);
    }
  };

  const handleAuth = async (p: string, action: 'login' | 'device_login' | 'logout'): Promise<void> => {
    const bk = `a:${p}`, rg = resetGen;
    if (busy.has(bk) || sig.aborted || !api.startAuth) return;
    const rep = findRep(p), cli = rep ? resolveDualTrack(rep).cli_access : null;
    const isDev = action === DEV_LOGIN, isOut = action === 'logout';
    const cmd = (isDev ? cli?.device_login_cmd : isOut ? cli?.logout_cmd : cli?.login_cmd)?.join(' '), cs = cmd ? ` (${cmd})` : '';
    const lbl = isDev ? 'Start device code' : isOut ? 'Sign out' : 'Sign in';
    const title = isDev ? `Start ${p} device-code sign-in?` : isOut ? `Sign out of ${p} CLI?` : `Sign in to ${p} CLI?`;
    const desc = isOut ? `Runs declared CLI sign-out${cs}. Stored API keys stay intact.` : `Runs declared CLI ${isDev ? 'device-code ' : ''}sign-in${cs} with API keys scrubbed.`;
    if (!(await askConfirm(title, desc, lbl, isOut ? 'danger' : 'warn')) || sig.aborted || rg !== resetGen) return;
    if (isOut) wipeAuth(p);
    authNotices.delete(p);
    await runOp(p, bk, action, `${lbl} (${p})\u2026`, async (dead) => {
      const res = await api.startAuth!(p, { action, confirmed: true }, sig);
      if (dead()) return null;
      const sess = res.session;
      if (isActive(sess)) {
        if (!expanded.has(p)) { cancelRemote(p, sess.session_id); return null; }
        authSess.set(p, sess); schedulePoll(p, sess.session_id);
        return [isDev ? 'Device code ready' : 'CLI sign-in started', 'info'];
      }
      wipeAuth(p); await applyOrReload(res.setup); if (dead()) return null; receipts.delete(p);
      const ok = res.ok && (!sess || sess.state === 'completed'), g = sess?.guidance ?? res.guidance;
      const msg = sess?.message || res.message || (ok ? (isOut ? 'Signed out of CLI. Stored API keys stay intact.' : 'Signed in to CLI.') : `CLI ${action.replace('_', ' ')} failed.`);
      authNotices.set(p, { tone: ok ? 'success' : 'danger', text: msg, ...(!ok && g ? { extra: g } : {}) });
      return [msg, ok ? 'ok' : 'danger'];
    }, (err) => {
      wipeAuth(p);
      const msg = errMsg(err), g = (err as { guidance?: unknown } | null)?.guidance;
      authNotices.set(p, { tone: 'danger', text: msg, ...(isStr(g) && g.trim() ? { extra: g } : {}) });
      return [msg, 'danger'];
    }, (card) => {
      emitSummary();
      focusFirst(card, actSel('copy-auth-code'), actSel('cancel-auth'), actSel('cli-sign-in'), actSel('cli-device-login'), actSel('cli-sign-out'));
    });
  };

  const handleCancelAuth = (p: string): void => {
    const cur = authSess.get(p);
    if (!cur || sig.aborted) return;
    wipeAuth(p);
    void runOp(p, `a:${p}`, 'cancel', `Cancelling ${p} sign-in\u2026`, async (dead) => {
      if (!isOffline() && api.cancelAuth) {
        const res = await api.cancelAuth(p, cur.session_id, sig);
        if (!dead() && res.setup) applySetup(res.setup);
      }
      if (dead()) return null;
      authNotices.set(p, { tone: 'info', text: 'CLI sign-in cancelled.' });
      return ['CLI sign-in cancelled', 'info'];
    }, (err) => {
      authNotices.set(p, { tone: 'warning', text: `Cancelled locally (${errMsg(err)}).` });
      return ['Sign-in cancelled locally', 'warn'];
    }, (card) => focusFirst(card, actSel('cli-device-login'), actSel('cli-sign-in'), actSel('toggle-provider-guide')));
  };

  const handleMode = (p: string, next: ProviderCredentialMode): void => {
    const bk = `m:${p}`, rep = findRep(p);
    if (busy.has(bk) || sig.aborted || rejectOff('Switch credential mode') || !rep) return;
    if (normMode(modeOv.get(p) ?? rep.credential_mode) === next) return;
    const lbl = MODE_OPTIONS.find(([m]) => m === next)?.[1] ?? next;
    modeOv.set(p, next); cardErrors.delete(p);
    void runOp(p, bk, '1', `Switching ${p} to ${lbl}\u2026`, async (dead) => {
      if (opts.setCredentialMode) {
        if (!(await opts.setCredentialMode(p, next))) throw new Error(`Could not set mode to ${lbl}.`);
      } else if (api.setCredentialMode) await api.setCredentialMode(p, next, sig);
      else throw new Error('Credential mode unavailable.');
      if (dead()) return null;
      const gen = cancelFetch();
      try {
        const fresh = await api.listSetup(sig, { refresh: true });
        if (!dead() && gen === reqGen) setOverview(fresh);
      } catch {
        const cur = findRep(p);
        if (cur) { upsert(effRep(cur)); persist(); }
      }
      modeOv.delete(p);
      return [`${p}: mode set to ${lbl}`, 'ok'];
    }, (err) => {
      modeOv.delete(p); const msg = errMsg(err); cardErrors.set(p, msg); return [msg, 'danger'];
    }, (card) => focusFirst(card, `${actSel('set-credential-mode')}[data-mode="${next}"]`));
  };

  const handleVerify = (p: string, target: ProviderVerifyTarget): void => {
    const bk = `v:${p}`, rep = findRep(p);
    if (busy.has(bk) || sig.aborted || rejectOff('Verify') || !rep) return;
    void runOp(p, bk, target, `Verifying ${target === 'auth' ? 'CLI sign-in' : target === 'secret' ? 'API key' : 'CLI & API key'}\u2026`, async (dead) => {
      const res = await api.verifySetup(p, { target }, sig);
      if (dead()) return null;
      const tk = res.secret_key ?? rep.secrets?.[0]?.key, lit = tk ? drafts.get(sk(p, tk)) : undefined;
      const checks = res.checks?.map((c) => ({ ...c, message: stripLit(c.message, lit), ...(c.recovery ? { recovery: stripLit(c.recovery, lit) } : {}) }));
      const clean: ProviderVerifyResponse = {
        ...res, target: res.target ?? target, message: stripLit(res.message, lit),
        ...(res.recovery ? { recovery: stripLit(res.recovery, lit) } : {}), ...(checks ? { checks } : {}),
      };
      receipts.set(p, clean); applySetup(res.setup);
      if (res.ok) {
        if (target !== 'auth') {
          if (tk) { scrubDraft(p, tk); openEditors.delete(sk(p, tk)); }
          else { scrubDraft(p); delPfx(openEditors, `${p}\0`); }
        }
        return [clean.message || 'Verified', 'ok'];
      }
      const fa = checks?.find((c) => !c.ok && c.track === 'api') ?? (target !== 'auth' ? clean : undefined);
      const fk = fa?.secret_key ?? tk;
      if (fk && (REOPEN_STATUSES.has(fa?.status ?? res.status) || fa?.http_status === 400)) openEditors.add(sk(p, fk));
      return [clean.message || 'Verification failed', 'warn'];
    }, (err) => {
      const help = rep.onboarding?.docs_url, msg = isOffline() ? 'Offline. Reconnect and retry verifying.' : errMsg(err);
      receipts.set(p, { ok: false, plugin: p, status: 'network_error', target, latency_ms: 0, message: msg, recovery: 'Saved key and input were kept. Retry when ready.', ...(help ? { help_url: help } : {}) });
      return [msg, 'danger'];
    }, (card) => {
      const rec = receipts.get(p);
      focusFirst(card, rec && !rec.ok && rec.secret_key ? inpSel(rec.secret_key) : '', actSel(target === 'auth' ? 'verify-cli' : target === 'secret' ? 'verify-api' : 'verify-provider'), actSel('verify-provider'));
    });
  };

  const buildSecretBox = (r: ProviderSetupReport, cli: ProviderCliAccess, s: ProviderSecretStatus, step: ProviderStepView | undefined, count: number, off: boolean): HTMLElement => {
    const p = r.plugin, k = s.key, id = sk(p, k), kds = { secretKey: k }, upd = s.present;
    const open = openEditors.has(id) || (!upd && !cli.authenticated && !s.satisfied_by_auth && !cli.declared && (count === 1 || !s.optional));
    const saving = busy.has(`s:${id}`), deleting = busy.has(`d:${id}`), isBusy = saving || deleting, dis = isBusy || off;
    const isEnv = s.backend === ENV, from = s.shareable_from ? ` from ${s.shareable_from}` : '', notice = secNotices.get(id);
    const hasLbl = !!(s.label && s.label !== k);
    const right = div(
      P + 'row',
      s.grant_required && !upd && btn(saving ? 'Sharing\u2026' : `Share${from}`, 'secondary', 'grant-secret', () => { void handleSaveSecret(p, s, '', true); }, dis, kds),
      !open && btn(upd ? (isEnv ? 'Override in vault' : 'Update key') : 'Add API key', 'outline', upd ? 'update-key' : 'add-key', () => {
        if (upd) drafts.delete(id);
        openEditors.add(id); focusFirst(replaceCard(p), inpSel(k));
      }, dis, kds),
      upd && !isEnv && api.deleteSecret && btn(deleting ? 'Deleting\u2026' : 'Delete key', 'ghost', 'delete-secret', () => { void handleDeleteSecret(p, k); }, dis, kds),
    );
    const box = pdiv(
      'secret', { secretKey: k, part: 'provider-secret' },
      div(
        P + 'secret-head',
        div(
          P + 'tr',
          hasLbl && h('span', P + 'step-title', s.label),
          h('span', hasLbl ? `${P}key ${P}key-muted` : P + 'key', k),
          upd ? badge(`${isEnv ? 'Env' : 'Saved'} \u00b7 ${s.backend ? SOURCE_LABELS[s.backend] : 'saved'}`, isEnv ? 'info' : 'ok', 'secret-status')
            : s.grant_required ? badge('Shareable key available', 'info', 'secret-status')
            : (s.optional || s.satisfied_by_auth) && badge('Optional', 'neutral', 'secret-status'),
          upd && s.fingerprint && h('span', P + 'sub', s.fingerprint),
        ),
        right.children.length > 0 && right,
      ),
      notice && callout(notice.tone, { part: 'secret-notice' }, [span(notice.text), notice.extra && span(notice.extra, 'format-warning')]),
    );
    if (!open) return box;

    const instr = upd ? s.update_instructions || r.onboarding?.update_instructions || s.find_instructions : s.find_instructions || step?.body || s.description;
    if (instr) box.append(copy(instr, upd ? 'update-instructions' : 'find-instructions'));
    const cLink = link(s.help_url ?? step?.url ?? r.onboarding?.docs_url, (step?.secret_key === k ? step.url_label : '') || (upd ? 'Manage API keys' : 'Open API key console'), 'link', 'console-link');
    if (cLink) box.append(div(P + 'row', cLink));

    const hintEl = h('p', P + 'hint', undefined, { part: 'format-hint' });
    hintEl.setAttribute('aria-live', 'polite');
    const applyHint = (v: string): void => {
      const fb = checkKeyFormatHint(s, v);
      hintEl.hidden = !fb; hintEl.textContent = fb?.text ?? '';
      if (fb) hintEl.dataset['tone'] = fb.tone; else delete hintEl.dataset['tone'];
    };
    const inp = doc.createElement('imp-input') as ImpInput;
    inp.type = 'password'; inp.size = 'sm'; inp.disabled = dis;
    inp.placeholder = s.placeholder || `Paste ${upd ? 'replacement ' : ''}API key\u2026`;
    Object.assign(inp.dataset, { impSecret: '1', secret: '1', secretKey: k });
    inp.setAttribute('autocomplete', 'off');
    inp.setAttribute('aria-label', s.label || k);
    const init = drafts.get(id) ?? '';
    if (init) inp.value = init;
    applyHint(init);
    inp.addEventListener('imp-input', () => { if (inp.value) drafts.set(id, inp.value); else drafts.delete(id); applyHint(inp.value); });
    inp.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !dis) { ev.preventDefault(); void handleSaveSecret(p, s, inp.value); } });
    const canClose = upd || cli.declared || (count > 1 && !!s.optional);
    const close = (): void => { scrubDraft(p, k); openEditors.delete(id); focusFirst(replaceCard(p), `${actSel(upd ? 'update-key' : 'add-key')}[data-secret-key="${esc(k)}"]`); };
    if (canClose) onEsc(box, close);
    box.append(
      div(P + 'row', inp, btn(saving ? 'Saving\u2026' : upd ? 'Save new key' : 'Save key', 'primary', 'save-secret', () => { void handleSaveSecret(p, s, inp.value); }, dis, kds), canClose && btn('Cancel', 'ghost', 'cancel-secret', close, isBusy)),
      hintEl,
    );
    return box;
  };

  const trackShell = (pfx: string, title: string, active: boolean, stLbl: string, stTone: BadgeTone, ...kids: Kid[]): HTMLElement => {
    const el = h(
      'section', P + 'track', undefined, { part: `${pfx}-access-track`, active: String(active) },
      div(P + 'sb', h('h5', P + 'title', title), div(P + 'tr', badge(stLbl, stTone, `${pfx}-track-status`), active && badge('Active', 'ok', `${pfx}-track-active`))),
      ...kids,
    );
    el.setAttribute('aria-label', title);
    return el;
  };

  const buildCard = (raw: ProviderSetupReport): HTMLElement => {
    const r = effRep(raw), p = r.plugin, d = resolveDualTrack(r), { cli_access: cli, api_access: ap, effective_access: eff } = d;
    const meta = opts.getMeta?.(p) ?? null, title = formatProviderTitle(p, meta), st = computeProviderStatus(r);
    const isOpen = expanded.has(p), off = isOffline(), vCur = busy.get(`v:${p}`), vDis = !!vCur || off;
    const guideId = `${P}guide-${p.replace(/[^a-zA-Z0-9_-]/g, '-')}`, fr = r.onboarding?.freshness, docs = r.onboarding?.docs_url;
    let fb: ImpBadge | null = null;
    if (fr && (fr.stale || fr.status === 'stale')) {
      fb = badge(fr.last_verified ? `Guide stale \u00b7 ${fr.last_verified}` : 'Guide stale', 'warn', 'freshness-badge');
      fb.title = `Last verified ${fr.last_verified ?? 'unknown'} (>${fr.max_age_days}d ago).`;
    } else if (fr && (fr.status === 'missing' || fr.status === 'invalid')) {
      fb = badge('Unverified guide', 'neutral', 'freshness-badge');
    }
    const gBtn = r.enabled || isOpen ? btn(isOpen ? 'Hide' : r.state === 'ready' ? 'Manage' : 'Setup', 'ghost', 'toggle-provider-guide', () => setGuideOpen(p, !expanded.has(p))) : null;
    if (gBtn) { gBtn.setAttribute('aria-expanded', String(isOpen)); gBtn.setAttribute('aria-controls', guideId); }
    const sw = doc.createElement('imp-switch') as ImpSwitch;
    sw.checked = r.enabled; sw.disabled = busy.has(`t:${p}`) || off;
    Object.assign(sw.dataset, { action: 'toggle-provider', provider: p });
    sw.setAttribute('aria-label', `Enable ${title}`);
    sw.addEventListener('imp-change', () => { void handleToggle(p, sw.checked); });
    const cErr = cardErrors.get(p), errCo = cErr ? callout('danger', { part: 'provider-error' }, [span(cErr)]) : null;
    const card = h(
      'article', P + 'card', undefined,
      { provider: p, enabled: String(r.enabled), status: READY_CODES.has(st.code) ? 'ready' : st.code, accessStatus: st.code, effectiveAccess: eff },
      div(P + 'head', div(`${P}col ${P}info`, div(P + 'tr', h('h4', P + 'title', title), badge(st.label, st.tone, 'provider-status'), fb), h('p', P + 'sub', quietSubtitle(r, d, meta))), div(P + 'ctrls', gBtn, sw)),
      !isOpen && errCo,
    );
    if (!isOpen) return card;

    const steps = r.onboarding?.steps ?? [], stepOf = (k: ProviderStepKind) => steps.find((s) => s.kind === k);
    const badBins = (r.binaries ?? []).filter((b) => b.state !== 'ready');
    const inst = steps.length
      ? steps.find((s) => s.kind === 'install' && s.status !== 'complete' && s.status !== 'skipped')
      : badBins.length ? { id: 'install', kind: 'install' as const, title: 'Install CLI', body: r.next_action ?? '', status: 'action_required' as const } : undefined;
    const authStep = stepOf('auth'), secStep = stepOf('secret'), verStep = stepOf('verify');
    const hasBoth = cli.declared && ap.declared, curMode = normMode(d.credential_mode);
    const vBtn = (t: ProviderVerifyTarget, lbl: string, act: string, variant: ButtonVariant = 'ghost', ds?: Ds): ImpButton =>
      btn(vCur === t || (act === 'verify-provider' && vCur) ? VERIFYING : lbl, variant, act, () => handleVerify(p, t), vDis, ds);

    let modeBar: HTMLElement | null = null;
    if (hasBoth) {
      const mDis = busy.has(`m:${p}`) || off || !(opts.setCredentialMode || api.setCredentialMode);
      const seg = pdiv('seg', { part: 'credential-mode-selector' }, ...MODE_OPTIONS.map(([m, lbl]) => {
        const b = h('button', P + 'seg-btn', lbl, { action: 'set-credential-mode', mode: m });
        b.type = 'button'; b.disabled = mDis; b.setAttribute('aria-pressed', String(curMode === m));
        b.addEventListener('click', () => handleMode(p, m));
        return b;
      }));
      seg.setAttribute('role', 'group'); seg.setAttribute('aria-label', `Credential mode for ${p}`);
      const base = curMode === CLI_LOGIN ? 'CLI login scrubs API keys and bills your subscription.'
        : curMode === API_KEY ? 'API key uses metered billing only (no CLI fallback).'
        : 'Auto prefers stored API key, then active CLI login, then ambient env.';
      const tail = d.precedence_note ? ` ${d.precedence_note}`
        : curMode === 'auto' && cli.authenticated && ap.has_env_key && !ap.has_stored_key ? ' Ambient env key detected; active CLI login wins.' : '';
      modeBar = pdiv('box', { part: 'credential-mode-bar' }, div(P + 'sb', div(P + 'tr', h('span', P + 'step-title', 'Active access'), badge(`Active: ${trackLabel(eff)}`, eff === UNCONF ? 'warn' : 'ok', 'effective-access-badge')), seg), copy(base + tail, 'credential-mode-note'));
    }

    let cliTrack: HTMLElement | null = null;
    if (cli.declared) {
      const rawS = authSess.get(p), live = isActive(rawS) ? rawS : null, aCur = busy.get(`a:${p}`), aDis = !!aCur || off;
      const aNot = authNotices.get(p), recDev = !!(cli.device_auth_recommended && cli.has_device_login);
      const canAuth = !!api.startAuth, help = authStep?.body || cli.help, presets = extractPresetCliRows(r);
      let bodyEl: HTMLElement;
      if (live) {
        const ch = live.challenge;
        bodyEl = pdiv(
          'challenge', { part: 'auth-challenge', sessionState: live.state },
          h('span', P + 'step-title', `Complete ${live.effective_action === DEV_LOGIN ? 'device-code' : 'CLI'} sign-in`),
          live.message && copy(live.message),
          div(
            P + 'row',
            link(ch?.verification_url, 'Open sign-in page', 'link', 'auth-challenge-link'),
            ch?.user_code && h('code', P + 'code', ch.user_code, { part: 'auth-user-code' }),
            ch?.user_code && copyBtn(ch.user_code, 'device code', 'Copy code', 'secondary', 'copy-auth-code'),
            btn(aCur === 'cancel' ? 'Cancelling\u2026' : 'Cancel', 'ghost', 'cancel-auth', () => handleCancelAuth(p), aCur === 'cancel'),
          ),
        );
        bodyEl.setAttribute('role', 'status');
        onEsc(bodyEl, () => handleCancelAuth(p));
      } else {
        const devB = canAuth && cli.has_device_login && btn(aCur === DEV_LOGIN ? 'Starting\u2026' : 'Device code', recDev ? (cli.authenticated ? 'outline' : 'primary') : 'secondary', 'cli-device-login', () => { void handleAuth(p, DEV_LOGIN); }, aDis);
        bodyEl = div(
          P + 'row',
          recDev && devB,
          canAuth && cli.has_login && btn(aCur === 'login' ? 'Signing in\u2026' : cli.authenticated ? 'Re-authenticate' : 'Sign in', !cli.authenticated && !recDev ? 'primary' : 'outline', 'cli-sign-in', () => { void handleAuth(p, 'login'); }, aDis),
          !recDev && devB,
          canAuth && cli.authenticated && cli.has_logout && btn(aCur === 'logout' ? 'Signing out\u2026' : 'Sign out', 'ghost', 'cli-sign-out', () => { void handleAuth(p, 'logout'); }, aDis),
          vBtn('auth', 'Verify CLI', 'verify-cli'),
        );
      }
      cliTrack = trackShell(
        'cli', 'CLI Sign-In (Subscription)', eff === CLI_LOGIN,
        live ? 'Awaiting sign-in' : cli.authenticated ? 'CLI signed in' : 'Not signed in',
        live ? 'info' : cli.authenticated ? 'ok' : 'warn',
        help && copy(help),
        aNot && callout(aNot.tone, { part: 'auth-notice' }, [span(aNot.text), aNot.extra && span(aNot.extra)]),
        bodyEl,
        recDev && !live && h('p', P + 'hint', 'Remote/headless host \u2014 Device code recommended.', { part: 'device-auth-hint' }),
        cli.login_cmd?.length ? cmdRow(cli.login_cmd.join(' '), 'CLI sign-in command') : null,
        cli.device_login_cmd?.length ? cmdRow(cli.device_login_cmd.join(' '), 'device-code command') : null,
        presets.length > 0 && h('div', `${P}col ${P}g1`, undefined, { part: 'preset-cli-list' }, ...presets.map((pr) => pdiv(
          'preset', { presetBinary: pr.binary },
          div(P + 'tr', h('span', P + 'step-title', pr.name), h('span', `${P}key ${P}key-muted`, pr.binary), badge(pr.installed ? 'CLI installed' : 'Not installed', pr.installed ? 'ok' : 'neutral')),
          pr.command && cmdRow(pr.command, `${pr.name} login command`),
        ))),
        link(cli.docs_url ?? authStep?.url, authStep?.url_label || 'CLI sign-in docs'),
      );
    }

    const secs = r.secrets ?? [];
    const apiTrack = ap.declared && trackShell(
      'api', 'API Key (Metered)', eff === API_KEY,
      ap.configured ? (ap.has_stored_key ? 'API key saved' : 'API key (env)') : 'Not configured',
      ap.configured ? 'ok' : cli.authenticated ? 'neutral' : 'warn',
      ap.has_env_key && !ap.has_stored_key && copy(eff === CLI_LOGIN ? 'Ambient env API key detected, overridden by active CLI sign-in.' : 'Using ambient env API key. Save a vault key to manage it here.', 'ambient-env-note'),
      ...secs.map((s) => buildSecretBox(r, cli, s, secStep, secs.length, off)),
      cli.declared && secs.length > 0 && div(P + 'row', vBtn('secret', 'Verify API key', 'verify-api')),
    );

    const pTgt: ProviderVerifyTarget = hasBoth ? 'both' : cli.declared ? 'auth' : 'secret';
    const pBtn = vBtn(pTgt, hasBoth ? 'Verify both' : cli.declared ? 'Verify CLI' : 'Verify API key', 'verify-provider', r.state === 'ready' ? 'primary' : 'secondary', { verifyTarget: pTgt });
    if (vCur) pBtn.setAttribute('aria-busy', 'true');
    const rec = receipts.get(p);
    let recCo: ImpCallout | null = null;
    if (rec) {
      const [tone, heading] = VERIFY_TITLES[rec.status] ?? V_FAIL;
      recCo = callout(
        tone, { part: 'verify-receipt', status: rec.status, ...(rec.target ? { target: rec.target } : {}) },
        [
          span(`${rec.message}${rec.latency_ms > 0 ? ` (${rec.latency_ms} ms)` : ''}`),
          rec.checks?.length ? h('ul', P + 'checks', undefined, { part: 'verify-checks' }, ...rec.checks.map((ck) => h(
            'li', P + 'tr', undefined, { track: ck.track ?? 'api', ok: String(ck.ok) },
            badge(`${ck.track === 'cli' ? 'CLI' : ck.secret_key || 'API key'}: ${ck.ok ? 'OK' : 'Failed'}`, ck.ok ? 'ok' : 'danger', 'verify-check-badge'),
            span(ck.message),
          ))) : null,
          rec.recovery && span(rec.recovery),
          !rec.ok && link(rec.help_url ?? docs, 'Open provider console', 'tlink', 'verify-help-link'),
        ],
        heading,
      );
      recCo.setAttribute('role', 'status');
    }

    const foot = div(P + 'foot', fr?.last_verified && span(`Instructions verified ${fr.last_verified}`), link(docs, 'Official docs', 'tlink', 'docs-link'));
    const guide = pdiv(
      'guide', { part: 'provider-guide' },
      errCo,
      off && h('p', P + 'hint', `Offline \u2014 actions disabled (${PROVIDER_OFFLINE_CODE}).`, { part: 'offline-note', code: PROVIDER_OFFLINE_CODE, tone: 'warn' }),
      inst && pdiv(
        'box', { part: 'install-section', stepKind: 'install' },
        h('h5', P + 'step-title', inst.title),
        inst.body && copy(inst.body),
        ...badBins.map((b) => {
          const rc = b.install_recipes?.find((x) => x.prerequisite_present) ?? b.install_recipes?.[0];
          return rc?.command && cmdRow(rc.command, `${b.name} install command`);
        }),
        link(inst.url ?? docs, inst.url_label || 'Open documentation'),
      ),
      modeBar,
      (cliTrack || apiTrack) && pdiv('tracks', { part: 'provider-tracks' }, cliTrack, apiTrack),
      pdiv('box', { part: 'verify-section', stepKind: 'verify' }, verStep?.body && copy(verStep.body), div(P + 'row', pBtn), recCo),
      foot.children.length > 0 && foot,
    );
    guide.id = guideId;
    onEsc(guide, () => setGuideOpen(p, false));
    card.append(guide);
    return card;
  };

  const emitSummary = (matched = lastMatched): void => {
    lastMatched = matched;
    if (!opts.onSummaryChange) return;
    const enabled = providers.filter((p) => p.enabled).length;
    const k = `${providers.length}:${enabled}:${matched}:${loaded ? 1 : 0}`;
    if (k !== lastSumKey) { lastSumKey = k; opts.onSummaryChange({ total: providers.length, enabled, matched, loaded }); }
  };

  const sync = (): void => {
    const prevVis = !section.hidden, { query, modifiedOnly, section: sf } = opts.getFilter();
    const skey = sf.trim().toLowerCase(), off = isOffline();
    const matched = filterProviders(providers, query, modifiedOnly, sf, opts.getMeta);
    const showEmpty = !modifiedOnly && (EXPLICIT_SECTIONS.has(skey) || (!!opts.container && !query.trim() && !skey));
    const vis = matched.length > 0 || (showEmpty && (!loaded || loading || loadError !== null || !providers.length));
    section.hidden = !vis;
    refreshBtn.disabled = loading || off;
    emitSummary(matched.length);
    const open = opts.isExpanded ? opts.isExpanded() : true;

    if (vis && open) {
      if (BROAD_SECTIONS.has(skey)) lastAutoSec = '';
      else if (matched.length === 1 && skey !== lastAutoSec) {
        lastAutoSec = skey;
        if (matched[0]!.enabled) expanded.add(matched[0]!.plugin);
      }
      if (loading && !loaded) {
        loadingEl.hidden = !loadingShown;
        if (!loadingShown && loadingTimer === null && !sig.aborted) {
          loadingTimer = setTimeout(() => {
            loadingTimer = null;
            if (!sig.aborted && loading && !loaded) { loadingShown = true; loadingEl.hidden = false; }
          }, LOADING_DELAY_MS);
        }
        stateCard.hidden = list.hidden = true;
      } else {
        stopLoadTimer(); loadingEl.hidden = true;
        const isErr = !!loadError && !providers.length;
        if (isErr || !matched.length) {
          stateCard.hidden = !isErr && !loaded;
          stateCard.kind = isErr ? (off ? 'offline' : 'error') : 'empty';
          stateCard.title = isErr ? (off ? 'Offline' : 'Could not load providers') : 'No provider plugins found';
          stateCard.description = isErr ? loadError! : 'Install a provider plugin declaring setup metadata.';
          retryBtn.hidden = !isErr; list.hidden = true;
        } else {
          stateCard.hidden = true; list.hidden = false;
          const act = doc.activeElement, ids = new Set(matched.map((p) => p.plugin));
          for (const [id, el] of [...cardEls]) if (!ids.has(id)) { cardEls.delete(id); cardSigs.delete(id); el.remove(); }
          matched.forEach((p, i) => {
            const cs = cardSig(p, off), prev = cardEls.get(p.plugin);
            let node = prev;
            if (!prev || cardSigs.get(p.plugin) !== cs) {
              if (prev) captureDrafts(p.plugin, prev);
              const fk = prev && act && prev.contains?.(act) ? act.closest?.<HTMLElement>('imp-input[data-secret-key]')?.dataset['secretKey'] : null;
              node = buildCard(p);
              cardEls.set(p.plugin, node); cardSigs.set(p.plugin, cs);
              if (prev?.parentNode === list) prev.replaceWith(node);
              if (fk) focusFirst(node, inpSel(fk));
            }
            const cur = list.children[i] ?? null;
            if (cur !== node) list.insertBefore(node!, cur);
          });
        }
      }
    } else {
      if (!open && authSess.size) {
        for (const p of [...authSess.keys()]) {
          wipeAuth(p, true); cardSigs.delete(p);
          for (const ch of cardEls.get(p)?.querySelectorAll('[data-part="auth-challenge"]') ?? []) ch.remove();
        }
      }
      if (!loading || loaded) { stopLoadTimer(); loadingEl.hidden = true; }
    }
    if (prevVis !== vis) opts.onVisibilityChange?.(vis);
  };

  const wipeAll = (): void => { stopPoll(); for (const c of ephemeral) c.clear(); };

  const refresh = async (rOpts?: { readonly force?: boolean }): Promise<void> => {
    if (sig.aborted) return;
    if (isOffline()) { if (!loaded) loadError = 'Reconnect to load provider setup.'; sync(); return; }
    const gen = cancelFetch(), ac = (fetchAc = new AbortController()), onAb = (): void => ac.abort();
    sig.addEventListener('abort', onAb, { once: true });
    loading = true; sync();
    try {
      const res = rOpts?.force ? await api.listSetup(ac.signal, { refresh: true }) : await api.listSetup(ac.signal);
      if (sig.aborted || gen !== reqGen) return;
      loaded = true; loadError = null; setOverview(res);
    } catch (err) {
      if (sig.aborted || gen !== reqGen) return;
      const st = errStatus(err);
      if (st === 401 || st === 403) {
        wipeAll(); providers = []; storeMeta = undefined; list.replaceChildren(); cache?.clear(st);
      }
      loadError = errMsg(err); loaded = true;
    } finally {
      sig.removeEventListener('abort', onAb);
      if (gen === reqGen && !sig.aborted) { fetchAc = null; loading = false; sync(); }
    }
  };

  const reset = (): void => {
    resetGen++; cancelFetch(); stopLoadTimer(); toasts.clear(); wipeAll();
    expanded.clear(); cardErrors.clear(); busy.clear();
    providers = []; storeMeta = undefined; loaded = false; loadError = null; lastAutoSec = '';
    list.replaceChildren(); sync();
  };

  sig.addEventListener('abort', () => { stopLoadTimer(); cancelFetch(); toasts.clear(); wipeAll(); }, { once: true });

  const seeded = cache ? sanitizeProviderSetupForCache(cache.peek()) : null;
  if (seeded) { providers = sortProviders(seeded.plugins); storeMeta = seeded.secret_store; loaded = true; }
  sync();
  void refresh();
  return { sync, refresh, reset, isVisible: () => !section.hidden };
}
