// Lazy, 100% declarative dual-track harness-provider onboarding (CLI sign-in + API key) for Settings.
// Every label, step, URL, prefix, hint, command, and instruction comes from GET /api/plugins/setup.
import {type BadgeTone, defineBadge, type ImpBadge} from '@imp/components/badge';
import {type ButtonVariant, defineButton, type ImpButton} from '@imp/components/button';
import {type CalloutTone, defineCallout, type ImpCallout} from '@imp/components/callout';
import {confirmGate, defineConfirmGate} from '@imp/components/confirm_gate';
import {defineInput, type ImpInput} from '@imp/components/input';
import {anchorCollapsedStickyHeader} from '@imp/components/section';
import {ImpSheet} from '@imp/components/sheet';
import {defineStateCard, type ImpStateCard} from '@imp/components/state_card';
import {defineSwitch, type ImpSwitch} from '@imp/components/switch';
import {createWorkingToasts, toast} from '@imp/components/toast';
import {copyText} from '@imp/core/format';
import type {ImpClient} from '@imp/core/host/client';
import {LOADING_DELAY_MS} from '@imp/core/motion';
import type * as ProfileSettingsModule from './profile_settings';
import type {
  MountedCompactProfileFields,
  ProfileSettingsApi,
  UserProfileSnapshot,
} from './profile_settings';

/** Canonical Settings section ID for harness and model provider onboarding. */
export const PROVIDERS_SECTION_ID = 'providers' as const;
/** Offline error code surfaced when OneWay mutations are attempted offline. */
export const PROVIDER_OFFLINE_CODE = 'E_OFFLINE_ONE_WAY' as const;
/** Canonical lowercase RFC 9180 HPKE algorithm ID (`specs/cloud.md` §4.3). */
export const ENC_ALG_HPKE_P256_AES256GCM = 'hpke-p256-hkdf-sha256-aes256gcm' as const;
/** RFC 9180 HPKE `info` domain string for volatile host-seal envelopes. */
export const HPKE_HOST_SEAL_INFO = 'imp-host-seal-v1' as const;
/** Store node ID publishing the host's volatile boot-scoped P-256 public key. */
export const HOST_SEAL_KEY_NODE_ID = 'system:host_seal_key' as const;
/** Sole principal permitted to publish `system:host_seal_key`. */
export const HOST_SEAL_KEY_WRITER_PRINCIPAL = 'agent:lead' as const;
/** Direct-Store `agent_command` op for HPKE-sealed API-key writes. */
export const OP_SETUP_SECRET_SET_SEALED = 'setup.secret_set_sealed' as const;
/** Direct-Store `agent_command` op for HPKE-sealed OAuth callback / OOB code delivery. */
export const OP_SETUP_AUTH_CALLBACK_SEALED = 'setup.auth_callback_sealed' as const;
/** Maximum forward freshness window for HPKE-sealed envelopes (60 s). */
export const SEALED_ENVELOPE_MAX_TTL_MS = 60_000;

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
  | 'awaiting_callback'
  | 'awaiting_code'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'timed_out';
/** Browser challenge delivery mode for managed CLI authentication (`specs/cloud.md` §4.3). */
export type ProviderAuthCallbackMode = 'device_code' | 'loopback_url' | 'oob_code';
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
  readonly door?: 'read' | 'two_way' | 'one_way';
  readonly requires_terminal?: boolean;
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
  readonly door?: 'read' | 'two_way' | 'one_way';
  readonly requires_terminal?: boolean;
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
  readonly callback_mode?: ProviderAuthCallbackMode;
  /** Display-only origin hint, e.g. `http://localhost:54545`. */
  readonly expected_callback_origin?: string;
  /** Exact bound callback path, e.g. `/callback` or `/oauth2callback`. */
  readonly expected_callback_path?: string;
  /** Remaining callback paste attempts before session burn (starts at 3). */
  readonly remaining_attempts?: number;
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

/** Write-only request body for `POST /api/plugins/{name}/setup/auth/callback` (`<= 8 KiB`). */
export interface ProviderAuthCallbackRequest {
  readonly session_id: string;
  readonly callback_url?: string;
  readonly authorization_code?: string;
  readonly confirmed: boolean;
}

/** Plaintext-free response payload for `POST /api/plugins/{name}/setup/auth/callback`. */
export interface ProviderAuthCallbackResponse {
  readonly ok: boolean;
  readonly pending?: boolean;
  readonly plugin: string;
  readonly session?: ProviderAuthSessionView;
  readonly message?: string;
  readonly verify?: ProviderVerifyResponse;
  readonly setup?: ProviderSetupReport;
}

/** Public key record published to `system:host_seal_key` (`visibility:owner_only`). */
export interface HostSealPublicKey {
  readonly key_id: string;
  readonly boot_id: string;
  readonly alg: string;
  /** Base64url (no padding) 65-byte uncompressed SEC1 NIST P-256 public key. */
  readonly public_key_b64: string;
  readonly expires_at_ms: number;
}

/** Wire envelope produced by RFC 9180 HPKE Base sealing against `HostSealPublicKey`. */
export interface HostSealEnvelope {
  readonly key_id: string;
  readonly alg: typeof ENC_ALG_HPKE_P256_AES256GCM;
  readonly enc_b64: string;
  readonly ciphertext_b64: string;
}

/** Context segments bound into the canonical NUL-delimited host-seal AAD. */
export interface HostSealAadContext {
  readonly storeUid: string;
  readonly keyId: string;
  readonly clientOpId: string;
  readonly op: string;
}

/** Plaintext payload sealed inside `setup.auth_callback_sealed` (never persisted to Store). */
export interface SealedAuthCallbackPayload {
  readonly plugin: string;
  readonly session_id: string;
  readonly callback_url?: string;
  readonly authorization_code?: string;
  readonly confirmed: boolean;
  readonly exp_ms: number;
  readonly nonce: string;
}

/** Secret-free client-side validation result for Path C loopback URL / OOB code paste. */
export interface AuthCallbackValidation {
  readonly ok: boolean;
  readonly tone: 'ok' | 'warn';
  readonly mode: 'loopback_url' | 'oob_code';
  readonly code?: string;
  readonly text: string;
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

/** Origin of a model entry exposed by a provider setup report. */
export type ProviderModelSource = 'builtin' | 'configured' | 'discovered' | 'custom';

/** Plaintext-free model entry surfaced by a provider setup report. */
export interface ProviderModelEntry {
  readonly id: string;
  readonly label: string;
  readonly source: ProviderModelSource;
  readonly enabled?: boolean;
  readonly is_default?: boolean;
  readonly is_active_default?: boolean;
}

/** Non-secret custom ACP command configuration for the Generic ACP provider section. */
export interface ProviderCustomCommandView {
  readonly command?: string;
  readonly args?: readonly string[];
  readonly child_env?: Readonly<Record<string, string>>;
}

/** Action requested by `setup.models`. */
export type ProviderModelsAction = 'add' | 'remove' | 'refresh' | 'set_default' | 'toggle';

/** Request payload for `ProviderSetupApi.updateModels`. */
export interface ProviderModelsRequest {
  readonly action: ProviderModelsAction;
  readonly model?: string;
  readonly label?: string;
  readonly enabled?: boolean;
}

/** Response returned by `ProviderSetupApi.updateModels`. */
export interface ProviderModelsResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly action: ProviderModelsAction;
  readonly model?: string;
  readonly active_default_model?: string;
  readonly discovered_count?: number;
  readonly note?: string;
  readonly setup?: ProviderSetupReport;
}

/** Per-plugin readiness and onboarding report from `GET /api/plugins/setup`. */
export interface ProviderSetupReport {
  readonly plugin: string;
  readonly display_name?: string;
  readonly sort_order?: number;
  readonly transport?: string;
  readonly backing_plugin?: string;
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
  readonly custom_command?: ProviderCustomCommandView;
  readonly models?: readonly ProviderModelEntry[];
  readonly models_exposed?: boolean;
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

/** Optional activation receipt returned by `setup.toggle_plugin`. */
export interface ProviderToggleResponse {
  readonly ok: boolean;
  readonly plugin?: string;
  readonly enabled?: boolean;
  readonly hot_reloaded?: boolean;
  readonly activation?: 'hot_reloaded' | 'saved_for_next_run';
  readonly active_default_model?: string | null;
  readonly setup?: ProviderSetupReport;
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
  submitAuthCallback?(
    plugin: string,
    req: ProviderAuthCallbackRequest,
    signal?: AbortSignal,
  ): Promise<ProviderAuthCallbackResponse>;
  cancelAuth?(plugin: string, sessionId?: string, signal?: AbortSignal): Promise<ProviderAuthResponse>;
  verifySetup(
    plugin: string,
    secretKeyOrOpts?: string | ProviderVerifyOptions,
    signal?: AbortSignal,
  ): Promise<ProviderVerifyResponse>;
  setCredentialMode?(plugin: string, mode: ProviderCredentialMode, signal?: AbortSignal): Promise<void>;
  setCustomCommand?(plugin: string, cfg: ProviderCustomCommandView, signal?: AbortSignal): Promise<void>;
  updateModels?(plugin: string, req: ProviderModelsRequest, signal?: AbortSignal): Promise<ProviderModelsResponse>;
  togglePlugin(plugin: string, enabled: boolean, signal?: AbortSignal): Promise<ProviderToggleResponse | void>;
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

/** Storage key recording dismissal or completion of the 3-step first-run onboarding sheet. */
export const FIRST_RUN_ONBOARDING_KEY = 'imp-ui-v2:firstRunOnboardingDone' as const;
/** Storage key persisting the user's chosen first-run update policy. */
export const UPDATE_POLICY_STORAGE_KEY = 'imp-ui-v2:updatePolicy' as const;

/** User-facing update policy selected in Step 2 of first-run onboarding. */
export type UpdatePolicy = 'prompt' | 'auto_idle' | 'manual';
/** Step index in the 3-step first-run onboarding sheet. */
export type FirstRunOnboardingStep = 1 | 2 | 3;
/** Minimal storage interface for onboarding persistence. */
export type OnboardingStorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

/** Ordered step metadata for the 3-step first-run onboarding flow. */
export const FIRST_RUN_ONBOARDING_STEPS: readonly { readonly step: FirstRunOnboardingStep; readonly label: string }[] = [
  { step: 1, label: 'Provider' },
  { step: 2, label: 'Updates' },
  { step: 3, label: 'Ready' },
];

/** Plain-language update policy choices mapped onto `[upgrade]` settings. */
export const UPDATE_POLICY_OPTIONS: readonly {
  readonly id: UpdatePolicy;
  readonly title: string;
  readonly description: string;
  readonly badge?: string;
}[] = [
  {
    id: 'prompt',
    title: 'Ask before updating',
    description: 'Show a calm notice when updates are ready. Nothing restarts until you confirm.',
    badge: 'Recommended',
  },
  {
    id: 'auto_idle',
    title: 'Auto-update when idle',
    description: 'Check automatically and apply updates only when no chats are actively running.',
  },
  {
    id: 'manual',
    title: 'Manual checks only',
    description: 'Skip background checks. Update whenever you click Check Now in Settings.',
  },
];

/** Shared persistence & navigation hooks for the 3-step first-run onboarding sheet. */
export interface FirstRunOnboardingConfig {
  readonly storage?: OnboardingStorageLike | null;
  readonly storageKey?: string;
  readonly policyStorageKey?: string;
  readonly initialPolicy?: UpdatePolicy;
  readonly getUpdatePolicy?: () => UpdatePolicy | undefined;
  readonly onSaveUpdatePolicy?: (policy: UpdatePolicy) => Promise<boolean | void> | boolean | void;
  readonly onOpenUpdates?: () => void;
  readonly onOpenRemoteAccess?: () => void;
  readonly onOpenCloudLauncher?: () => void;
  readonly onTryDemo?: () => void;
  readonly onComplete?: (result: { readonly policy: UpdatePolicy; readonly connectedProvider: string | null }) => void;
  readonly onDismiss?: () => void;
  readonly autoOpenFirstRun?: boolean;
  readonly isReadOnly?: () => boolean;
  /** Optional lazy resolver for the caller's canonical `human:<id>` profile API (Step 3 setup). */
  readonly getProfileApi?: () => Promise<ProfileSettingsApi | null> | ProfileSettingsApi | null;
  /** Optional viewer label used as the avatar fallback and solo `human:owner` alias. */
  readonly getProfileViewer?: () => string;
  /** Invoked after Step 3 persists the user's profile so Settings cues stay in sync. */
  readonly onProfileSaved?: (snap: UserProfileSnapshot) => void;
}

/** Options passed to `mountFirstRunOnboardingSheet`. */
export interface FirstRunOnboardingOptions extends FirstRunOnboardingConfig {
  readonly api: ProviderSetupApi;
  readonly initialProviders?: readonly ProviderSetupReport[];
  readonly getMeta?: (plugin: string) => ProviderMeta | null;
  readonly setEnabled?: (plugin: string, enabled: boolean) => Promise<boolean | ProviderToggleResponse>;
  readonly isOffline?: () => boolean;
  readonly onProviderChanged?: (report: ProviderSetupReport) => void;
  readonly signal: AbortSignal;
}

/** Handle controlling a mounted 3-step first-run onboarding sheet. */
export interface MountedFirstRunOnboarding {
  readonly element: ImpSheet;
  open(step?: FirstRunOnboardingStep): void;
  close(reason?: 'dismiss' | 'complete'): void;
  setStep(step: FirstRunOnboardingStep): void;
  getStep(): FirstRunOnboardingStep;
  getPolicy(): UpdatePolicy;
  isOpen(): boolean;
  dispose(): void;
}

/** Configuration passed when mounting the provider onboarding section. */
export interface ProviderOnboardingOptions {
  readonly api: ProviderSetupApi;
  readonly cache?: ProviderSetupCache;
  readonly getFilter: () => { readonly query: string; readonly modifiedOnly: boolean; readonly section: string };
  readonly isOffline: () => boolean;
  readonly getMeta?: (plugin: string) => ProviderMeta | null;
  readonly setEnabled: (plugin: string, enabled: boolean) => Promise<boolean | ProviderToggleResponse>;
  readonly setCredentialMode?: (plugin: string, mode: ProviderCredentialMode) => Promise<boolean>;
  /** Clears active Settings filters/section (when inside `container`) or opens Settings -> Providers (when embedded). */
  readonly onOpenSettings?: () => void;
  readonly onVisibilityChange?: (visible: boolean) => void;
  readonly container?: HTMLElement;
  readonly isExpanded?: () => boolean;
  readonly onSummaryChange?: (summary: ProviderOnboardingSummary) => void;
  readonly onboarding?: FirstRunOnboardingConfig;
  readonly signal: AbortSignal;
}

/** Handle controlling a mounted provider onboarding section. */
export interface MountedProviderOnboarding {
  sync(): void;
  refresh(opts?: { readonly force?: boolean }): Promise<void>;
  reset(): void;
  isVisible(): boolean;
  openOnboarding(step?: FirstRunOnboardingStep): MountedFirstRunOnboarding | null;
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
interface Notice { readonly tone: CalloutTone; readonly text: string; readonly extra?: string; readonly output?: readonly string[]; }
type Rec = Record<string, unknown>;
type ToastTone = 'ok' | 'warn' | 'danger' | 'info';

const mkSet = (s: string): Set<string> => new Set(s.split(' '));
const EXPLICIT_SECTIONS = mkSet(`${PROVIDERS_SECTION_ID} provider packages package agent-runtimes agent_runtimes onboarding`);
const BROAD_SECTIONS = new Set(['', ...EXPLICIT_SECTIONS, ...mkSet('plugins models runtimes setup')]);
const SEARCH_TERMS = 'providers packages harness runtimes api keys secrets onboarding setup verify plugins models auth credential';
const SETUP_STATES = mkSet('ready needs_binary outdated needs_auth needs_secret error');
const SECRET_BACKENDS = mkSet('keychain vault environment');
const AUTH_SOURCES = new Set(['cli_auth', ...SECRET_BACKENDS]);
const CREDENTIAL_MODES = mkSet('auto cli_login api_key subscription enterprise');
const EFFECTIVE_ACCESSES = mkSet('cli_login api_key unconfigured');
const STEP_KINDS = mkSet('detect install auth secret verify');
const STEP_STATUSES = mkSet('complete skipped action_required optional pending');
const FRESH_STATUSES = mkSet('fresh stale future missing invalid');
const VALIDATE_KINDS = mkSet('http_get auth_probe rpc');
const MODEL_SOURCES = mkSet('builtin configured discovered custom');
const ENV_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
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
section.imp-wb-prov{container-type:inline-size;inline-size:100%;box-sizing:border-box;content-visibility:visible;contain-intrinsic-size:none}
.imp-wb-prov .imp-wb-settings-sec{content-visibility:visible;contain-intrinsic-size:none}
.imp-wb-prov .imp-wb-settings-sec,.imp-wb-prov-guide{gap:var(--imp-space-3)}
.imp-wb-prov-col,.imp-wb-prov-card,.imp-wb-prov-guide,.imp-wb-prov-box,.imp-wb-prov-track,.imp-wb-prov-challenge,.imp-wb-prov-secret,.imp-wb-prov-preset,.imp-wb-prov-checks,.imp-wb-prov-rb{display:flex;flex-direction:column;min-inline-size:0;gap:var(--imp-space-2)}
.imp-wb-prov-card{gap:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);overflow:clip;scroll-margin-block-end:var(--imp-space-2)}
.imp-wb-prov-card[data-imp-sticky-section]{overflow:visible}
.imp-wb-prov-card[data-imp-sticky-section]>.imp-wb-prov-head{--_sticky-bg:var(--imp-surface-1);padding-block:var(--imp-space-2);border-start-start-radius:calc(var(--imp-radius-md) - var(--imp-border-width));border-start-end-radius:calc(var(--imp-radius-md) - var(--imp-border-width))}
.imp-wb-prov-card[data-imp-sticky-section]>.imp-wb-prov-head .imp-wb-prov-sub{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.imp-wb-prov-card[data-imp-sticky-section]>.imp-wb-prov-head[data-imp-sticky-stuck='true']{border-radius:0}
.imp-wb-prov-card[data-imp-sticky-section]>.imp-wb-prov-head[data-imp-sticky-stuck='true'][data-imp-sticky-trail]::before{content:none}
.imp-wb-prov-card[data-imp-sticky-section]>.imp-wb-prov-guide{border-end-start-radius:calc(var(--imp-radius-md) - var(--imp-border-width));border-end-end-radius:calc(var(--imp-radius-md) - var(--imp-border-width))}
.imp-wb-prov-card[data-enabled='true']{border-color:var(--imp-border)}
.imp-wb-prov-card:is([data-status='ready'],[data-status='auto_detected']){border-color:color-mix(in oklab,var(--imp-ok) 34%,var(--imp-border-subtle))}
.imp-wb-prov-card:is([data-status='needs_key'],[data-status='needs_auth'],[data-status='needs_cli']){border-color:color-mix(in oklab,var(--imp-warn) 34%,var(--imp-border-subtle))}
.imp-wb-prov-card[data-status='error']{border-color:color-mix(in oklab,var(--imp-danger) 40%,var(--imp-border-subtle))}
.imp-wb-prov-head,.imp-wb-prov-row,.imp-wb-prov-tr,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-cmd,.imp-wb-prov-foot,.imp-wb-prov-ctrls{display:flex;align-items:center;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-row,.imp-wb-prov-tr,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-foot{flex-wrap:wrap}
.imp-wb-prov-head,.imp-wb-prov-sb,.imp-wb-prov-secret-head,.imp-wb-prov-cmd,.imp-wb-prov-foot{justify-content:space-between}
.imp-wb-prov-head{gap:var(--imp-space-3);padding:var(--imp-space-3)}
.imp-wb-prov-info{gap:var(--imp-space-0h);flex:1 1 auto}
.imp-wb-prov-tr{row-gap:var(--imp-space-1)}
.imp-wb-prov-ctrls{flex:0 0 auto}
.imp-wb-prov imp-badge,.imp-wb-ob-sheet imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box}
.imp-wb-prov-title,.imp-wb-prov-step-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);line-height:var(--imp-lh-heading);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-step-title{font-weight:var(--imp-fw-medium)}
.imp-wb-prov-sub,.imp-wb-prov-copy,.imp-wb-prov-hint{margin:0;font-size:var(--imp-fs-xs);line-height:var(--imp-lh-prose);color:var(--imp-fg-muted);overflow-wrap:anywhere}
:is(.imp-wb-prov-copy,.imp-wb-prov-rb) code{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);color:var(--imp-on-literal-soft);background-color:var(--imp-literal-soft);border:var(--imp-border-width) solid color-mix(in oklab,var(--imp-literal) 24%,var(--imp-border-subtle));border-radius:var(--imp-radius-xs);padding-inline:var(--imp-space-1);overflow-wrap:anywhere}
.imp-wb-prov-hint[data-tone='warn']{color:var(--imp-on-warn-soft)}
.imp-wb-prov-hint[data-tone='ok']{color:var(--imp-on-ok-soft)}
.imp-wb-prov-guide{padding:var(--imp-space-3);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-2)}
.imp-wb-prov-box{padding:0;background:transparent}
.imp-wb-prov-box+.imp-wb-prov-box,.imp-wb-prov-tracks+.imp-wb-prov-box{padding-block-start:var(--imp-space-3);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-prov-track{padding:var(--imp-space-3);border:var(--imp-border-width) solid transparent;border-radius:var(--imp-radius-sm);background:var(--imp-surface-1)}
.imp-wb-prov-track[data-active='true']{border-color:color-mix(in oklab,var(--imp-ok) 36%,var(--imp-border-subtle));background:color-mix(in oklab,var(--imp-ok) 4%,var(--imp-surface-1))}
.imp-wb-prov-secret{padding:var(--imp-space-2) 0 0;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:transparent}
.imp-wb-prov-preset{gap:var(--imp-space-1);padding:var(--imp-space-2);border-radius:var(--imp-radius-xs);background:var(--imp-surface-2)}
.imp-wb-prov-challenge,.imp-wb-prov-cmd,.imp-wb-prov-seg{border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1)}
.imp-wb-prov-challenge{padding:var(--imp-space-2) var(--imp-space-3);border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft)}
.imp-wb-prov-cmd{background:var(--imp-surface-2);border-radius:var(--imp-radius-xs);padding:var(--imp-space-1) var(--imp-space-2)}
.imp-wb-prov-code{border-radius:var(--imp-radius-xs);padding:var(--imp-space-1) var(--imp-space-2)}
.imp-wb-prov-tracks{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,18rem),1fr));gap:var(--imp-space-3);min-inline-size:0}
.imp-wb-prov-seg{display:inline-flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-0h);padding:var(--imp-space-0h);max-inline-size:100%;background:var(--imp-surface-3)}
.imp-wb-prov-seg-btn{appearance:none;border:var(--imp-border-width) solid transparent;background:transparent;color:var(--imp-fg-muted);font-family:inherit;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);min-block-size:var(--imp-control-xs);padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-xs);cursor:pointer;white-space:nowrap;touch-action:manipulation;box-sizing:border-box}
.imp-wb-prov-seg-btn[aria-pressed='true']{background:var(--imp-surface-1);color:var(--imp-fg);box-shadow:var(--imp-shadow-1)}
.imp-wb-prov-seg-btn:disabled{opacity:1;color:var(--imp-fg-subtle);cursor:not-allowed}
.imp-wb-prov-seg-btn[aria-pressed='true']:disabled{background:var(--imp-surface-2);color:var(--imp-fg-muted);border-color:var(--imp-border-subtle);box-shadow:none}
.imp-wb-prov-key,.imp-wb-prov-code,.imp-wb-prov-cmd>code{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-card[data-enabled='false'] .imp-wb-prov-title,.imp-wb-prov-key-muted{color:var(--imp-fg-muted)}
.imp-wb-prov-code{font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);letter-spacing:.06em;background:var(--imp-surface-1);border:var(--imp-border-width) solid var(--imp-border)}
.imp-wb-prov-cmd>code{overflow-x:auto;overscroll-behavior-x:contain;-webkit-overflow-scrolling:touch;white-space:nowrap;min-inline-size:0;flex:1 1 auto}
.imp-wb-prov-out{margin:var(--imp-space-1) 0 0;padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-xs);background:var(--imp-surface-2);border:var(--imp-border-width) solid var(--imp-border-subtle);font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);color:var(--imp-fg);white-space:pre-wrap;overflow-wrap:anywhere;max-block-size:10rem;overflow-y:auto}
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
.imp-wb-prov-models{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:var(--imp-space-1);min-inline-size:0}
.imp-wb-prov-model{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:var(--imp-space-1) var(--imp-space-2);min-inline-size:0;min-block-size:var(--imp-control-sm);padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-xs);background:var(--imp-surface-1)}
.imp-wb-prov-model-main{display:flex;align-items:center;flex-wrap:wrap;gap:var(--imp-space-1) var(--imp-space-2);min-inline-size:0;flex:1 1 auto}
.imp-wb-prov-model-label{font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);color:var(--imp-fg);overflow-wrap:anywhere}
.imp-wb-prov-model-ctrls{display:flex;align-items:center;gap:var(--imp-space-1);flex:0 0 auto}
.imp-wb-prov-model[data-model-enabled='false'] .imp-wb-prov-model-label{color:var(--imp-fg-muted)}
.imp-wb-prov-fields{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,14rem),1fr));gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-prov-fld{display:flex;flex-direction:column;gap:var(--imp-space-0h);min-inline-size:0}
.imp-wb-prov-fld imp-input{inline-size:100%}
.imp-wb-prov-fld-lbl{font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);color:var(--imp-fg-muted)}
.imp-wb-ob-sheet{max-inline-size:min(40rem,100%);margin-inline:auto}
.imp-wb-ob-sheet:is(:not([side]),[side='bottom']){block-size:auto;max-block-size:min(92dvb,calc(100dvb - var(--_sheet-top,0px) - var(--_sheet-bottom,0px)));padding-block-end:var(--imp-space-4);border-block-end-width:0}
.imp-wb-ob-wrap{display:flex;flex-direction:column;gap:var(--imp-space-3);min-inline-size:0;inline-size:100%;max-inline-size:100%;box-sizing:border-box}
.imp-wb-ob-steps{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:var(--imp-space-2);list-style:none;margin:0;padding:0;min-inline-size:0}
.imp-wb-ob-step-btn{appearance:none;display:flex;align-items:center;justify-content:center;gap:var(--imp-space-1);inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:var(--imp-control-sm);padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-2);color:var(--imp-fg-muted);font-family:inherit;font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);text-align:center;white-space:nowrap;cursor:pointer;touch-action:manipulation;box-sizing:border-box;overflow-wrap:anywhere}
.imp-wb-ob-step-btn[data-state='active']{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft);font-weight:var(--imp-fw-semibold)}
.imp-wb-ob-step-btn[data-state='done']{border-color:var(--imp-ok);background:var(--imp-ok-soft);color:var(--imp-on-ok-soft)}
.imp-wb-ob-body{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-ob-title{margin:0;font-size:var(--imp-fs-md);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.imp-wb-ob-sub{margin:0;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-ob-list{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-ob-opt{appearance:none;display:flex;flex-direction:column;align-items:stretch;gap:var(--imp-space-1);inline-size:100%;min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);color:var(--imp-fg);font-family:inherit;text-align:start;cursor:pointer;touch-action:manipulation;box-sizing:border-box}
.imp-wb-ob-opt[aria-pressed='true'],.imp-wb-ob-opt[data-selected='true']{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft)}
.imp-wb-ob-opt-head{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium)}
.imp-wb-ob-opt-desc{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-ob-opt[aria-pressed='true'] .imp-wb-ob-opt-desc{color:var(--imp-on-accent-soft)}
.imp-wb-ob-card{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);box-sizing:border-box}
.imp-wb-ob-row{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-ob-row>imp-input{flex:1 1 12rem;min-inline-size:0}
.imp-wb-ob-foot{position:sticky;inset-block-end:calc(-1 * var(--imp-space-4));z-index:var(--imp-z-raised);display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);margin-block-end:calc(-1 * var(--imp-space-4));padding-block:var(--imp-space-2) var(--imp-space-4);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:var(--imp-surface-overlay);min-inline-size:0}
.imp-wb-ob-foot-end{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);margin-inline-start:auto}
.imp-wb-ob-step-btn:focus-visible,.imp-wb-ob-opt:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
@media (max-width:767.98px){
.imp-wb-prov-head{align-items:flex-start}
.imp-wb-prov-row>imp-input,.imp-wb-ob-row>imp-input{flex-basis:100%}
}
@container (max-inline-size:40rem){
.imp-wb-prov-head{align-items:flex-start}
.imp-wb-prov-row>imp-input{flex-basis:100%}
}
@media (any-pointer:coarse){
.imp-wb-prov-link,.imp-wb-prov-tlink,.imp-wb-prov-seg-btn,.imp-wb-prov imp-button,.imp-wb-ob-step-btn,.imp-wb-ob-opt,.imp-wb-ob-sheet imp-button{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
.imp-wb-prov imp-input,.imp-wb-ob-sheet imp-input{min-block-size:var(--imp-touch-min)}
}
@media (forced-colors:active){.imp-wb-prov-card,.imp-wb-prov-track,.imp-wb-prov-seg,.imp-wb-prov-model,.imp-wb-ob-step-btn,.imp-wb-ob-opt,.imp-wb-ob-card{border-color:CanvasText}.imp-wb-prov-seg-btn[aria-pressed='true']{background:Highlight;color:HighlightText}.imp-wb-prov-seg-btn:disabled,.imp-wb-prov-seg-btn[aria-pressed='true']:disabled{background:ButtonFace;color:GrayText;border-color:GrayText}}}`;

const styledDocs = new WeakSet<Document>();
function ensureProvStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (Ctor && Array.isArray(doc.adoptedStyleSheets)) {
    try {
      const sh = new Ctor(); sh.replaceSync(STYLES);
      doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sh]; styledDocs.add(doc);
    } catch { /* non-browser DOM shim */ }
  }
}
const isStored = (b?: string): boolean => b === 'vault' || b === 'keychain';
const normMode = (m?: ProviderCredentialMode): ProviderCredentialMode => (m === 'subscription' ? CLI_LOGIN : m ?? 'auto');
type ActiveAuthState = 'running' | 'awaiting_user' | 'awaiting_callback' | 'awaiting_code';
const isActive = (s?: ProviderAuthSessionView | null): s is ProviderAuthSessionView & { readonly state: ActiveAuthState } =>
  s?.state === 'running' || s?.state === 'awaiting_user' || s?.state === 'awaiting_callback' || s?.state === 'awaiting_code';
const resolveCallbackMode = (
  ch?: ProviderAuthChallenge,
  state?: ProviderAuthSessionState,
): 'loopback_url' | 'oob_code' | null => {
  if (ch?.callback_mode === 'oob_code' || state === 'awaiting_code') return 'oob_code';
  if (ch?.callback_mode === 'loopback_url' || state === 'awaiting_callback') return 'loopback_url';
  return null;
};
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

const KNOWN_PROVIDER_WORDS: Readonly<Record<string, string>> = Object.freeze({
  openai: 'OpenAI',
  opencode: 'OpenCode',
});

/** Formats a human-readable provider card title from metadata or plugin ID. */
export function formatProviderTitle(plugin: string, meta?: ProviderMeta | null): string {
  const t = meta?.title?.trim();
  return t
    ? t.replace(/^Enable\s+/i, '') || t
    : plugin.split(/[_-]+/).filter(Boolean).map((w) => {
        const known = KNOWN_PROVIDER_WORDS[w.toLowerCase()];
        return known ?? (w.length <= 3 ? w.toUpperCase() : w[0]!.toUpperCase() + w.slice(1));
      }).join(' ');
}

function providerTitle(r: ProviderSetupReport, meta?: ProviderMeta | null): string {
  return r.display_name?.trim() || formatProviderTitle(r.plugin, meta);
}

/** Splits a shell-free custom ACP argument string honoring single and double quotes. */
export function parseCommandArgs(raw: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quote = '';
  let inTok = false;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]!;
    if (quote) {
      if (ch === quote) quote = '';
      else if (ch === '\\' && quote === '"' && i + 1 < raw.length) cur += raw[++i]!;
      else cur += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch; inTok = true;
    } else if (/\s/.test(ch)) {
      if (inTok) { out.push(cur); cur = ''; inTok = false; }
    } else {
      cur += ch; inTok = true;
    }
  }
  if (inTok) out.push(cur);
  return out;
}

function formatCommandArgs(args: readonly string[] | undefined): string {
  return (args ?? []).map((a) => (/[\s"']/.test(a) || !a ? `"${a.replace(/(["\\])/g, '\\$1')}"` : a)).join(' ');
}

/** Parses comma/semicolon/newline-separated non-secret `KEY=value` pairs for Generic ACP. */
export function parseChildEnv(raw: string): { readonly env: Record<string, string>; readonly error?: string } {
  const env: Record<string, string> = {};
  for (const part of raw.split(/[,;\r\n]+/)) {
    const item = part.trim();
    if (!item) continue;
    const eq = item.indexOf('=');
    if (eq <= 0) return { env: {}, error: `Expected KEY=value entry (got '${item}').` };
    const k = item.slice(0, eq).trim();
    const v = item.slice(eq + 1).trim();
    if (!ENV_NAME_RE.test(k)) return { env: {}, error: `Invalid environment variable name '${k}'.` };
    env[k] = v;
  }
  return { env };
}

function formatChildEnv(env: Readonly<Record<string, string>> | undefined): string {
  return Object.entries(env ?? {}).map(([k, v]) => `${k}=${v}`).join(', ');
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
      pick(a as unknown as Rec, co, 'label docs_url help diagnostic door', nonEmpty);
      if (a.requires_terminal) co['requires_terminal'] = true;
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
      p.plugin, providerTitle(p, m), p.transport ?? '', m?.description ?? '', p.summary,
      ...(p.binaries ?? []).flatMap((b) => [b.binary, b.name]),
      ...(p.secrets ?? []).flatMap((s) => [s.key, s.label ?? '']),
      ...(p.models ?? []).flatMap((md) => [md.id, md.label]),
      ...(p.onboarding?.steps ?? []).map((s) => s.title),
    ].some((v) => v.toLowerCase().includes(q));
  });
}

function sanitizeProviderReport(raw: unknown): ProviderSetupReport | null {
  if (!isObj(raw) || !nonEmpty(raw['plugin']) || !isBool(raw['enabled']) || raw['has_setup'] !== true || !inSet(raw['state'], SETUP_STATES) || !isStr(raw['badge']) || !isStr(raw['summary'])) return null;
  const out: Rec = { has_setup: true };
  pick(raw, out, 'plugin display_name transport backing_plugin state badge summary next_action precedence_note', isStr);
  pick(raw, out, 'sort_order', isNum);
  pick(raw, out, 'enabled default_enabled is_harness_provider require_any_binary both_configured models_exposed', isBool);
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
    const door = src['door'];
    if (door === 'read' || door === 'two_way' || door === 'one_way') o['door'] = door;
    pick(src, o, bools, isBool);
    pickArrs(src, o, arrs);
    pickUrl(src, o, 'docs_url');
    return o;
  };
  const ao = cleanAuth(raw['auth'], 'authenticated satisfied_by_secret requires_terminal', [...CMD_KEYS, 'satisfies_secrets']);
  if (ao) out['auth'] = ao;
  const cao = cleanAuth(raw['cli_access'], 'declared authenticated has_login has_device_login has_logout device_auth_recommended requires_terminal', CMD_KEYS, true);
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

  // Retain only the presence marker for custom_command and scrub binaries/summary/next_action so
  // local executable paths or names never enter the client cache.
  if (isObj(raw['custom_command'])) {
    out['custom_command'] = {};
    if (Array.isArray(out['binaries'])) {
      out['binaries'] = (out['binaries'] as Rec[]).map((b) => ({
        name: 'Custom ACP CLI',
        binary: 'custom-acp',
        state: b['state'],
      }));
    }
    const st = raw['state'];
    out['summary'] = st === 'ready'
      ? 'Custom ACP command configured.'
      : st === 'error'
        ? 'Custom ACP command needs attention.'
        : 'Configure a custom ACP command.';
    delete out['next_action'];
  }
  const models = mapObj(raw['models'], (md) => {
    if (!nonEmpty(md['id']) || !isStr(md['label']) || !inSet(md['source'], MODEL_SOURCES)) return null;
    const mo: Rec = {};
    pick(md, mo, 'id label source', isStr);
    pick(md, mo, 'enabled is_default is_active_default', isBool);
    return mo;
  });
  if (models) out['models'] = models;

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

const RESERVED_CALLBACK_PORTS: ReadonlySet<number> = new Set([5432, 6543, 2019, 7700, 7710]);
const ALLOWED_CALLBACK_QUERY_KEYS: ReadonlySet<string> = new Set([
  'code', 'state', 'scope', 'iss', 'session_state', 'authuser',
  'prompt', 'hd', 'error', 'error_description', 'error_uri',
]);
const OOB_CODE_RE = /^[A-Za-z0-9._~+/=#:-]{8,1024}$/;
const VISIBLE_ASCII_RE = /^[\x21-\x7e]+$/;
const CANON_PORT_RE = /^[1-9][0-9]{3,4}$/;
const BAD_ENCODED_PATH_RE = /%(?:2f|2e|5c|00)/i;
const SENSITIVE_QUERY_RE = /([?&](?:code|state|access_token|id_token|refresh_token|authorization_code|session_state|error_description)=)[^&\s#]+/gi;
const LOOPBACK_QUERY_RE = /(http:\/\/(?:localhost|127\.0\.0\.1):\d+\/[^\s?#]*)[?#][^\s]+/gi;
const B64URL_RE = /^[A-Za-z0-9_-]+$/;
const HPKE_VER = new Uint8Array([0x48, 0x50, 0x4b, 0x45, 0x2d, 0x76, 0x31]); // "HPKE-v1"
const HPKE_KEM_SUITE = new Uint8Array([0x4b, 0x45, 0x4d, 0x00, 0x10]); // "KEM\0\x10"
const HPKE_SUITE = new Uint8Array([0x48, 0x50, 0x4b, 0x45, 0x00, 0x10, 0x00, 0x01, 0x00, 0x02]);
const ZERO_SALT_32 = new Uint8Array(32);
const DEFAULT_SEALED_TTL_MS = 30_000;
const MAX_AAD_SEG_BYTES = 256;
const MAX_SEALED_SECRET_CT_BYTES = 32 * 1024;
const MAX_SEALED_CALLBACK_CT_BYTES = 16 * 1024;
const P256_UNCOMPRESSED_LEN = 65;

const parseExpectedLoopbackOrigin = (raw?: string): { readonly host: string; readonly port: number } | null => {
  const s = raw?.trim() ?? '';
  if (!s.startsWith('http://')) return null;
  const auth = s.slice(7);
  const idx = auth.indexOf(':');
  if (idx <= 0 || auth.indexOf(':', idx + 1) !== -1 || /[/@?#\\]/.test(auth)) return null;
  const host = auth.slice(0, idx).toLowerCase(), portStr = auth.slice(idx + 1);
  if ((host !== 'localhost' && host !== '127.0.0.1') || !CANON_PORT_RE.test(portStr)) return null;
  const port = Number(portStr);
  return port >= 1024 && port <= 65535 && !RESERVED_CALLBACK_PORTS.has(port) ? { host, port } : null;
};

const isCleanCallbackPath = (rawPath: string): boolean =>
  rawPath.startsWith('/')
  && rawPath.length <= 128
  && VISIBLE_ASCII_RE.test(rawPath)
  && !rawPath.includes('\\')
  && !rawPath.includes('//')
  && !rawPath.includes('/./')
  && !rawPath.includes('/../')
  && !rawPath.endsWith('/.')
  && !rawPath.endsWith('/..')
  && !BAD_ENCODED_PATH_RE.test(rawPath);

/**
 * Pre-parse client-side sanity check for Path C loopback OAuth redirect URLs and OOB codes
 * (`specs/cloud.md` §4.3). Never echoes pasted `code`, `state`, query strings, or fragments.
 */
export function validateAuthCallbackInput(
  raw: string,
  challenge?: ProviderAuthChallenge,
  state?: ProviderAuthSessionState,
): AuthCallbackValidation | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const mode = resolveCallbackMode(challenge, state) ?? 'loopback_url';
  const fail = (code: string, text: string): AuthCallbackValidation => ({ ok: false, tone: 'warn', mode, code, text });
  if (mode === 'oob_code') {
    if (trimmed.startsWith('https://')) {
      if (trimmed.length > 4096 || !VISIBLE_ASCII_RE.test(trimmed) || trimmed.includes('#')) {
        return fail('E_CALLBACK_MALFORMED', 'Paste a single-line https:// callback URL without spaces or a URL fragment.');
      }
      let parsed: URL;
      try {
        parsed = new URL(trimmed);
      } catch {
        return fail('E_CALLBACK_MALFORMED', 'Paste a valid https:// callback URL or authorization code.');
      }
      if (parsed.protocol !== 'https:' || parsed.username || parsed.password) {
        return fail('E_CALLBACK_MALFORMED', 'Callback URL must be a plain https:// URL without credentials.');
      }
      if (parsed.searchParams.has('error')) {
        return fail('E_CALLBACK_OAUTH_ERROR', 'The callback URL reports an OAuth error. Retry sign-in.');
      }
      const codes = parsed.searchParams.getAll('code');
      const states = parsed.searchParams.getAll('state');
      if (codes.length !== 1 || states.length > 1 || !OOB_CODE_RE.test(codes[0]!)) {
        return fail('E_CALLBACK_MALFORMED', 'Callback URL must contain a single valid code parameter.');
      }
      return { ok: true, tone: 'ok', mode, text: 'Callback URL contains a valid authorization code.' };
    }
    if (!OOB_CODE_RE.test(trimmed)) {
      return fail('E_CALLBACK_MALFORMED', 'Enter a single authorization code (8–1024 valid characters, no spaces or line breaks).');
    }
    return { ok: true, tone: 'ok', mode, text: 'Authorization code format looks valid.' };
  }
  if (trimmed.length > 4096 || !VISIBLE_ASCII_RE.test(trimmed) || trimmed.includes('#')) {
    return fail('E_CALLBACK_MALFORMED', 'Paste the single-line redirect URL without spaces, control characters, or a URL fragment.');
  }
  if (!trimmed.startsWith('http://')) {
    return fail('E_CALLBACK_SCHEME_DENIED', 'Redirect URL must start with lowercase http:// (local loopback only).');
  }
  const rest = trimmed.slice(7);
  const slash = rest.indexOf('/');
  if (slash <= 0) {
    return fail('E_CALLBACK_MALFORMED', 'Redirect URL must include a loopback host, port, and callback path.');
  }
  const auth = rest.slice(0, slash);
  if (auth.includes('@')) {
    return fail('E_CALLBACK_MALFORMED', 'Redirect URL must not contain credentials or userinfo.');
  }
  if (/[?#\\]/.test(auth)) {
    return fail('E_CALLBACK_HOST_DENIED', 'Redirect URL host is malformed.');
  }
  const colon = auth.indexOf(':');
  if (colon <= 0 || auth.indexOf(':', colon + 1) !== -1) {
    return fail('E_CALLBACK_HOST_DENIED', 'Redirect URL must specify literal localhost or 127.0.0.1 with an explicit port.');
  }
  const rawHost = auth.slice(0, colon), rawPort = auth.slice(colon + 1);
  const normHost = rawHost.toLowerCase();
  if (normHost !== 'localhost' && rawHost !== '127.0.0.1') {
    return fail('E_CALLBACK_HOST_DENIED', 'Redirect URL host must be literal localhost or 127.0.0.1.');
  }
  if (!CANON_PORT_RE.test(rawPort)) {
    return fail('E_CALLBACK_PORT_MISMATCH', 'Redirect URL port must be a canonical port between 1024 and 65535.');
  }
  const port = Number(rawPort);
  const expOrigin = parseExpectedLoopbackOrigin(challenge?.expected_callback_origin);
  if (port < 1024 || port > 65535 || RESERVED_CALLBACK_PORTS.has(port)) {
    return fail('E_CALLBACK_PORT_MISMATCH', 'Redirect URL uses a disallowed or reserved port.');
  }
  if (expOrigin && port !== expOrigin.port) {
    return fail('E_CALLBACK_PORT_MISMATCH', `Expected loopback port ${expOrigin.port}.`);
  }
  const afterAuth = rest.slice(slash);
  const qIdx = afterAuth.indexOf('?');
  const rawPath = qIdx < 0 ? afterAuth : afterAuth.slice(0, qIdx);
  if (!isCleanCallbackPath(rawPath)) {
    return fail('E_CALLBACK_PATH_MISMATCH', 'Redirect URL callback path contains disallowed segments or encoding.');
  }
  const expPath = challenge?.expected_callback_path && isCleanCallbackPath(challenge.expected_callback_path)
    ? challenge.expected_callback_path
    : null;
  if (expPath && rawPath !== expPath) {
    return fail('E_CALLBACK_PATH_MISMATCH', `Expected callback path ${expPath}.`);
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return fail('E_CALLBACK_MALFORMED', 'Redirect URL could not be parsed.');
  }
  if (parsed.protocol !== 'http:' || parsed.username || parsed.password || parsed.hash || parsed.pathname !== rawPath) {
    return fail('E_CALLBACK_PATH_MISMATCH', 'Redirect URL did not match the expected loopback path.');
  }
  const seen = new Map<string, number>();
  for (const [k] of parsed.searchParams) {
    if (!ALLOWED_CALLBACK_QUERY_KEYS.has(k)) {
      return fail('E_CALLBACK_PARAM_DENIED', 'Redirect URL contains an unexpected query parameter.');
    }
    seen.set(k, (seen.get(k) ?? 0) + 1);
  }
  if ((seen.get('code') ?? 0) > 1 || (seen.get('state') ?? 0) > 1 || (seen.get('error') ?? 0) > 1) {
    return fail('E_CALLBACK_PARAM_DENIED', 'Redirect URL contains duplicate OAuth parameters.');
  }
  const stVal = parsed.searchParams.get('state') ?? '';
  if (!stVal) {
    return fail('E_CALLBACK_STATE_MISMATCH', 'Redirect URL is missing the required OAuth state parameter.');
  }
  const hasErr = (seen.get('error') ?? 0) === 1;
  const hasCode = (seen.get('code') ?? 0) === 1;
  if (hasErr && hasCode) {
    return fail('E_CALLBACK_PARAM_DENIED', 'Redirect URL cannot include both code and error parameters.');
  }
  if (!hasErr) {
    const codeVal = parsed.searchParams.get('code') ?? '';
    if (!codeVal || codeVal.length > 2048) {
      return fail('E_CALLBACK_PARAM_DENIED', 'Redirect URL is missing a valid OAuth code parameter.');
    }
  }
  const hintHost = expOrigin ? expOrigin.host : normHost;
  const hintPort = expOrigin ? expOrigin.port : port;
  const hintPath = expPath ?? rawPath;
  return { ok: true, tone: 'ok', mode, text: `Matches ${hintHost}:${hintPort}${hintPath}` };
}

/** Scrubs pasted OAuth callback URLs, OOB codes, and `code`/`state` values from display text. */
export function sanitizeCallbackMessage(msg: string, pasted?: string): string {
  let out = msg;
  const scrub = (tok: string): void => {
    if (tok.length >= 2) out = out.split(tok).join('[REDACTED]');
  };
  if (pasted) {
    const t = pasted.trim();
    scrub(pasted);
    if (t !== pasted) scrub(t);
    const qIdx = t.indexOf('?');
    if (qIdx >= 0) {
      const qs = t.slice(qIdx + 1);
      scrub(qs);
      for (const part of qs.split(/[&#]/)) {
        const eq = part.indexOf('=');
        if (eq < 0) continue;
        const val = part.slice(eq + 1);
        scrub(val);
        try { scrub(decodeURIComponent(val.replace(/\+/g, ' '))); } catch { /* ignore invalid pct */ }
      }
    }
    const hIdx = t.indexOf('#');
    if (hIdx >= 0) scrub(t.slice(hIdx + 1));
  }
  out = out.replace(SENSITIVE_QUERY_RE, '$1[REDACTED]');
  out = out.replace(LOOPBACK_QUERY_RE, '$1?[REDACTED]');
  return out;
}

const utf8Bytes = (s: string): Uint8Array<ArrayBuffer> => {
  const raw = new TextEncoder().encode(s);
  const out = new Uint8Array(raw.byteLength);
  out.set(raw);
  return out;
};

const concatBytes = (...parts: readonly Uint8Array[]): Uint8Array<ArrayBuffer> => {
  let total = 0;
  for (const p of parts) total += p.byteLength;
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) { out.set(p, off); off += p.byteLength; }
  return out;
};

const toBase64Url = (bytes: Uint8Array): string => {
  let bin = '';
  for (let i = 0; i < bytes.byteLength; i++) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
};

const fromBase64Url = (raw: string): Uint8Array<ArrayBuffer> | null => {
  if (!raw || !B64URL_RE.test(raw) || raw.length % 4 === 1) return null;
  const pad = raw.length % 4 === 0 ? '' : '='.repeat(4 - (raw.length % 4));
  try {
    const bin = atob(raw.replace(/-/g, '+').replace(/_/g, '/') + pad);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  } catch { return null; }
};

/** Builds the injective NUL-delimited AAD for `imp-host-seal-v1` HPKE envelopes. */
export function buildHostSealAad(ctx: HostSealAadContext): Uint8Array<ArrayBuffer> {
  const segs: readonly (readonly [string, string])[] = [
    ['store_uid', ctx.storeUid],
    ['key_id', ctx.keyId],
    ['client_op_id', ctx.clientOpId],
    ['op', ctx.op],
  ];
  const encoded: Uint8Array<ArrayBuffer>[] = [utf8Bytes(HPKE_HOST_SEAL_INFO)];
  const nul = new Uint8Array([0]);
  for (const [label, val] of segs) {
    const b = utf8Bytes(val);
    if (b.byteLength === 0 || b.byteLength > MAX_AAD_SEG_BYTES || b.includes(0)) {
      throw Object.assign(new Error(`Invalid host-seal AAD segment '${label}'.`), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
    }
    encoded.push(nul, b);
  }
  return concatBytes(...encoded);
}

/** Validates a `system:host_seal_key` body record strictly against `ENC_ALG_HPKE_P256_AES256GCM`. */
export function parseHostSealPublicKey(raw: unknown, nowMs = Date.now()): HostSealPublicKey {
  const bad = (code: string, msg: string): never => { throw Object.assign(new Error(msg), { status: 400, code }); };
  if (!isObj(raw)) bad('E_SEALED_ENVELOPE_INVALID', 'Host seal public key is unavailable.');
  const r = raw as Rec;
  const alg = r['alg'];
  if (alg !== ENC_ALG_HPKE_P256_AES256GCM) {
    bad('E_SEALED_ALG_UNSUPPORTED', `Host seal key alg must be exact lowercase '${ENC_ALG_HPKE_P256_AES256GCM}'.`);
  }
  const keyId = isStr(r['key_id']) ? r['key_id'].trim() : '';
  const bootId = isStr(r['boot_id']) ? r['boot_id'].trim() : '';
  const pkB64 = isStr(r['public_key_b64']) ? r['public_key_b64'].trim() : '';
  const exp = r['expires_at_ms'];
  if (!keyId || !bootId || !pkB64 || !isNum(exp)) {
    bad('E_SEALED_ENVELOPE_INVALID', 'Host seal public key record is incomplete.');
  }
  if ((exp as number) <= nowMs) {
    bad('E_SEALED_ENVELOPE_EXPIRED', 'Host seal public key has expired.');
  }
  const pkBytes = fromBase64Url(pkB64);
  if (!pkBytes || pkBytes.byteLength !== P256_UNCOMPRESSED_LEN || pkBytes[0] !== 0x04) {
    bad('E_SEALED_ENVELOPE_INVALID', 'Host seal public key is not a valid uncompressed P-256 point.');
  }
  return { key_id: keyId, boot_id: bootId, alg: ENC_ALG_HPKE_P256_AES256GCM, public_key_b64: pkB64, expires_at_ms: Math.trunc(exp as number) };
}

const hmacSha256 = async (subtle: SubtleCrypto, keyBytes: Uint8Array<ArrayBuffer>, data: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> => {
  const k = await subtle.importKey('raw', keyBytes.byteLength > 0 ? keyBytes : ZERO_SALT_32, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
  return new Uint8Array(await subtle.sign('HMAC', k, data));
};

const hpkeLabeledExtract = async (
  subtle: SubtleCrypto,
  suiteId: Uint8Array,
  salt: Uint8Array<ArrayBuffer>,
  label: string,
  ikm: Uint8Array,
): Promise<Uint8Array<ArrayBuffer>> => {
  const labeled = concatBytes(HPKE_VER, suiteId, utf8Bytes(label), ikm);
  try {
    return await hmacSha256(subtle, salt, labeled);
  } finally {
    labeled.fill(0);
  }
};

const hpkeLabeledExpand = async (
  subtle: SubtleCrypto,
  suiteId: Uint8Array,
  prk: Uint8Array<ArrayBuffer>,
  label: string,
  info: Uint8Array,
  len: number,
): Promise<Uint8Array<ArrayBuffer>> => {
  const lBytes = new Uint8Array([(len >>> 8) & 0xff, len & 0xff]);
  const labeled = concatBytes(lBytes, HPKE_VER, suiteId, utf8Bytes(label), info);
  const out = new Uint8Array(len);
  let prev = new Uint8Array(0);
  let off = 0;
  let counter = 1;
  while (off < len) {
    const block = await hmacSha256(subtle, prk, concatBytes(prev, labeled, new Uint8Array([counter++])));
    prev.fill(0);
    const take = Math.min(block.byteLength, len - off);
    out.set(block.subarray(0, take), off);
    off += take;
    prev = block;
  }
  prev.fill(0);
  return out;
};

/**
 * Seals `plaintext` against `recipient` using single-shot RFC 9180 HPKE Base mode
 * (`DHKEM(P-256, HKDF-SHA256)`, `HKDF-SHA256`, `AES-256-GCM`) and `imp-host-seal-v1` AAD.
 */
export async function sealHostEnvelope(
  recipient: HostSealPublicKey,
  ctx: { readonly storeUid: string; readonly clientOpId: string; readonly op: string },
  plaintext: Uint8Array,
  opts?: { readonly nowMs?: number; readonly maxCiphertextBytes?: number; readonly subtle?: SubtleCrypto },
): Promise<HostSealEnvelope> {
  const valid = parseHostSealPublicKey(recipient, opts?.nowMs ?? Date.now());
  const maxCt = opts?.maxCiphertextBytes ?? 512 * 1024;
  if (plaintext.byteLength + 16 > maxCt) {
    throw Object.assign(new Error('Sealed envelope payload exceeds size limit.'), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
  }
  const subtle = opts?.subtle ?? globalThis.crypto?.subtle;
  if (!subtle) {
    throw Object.assign(new Error('WebCrypto SubtleCrypto is required for sealed auth transport.'), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
  }
  const pkRm = fromBase64Url(valid.public_key_b64)!;
  const aad = buildHostSealAad({ storeUid: ctx.storeUid, keyId: valid.key_id, clientOpId: ctx.clientOpId, op: ctx.op });
  const pkR = await subtle.importKey('raw', pkRm, { name: 'ECDH', namedCurve: 'P-256' }, false, []);
  const eph = await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveBits']);
  const enc = new Uint8Array(await subtle.exportKey('raw', eph.publicKey));
  if (enc.byteLength !== P256_UNCOMPRESSED_LEN || enc[0] !== 0x04) {
    throw Object.assign(new Error('Unexpected ephemeral P-256 key length.'), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
  }
  const empty = new Uint8Array(0);
  const ptBuf = new Uint8Array(plaintext.byteLength);
  ptBuf.set(plaintext);
  const sensitive: Uint8Array[] = [ptBuf];
  try {
    const dh = new Uint8Array(await subtle.deriveBits({ name: 'ECDH', public: pkR }, eph.privateKey, 256));
    sensitive.push(dh);
    const kemCtx = concatBytes(enc, pkRm);
    const eaePrk = await hpkeLabeledExtract(subtle, HPKE_KEM_SUITE, empty, 'eae_prk', dh);
    sensitive.push(eaePrk);
    const sharedSecret = await hpkeLabeledExpand(subtle, HPKE_KEM_SUITE, eaePrk, 'shared_secret', kemCtx, 32);
    sensitive.push(sharedSecret);
    const pskIdHash = await hpkeLabeledExtract(subtle, HPKE_SUITE, empty, 'psk_id_hash', empty);
    const infoHash = await hpkeLabeledExtract(subtle, HPKE_SUITE, empty, 'info_hash', utf8Bytes(HPKE_HOST_SEAL_INFO));
    const ksCtx = concatBytes(new Uint8Array([0x00]), pskIdHash, infoHash);
    const secret = await hpkeLabeledExtract(subtle, HPKE_SUITE, sharedSecret, 'secret', empty);
    sensitive.push(secret);
    const keyBytes = await hpkeLabeledExpand(subtle, HPKE_SUITE, secret, 'key', ksCtx, 32);
    sensitive.push(keyBytes);
    const baseNonce = await hpkeLabeledExpand(subtle, HPKE_SUITE, secret, 'base_nonce', ksCtx, 12);
    sensitive.push(baseNonce);
    const aeadKey = await subtle.importKey('raw', keyBytes, { name: 'AES-GCM' }, false, ['encrypt']);
    const ct = new Uint8Array(await subtle.encrypt({ name: 'AES-GCM', iv: baseNonce, additionalData: aad, tagLength: 128 }, aeadKey, ptBuf));
    return {
      key_id: valid.key_id,
      alg: ENC_ALG_HPKE_P256_AES256GCM,
      enc_b64: toBase64Url(enc),
      ciphertext_b64: toBase64Url(ct),
    };
  } finally {
    for (const buf of sensitive) buf.fill(0);
  }
}

const mintSealedNonce = (): string => {
  const c = globalThis.crypto;
  if (!c?.getRandomValues) {
    throw Object.assign(new Error('CSPRNG unavailable for sealed auth transport.'), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
  }
  const buf = new Uint8Array(16);
  c.getRandomValues(buf);
  return toBase64Url(buf);
};

function parseSetupOverview(raw: unknown): ProviderSetupOverview {
  const truncated = isObj(raw) && raw['body_truncated'] === true;
  if (!isObj(raw) || truncated || !Array.isArray(raw['plugins'])) {
    throw Object.assign(
      new Error(truncated ? 'Provider setup response was truncated.' : 'Invalid provider setup response (missing plugins list).'),
      { status: truncated ? 409 : 502, code: truncated ? 'E_BODY_TRUNCATED' : 'E_INVALID_SETUP_RESPONSE' },
    );
  }
  return raw as unknown as ProviderSetupOverview;
}

/** Creates HTTP callers for provider setup backed by `ImpClient` (`no-cache` GET, `no-store` refresh/mutations). */
export function createHttpProviderSetupApi(client: ImpClient): ProviderSetupApi {
  const enc = encodeURIComponent, pp = (p: string, t: string): string => `/api/plugins/${enc(p)}${t}`;
  const getDs = async (s?: AbortSignal) => {
    const g = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
    const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
    if (!g && !isStatic) return null;
    const ds = await import('./direct_store.js');
    const b = ds.getDirectStoreBinding(client) ?? (isStatic ? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, s) : null);
    return b ? { ds, b } : null;
  };
  type DsCtx = NonNullable<Awaited<ReturnType<typeof getDs>>>;
  const requireApprover = async (ctx: DsCtx, s?: AbortSignal): Promise<string> => {
    const approvedBy = await ctx.ds.resolveDirectHumanPrincipal(client, ctx.b, undefined, s);
    if (!approvedBy) {
      throw Object.assign(new Error('Authenticated human owner required for this action in Direct-Store mode.'), { status: 403, code: 'E_APPROVAL_REQUIRED' });
    }
    return approvedBy;
  };
  const dispatchSealed = async <T>(
    ctx: DsCtx,
    op: string,
    maxCiphertextBytes: number,
    opPrefix: string,
    noun: string,
    buildPayload: (nowMs: number, nonce: string) => unknown,
    s?: AbortSignal,
  ): Promise<T> => {
    const readSealNode = async () => {
      const res = await ctx.ds.directStoreRead(
        client,
        ctx.b,
        { Node: { id: HOST_SEAL_KEY_NODE_ID } },
        { ...(s ? { signal: s } : {}) },
      );
      const node = isObj(res.result) && 'Node' in res.result ? res.result['Node'] : res.result;
      if (!isObj(node) || node['deleted'] === true) {
        throw Object.assign(new Error(`Host seal key (system:host_seal_key) is unavailable; refusing plaintext ${noun} in Direct-Store mode.`), { status: 400, code: 'E_SEALED_KEY_UNKNOWN' });
      }
      const owner = isStr(node['owner']) ? node['owner'].trim() : '';
      if (owner !== HOST_SEAL_KEY_WRITER_PRINCIPAL) {
        throw Object.assign(new Error('Host seal key owner is untrusted.'), { status: 403, code: 'E_SEALED_FORBIDDEN' });
      }
      return { res, node };
    };
    let { res: readRes, node: rawNode } = await readSealNode();
    let nowMs = Date.now();
    const expMs = isObj(rawNode['body']) ? rawNode['body']['expires_at_ms'] : undefined;
    if (isNum(expMs) && expMs <= nowMs) {
      try {
        await ctx.ds.dispatchAgentCommand(client, ctx.b, {
          op: 'setup.list',
          door: 'read',
          params: { refresh: false },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
      } catch (err) {
        // SetupListHandler publishes system:host_seal_key before returning the combined overview.
        const code = (err as { code?: unknown } | null)?.code;
        if (code !== 'E_BODY_TRUNCATED' && code !== 'E_PAYLOAD_TOO_LARGE') throw err;
      }
      ({ res: readRes, node: rawNode } = await readSealNode());
      nowMs = Date.now();
    }
    let storeUid = readRes.headers.get('x-imp-store-uid')?.trim() ?? '';
    if (!storeUid) {
      const metaRes = await ctx.ds.directStoreRead(client, ctx.b, 'SyncMeta', { ...(s ? { signal: s } : {}) });
      const metaObj = isObj(metaRes.result) && isObj(metaRes.result['SyncMeta']) ? metaRes.result['SyncMeta'] : null;
      storeUid = (metaObj && isStr(metaObj['store_uid']) ? metaObj['store_uid'].trim() : '')
        || (metaRes.headers.get('x-imp-store-uid')?.trim() ?? '');
    }
    if (!storeUid) {
      throw Object.assign(new Error(`Unable to resolve store_uid for sealed ${noun} transport.`), { status: 400, code: 'E_SEALED_ENVELOPE_INVALID' });
    }
    const pubKey = parseHostSealPublicKey(rawNode['body'], nowMs);
    const clientOpId = globalThis.crypto?.randomUUID?.() ?? `${opPrefix}-${mintSealedNonce()}`;
    const pt = utf8Bytes(JSON.stringify(buildPayload(nowMs, mintSealedNonce())));
    let envelope: HostSealEnvelope;
    try {
      envelope = await sealHostEnvelope(
        pubKey,
        { storeUid, clientOpId, op },
        pt,
        { nowMs, maxCiphertextBytes },
      );
    } finally {
      pt.fill(0);
    }
    const out = await ctx.ds.dispatchAgentCommand<T>(client, ctx.b, {
      op,
      door: 'two_way',
      params: { ...envelope },
      clientOpId,
      targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
      ...(s ? { signal: s } : {}),
    });
    return out.result;
  };
  const send = <T>(path: string, method: string, body?: unknown, signal?: AbortSignal, cache: RequestCache = 'no-store'): Promise<T> =>
    client.json<T>(path, {
      method, cache,
      ...(body !== undefined ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}),
      ...(signal ? { signal } : {}),
    });
  const runSetupList = async (ctx: DsCtx, refresh: boolean, s?: AbortSignal): Promise<ProviderSetupOverview> => {
    try {
      const out = await ctx.ds.dispatchAgentCommand(client, ctx.b, { op: 'setup.list', door: 'read', params: { refresh }, targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL, ...(s ? { signal: s } : {}) });
      return parseSetupOverview(out.result);
    } catch (err) {
      const code = (err as { code?: unknown } | null)?.code;
      if (code === 'E_BODY_TRUNCATED' || code === 'E_PAYLOAD_TOO_LARGE') {
        // SetupListHandler projects per-package plugin_setup:<name> nodes before returning the combined overview.
        const projected = await ctx.ds.fetchProviderSetupDirect(client, ctx.b, undefined, s);
        if (projected.plugins.length > 0) return projected as unknown as ProviderSetupOverview;
      }
      throw err;
    }
  };
  return {
    async listSetup(s, o) {
      const ctx = await getDs(s);
      if (ctx) {
        if (o?.refresh) return runSetupList(ctx, true, s);
        const direct = await ctx.ds.fetchProviderSetupDirect(client, ctx.b, undefined, s);
        if (direct.plugins.length > 0) return direct as unknown as ProviderSetupOverview;
        try {
          return await runSetupList(ctx, false, s);
        } catch (err) {
          const rec = err as { status?: unknown; code?: unknown } | null;
          if (rec?.status === 403 || rec?.code === 'E_APPROVAL_REQUIRED') {
            return direct as unknown as ProviderSetupOverview;
          }
          throw err;
        }
      }
      return parseSetupOverview(await send(`/api/plugins/setup${o?.refresh ? '?refresh=1' : ''}`, 'GET', undefined, s, o?.refresh ? 'no-store' : 'no-cache'));
    },
    async putSecret(p, req, s) {
      const ctx = await getDs(s);
      if (ctx) {
        if (req.grant_existing) {
          throw Object.assign(new Error(`Sharing an existing global secret is unavailable in Direct-Store mode; run \`imp secret set ${req.key} --plugin ${p} --grant\` on the host CLI.`), { status: 400, code: 'E_UNSUPPORTED_DIRECT_STORE' });
        }
        const val = typeof req.value === 'string' ? req.value : '';
        if (!val.length) {
          throw Object.assign(new Error('Provide a non-empty secret value.'), { status: 400, code: 'E_VALIDATION' });
        }
        try {
          return await dispatchSealed<ProviderSecretMutationResponse>(
            ctx,
            OP_SETUP_SECRET_SET_SEALED,
            MAX_SEALED_SECRET_CT_BYTES,
            'sec',
            'secret',
            (nowMs, nonce) => ({
              plugin: p,
              key: req.key,
              scope: req.global ? 'global' : 'plugin',
              value: val,
              exp_ms: nowMs + DEFAULT_SEALED_TTL_MS,
              nonce,
            }),
            s,
          );
        } catch (err) {
          const rec = err as { status?: unknown; code?: unknown } | null;
          throw Object.assign(new Error(errMsg(err, val)), {
            ...(isNum(rec?.status) ? { status: rec.status } : {}),
            ...(isStr(rec?.code) ? { code: rec.code } : {}),
          });
        }
      }
      return send(pp(p, '/secrets'), 'PUT', req, s);
    },
    async deleteSecret(p, k, s) {
      const ctx = await getDs(s);
      if (ctx) {
        const approvedBy = await requireApprover(ctx, s);
        const out = await ctx.ds.dispatchAgentCommand<ProviderSecretMutationResponse>(client, ctx.b, {
          op: 'setup.secret_delete',
          door: 'one_way',
          params: { plugin: p, key: k },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          approval: { approvedBy },
          ...(s ? { signal: s } : {}),
        });
        return out.result;
      }
      return send(pp(p, `/secrets?key=${enc(k)}`), 'DELETE', undefined, s);
    },
    async startAuth(p, req, s) {
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.b, {
          op: 'plugin.setup.auth',
          door: 'two_way',
          params: { plugin: p, ...req },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
        return out.result as unknown as ProviderAuthResponse;
      }
      return send(pp(p, '/setup/auth'), 'POST', req, s);
    },
    async getAuthStatus(p, s, o) {
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.b, { op: 'setup.auth_status', door: 'read', params: { plugin: p, ...(o?.refresh ? { refresh: true } : {}) }, targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL, ...(s ? { signal: s } : {}) });
        return out.result as unknown as ProviderAuthResponse;
      }
      return send(pp(p, `/setup/auth${o?.refresh ? '?refresh=1' : ''}`), 'GET', undefined, s);
    },
    async submitAuthCallback(p, req, s) {
      const secret = req.callback_url ?? req.authorization_code ?? '';
      const hasUrl = typeof req.callback_url === 'string' && req.callback_url.length > 0;
      const hasCode = typeof req.authorization_code === 'string' && req.authorization_code.length > 0;
      if (!req.session_id.trim() || hasUrl === hasCode) {
        throw Object.assign(new Error('Provide either a callback URL or an authorization code.'), { status: 400, code: 'E_CALLBACK_MALFORMED' });
      }
      const body: ProviderAuthCallbackRequest = {
        session_id: req.session_id.trim(),
        ...(hasUrl ? { callback_url: req.callback_url!.trim() } : { authorization_code: req.authorization_code!.trim() }),
        confirmed: req.confirmed === true,
      };
      try {
        const ctx = await getDs(s);
        if (ctx) {
          return await dispatchSealed<ProviderAuthCallbackResponse>(
            ctx,
            OP_SETUP_AUTH_CALLBACK_SEALED,
            MAX_SEALED_CALLBACK_CT_BYTES,
            'cb',
            'callback',
            (nowMs, nonce): SealedAuthCallbackPayload => ({
              plugin: p,
              session_id: body.session_id,
              ...(body.callback_url !== undefined ? { callback_url: body.callback_url } : {}),
              ...(body.authorization_code !== undefined ? { authorization_code: body.authorization_code } : {}),
              confirmed: body.confirmed,
              exp_ms: nowMs + DEFAULT_SEALED_TTL_MS,
              nonce,
            }),
            s,
          );
        }
        return await send<ProviderAuthCallbackResponse>(pp(p, '/setup/auth/callback'), 'POST', body, s);
      } catch (err) {
        const rec = err as { status?: unknown; code?: unknown; remaining_attempts?: unknown; details?: unknown } | null;
        const clean = sanitizeCallbackMessage(err instanceof Error && err.message.trim() ? err.message : 'Callback submission failed.', secret);
        const rem = isNum(rec?.remaining_attempts)
          ? rec.remaining_attempts
          : (isObj(rec?.details) && isNum(rec.details['remaining_attempts']) ? rec.details['remaining_attempts'] : undefined);
        throw Object.assign(new Error(clean), {
          ...(isNum(rec?.status) ? { status: rec.status } : {}),
          ...(isStr(rec?.code) ? { code: rec.code } : {}),
          ...(rem !== undefined ? { remaining_attempts: rem } : {}),
        });
      }
    },
    async cancelAuth(p, sid, s) {
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.b, {
          op: 'plugin.setup.auth.cancel',
          door: 'two_way',
          params: { plugin: p, confirmed: true, ...(sid ? { session_id: sid } : {}) },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
        return out.result as unknown as ProviderAuthResponse;
      }
      return send(pp(p, '/setup/auth/cancel'), 'POST', { confirmed: true, ...(sid ? { session_id: sid } : {}) }, s);
    },
    async verifySetup(p, o, s) {
      const body = isStr(o)
        ? (o ? { secret_key: o } : {})
        : { ...(o?.target ? { target: o.target } : {}), ...(o?.secretKey ? { secret_key: o.secretKey } : {}) };
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.b, { op: 'plugin.setup.verify', door: 'two_way', params: { plugin: p, ...body }, targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL, ...(s ? { signal: s } : {}) });
        return out.result as unknown as ProviderVerifyResponse;
      }
      return send(pp(p, '/setup/verify'), 'POST', body, s);
    },
    async setCredentialMode(p, mode, s) {
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<{ readonly ok?: boolean; readonly error?: string }>(client, ctx.b, {
          op: 'plugin.group.config',
          door: 'two_way',
          params: { group: p, config: { credential_mode: mode } },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
        if (out.result?.ok === false) throw new Error(out.result.error || 'Could not update credential mode.');
        return;
      }
      const baseHash = (await send<{ readonly file?: { readonly baseHash?: string } }>('/api/settings?view=values', 'GET', undefined, s)).file?.baseHash;
      if (!baseHash) throw new Error('Settings baseHash unavailable.');
      const res = await send<{ readonly ok?: boolean; readonly error?: string }>('/api/settings', 'PATCH', {
        clientOpId: `prov-mode-${p}-${Date.now().toString(36)}`, baseHash,
        ops: [{ op: 'set', path: `plugins.${p}.credential_mode`, value: mode }],
      }, s);
      if (res.ok === false) throw new Error(res.error || 'Could not update credential mode.');
    },
    async setCustomCommand(p, cfg, s) {
      const cmd = cfg.command?.trim() || null;
      // Pin preset='custom' and explicit args (including []) when a command is set so TOML
      // defaults never inherit the built-in gemini preset (--acp / GEMINI_API_KEY); clear all
      // three together when removing the command so preset='custom' is never left orphaned.
      const preset = cmd === null ? null : 'custom';
      const args = cmd === null ? null : (cfg.args ? [...cfg.args] : []);
      const childEnv = cfg.child_env ? { ...cfg.child_env } : {};
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<{ readonly ok?: boolean; readonly error?: string }>(client, ctx.b, {
          op: 'plugin.group.config',
          door: 'two_way',
          params: { group: p, config: { preset, command: cmd, args, child_env: childEnv } },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
        if (out.result?.ok === false) throw new Error(out.result.error || 'Could not save custom ACP command.');
        return;
      }
      const baseHash = (await send<{ readonly file?: { readonly baseHash?: string } }>('/api/settings?view=values', 'GET', undefined, s)).file?.baseHash;
      if (!baseHash) throw new Error('Settings baseHash unavailable.');
      const res = await send<{ readonly ok?: boolean; readonly error?: string }>('/api/settings', 'PATCH', {
        clientOpId: `prov-cmd-${p}-${Date.now().toString(36)}`, baseHash,
        ops: [
          preset === null ? { op: 'unset', path: `plugins.${p}.preset` } : { op: 'set', path: `plugins.${p}.preset`, value: preset },
          cmd === null ? { op: 'unset', path: `plugins.${p}.command` } : { op: 'set', path: `plugins.${p}.command`, value: cmd },
          args === null ? { op: 'unset', path: `plugins.${p}.args` } : { op: 'set', path: `plugins.${p}.args`, value: args },
          { op: 'set', path: `plugins.${p}.child_env`, value: childEnv },
        ],
      }, s);
      if (res.ok === false) throw new Error(res.error || 'Could not save custom ACP command.');
    },
    async updateModels(p, req, s) {
      const body = {
        action: req.action,
        ...(req.model !== undefined ? { model: req.model } : {}),
        ...(req.label !== undefined ? { label: req.label } : {}),
        ...(req.enabled !== undefined ? { enabled: req.enabled } : {}),
      };
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<ProviderModelsResponse>(client, ctx.b, {
          op: 'setup.models',
          door: 'two_way',
          params: { plugin: p, ...body },
          targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL,
          ...(s ? { signal: s } : {}),
        });
        return out.result;
      }
      return send<ProviderModelsResponse>(pp(p, '/setup/models'), 'POST', body, s);
    },
    async togglePlugin(p, enabled, s) {
      const ctx = await getDs(s);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand<ProviderToggleResponse>(client, ctx.b, { op: 'setup.toggle_plugin', door: 'two_way', params: { plugin: p, enabled }, targetActor: HOST_SEAL_KEY_WRITER_PRINCIPAL, ...(s ? { signal: s } : {}) });
        return out.result;
      }
      await send(pp(p, '/toggle'), 'POST', { enabled }, s);
      return undefined;
    },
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
  a === CLI_LOGIN ? 'CLI login (subscription)' : a === API_KEY ? 'API key (metered)' : 'none';
const sortProviders = (rows: readonly ProviderSetupReport[]): ProviderSetupReport[] =>
  rows.filter((r) => isObj(r) && isProviderReport(r)).sort((a, b) => {
    const oa = isNum(a.sort_order) ? a.sort_order : Number.MAX_SAFE_INTEGER;
    const ob = isNum(b.sort_order) ? b.sort_order : Number.MAX_SAFE_INTEGER;
    return oa !== ob ? oa - ob : a.plugin < b.plugin ? -1 : a.plugin > b.plugin ? 1 : 0;
  });
const delPfx = (col: { keys(): Iterable<string>; delete(k: string): boolean }, pfx: string): void => {
  for (const k of [...col.keys()]) if (k.startsWith(pfx)) col.delete(k);
};
const onEsc = (el: HTMLElement, fn: () => void): void => {
  el.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape' && !ev.isComposing) { ev.preventDefault(); ev.stopPropagation(); fn(); }
  });
};
const findFocusable = (root: HTMLElement | null | undefined, sels: readonly string[]): HTMLElement | null => {
  if (!root) return null;
  for (const s of sels) {
    const el = s ? root.querySelector<HTMLElement>(s) : null;
    if (el) {
      const inp = el.tagName === 'IMP-INPUT' ? (el as ImpInput).inputElement : null;
      return inp ?? el.querySelector<HTMLElement>('input, button, a[href], [tabindex="0"]') ?? el;
    }
  }
  return null;
};
const focusFirst = (root: HTMLElement | null | undefined, ...sels: string[]): void => {
  findFocusable(root, sels)?.focus();
};
const revealExpandedCard = (card: HTMLElement | null): void => {
  if (!card || typeof card.scrollIntoView !== 'function') return;
  card.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
};

/** Appends plain text with paired single-backtick spans rendered as safe `<code>` DOM nodes. */
export function appendInlineCode(doc: Document, host: HTMLElement, text: string): void {
  if (!text.includes('`')) { host.textContent = text; return; }
  let last = 0;
  for (const m of text.matchAll(/`([^`]+)`/g)) {
    const idx = m.index ?? 0;
    if (idx > last) host.append(doc.createTextNode(text.slice(last, idx)));
    const code = doc.createElement('code');
    code.textContent = m[1]!;
    host.append(code);
    last = idx + m[0].length;
  }
  if (last < text.length) host.append(doc.createTextNode(text.slice(last)));
}

function isModelsExposed(r: ProviderSetupReport): boolean {
  return r.enabled && r.state === 'ready' && r.models_exposed !== false && (r.models?.some((m) => m.enabled !== false) ?? false);
}

function quietSubtitle(r: ProviderSetupReport, d: ProviderDualTrackView, meta?: ProviderMeta | null): string {
  const { cli_access: c, api_access: a, effective_access: eff } = d, ad = r.onboarding?.auto_detected;
  const via = r.transport === 'acp' && r.backing_plugin ? ' \u00b7 via ACP' : r.custom_command ? ' \u00b7 custom ACP CLI' : '';
  if (!r.enabled) {
    const presets = extractPresetCliRows(r);
    const pfx = presets.length > 0 ? ` \u00b7 presets: ${presets.map((x) => x.binary).join(', ')}` : via;
    return c.authenticated || a.configured || ad?.already_authenticated
      ? (a.has_stored_key ? `Off${pfx} \u00b7 saved key kept in vault. Enable to resume.` : `Off${pfx} \u00b7 existing credentials detected. Enable to use.`)
      : `Off by default${pfx} \u00b7 enable for guided setup.`;
  }
  if (r.state === 'ready') {
    const mc = isModelsExposed(r) ? r.models!.filter((m) => m.enabled !== false).length : 0;
    const tail = `${via}${mc > 0 ? ` \u00b7 ${mc} ${mc === 1 ? 'model' : 'models'} exposed` : ''}`;
    if (d.both_configured) {
      return `CLI + API ready \u00b7 active: ${trackLabel(eff)}${a.has_env_key && !a.has_stored_key && eff === CLI_LOGIN ? ' \u00b7 ambient env overridden' : ''}${tail}.`;
    }
    if (c.authenticated) {
      return eff === UNCONF ? `CLI signed in \u00b7 API key mode selected (no key set)${via}.` : `Active: ${trackLabel(CLI_LOGIN)}${a.declared ? '. API key optional' : ''}${tail}.`;
    }
    if (a.configured) {
      const src = a.has_stored_key ? 'saved in vault/keychain' : 'ambient env key';
      return eff === UNCONF ? `API key (${src}) \u00b7 CLI login mode selected (not signed in)${via}.` : `Active: API key (${src})${c.declared ? '. CLI sign-in also available' : ''}${tail}.`;
    }
    if (r.custom_command?.command) return `Command: ${r.custom_command.command}${mc > 0 ? ` \u00b7 ${mc} ${mc === 1 ? 'model' : 'models'} exposed` : ''}.`;
    if (ad?.already_authenticated) return `Authenticated via ${formatAuthSources(ad.sources)}${tail}.`;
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
  ensureProvStyles(doc);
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
  const inlineSpan = (t: string, part?: string): HTMLSpanElement => {
    const el = h('span', undefined, undefined, part ? { part } : undefined);
    appendInlineCode(doc, el, t);
    return el;
  };
  const copy = (t: string, part?: string): HTMLParagraphElement => {
    const el = h('p', P + 'copy', undefined, part ? { part } : undefined);
    appendInlineCode(doc, el, t);
    return el;
  };
  const badge = (text: string, tone: BadgeTone, part?: string, dot = false): ImpBadge => {
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.size = 'sm'; b.tone = tone; b.variant = 'soft'; b.dot = dot; b.textContent = text;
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

  let onboardingSheet: MountedFirstRunOnboarding | null = null;
  let autoOpenedOnboarding = false;
  let guideBtn!: ImpButton;
  const openOnboarding = (step: FirstRunOnboardingStep = 1): MountedFirstRunOnboarding | null => {
    if (sig.aborted || !doc.body) return null;
    if (!onboardingSheet) {
      onboardingSheet = mountFirstRunOnboardingSheet(doc.body, {
        ...opts.onboarding,
        api,
        ...(loaded ? { initialProviders: providers } : {}),
        ...(opts.getMeta ? { getMeta: opts.getMeta } : {}),
        setEnabled: opts.setEnabled,
        isOffline,
        onProviderChanged: () => { void refresh({ force: true }); },
        signal: sig,
      });
      const shEl = onboardingSheet.element;
      if (!shEl.id) shEl.id = 'imp-wb-ob-sheet';
      guideBtn.setAttribute('aria-controls', shEl.id);
      shEl.addEventListener('imp-open-change', (ev: Event) => {
        const open = Boolean((ev as CustomEvent<{ open?: boolean }>).detail?.open);
        guideBtn.setAttribute('aria-expanded', String(open));
      }, { signal: sig });
    }
    onboardingSheet.open(step);
    guideBtn.setAttribute('aria-expanded', 'true');
    return onboardingSheet;
  };
  guideBtn = btn('Setup guide', 'ghost', 'open-onboarding', () => {
    if (onboardingSheet?.isOpen()) onboardingSheet.close('dismiss');
    else openOnboarding(1);
  });
  guideBtn.setAttribute('aria-haspopup', 'dialog');
  guideBtn.setAttribute('aria-expanded', 'false');
  const refreshBtn = btn('Refresh', 'ghost', 'refresh-providers', () => { void refresh({ force: true }); });
  const loadingEl = h('p', 'imp-wb-devices-loading', 'Loading providers\u2026');
  loadingEl.setAttribute('role', 'status');
  loadingEl.hidden = true;
  const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
  stateCard.dataset['part'] = 'providers-state';
  stateCard.hidden = true;
  const retryLabel = span('Reload providers');
  const retryBtn = btn('', 'primary', 'retry-providers', () => { void refresh(); });
  retryBtn.append(retryLabel);
  const escapeLabel = span('Back to Settings');
  const escapeBtn = btn('', 'secondary', 'providers-open-settings', () => { opts.onOpenSettings?.(); });
  escapeBtn.append(escapeLabel);
  escapeBtn.hidden = true;
  const stateActions = h('div', undefined, undefined, { slot: 'actions', part: 'providers-state-actions' }, retryBtn, escapeBtn);
  stateCard.append(stateActions);
  const inlineErrText = span('');
  const inlineRetryBtn = btn('Retry', 'secondary', 'retry-providers-inline', () => { void refresh(loadErrorForced ? { force: true } : undefined); });
  inlineRetryBtn.dataset['slot'] = 'actions';
  const inlineErr = callout('danger', { part: 'providers-refresh-error' }, [inlineErrText]);
  inlineErr.append(inlineRetryBtn);
  inlineErr.setAttribute('role', 'alert');
  inlineErr.hidden = true;
  const list = pdiv('col', { part: 'providers-list' });
  const secHead = div(
    'imp-wb-settings-sec-head imp-wb-devices-head imp-section-sticky-head',
    div('imp-wb-devices-head-text', h('h3', 'imp-wb-settings-sec-title', 'Harness & Model Providers')),
    div('imp-wb-devices-actions', guideBtn, refreshBtn),
  );
  secHead.dataset['impStickyHead'] = '1';
  secHead.dataset['impStickyLabel'] = 'Harness & Model Providers';
  const secDesc = h(
    'p',
    'imp-wb-settings-sec-desc',
    'Providers start off by default. Turn one on for guided setup; turning it off keeps saved keys.',
  );
  const sec = div(
    'imp-wb-settings-sec',
    secHead,
    secDesc,
    loadingEl, inlineErr, stateCard, list,
  );
  sec.dataset['impStickySection'] = '1';
  const notifyStickyChange = (open = true): void => {
    if (typeof CustomEvent === 'function' && typeof sec.dispatchEvent === 'function') {
      sec.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, detail: { open } }));
    }
  };
  if (opts.container) opts.container.replaceChildren(sec);
  else section.replaceChildren(h('h2', 'imp-wb-settings-cat-title', 'Providers'), sec);

  let providers: ProviderSetupReport[] = [], storeMeta: ProviderSetupOverview['secret_store'];
  let loaded = false, loading = false, loadingShown = false, loadError: string | null = null;
  let loadErrorForced = false;
  let loadingTimer: ReturnType<typeof setTimeout> | null = null, fetchAc: AbortController | null = null;
  let reqGen = 0, resetGen = 0, lastAutoSec = '', lastMatched = 0, lastSumKey = '';
  const expanded = new Set<string>(), openEditors = new Set<string>();
  const busy = new Map<string, string>();
  const modeOv = new Map<string, ProviderCredentialMode>();
  const enabledOv = new Map<string, boolean>();
  // Ephemeral in-memory drafts & login challenges (never persisted to cache/storage/URL).
  const drafts = new Map<string, string>(), cbDrafts = new Map<string, string>(), authSess = new Map<string, ProviderAuthSessionView>();
  const modelDrafts = new Map<string, string>();
  const cmdDrafts = new Map<string, { readonly command: string; readonly args: string; readonly env: string }>();
  const authPolls = new Map<string, ReturnType<typeof setTimeout>>();
  const authNotices = new Map<string, Notice>();
  const secNotices = new Map<string, Notice>();
  const cardNotices = new Map<string, Notice>();
  const modelNotices = new Map<string, Notice>();
  const cmdNotices = new Map<string, Notice>();
  const cardErrors = new Map<string, string>(), receipts = new Map<string, ProviderVerifyResponse>();
  const cardEls = new Map<string, HTMLElement>(), cardSigs = new Map<string, string>();
  const ephemeral = [openEditors, drafts, cbDrafts, modelDrafts, cmdDrafts, authSess, authNotices, modeOv, enabledOv, secNotices, cardNotices, modelNotices, cmdNotices, receipts, cardEls, cardSigs];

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
    stopPoll(p); authSess.delete(p); cbDrafts.delete(p);
    for (const inp of cardEls.get(p)?.querySelectorAll<ImpInput>('imp-input[data-part="auth-callback-input"]') ?? []) {
      inp.value = '';
    }
    if (remote && isActive(cur)) cancelRemote(p, cur.session_id);
  };
  const scrubDraft = (p: string, k?: string): void => {
    if (k !== undefined) drafts.delete(sk(p, k)); else delPfx(drafts, `${p}\0`);
    for (const inp of cardEls.get(p)?.querySelectorAll<ImpInput>('imp-input[data-secret-key]') ?? []) {
      if (k === undefined || inp.dataset['secretKey'] === k) inp.value = '';
    }
  };
  const clearPlugin = (p: string): void => { scrubDraft(p); cmdDrafts.delete(p); modelDrafts.delete(p); delPfx(openEditors, `${p}\0`); wipeAuth(p, true); };
  const captureDrafts = (p: string, card: HTMLElement): void => {
    for (const inp of card.querySelectorAll<ImpInput>('imp-input[data-secret-key]')) {
      const k = inp.dataset['secretKey'];
      if (k) { if (inp.value) drafts.set(sk(p, k), inp.value); else drafts.delete(sk(p, k)); }
    }
    const mInp = card.querySelector<ImpInput>('imp-input[data-part="add-model-input"]');
    if (mInp) { if (mInp.value) modelDrafts.set(p, mInp.value); else modelDrafts.delete(p); }
  };
  const exposedDigest = (rows: readonly ProviderSetupReport[]): string =>
    rows.map((r) => `${r.plugin}:${r.enabled ? 1 : 0}:${r.state}:${r.models_exposed === false ? 0 : 1}:${(r.models ?? []).map((m) => `${m.id}=${m.label}:${m.enabled === false ? 0 : 1}:${m.is_default ? 1 : 0}:${m.is_active_default ? 1 : 0}`).join(',')}`).join('|');
  const notifyModelsChanged = (): void => {
    if (sig.aborted || typeof CustomEvent !== 'function' || typeof doc.dispatchEvent !== 'function') return;
    try {
      doc.dispatchEvent(new CustomEvent('imp-domain-rev', {
        detail: { storeId: '', storeUid: '', asOfSeq: 0, domains: ['models', 'plugins'], viewerDomains: [], resync: false },
      }));
    } catch { /* non-browser DOM shim */ }
  };
  const persist = (): void => {
    if (!cache || sig.aborted) return;
    const clean = sanitizeProviderSetupForCache({ plugins: providers, ...(storeMeta ? { secret_store: storeMeta } : {}) });
    if (clean) cache.save(clean);
  };
  const syncInlineErr = (): void => {
    const show = loadError !== null && providers.length > 0 && !list.hidden;
    inlineErr.hidden = !show;
    if (show) {
      inlineErrText.textContent = `Could not refresh providers: ${loadError}`;
      inlineRetryBtn.disabled = loading || isOffline();
    }
  };
  const setOverview = (ov: ProviderSetupOverview): void => {
    const valid = parseSetupOverview(ov);
    const prev = loaded ? exposedDigest(providers) : null;
    providers = sortProviders(valid.plugins); storeMeta = valid.secret_store; persist();
    if (prev !== null && prev !== exposedDigest(providers)) notifyModelsChanged();
  };
  const upsert = (rep: ProviderSetupReport): void => {
    const i = providers.findIndex((p) => p.plugin === rep.plugin);
    if (i >= 0) providers[i] = rep; else if (isProviderReport(rep)) providers.push(rep);
  };
  const applySetup = (setup?: ProviderSetupReport): void => {
    cancelFetch(); refreshBtn.disabled = isOffline();
    if (setup) { upsert(setup); persist(); } else cache?.clear();
    notifyModelsChanged();
  };
  const applyOrReload = async (setup?: ProviderSetupReport): Promise<void> => {
    if (setup) { applySetup(setup); return; }
    const rg = resetGen;
    const gen = cancelFetch();
    refreshBtn.disabled = isOffline();
    try {
      const fresh = await api.listSetup(sig, { refresh: true });
      if (!sig.aborted && rg === resetGen && gen === reqGen) { setOverview(fresh); loadError = null; loadErrorForced = false; notifyModelsChanged(); }
    } catch (err) {
      if (!sig.aborted && rg === resetGen && gen === reqGen) {
        loadError = errMsg(err); loadErrorForced = true;
        const st = errStatus(err);
        if (st === 401 || st === 403) cache?.clear(st);
      }
    }
    if (!sig.aborted && rg === resetGen && gen === reqGen) syncInlineErr();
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
      r.custom_command ?? null,
      r.custom_command ? r.summary : null,
      modeOv.get(p), enabledOv.get(p), m?.title, m?.description, off, expanded.has(p),
      [...busy].filter(([k]) => k.slice(2) === p || k.slice(2).startsWith(pfx)),
      [...openEditors].filter((k) => k.startsWith(pfx)),
      [...secNotices].filter(([k]) => k.startsWith(pfx)),
      authNotices.get(p), cardNotices.get(p), modelNotices.get(p), cmdNotices.get(p), cardErrors.get(p),
      s && [
        s.session_id, s.state, s.effective_action,
        s.challenge?.verification_url, s.challenge?.user_code,
        s.challenge?.callback_mode, s.challenge?.expected_callback_origin,
        s.challenge?.expected_callback_path, s.challenge?.remaining_attempts,
        s.message, s.guidance,
      ],
      rec && [rec.ok, rec.status, rec.target, rec.secret_key, rec.http_status, rec.latency_ms, rec.message, rec.recovery, rec.help_url, rec.checks],
    ]);
  };
  const anchorCardCollapse = (p: string): boolean => {
    const old = cardEls.get(p);
    const prevHead = old?.isConnected && !expanded.has(p)
      ? old.querySelector<HTMLElement>(':scope > [data-imp-sticky-head]')
      : null;
    return prevHead ? anchorCollapsedStickyHeader(prevHead) : false;
  };
  const replaceCard = (p: string): HTMLElement | null => {
    const rep = findRep(p), old = cardEls.get(p), isOpen = expanded.has(p);
    const wasSticky = Boolean(old?.hasAttribute('data-imp-sticky-section'));
    if (!rep || !old || !old.isConnected) {
      sync();
      if (wasSticky && !isOpen) notifyStickyChange(false);
      return cardEls.get(p) ?? null;
    }
    captureDrafts(p, old);
    const next = buildCard(rep);
    old.replaceWith(next);
    cardEls.set(p, next);
    cardSigs.set(p, cardSig(rep, isOffline()));
    if (isOpen || wasSticky) notifyStickyChange(isOpen);
    return next;
  };
  const rejectOff = (label: string): boolean => {
    if (!isOffline()) return false;
    toasts.emit({ title: `${label} unavailable offline`, description: `${PROVIDER_OFFLINE_CODE}: reconnect to continue.`, tone: 'warn', durationMs: 3600 });
    return true;
  };
  const askConfirm = (
    title: string,
    description: string,
    confirmLabel: string,
    tone: 'warn' | 'danger',
    reversibility: 'two-way' | 'one-way' = 'one-way',
  ): Promise<boolean> =>
    rejectOff(confirmLabel) ? Promise.resolve(false) : confirmGate({
      title, description, confirmLabel, cancelLabel: 'Cancel', tone,
      reversibility, requireTrusted: true, signal: sig, host: doc.body ?? section,
    });
  const authFailureOutput = (sess: ProviderAuthSessionView | null | undefined, msg: string): readonly string[] | undefined => {
    const lines = (sess?.output_lines ?? [])
      .map((l) => sanitizeCallbackMessage(l).trim())
      .filter((l) => l && l !== '[oauth consent url]' && !l.startsWith('https://') && !l.startsWith('http://') && !msg.includes(l))
      .slice(-6);
    return lines.length ? lines : undefined;
  };
  const setGuideOpen = (p: string, open: boolean): void => {
    if (open) expanded.add(p); else { expanded.delete(p); clearPlugin(p); }
    const anchored = !open && anchorCardCollapse(p);
    const card = replaceCard(p);
    if (open) revealExpandedCard(card);
    findFocusable(card, [actSel('toggle-provider-guide'), actSel('toggle-provider')])
      ?.focus({ preventScroll: anchored });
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
    const curRep = findRep(p);
    const title = curRep ? providerTitle(curRep, opts.getMeta?.(p)) : formatProviderTitle(p, opts.getMeta?.(p));
    const verb = next ? 'Enabled' : 'Disabled';
    busy.set(bk, '1'); enabledOv.set(p, next); cardErrors.delete(p); cardNotices.delete(p); replaceCard(p);
    const wt = toasts.open(`${next ? 'Enabling' : 'Disabling'} ${title}\u2026`);
    try {
      const raw = await opts.setEnabled(p, next);
      if (sig.aborted) { toasts.dismiss(wt); return; }
      const resObj = isObj(raw) ? (raw as unknown as ProviderToggleResponse) : null;
      const ok = resObj ? resObj.ok !== false : Boolean(raw);
      if (!ok) {
        const msg = `Could not ${next ? 'enable' : 'disable'} provider.`;
        cardErrors.set(p, msg);
        toasts.settle(wt, { title: msg, tone: 'danger', durationMs: 4500 });
        return;
      }
      const gen = cancelFetch(), cur = findRep(p);
      refreshBtn.disabled = isOffline();
      if (resObj?.setup) {
        upsert(resObj.setup);
        if ('active_default_model' in resObj) syncSiblingActiveDefault(p, resObj.active_default_model ?? undefined);
        persist();
        notifyModelsChanged();
      }
      else if (cur) { upsert({ ...cur, enabled: next }); persist(); }
      if (next) expanded.add(p); else { expanded.delete(p); clearPlugin(p); }
      const act = resObj?.activation;
      const actMsg = act === 'hot_reloaded'
        ? `${verb} ${title} \u00b7 ${next ? 'active' : 'applied'} now.`
        : act === 'saved_for_next_run'
          ? `${verb} ${title} \u00b7 saved to config.toml (active for new runs; restart running agents to apply).`
          : `${verb} ${title}.`;
      const toastMsg = act === 'saved_for_next_run' ? `${verb} ${title} \u00b7 saved to config.toml.` : actMsg;
      if (act && next) cardNotices.set(p, { tone: act === 'hot_reloaded' ? 'success' : 'info', text: actMsg });
      toasts.settle(wt, { title: toastMsg, tone: 'ok', durationMs: 3600 });
      if (!resObj?.setup) {
        try {
          const fresh = await api.listSetup(sig, { refresh: true });
          if (!sig.aborted && gen === reqGen) { setOverview(fresh); loaded = true; loadError = null; loadErrorForced = false; notifyModelsChanged(); }
        } catch (err) {
          const st = errStatus(err);
          if (!sig.aborted && gen === reqGen) {
            loadError = errMsg(err); loadErrorForced = true;
            if (st === 401 || st === 403) cache?.clear(st);
          }
        }
      }
    } catch (err) {
      if (sig.aborted) toasts.dismiss(wt);
      else {
        const msg = errMsg(err);
        cardErrors.set(p, msg);
        toasts.settle(wt, { title: msg, tone: 'danger', durationMs: 4500 });
      }
    } finally {
      busy.delete(bk); enabledOv.delete(p);
      if (!sig.aborted) {
        const anchored = !next && anchorCardCollapse(p);
        const card = replaceCard(p); syncInlineErr(); emitSummary();
        if (next && expanded.has(p)) {
          revealExpandedCard(card);
          focusFirst(card, 'imp-input[data-secret="1"]', actSel('verify-provider'), actSel('toggle-provider-guide'));
        } else findFocusable(card, [actSel('toggle-provider')])?.focus({ preventScroll: anchored });
      }
    }
  };

  const handleSaveSecret = async (p: string, s: ProviderSecretStatus, val: string, grant = false): Promise<void> => {
    const k = s.key, id = sk(p, k), bk = `s:${id}`, rg = resetGen;
    if (busy.has(bk) || sig.aborted || rejectOff(grant ? 'Share key' : 'Save key')) return;
    if (grant) {
      const from = s.shareable_from ? ` from ${s.shareable_from}` : '';
      if (!(await askConfirm(`Share ${k}${from}?`, `Grant ${p} access to shared global ${k}${from}.`, 'Share key', 'warn', 'two-way')) || sig.aborted || rg !== resetGen) return;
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
    const curRep = findRep(p);
    const hasCli = Boolean(curRep && resolveDualTrack(curRep).cli_access.declared);
    if (!(await askConfirm(`Delete ${k} for ${p}?`, `Removes stored ${k}.${hasCli ? ' Active CLI sign-in stays intact.' : ''}`, 'Delete key', 'danger')) || sig.aborted || rg !== resetGen) return;
    secNotices.delete(id);
    await runOp(p, bk, '1', `Deleting ${k}\u2026`, async (dead) => {
      const res = await api.deleteSecret!(p, k, sig);
      if (dead()) return null;
      await applyOrReload(res.setup);
      if (dead()) return null;
      scrubDraft(p, k); openEditors.delete(id); receipts.delete(p);
      secNotices.set(id, { tone: 'info', text: `Deleted ${k}.${hasCli ? ' CLI sign-in unchanged.' : ''}` });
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
        const text = sess?.message || res.message || `CLI sign-in ${st === 'timed_out' ? 'timed out' : 'failed'}.`;
        const output = authFailureOutput(sess, text);
        authNotices.set(p, { tone: 'danger', text, ...(g ? { extra: g } : {}), ...(output ? { output } : {}) });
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
    const isNoBrowser = Boolean(cli?.device_login_cmd?.includes('--no-browser'));
    const lbl = isDev ? (isNoBrowser ? 'No-browser sign-in' : 'Start device code') : isOut ? 'Sign out' : 'Sign in';
    if (rejectOff(lbl)) return;
    if (isOut) {
      const cmd = cli?.logout_cmd?.join(' ');
      const cs = cmd ? ` (${cmd})` : '';
      const desc = `Runs declared CLI sign-out${cs}. Stored API keys stay intact, and you can sign back in anytime.`;
      if (!(await askConfirm(`Sign out of ${p} CLI?`, desc, lbl, 'warn', 'two-way')) || sig.aborted || rg !== resetGen) return;
      wipeAuth(p);
    }
    authNotices.delete(p);
    await runOp(p, bk, action, `${lbl} (${p})\u2026`, async (dead) => {
      const res = await api.startAuth!(p, { action, confirmed: true }, sig);
      if (dead()) return null;
      const sess = res.session;
      if (isActive(sess)) {
        if (!expanded.has(p)) { cancelRemote(p, sess.session_id); return null; }
        authSess.set(p, sess); schedulePoll(p, sess.session_id);
        return [isDev ? (isNoBrowser ? 'Sign-in link ready' : 'Device code ready') : 'CLI sign-in started', 'info'];
      }
      wipeAuth(p); await applyOrReload(res.setup); if (dead()) return null; receipts.delete(p);
      const ok = res.ok && (!sess || sess.state === 'completed'), g = sess?.guidance ?? res.guidance;
      const msg = sess?.message || res.message || (ok ? (isOut ? 'Signed out of CLI. Stored API keys stay intact.' : 'Signed in to CLI.') : `CLI ${action.replace('_', ' ')} failed.`);
      const output = ok ? undefined : authFailureOutput(sess, msg);
      authNotices.set(p, { tone: ok ? 'success' : 'danger', text: msg, ...(!ok && g ? { extra: g } : {}), ...(output ? { output } : {}) });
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

  const handleSubmitCallback = async (p: string, raw: string, inp?: ImpInput): Promise<void> => {
    const cur = authSess.get(p), bk = `a:${p}`;
    if (!cur || !isActive(cur) || busy.has(bk) || sig.aborted || rejectOff('Complete sign-in')) return;
    const mode = resolveCallbackMode(cur.challenge, cur.state);
    if (!mode || !api.submitAuthCallback) return;
    const check = validateAuthCallbackInput(raw, cur.challenge, cur.state);
    if (!check || !check.ok) {
      authNotices.set(p, {
        tone: 'warning',
        text: check?.text ?? (mode === 'oob_code' ? 'Paste the authorization code first.' : 'Paste the full localhost redirect URL first.'),
      });
      replaceCard(p);
      return;
    }
    const trimmed = raw.trim();
    cbDrafts.delete(p);
    if (inp) inp.value = '';
    authNotices.delete(p);
    const req: ProviderAuthCallbackRequest = {
      session_id: cur.session_id,
      ...(mode === 'oob_code' ? { authorization_code: trimmed } : { callback_url: trimmed }),
      confirmed: true,
    };
    await runOp(p, bk, 'callback', `Completing ${p} sign-in\u2026`, async (dead) => {
      const res = await api.submitAuthCallback!(p, req, sig);
      if (dead()) return null;
      const sess = res.session;
      const cleanMsg = (m: string | undefined, fallback: string): string =>
        sanitizeCallbackMessage(m && m.trim() ? m : fallback, raw);
      if (res.pending || (isActive(sess) && sess.state !== 'awaiting_callback' && sess.state !== 'awaiting_code')) {
        const nextSess = sess && isActive(sess) ? sess : { ...cur, state: 'running' as const };
        authSess.set(p, nextSess);
        schedulePoll(p, nextSess.session_id);
        const msg = cleanMsg(res.message, 'Callback received. Finishing token exchange\u2026');
        authNotices.set(p, { tone: 'info', text: msg });
        return [msg, 'info'];
      }
      if (isActive(sess)) {
        authSess.set(p, sess);
        schedulePoll(p, sess.session_id);
        const msg = cleanMsg(res.message, 'Sign-in is still awaiting completion.');
        authNotices.set(p, { tone: 'info', text: msg });
        return [msg, 'info'];
      }
      wipeAuth(p);
      await applyOrReload(res.setup);
      if (dead()) return null;
      if (res.verify) {
        receipts.set(p, {
          ...res.verify,
          message: sanitizeCallbackMessage(res.verify.message, raw),
          ...(res.verify.recovery ? { recovery: sanitizeCallbackMessage(res.verify.recovery, raw) } : {}),
          ...(res.verify.checks ? {
            checks: res.verify.checks.map((c) => ({
              ...c,
              message: sanitizeCallbackMessage(c.message, raw),
              ...(c.recovery ? { recovery: sanitizeCallbackMessage(c.recovery, raw) } : {}),
            })),
          } : {}),
        });
      } else {
        receipts.delete(p);
      }
      const ok = res.ok && (!sess || sess.state === 'completed');
      const msg = cleanMsg(sess?.message || res.message, ok ? 'Verified — signed in to CLI.' : 'CLI sign-in failed.');
      authNotices.set(p, { tone: ok ? 'success' : 'danger', text: msg });
      return [msg, ok ? 'ok' : 'danger'];
    }, (err) => {
      const st = errStatus(err);
      const rec = err as { remaining_attempts?: unknown; code?: unknown } | null;
      const rem = isNum(rec?.remaining_attempts) ? Math.max(0, Math.trunc(rec.remaining_attempts)) : undefined;
      if (st === 409 || st === 410 || st === 423 || rec?.code === 'E_CALLBACK_LOCKED' || rem === 0) {
        wipeAuth(p);
      } else if (rem !== undefined) {
        const liveNow = authSess.get(p);
        if (liveNow && liveNow.session_id === cur.session_id) {
          authSess.set(p, { ...liveNow, challenge: { ...liveNow.challenge, remaining_attempts: rem } });
        }
      }
      const msg = sanitizeCallbackMessage(err instanceof Error && err.message.trim() ? err.message : 'Callback rejected.', raw);
      authNotices.set(p, { tone: 'danger', text: msg });
      return [msg, 'danger'];
    }, (card) => {
      emitSummary();
      focusFirst(card, '[data-part="auth-callback-input"]', actSel('verify-cli'), actSel('cli-sign-in'));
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
      refreshBtn.disabled = isOffline();
      try {
        const fresh = await api.listSetup(sig, { refresh: true });
        if (!dead() && gen === reqGen) { setOverview(fresh); loadError = null; loadErrorForced = false; }
      } catch (err) {
        if (!dead() && gen === reqGen) {
          loadError = errMsg(err); loadErrorForced = true;
          const st = errStatus(err);
          if (st === 401 || st === 403) cache?.clear(st);
          else {
            const cur = findRep(p);
            if (cur) { upsert(effRep(cur)); persist(); }
          }
        }
      }
      modeOv.delete(p);
      return [`${p}: mode set to ${lbl}`, 'ok'];
    }, (err) => {
      modeOv.delete(p); const msg = errMsg(err); cardErrors.set(p, msg); return [msg, 'danger'];
    }, (card) => { syncInlineErr(); focusFirst(card, `${actSel('set-credential-mode')}[data-mode="${next}"]`); });
  };

  const handleSaveCustomCommand = (p: string, rawCmd: string, rawArgs: string, rawEnv: string): void => {
    const bk = `c:${p}`;
    if (busy.has(bk) || sig.aborted || rejectOff('Save ACP command') || !api.setCustomCommand) return;
    cmdDrafts.set(p, { command: rawCmd, args: rawArgs, env: rawEnv });
    const parsedEnv = parseChildEnv(rawEnv);
    if (parsedEnv.error) {
      cmdNotices.set(p, { tone: 'danger', text: parsedEnv.error });
      replaceCard(p);
      return;
    }
    const cmd = rawCmd.trim();
    const args = parseCommandArgs(rawArgs);
    cmdNotices.delete(p);
    void runOp(p, bk, '1', 'Saving custom ACP command\u2026', async (dead) => {
      await api.setCustomCommand!(p, {
        ...(cmd ? { command: cmd } : {}),
        args,
        child_env: parsedEnv.env,
      }, sig);
      if (dead()) return null;
      cmdDrafts.delete(p);
      await applyOrReload();
      notifyModelsChanged();
      cmdNotices.set(p, { tone: 'success', text: cmd ? `Saved command \`${cmd}\`.` : 'Cleared custom ACP command.' });
      return [cmd ? 'Saved custom ACP command' : 'Cleared custom ACP command', 'ok'];
    }, (err) => {
      const msg = errMsg(err);
      cmdNotices.set(p, { tone: 'danger', text: msg });
      return [msg, 'danger'];
    }, (card) => { syncInlineErr(); emitSummary(); focusFirst(card, actSel('save-acp-command')); });
  };

  const syncSiblingActiveDefault = (skipPlugin: string, activeId: string | undefined): void => {
    const normActive = activeId?.trim().replace(/^([^/:]+):/, '$1/');
    let dirty = false;
    for (let i = 0; i < providers.length; i++) {
      const sib = providers[i]!;
      if (sib.plugin === skipPlugin || !sib.models?.length) continue;
      const sibReady = sib.enabled && sib.state === 'ready';
      let changed = false;
      const nextModels = sib.models.map((m) => {
        const want = sibReady && m.enabled !== false && Boolean(normActive) && m.id === normActive;
        if (Boolean(m.is_active_default) === want) return m;
        changed = true;
        if (want) return { ...m, is_active_default: true };
        const { is_active_default: _drop, ...rest } = m;
        return rest;
      });
      if (changed) {
        providers[i] = { ...sib, models: nextModels };
        replaceCard(sib.plugin);
        dirty = true;
      }
    }
    if (dirty) persist();
  };

  const handleUpdateModels = (p: string, req: ProviderModelsRequest, focusSel: string): void => {
    const bk = `l:${p}`;
    const label = req.action === 'add' ? 'Add model'
      : req.action === 'remove' ? 'Remove model'
      : req.action === 'set_default' ? 'Set default model'
      : req.action === 'toggle' ? (req.enabled ? 'Enable model' : 'Disable model')
      : 'Refresh models';
    if (busy.has(bk) || sig.aborted || rejectOff(label) || !api.updateModels) return;
    if (req.action === 'add' && !req.model?.trim()) {
      modelNotices.set(p, { tone: 'warning', text: 'Enter a model ID before adding.' });
      focusFirst(replaceCard(p), 'imp-input[data-part="add-model-input"]');
      return;
    }
    modelNotices.delete(p);
    const working = req.action === 'add' ? `Adding model ${req.model!.trim()}\u2026`
      : req.action === 'remove' ? `Removing model ${req.model ?? ''}\u2026`
      : req.action === 'set_default' ? `Setting ${req.model ?? 'model'} as default\u2026`
      : req.action === 'toggle' ? `${req.enabled ? 'Enabling' : 'Disabling'} ${req.model ?? 'model'}\u2026`
      : 'Refreshing models\u2026';
    void runOp(p, bk, req.action, working, async (dead) => {
      const res = await api.updateModels!(p, req.action === 'add' ? { ...req, model: req.model!.trim() } : req, sig);
      if (dead()) return null;
      if (res.ok === false) throw new Error(res.note || `Could not ${label.toLowerCase()}.`);
      if (req.action === 'add') {
        modelDrafts.delete(p);
        const inp = cardEls.get(p)?.querySelector<ImpInput>('imp-input[data-part="add-model-input"]');
        if (inp) inp.value = '';
      }
      await applyOrReload(res.setup);
      if (res.setup) {
        const nextActive = res.active_default_model ?? res.setup.models?.find((m) => m.is_active_default)?.id;
        if (nextActive !== undefined) syncSiblingActiveDefault(p, nextActive);
      }
      if (res.note) modelNotices.set(p, { tone: 'info', text: res.note });
      const done = req.action === 'add' ? `Added ${res.model ?? req.model!.trim()}`
        : req.action === 'remove' ? `Removed ${res.model ?? req.model ?? 'model'}`
        : req.action === 'set_default' ? `Default model set to ${res.model ?? req.model ?? 'model'}`
        : req.action === 'toggle' ? `${req.enabled ? 'Enabled' : 'Disabled'} ${res.model ?? req.model ?? 'model'}`
        : (typeof res.discovered_count === 'number' && res.discovered_count > 0
          ? `Refreshed (${res.discovered_count} discovered)`
          : 'Models refreshed');
      return [done, 'ok'];
    }, (err) => {
      const msg = errMsg(err);
      modelNotices.set(p, { tone: 'danger', text: msg });
      return [msg, 'danger'];
    }, (card) => { syncInlineErr(); focusFirst(card, focusSel); });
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

  const buildSecretBox = (r: ProviderSetupReport, cli: ProviderCliAccess, s: ProviderSecretStatus, step: ProviderStepView | undefined, count: number, off: boolean, allowPrimary = true): HTMLElement => {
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
    inp.placeholder = s.placeholder || (upd ? 'Paste new key\u2026' : 'Paste API key\u2026');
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
      div(P + 'row', inp, btn(saving ? 'Saving\u2026' : upd ? 'Save new key' : 'Save key', allowPrimary ? 'primary' : 'secondary', 'save-secret', () => { void handleSaveSecret(p, s, inp.value); }, dis, kds), canClose && btn('Cancel', 'ghost', 'cancel-secret', close, isBusy)),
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
    const meta = opts.getMeta?.(p) ?? null;
    const title = providerTitle(r, meta);
    const st = computeProviderStatus(r);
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
    sw.checked = enabledOv.get(p) ?? r.enabled; sw.disabled = busy.has(`t:${p}`) || off;
    Object.assign(sw.dataset, { action: 'toggle-provider', provider: p });
    sw.setAttribute('aria-label', `Enable ${title}`);
    sw.addEventListener('imp-change', () => { void handleToggle(p, sw.checked); });
    const cErr = cardErrors.get(p), errCo = cErr ? callout('danger', { part: 'provider-error' }, [span(cErr)]) : null;
    const cardHead = div(
      isOpen ? `${P}head imp-section-sticky-head` : P + 'head',
      div(`${P}col ${P}info`, div(P + 'tr', h('h4', P + 'title', title), badge(st.label, st.tone, 'provider-status', true), fb), h('p', P + 'sub', quietSubtitle(r, d, meta))),
      div(P + 'ctrls', gBtn, sw),
    );
    if (isOpen) {
      cardHead.dataset['impStickyHead'] = '1';
      cardHead.dataset['impStickyLabel'] = title;
      cardHead.dataset['impStickyCollapsed'] = 'false';
    }
    const card = h(
      'article', P + 'card', undefined,
      {
        provider: p,
        enabled: String(r.enabled),
        status: READY_CODES.has(st.code) ? 'ready' : st.code,
        accessStatus: st.code,
        effectiveAccess: eff,
        ...(isOpen ? { impStickySection: '1' } : {}),
      },
      cardHead,
      !isOpen && errCo,
    );
    if (!isOpen) return card;

    const steps = r.onboarding?.steps ?? [], stepOf = (k: ProviderStepKind) => steps.find((s) => s.kind === k);
    const badBins = (r.binaries ?? []).filter((b) => b.state !== 'ready');
    const inst = steps.length
      ? steps.find((s) => s.kind === 'install' && s.status !== 'complete' && s.status !== 'skipped' && !(r.custom_command && s.id === 'acp_command'))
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

    let hasCliPrimary = false;
    let cliTrack: HTMLElement | null = null;
    if (cli.declared) {
      const rawS = authSess.get(p), live = isActive(rawS) ? rawS : null, aCur = busy.get(`a:${p}`), aDis = !!aCur || off;
      const aNot = authNotices.get(p), recDev = !!(cli.device_auth_recommended && cli.has_device_login);
      const canAuth = !!api.startAuth, help = authStep?.body || cli.help, presets = extractPresetCliRows(r);
      let bodyEl: HTMLElement;
      if (live) {
        const ch = live.challenge;
        const cbMode = resolveCallbackMode(ch, live.state);
        const isOob = cbMode === 'oob_code';
        let cbBox: HTMLElement | null = null;
        if (cbMode && api.submitAuthCallback) {
          hasCliPrimary = true;
          const cbHint = h('p', P + 'hint', undefined, { part: 'auth-callback-hint' });
          cbHint.setAttribute('aria-live', 'polite');
          const applyCbHint = (v: string): void => {
            const res = validateAuthCallbackInput(v, ch, live.state);
            cbHint.hidden = !res;
            cbHint.textContent = res?.text ?? '';
            if (res) {
              cbHint.dataset['tone'] = res.tone;
              cbHint.dataset['valid'] = String(res.ok);
            } else {
              delete cbHint.dataset['tone'];
              delete cbHint.dataset['valid'];
            }
          };
          const expOrig = parseExpectedLoopbackOrigin(ch?.expected_callback_origin);
          const expPath = ch?.expected_callback_path && isCleanCallbackPath(ch.expected_callback_path) ? ch.expected_callback_path : '/callback';
          const expUrlHint = `http://${expOrig ? `${expOrig.host}:${expOrig.port}` : 'localhost:<port>'}${expPath}`;
          const cbInp = doc.createElement('imp-input') as ImpInput;
          cbInp.type = 'password';
          cbInp.size = 'sm';
          cbInp.disabled = aDis;
          cbInp.placeholder = isOob ? 'Paste authorization code\u2026' : 'Paste redirect URL\u2026';
          Object.assign(cbInp.dataset, { impSecret: '1', secret: '1', part: 'auth-callback-input', callbackMode: cbMode });
          cbInp.setAttribute('autocomplete', 'off');
          cbInp.setAttribute('aria-label', isOob ? `${title} authorization code` : `${title} loopback redirect URL`);
          const initCb = cbDrafts.get(p) ?? '';
          if (initCb) cbInp.value = initCb;
          applyCbHint(initCb);
          const onCbInput = (): void => {
            if (cbInp.value) cbDrafts.set(p, cbInp.value); else cbDrafts.delete(p);
            applyCbHint(cbInp.value);
          };
          cbInp.addEventListener('imp-input', onCbInput);
          cbInp.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !aDis) {
              ev.preventDefault();
              void handleSubmitCallback(p, cbInp.value, cbInp);
            }
          });
          const rem = typeof ch?.remaining_attempts === 'number' && Number.isFinite(ch.remaining_attempts)
            ? Math.max(0, Math.trunc(ch.remaining_attempts))
            : null;
          cbBox = pdiv(
            'col',
            { part: 'auth-callback-box', callbackMode: cbMode },
            copy(
              isOob
                ? 'After approving in your browser, copy the one-time authorization code (or full https:// callback URL) and paste it below.'
                : `After approving, your browser will redirect to ${expUrlHint} (which won\u2019t connect) \u2014 copy that full address bar URL and paste it below.`,
              'auth-callback-help',
            ),
            div(
              P + 'row',
              cbInp,
              btn(aCur === 'callback' ? 'Completing\u2026' : 'Complete Sign-In', 'primary', 'submit-auth-callback', () => { void handleSubmitCallback(p, cbInp.value, cbInp); }, aDis),
            ),
            cbHint,
            rem !== null && h('p', P + 'hint', `${rem} ${rem === 1 ? 'attempt' : 'attempts'} remaining before this sign-in session resets.`, { part: 'auth-callback-attempts' }),
            h('p', P + 'hint', 'CLI subscription OAuth runs the provider\u2019s unmodified official CLI on your own instance; follow each provider\u2019s subscription vs. metered API terms.', { part: 'auth-terms-note' }),
          );
        }
        bodyEl = pdiv(
          'challenge', { part: 'auth-challenge', sessionState: live.state, ...(cbMode ? { callbackMode: cbMode } : {}) },
          h('span', P + 'step-title', `Complete ${!isOob && live.effective_action === DEV_LOGIN ? 'device-code' : 'CLI'} sign-in`),
          live.message && copy(sanitizeCallbackMessage(live.message)),
          div(
            P + 'row',
            link(ch?.verification_url, cbMode ? `Open ${title} Sign-In` : 'Open sign-in page', 'link', 'auth-challenge-link'),
            ch?.user_code && h('code', P + 'code', ch.user_code, { part: 'auth-user-code' }),
            ch?.user_code && copyBtn(ch.user_code, 'device code', 'Copy code', 'secondary', 'copy-auth-code'),
            btn(aCur === 'cancel' ? 'Cancelling\u2026' : 'Cancel', 'ghost', 'cancel-auth', () => handleCancelAuth(p), aCur === 'cancel'),
          ),
          cbBox,
          !cbBox && live.guidance && h('p', P + 'hint', sanitizeCallbackMessage(live.guidance), { part: 'auth-guidance' }),
        );
        bodyEl.setAttribute('role', 'status');
        onEsc(bodyEl, () => handleCancelAuth(p));
      } else {
        const needsTerm = Boolean(cli.requires_terminal);
        const canSignIn = canAuth && cli.has_login && !needsTerm;
        const isNoBrowser = Boolean(cli.device_login_cmd?.includes('--no-browser'));
        const devLabel = isNoBrowser ? 'No-browser sign-in' : 'Device code';
        const devPrimary = Boolean(canAuth && cli.has_device_login && recDev && !cli.authenticated);
        const signInPrimary = Boolean(canSignIn && !cli.authenticated && !recDev);
        hasCliPrimary = devPrimary || signInPrimary;
        const devB = canAuth && cli.has_device_login && btn(aCur === DEV_LOGIN ? 'Starting\u2026' : devLabel, devPrimary ? 'primary' : recDev ? 'outline' : 'secondary', 'cli-device-login', () => { void handleAuth(p, DEV_LOGIN); }, aDis);
        bodyEl = div(
          P + 'row',
          recDev && devB,
          canSignIn && btn(aCur === 'login' ? 'Signing in\u2026' : cli.authenticated ? 'Re-authenticate' : 'Sign in', signInPrimary ? 'primary' : 'outline', 'cli-sign-in', () => { void handleAuth(p, 'login'); }, aDis),
          !recDev && devB,
          canAuth && cli.authenticated && cli.has_logout && btn(aCur === 'logout' ? 'Signing out\u2026' : 'Sign out', 'ghost', 'cli-sign-out', () => { void handleAuth(p, 'logout'); }, aDis),
          vBtn('auth', 'Verify CLI', 'verify-cli'),
        );
      }
      const isNoBrowserCmd = Boolean(cli.device_login_cmd?.includes('--no-browser'));
      cliTrack = trackShell(
        'cli', 'CLI Sign-In (Subscription)', eff === CLI_LOGIN,
        live ? 'Awaiting sign-in' : cli.authenticated ? 'CLI signed in' : 'Not signed in',
        live ? 'info' : cli.authenticated ? 'ok' : 'warn',
        help && copy(help),
        aNot && callout(aNot.tone, { part: 'auth-notice' }, [
          span(aNot.text),
          aNot.extra && span(aNot.extra),
          aNot.output?.length ? h('pre', P + 'out', aNot.output.join('\n'), { part: 'auth-output' }) : null,
        ]),
        bodyEl,
        cli.requires_terminal && !live && h('p', P + 'hint', 'Requires an interactive terminal \u2014 run the command below in your terminal, then click Verify CLI.', { part: 'terminal-auth-hint' }),
        recDev && !live && h('p', P + 'hint', isNoBrowserCmd ? 'Remote/headless host \u2014 No-browser sign-in recommended.' : 'Remote/headless host \u2014 Device code recommended.', { part: 'device-auth-hint' }),
        cli.login_cmd?.length ? cmdRow(cli.login_cmd.join(' '), 'CLI sign-in command') : null,
        cli.device_login_cmd?.length ? cmdRow(cli.device_login_cmd.join(' '), isNoBrowserCmd ? 'no-browser sign-in command' : 'device-code command') : null,
        presets.length > 0 && h('div', `${P}col ${P}g1`, undefined, { part: 'preset-cli-list' }, ...presets.map((pr) => pdiv(
          'preset', { presetBinary: pr.binary },
          div(P + 'tr', h('span', P + 'step-title', pr.name), h('span', `${P}key ${P}key-muted`, pr.binary), badge(pr.installed ? 'CLI installed' : 'Not installed', pr.installed ? 'ok' : 'neutral')),
          pr.command && cmdRow(pr.command, `${pr.name} login command`),
        ))),
        link(cli.docs_url ?? authStep?.url, authStep?.url_label || 'CLI sign-in docs'),
      );
    }

    const secs = r.secrets ?? [];
    const isSecOpen = (s: ProviderSecretStatus): boolean =>
      openEditors.has(sk(p, s.key)) || (!s.present && !cli.authenticated && !s.satisfied_by_auth && !cli.declared && (secs.length === 1 || !s.optional));
    const hasOpenSecret = ap.declared && secs.some(isSecOpen);
    let secretPrimaryUsed = hasCliPrimary;
    const apiTrack = ap.declared && trackShell(
      'api', 'API Key (Metered)', eff === API_KEY,
      ap.configured ? (ap.has_stored_key ? 'API key saved' : 'API key (env)') : 'Not configured',
      ap.configured ? 'ok' : cli.authenticated ? 'neutral' : 'warn',
      ap.has_env_key && !ap.has_stored_key && copy(eff === CLI_LOGIN ? 'Ambient env API key detected, overridden by active CLI sign-in.' : 'Using ambient env API key. Save a vault key to manage it here.', 'ambient-env-note'),
      ...secs.map((s) => {
        const allow = !secretPrimaryUsed && isSecOpen(s);
        if (allow) secretPrimaryUsed = true;
        return buildSecretBox(r, cli, s, secStep, secs.length, off, allow);
      }),
      cli.declared && secs.length > 0 && div(P + 'row', vBtn('secret', 'Verify API key', 'verify-api')),
    );

    const pTgt: ProviderVerifyTarget = hasBoth ? 'both' : cli.declared ? 'auth' : 'secret';
    const pBtn = vBtn(pTgt, hasBoth ? 'Verify both' : cli.declared ? 'Verify CLI' : 'Verify API key', 'verify-provider', r.state === 'ready' && !hasCliPrimary && !hasOpenSecret ? 'primary' : 'secondary', { verifyTarget: pTgt });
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
          rec.recovery && inlineSpan(rec.recovery),
          !rec.ok && link(rec.help_url ?? docs, 'Open provider console', 'tlink', 'verify-help-link'),
        ],
        heading,
      );
      recCo.setAttribute('role', 'status');
    }

    let customCmdBox: HTMLElement | null = null;
    if (r.custom_command) {
      const cc = r.custom_command;
      const cd = cmdDrafts.get(p);
      const cBusy = busy.has(`c:${p}`);
      const cDis = cBusy || off || !api.setCustomCommand;
      const mkCmdInp = (part: string, lbl: string, ph: string, val: string): readonly [HTMLElement, ImpInput] => {
        const inp = doc.createElement('imp-input') as ImpInput;
        inp.size = 'sm'; inp.disabled = cDis; inp.placeholder = ph; inp.value = val;
        inp.dataset['part'] = part;
        inp.setAttribute('aria-label', `${title} ${lbl}`);
        inp.setAttribute('autocomplete', 'off');
        return [div(P + 'fld', h('span', P + 'fld-lbl', lbl), inp), inp];
      };
      const [cmdFld, cmdInp] = mkCmdInp('acp-command-input', 'Command', 'e.g. my-agent-acp', cd?.command ?? cc.command ?? '');
      const [argsFld, argsInp] = mkCmdInp('acp-args-input', 'Arguments', 'e.g. acp --stdio', cd?.args ?? formatCommandArgs(cc.args));
      const [envFld, envInp] = mkCmdInp('acp-env-input', 'Environment (non-secret)', 'KEY=value, FOO=bar', cd?.env ?? formatChildEnv(cc.child_env));
      const saveDraft = (): void => { cmdDrafts.set(p, { command: cmdInp.value, args: argsInp.value, env: envInp.value }); };
      const submitCmd = (): void => handleSaveCustomCommand(p, cmdInp.value, argsInp.value, envInp.value);
      for (const inp of [cmdInp, argsInp, envInp]) {
        inp.addEventListener('imp-input', saveDraft);
        inp.addEventListener('keydown', (ev) => {
          if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !cDis) { ev.preventDefault(); submitCmd(); }
        });
      }
      const cmdBin = (r.binaries ?? [])[0];
      const cmdBadge = cmdBin
        ? cmdBin.state === 'ready'
          ? badge('Binary found', 'ok', 'acp-command-status')
          : cmdBin.state === 'error'
            ? badge('Invalid binary', 'danger', 'acp-command-status')
            : badge('Binary missing', 'warn', 'acp-command-status')
        : badge('Not configured', 'warn', 'acp-command-status');
      const cmdDiag = cmdBin && cmdBin.state !== 'ready' && cmdBin.diagnostic
        ? h('p', P + 'hint', cmdBin.diagnostic, { part: 'acp-command-diagnostic', tone: 'warn' })
        : null;
      const cn = cmdNotices.get(p);
      const cnCo = cn ? callout(cn.tone, { part: 'acp-command-notice' }, [inlineSpan(cn.text)]) : null;
      if (cnCo) cnCo.setAttribute('role', 'status');
      customCmdBox = pdiv(
        'box', { part: 'custom-command-section' },
        div(P + 'sb', div(P + 'tr', h('h5', P + 'step-title', 'Custom ACP command'), cmdBadge)),
        copy('Run any ACP v1 stdio executable. Save API keys in the API Key section below, never in environment overrides.'),
        cmdDiag,
        div(P + 'fields', cmdFld, argsFld, envFld),
        div(P + 'row', btn(cBusy ? 'Saving\u2026' : 'Save command', 'secondary', 'save-acp-command', submitCmd, cDis)),
        cnCo,
      );
    }

    let modelsBox: HTMLElement | null = null;
    if (r.models !== undefined || (r.is_harness_provider === true && !!api.updateModels)) {
      const mList = r.models ?? [];
      const enabledCount = mList.filter((m) => m.enabled !== false).length;
      const exposed = isModelsExposed(r);
      const isReady = r.enabled && r.state === 'ready';
      const lCur = busy.get(`l:${p}`);
      const lDis = !!lCur || off || !api.updateModels;
      const mBadge = exposed
        ? badge(`${enabledCount} exposed`, 'ok', 'provider-models-status')
        : badge('Not exposed', 'neutral', 'provider-models-status');
      const refBtn = btn(
        lCur === 'refresh' ? 'Refreshing\u2026' : 'Refresh',
        'ghost',
        'refresh-provider-models',
        () => handleUpdateModels(p, { action: 'refresh' }, actSel('refresh-provider-models')),
        lDis,
      );
      refBtn.setAttribute('aria-label', `Refresh ${title} models`);
      const addInp = doc.createElement('imp-input') as ImpInput;
      addInp.size = 'sm'; addInp.disabled = lDis;
      addInp.placeholder = 'Model ID (e.g. my-model)';
      addInp.dataset['part'] = 'add-model-input';
      addInp.setAttribute('aria-label', `Add custom model ID for ${title}`);
      addInp.setAttribute('autocomplete', 'off');
      const initMd = modelDrafts.get(p) ?? '';
      if (initMd) addInp.value = initMd;
      addInp.addEventListener('imp-input', () => {
        if (addInp.value) modelDrafts.set(p, addInp.value); else modelDrafts.delete(p);
      });
      const submitAdd = (): void => handleUpdateModels(p, { action: 'add', model: addInp.value }, 'imp-input[data-part="add-model-input"]');
      addInp.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !lDis) { ev.preventDefault(); submitAdd(); }
      });
      const addBtn = btn(lCur === 'add' ? 'Adding\u2026' : '+ Add model', 'secondary', 'add-provider-model', submitAdd, lDis);
      const rows = mList.map((md) => {
        const isOn = md.enabled !== false;
        const isActiveDef = md.is_active_default === true;
        const isProvDef = md.is_default === true;
        const tag = md.source === 'custom' ? 'Custom'
          : (isProvDef && !isActiveDef) ? 'Default'
          : md.source === 'discovered' ? 'Discovered'
          : md.source === 'configured' ? 'Configured'
          : '';
        const defBadge = isActiveDef
          ? badge('Active default', 'ok', 'provider-model-default')
          : (md.source === 'custom' && isProvDef ? badge('Default', 'neutral', 'provider-model-default') : null);
        let defBtn: ImpButton | null = null;
        if (api.updateModels && isOn && !(isReady ? isActiveDef : isProvDef)) {
          defBtn = btn('Set default', 'ghost', 'set-default-provider-model', () => handleUpdateModels(p, { action: 'set_default', model: md.id }, actSel('add-provider-model')), lDis, { modelId: md.id });
          defBtn.setAttribute('aria-label', `Set ${md.id} as default model`);
        }
        let rmBtn: ImpButton | null = null;
        if (md.source === 'custom' && api.updateModels) {
          rmBtn = btn('Remove', 'ghost', 'remove-provider-model', () => handleUpdateModels(p, { action: 'remove', model: md.id }, actSel('add-provider-model')), lDis, { modelId: md.id });
          rmBtn.setAttribute('aria-label', `Remove model ${md.id}`);
        }
        let mSw: ImpSwitch | null = null;
        if (api.updateModels) {
          mSw = doc.createElement('imp-switch') as ImpSwitch;
          mSw.size = 'sm';
          mSw.checked = isOn;
          mSw.disabled = lDis;
          Object.assign(mSw.dataset, { action: 'toggle-provider-model', provider: p, modelId: md.id });
          mSw.setAttribute('aria-label', `Enable model ${md.id}`);
          const escId = md.id.replace(/["\\]/g, '\\$&');
          const swEl = mSw;
          mSw.addEventListener('imp-change', () => {
            handleUpdateModels(p, { action: 'toggle', model: md.id, enabled: swEl.checked }, `imp-switch[data-action="toggle-provider-model"][data-model-id="${escId}"]`);
          });
        }
        return h(
          'li', P + 'model', undefined, { part: 'provider-model-row', modelId: md.id, modelSource: md.source, modelEnabled: String(isOn) },
          div(
            P + 'model-main',
            h('span', P + 'model-label', md.label || md.id),
            md.label && md.label !== md.id && h('code', `${P}key ${P}key-muted`, md.id),
            defBadge,
            tag && badge(tag, md.source === 'custom' ? 'info' : 'neutral', 'provider-model-tag'),
          ),
          (defBtn || rmBtn || mSw) ? div(P + 'model-ctrls', defBtn, rmBtn, mSw) : null,
        );
      });
      const mn = modelNotices.get(p);
      const mnCo = mn ? callout(mn.tone, { part: 'provider-models-notice' }, [inlineSpan(mn.text)]) : null;
      if (mnCo) mnCo.setAttribute('role', 'status');
      modelsBox = pdiv(
        'box', { part: 'models-section', exposed: String(exposed) },
        div(P + 'sb', div(P + 'tr', h('h5', P + 'step-title', 'Models'), mBadge), refBtn),
        copy(
          exposed
            ? 'Automatically available in the Add agent model picker.'
            : (isReady && mList.length > 0
              ? 'Turn on at least one model (or add a custom model ID) to expose it in the Add agent model picker.'
              : 'Enable and finish setup to expose these models in the Add agent model picker.'),
          'provider-models-hint',
        ),
        rows.length > 0
          ? h('ul', P + 'models', undefined, { part: 'provider-models-list' }, ...rows)
          : h('p', P + 'hint', 'No models listed yet. Refresh or add a custom model ID below.', { part: 'provider-models-empty' }),
        div(P + 'row', addInp, addBtn),
        mnCo,
      );
    }

    const foot = div(P + 'foot', fr?.last_verified && span(`Instructions verified ${fr.last_verified}`), link(docs, 'Official docs', 'tlink', 'docs-link'));
    const cNote = cardNotices.get(p);
    const noteCo = cNote ? callout(cNote.tone, { part: 'provider-activation' }, [span(cNote.text)]) : null;
    if (noteCo) noteCo.setAttribute('role', 'status');
    const guide = pdiv(
      'guide', { part: 'provider-guide' },
      errCo,
      noteCo,
      off && h('p', P + 'hint', `Offline \u2014 actions disabled (${PROVIDER_OFFLINE_CODE}).`, { part: 'offline-note', code: PROVIDER_OFFLINE_CODE, tone: 'warn' }),
      inst && pdiv(
        'box', { part: 'install-section', stepKind: 'install' },
        h('h5', P + 'step-title', inst.title),
        inst.body && copy(inst.body),
        ...badBins.flatMap((b) => {
          const rc = b.install_recipes?.find((x) => x.prerequisite_present) ?? b.install_recipes?.[0];
          const diag = b.diagnostic && (b.state === 'error' || b.state === 'outdated')
            ? h('p', P + 'hint', b.diagnostic, { part: 'binary-diagnostic', tone: 'warn' })
            : null;
          return [diag, rc?.command && cmdRow(rc.command, `${b.name} install command`)];
        }),
        link(inst.url ?? docs, inst.url_label || 'Open documentation'),
      ),
      customCmdBox,
      modeBar,
      (cliTrack || apiTrack) && pdiv('tracks', { part: 'provider-tracks' }, cliTrack, apiTrack),
      modelsBox,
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
    const showEmpty = !modifiedOnly && (
      EXPLICIT_SECTIONS.has(skey)
      || (!query.trim() && (skey === 'models' || skey === 'plugins') && (!loaded || loading || loadError !== null))
      || (!!opts.container && !query.trim() && !skey)
    );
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
        syncInlineErr();
      } else {
        stopLoadTimer(); loadingEl.hidden = true;
        const isErr = !!loadError && !providers.length;
        const isFiltered = !isErr && providers.length > 0 && !matched.length;
        if (isErr || !matched.length) {
          stateCard.hidden = !isErr && !loaded;
          stateCard.kind = isErr ? (off ? 'offline' : 'error') : 'empty';
          stateCard.title = isErr
            ? (off ? 'Offline' : 'Could not load providers')
            : isFiltered ? 'No matching providers' : 'No provider packages found';
          stateCard.description = isErr
            ? loadError!
            : isFiltered
              ? 'No provider packages match the current filter.'
              : 'Reload to check for built-in providers, or install a provider package declaring setup metadata.';
          const hasQuery = Boolean(query.trim());
          const showEscape = Boolean(opts.onOpenSettings) && (!opts.container || hasQuery || Boolean(skey));
          escapeBtn.hidden = !showEscape;
          if (showEscape) {
            escapeBtn.variant = isFiltered ? 'primary' : 'secondary';
            escapeLabel.textContent = opts.container
              ? (hasQuery ? 'Clear filters' : 'Back to Settings')
              : 'Open Provider Settings';
          }
          retryBtn.hidden = isFiltered && showEscape;
          retryBtn.variant = 'primary';
          retryBtn.disabled = loading || off;
          retryLabel.textContent = isErr
            ? (loading ? 'Retrying\u2026' : 'Retry')
            : (loading ? 'Reloading\u2026' : 'Reload providers');
          list.hidden = true;
          syncInlineErr();
        } else {
          stateCard.hidden = true; list.hidden = false;
          syncInlineErr();
          const act = doc.activeElement, ids = new Set(matched.map((p) => p.plugin));
          let stickyDirty = false;
          for (const [id, el] of [...cardEls]) if (!ids.has(id)) {
            if (el.hasAttribute('data-imp-sticky-section')) stickyDirty = true;
            cardEls.delete(id); cardSigs.delete(id); el.remove();
          }
          matched.forEach((p, i) => {
            const cs = cardSig(p, off), prev = cardEls.get(p.plugin);
            let node = prev;
            if (!prev || cardSigs.get(p.plugin) !== cs) {
              if (prev) {
                if (prev.hasAttribute('data-imp-sticky-section')) stickyDirty = true;
                captureDrafts(p.plugin, prev);
              }
              const fk = prev && act && prev.contains?.(act) ? act.closest?.<HTMLElement>('imp-input[data-secret-key]')?.dataset['secretKey'] : null;
              node = buildCard(p);
              cardEls.set(p.plugin, node); cardSigs.set(p.plugin, cs);
              if (prev?.parentNode === list) prev.replaceWith(node);
              if (fk) focusFirst(node, inpSel(fk));
            }
            const cur = list.children[i] ?? null;
            if (cur !== node) list.insertBefore(node!, cur);
          });
          if (expanded.size > 0 || stickyDirty) notifyStickyChange(expanded.size > 0);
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
      const wasLoaded = loaded;
      setOverview(res); loaded = true; loadError = null; loadErrorForced = false;
      if (
        opts.onboarding?.autoOpenFirstRun &&
        !wasLoaded &&
        !rOpts?.force &&
        !autoOpenedOnboarding &&
        shouldShowFirstRunOnboarding({
          providers,
          ...(opts.onboarding.storage !== undefined ? { storage: opts.onboarding.storage } : {}),
          ...(opts.onboarding.storageKey ? { storageKey: opts.onboarding.storageKey } : {}),
          readOnly: opts.onboarding.isReadOnly?.() === true,
        })
      ) {
        autoOpenedOnboarding = true;
        openOnboarding(1);
      }
    } catch (err) {
      if (sig.aborted || gen !== reqGen) return;
      const st = errStatus(err);
      if (st === 401 || st === 403) {
        wipeAll(); providers = []; storeMeta = undefined; list.replaceChildren(); cache?.clear(st);
      }
      loadError = errMsg(err); loadErrorForced = rOpts?.force === true; loaded = true;
    } finally {
      sig.removeEventListener('abort', onAb);
      if (gen === reqGen && !sig.aborted) { fetchAc = null; loading = false; sync(); }
    }
  };

  const reset = (): void => {
    resetGen++; cancelFetch(); stopLoadTimer(); toasts.clear(); wipeAll();
    expanded.clear(); cardErrors.clear(); busy.clear();
    providers = []; storeMeta = undefined; loaded = false; loadError = null; loadErrorForced = false; lastAutoSec = '';
    inlineErr.hidden = true; list.replaceChildren(); sync();
  };

  sig.addEventListener('abort', () => { stopLoadTimer(); cancelFetch(); toasts.clear(); wipeAll(); }, { once: true });

  const seeded = cache ? sanitizeProviderSetupForCache(cache.peek()) : null;
  if (seeded) { providers = sortProviders(seeded.plugins); storeMeta = seeded.secret_store; loaded = true; }
  sync();
  void refresh();
  return { sync, refresh, reset, isVisible: () => !section.hidden, openOnboarding };
}

const readObStore = (s: OnboardingStorageLike | null | undefined, k: string): string | null => {
  try { return s?.getItem(k) ?? null; } catch { return null; }
};
const writeObStore = (s: OnboardingStorageLike | null | undefined, k: string, v: string): void => {
  try { s?.setItem(k, v); } catch { /* ignore quota/private-mode errors */ }
};

/** Parses a stored or untrusted update policy token fail-closed. */
export function parseUpdatePolicy(raw: unknown): UpdatePolicy | null {
  return raw === 'prompt' || raw === 'auto_idle' || raw === 'manual' ? raw : null;
}

/** Maps a plain-language `UpdatePolicy` onto `[upgrade]` config booleans. */
export function updatePolicyToSettings(policy: UpdatePolicy): {
  readonly enabled: boolean;
  readonly autoApply: boolean;
  readonly deferWhenBusy: boolean;
} {
  if (policy === 'auto_idle') return { enabled: true, autoApply: true, deferWhenBusy: true };
  if (policy === 'manual') return { enabled: false, autoApply: false, deferWhenBusy: true };
  return { enabled: true, autoApply: false, deferWhenBusy: true };
}

/** Derives the matching `UpdatePolicy` from `[upgrade]` config booleans. */
export function settingsToUpdatePolicy(cfg: { readonly enabled?: boolean | null; readonly autoApply?: boolean | null }): UpdatePolicy {
  if (cfg.enabled === false) return 'manual';
  if (cfg.autoApply === true) return 'auto_idle';
  return 'prompt';
}

function hasDetectedCredentials(r: ProviderSetupReport): boolean {
  const d = resolveDualTrack(r);
  return Boolean(d.cli_access.authenticated || d.api_access.configured || r.onboarding?.auto_detected?.already_authenticated);
}

function isProviderConnected(r: ProviderSetupReport): boolean {
  if (!r.enabled || r.state !== 'ready') return false;
  return resolveDualTrack(r).effective_access !== UNCONF
    || hasDetectedCredentials(r)
    || Boolean(r.custom_command?.command?.trim());
}

function detectedSourceLabel(r: ProviderSetupReport): string | null {
  const d = resolveDualTrack(r);
  if (d.cli_access.authenticated && d.api_access.configured) return 'Signed-in CLI & API key detected';
  if (d.cli_access.authenticated) return 'Signed-in local CLI detected';
  if (d.api_access.has_stored_key) return 'Saved API key ready';
  if (d.api_access.has_env_key) return 'Environment API key detected';
  if (r.onboarding?.auto_detected?.already_authenticated) {
    const src = formatAuthSources(r.onboarding.auto_detected.sources);
    return src ? `Detected (${src})` : 'Credentials detected';
  }
  return null;
}

/** Returns true when first-run onboarding should open (zero connected providers, not dismissed, not read-only). */
export function shouldShowFirstRunOnboarding(opts: {
  readonly providers: readonly ProviderSetupReport[];
  readonly storage?: OnboardingStorageLike | null;
  readonly storageKey?: string;
  readonly readOnly?: boolean;
}): boolean {
  if (opts.readOnly) return false;
  const key = opts.storageKey?.trim() || FIRST_RUN_ONBOARDING_KEY;
  const stored = readObStore(opts.storage, key);
  if (stored === '1' || stored === 'done' || stored === 'dismissed') return false;
  return !opts.providers.some(isProviderConnected);
}

/** Mounts the dismissible, revisit-able 3-step first-run onboarding `<imp-sheet>`. */
export function mountFirstRunOnboardingSheet(
  host: HTMLElement,
  opts: FirstRunOnboardingOptions,
): MountedFirstRunOnboarding {
  const doc = host.ownerDocument;
  defineBadge(); defineButton(); defineCallout(); defineInput();
  void ImpSheet;
  ensureProvStyles(doc);

  const ac = new AbortController();
  const sig = ac.signal;
  const onParentAbort = (): void => dispose();
  opts.signal.addEventListener('abort', onParentAbort, { once: true });

  const doneKey = opts.storageKey?.trim() || FIRST_RUN_ONBOARDING_KEY;
  const policyKey = opts.policyStorageKey?.trim() || UPDATE_POLICY_STORAGE_KEY;
  const resolveInitialPolicy = (): UpdatePolicy =>
    opts.getUpdatePolicy?.()
    ?? opts.initialPolicy
    ?? parseUpdatePolicy(readObStore(opts.storage, policyKey))
    ?? 'prompt';

  let step: FirstRunOnboardingStep = 1;
  let policy: UpdatePolicy = resolveInitialPolicy();
  let providers: ProviderSetupReport[] = opts.initialProviders ? sortProviders(opts.initialProviders) : [];
  let loaded = Boolean(opts.initialProviders);
  let loading = false;
  let busy = false;
  let selectedPlugin: string | null = null;
  let keyDraft = '';
  let statusNotice: { readonly tone: CalloutTone; readonly text: string } | null = null;
  let closeReason: 'dismiss' | 'complete' | 'handoff' | null = null;
  let activeKeyInput: ImpInput | null = null;
  let disposed = false;

  const mkEl = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string): HTMLElementTagNameMap[K] => {
    const el = doc.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined) el.textContent = text;
    return el;
  };
  const mkBtn = (label: string, variant: ButtonVariant, action: string, fn: () => void, disabled = false): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = variant;
    b.disabled = disabled;
    b.dataset['action'] = action;
    b.textContent = label;
    b.addEventListener('click', fn, { signal: sig });
    return b;
  };
  const mkBadge = (text: string, tone: BadgeTone): ImpBadge => {
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.size = 'sm';
    b.variant = 'soft';
    b.tone = tone;
    b.textContent = text;
    return b;
  };

  const sheet = doc.createElement('imp-sheet') as ImpSheet;
  sheet.className = 'imp-wb-ob-sheet';
  sheet.dataset['part'] = 'first-run-onboarding-sheet';
  sheet.side = 'bottom';
  sheet.detents = [0.92];
  sheet.activeDetent = 0.92;
  sheet.dismissible = true;
  sheet.modal = true;
  sheet.title = 'Welcome to Impromptu';
  sheet.hidden = true;

  const wrap = mkEl('div', 'imp-wb-ob-wrap');
  const stepsOl = mkEl('ol', 'imp-wb-ob-steps');
  stepsOl.dataset['part'] = 'onboarding-stepper';
  stepsOl.setAttribute('aria-label', 'Setup steps');
  const stepBtns = FIRST_RUN_ONBOARDING_STEPS.map((s) => {
    const li = mkEl('li');
    const b = mkEl('button', 'imp-wb-ob-step-btn', `${s.step}. ${s.label}`);
    b.type = 'button';
    b.dataset['step'] = String(s.step);
    b.addEventListener('click', () => {
      if (busy) return;
      statusNotice = null;
      step = s.step;
      render();
    }, { signal: sig });
    li.append(b);
    stepsOl.append(li);
    return b;
  });

  const body = mkEl('div', 'imp-wb-ob-body');
  body.dataset['part'] = 'onboarding-body';
  const foot = mkEl('div', 'imp-wb-ob-foot');
  foot.dataset['part'] = 'onboarding-footer';
  if (opts.onTryDemo || opts.onOpenCloudLauncher) {
    const choice = mkEl('div', 'imp-wb-ob-card');
    choice.dataset['part'] = 'welcome-cloud-choice';
    const row = mkEl('div', 'imp-wb-ob-row');
    row.append(mkEl('p', 'imp-wb-ob-sub', 'Explore locally in a disposable demo or deploy your own always-on instance.'));
    const actions = mkEl('div', 'imp-wb-ob-row');
    if (opts.onTryDemo) {
      const demoBtn = doc.createElement('imp-button') as ImpButton;
      demoBtn.size = 'sm'; demoBtn.variant = 'secondary'; demoBtn.dataset['action'] = 'try-demo';
      demoBtn.textContent = 'Try Demo';
      demoBtn.addEventListener('click', () => { opts.onTryDemo?.(); }, { signal: sig });
      actions.append(demoBtn);
    }
    if (opts.onOpenCloudLauncher) {
      const cloudBtn = doc.createElement('imp-button') as ImpButton;
      cloudBtn.size = 'sm'; cloudBtn.variant = 'outline'; cloudBtn.dataset['action'] = 'open-cloud-launcher';
      cloudBtn.textContent = 'Set up on Cloud (Free Tier)';
      cloudBtn.addEventListener('click', () => {
        if (sheet.open) {
          closeReason = 'handoff';
          sheet.close('programmatic');
        }
        opts.onOpenCloudLauncher?.();
      }, { signal: sig });
      actions.append(cloudBtn);
    }
    row.append(actions);
    choice.append(row);
    wrap.append(choice);
  }
  wrap.append(stepsOl, body, foot);
  sheet.append(wrap);
  host.append(sheet);

  const wipeSecret = (): void => {
    keyDraft = '';
    if (activeKeyInput) activeKeyInput.value = '';
    activeKeyInput = null;
  };

  const pickDefaultPlugin = (): void => {
    if (selectedPlugin && providers.some((p) => p.plugin === selectedPlugin)) return;
    const connected = providers.find(isProviderConnected);
    const detected = providers.find(hasDetectedCredentials);
    selectedPlugin = (connected ?? detected ?? providers[0])?.plugin ?? null;
  };

  const enableProvider = async (plugin: string): Promise<{ ok: boolean; setup?: ProviderSetupReport }> => {
    const res = opts.setEnabled
      ? await opts.setEnabled(plugin, true)
      : await opts.api.togglePlugin(plugin, true, sig);
    if (isObj(res)) {
      const setup = isObj(res['setup']) ? (res['setup'] as unknown as ProviderSetupReport) : undefined;
      return { ok: res['ok'] !== false, ...(setup ? { setup } : {}) };
    }
    return { ok: opts.setEnabled ? Boolean(res) : true };
  };

  const upsertProvider = (next: ProviderSetupReport): void => {
    const idx = providers.findIndex((p) => p.plugin === next.plugin);
    if (idx >= 0) providers[idx] = next;
    else providers.push(next);
    opts.onProviderChanged?.(next);
  };

  const loadProviders = async (): Promise<void> => {
    if (loading || sig.aborted) return;
    if (opts.isOffline?.()) {
      if (!loaded) statusNotice = { tone: 'warning', text: 'You are offline. Reconnect to detect providers, or skip for now.' };
      render();
      return;
    }
    loading = true;
    statusNotice = null;
    render();
    try {
      const ov = await opts.api.listSetup(sig);
      if (sig.aborted) return;
      providers = sortProviders(parseSetupOverview(ov).plugins);
      loaded = true;
      pickDefaultPlugin();
    } catch (err) {
      if (sig.aborted) return;
      loaded = true;
      statusNotice = { tone: 'danger', text: errMsg(err) || 'Could not load providers.' };
    } finally {
      loading = false;
      if (!sig.aborted) render();
    }
  };

  const handleUseDetected = async (rep: ProviderSetupReport): Promise<void> => {
    if (busy || sig.aborted) return;
    if (opts.isOffline?.()) { statusNotice = { tone: 'warning', text: 'Reconnect to turn on this provider.' }; render(); return; }
    busy = true;
    statusNotice = null;
    render();
    try {
      let updated: ProviderSetupReport = { ...rep, enabled: true };
      if (!rep.enabled) {
        const en = await enableProvider(rep.plugin);
        if (sig.aborted) return;
        if (!en.ok) { statusNotice = { tone: 'danger', text: 'Could not enable provider.' }; return; }
        if (en.setup) updated = en.setup;
      }
      upsertProvider(updated);
      selectedPlugin = rep.plugin;
      const name = providerTitle(updated, opts.getMeta?.(rep.plugin));
      const st = computeProviderStatus(updated);
      statusNotice = isProviderConnected(updated)
        ? { tone: 'success', text: `${name} is ready to use.` }
        : { tone: 'warning', text: `${name} enabled \u2014 finish setup in Settings \u2192 Model Providers (${st.label}).` };
    } catch (err) {
      if (!sig.aborted) statusNotice = { tone: 'danger', text: errMsg(err) || 'Could not enable provider.' };
    } finally {
      busy = false;
      if (!sig.aborted) render();
    }
  };

  const handleSaveKey = async (rep: ProviderSetupReport, secret: ProviderSecretStatus): Promise<void> => {
    if (busy || sig.aborted) return;
    const raw = (activeKeyInput?.value ?? keyDraft).trim();
    if (!raw) {
      statusNotice = { tone: 'warning', text: 'Paste an API key first, or skip for now.' };
      render();
      return;
    }
    if (opts.isOffline?.()) {
      statusNotice = { tone: 'warning', text: 'Reconnect to save and verify your API key.' };
      render();
      return;
    }
    busy = true;
    statusNotice = null;
    render();
    try {
      const saved = await opts.api.putSecret(rep.plugin, { key: secret.key, value: raw }, sig);
      if (sig.aborted) return;
      wipeSecret();
      let nextRep = saved.setup ?? rep;
      if (!nextRep.enabled) {
        const en = await enableProvider(rep.plugin);
        if (sig.aborted) return;
        if (en.ok) nextRep = en.setup ?? { ...nextRep, enabled: true };
      }
      const ver = await opts.api.verifySetup(rep.plugin, { secretKey: secret.key, target: 'secret' }, sig);
      if (sig.aborted) return;
      if (ver.setup) nextRep = { ...ver.setup, enabled: nextRep.enabled || ver.setup.enabled };
      upsertProvider(nextRep);
      const name = providerTitle(nextRep, opts.getMeta?.(rep.plugin));
      const st = computeProviderStatus(nextRep);
      statusNotice = ver.ok
        ? (isProviderConnected(nextRep)
          ? { tone: 'success', text: `${name} connected and verified.` }
          : { tone: 'warning', text: `Key saved and verified for ${name}. Finish setup in Settings \u2192 Model Providers (${st.label}).` })
        : { tone: 'warning', text: stripLit(ver.message || 'Key saved, but verification did not succeed yet.', raw) };
    } catch (err) {
      if (!sig.aborted) statusNotice = { tone: 'danger', text: errMsg(err, raw) || 'Could not save API key.' };
    } finally {
      busy = false;
      if (!sig.aborted) render();
    }
  };

  const savePolicyAndAdvance = async (): Promise<void> => {
    if (busy || sig.aborted) return;
    busy = true;
    statusNotice = null;
    render();
    try {
      if (opts.onSaveUpdatePolicy) {
        const ok = await opts.onSaveUpdatePolicy(policy);
        if (sig.aborted) return;
        if (ok === false) {
          statusNotice = { tone: 'danger', text: 'Could not save update policy. Try again or pick another option.' };
          return;
        }
      }
      writeObStore(opts.storage, policyKey, policy);
      step = 3;
    } catch (err) {
      if (!sig.aborted) statusNotice = { tone: 'danger', text: errMsg(err) || 'Could not save update policy.' };
    } finally {
      busy = false;
      if (!sig.aborted) render();
    }
  };

  const connectedProvider = (): ProviderSetupReport | null => providers.find(isProviderConnected) ?? null;

  const renderNotice = (): void => {
    if (!statusNotice) return;
    const co = doc.createElement('imp-callout') as ImpCallout;
    co.tone = statusNotice.tone;
    co.dataset['part'] = 'onboarding-notice';
    co.append(mkEl('span', undefined, statusNotice.text));
    body.append(co);
  };

  const renderStep1 = (): void => {
    body.append(
      mkEl('h3', 'imp-wb-ob-title', 'Connect a model provider'),
      mkEl('p', 'imp-wb-ob-sub', 'Use a login or key already on this machine, or paste one API key. You can add more anytime in Settings.'),
    );
    renderNotice();
    if (loading && !loaded) {
      const p = mkEl('p', 'imp-wb-ob-sub', 'Checking for available providers\u2026');
      p.setAttribute('role', 'status');
      body.append(p);
      return;
    }
    if (!providers.length) {
      const actions = mkEl('div', 'imp-wb-ob-row');
      actions.append(mkBtn(
        loading ? 'Reloading\u2026' : 'Reload providers',
        'secondary',
        'onboarding-reload-providers',
        () => { void loadProviders(); },
        loading || busy || opts.isOffline?.() === true,
      ));
      body.append(
        mkEl('p', 'imp-wb-ob-sub', 'No model providers were found yet. You can continue now and configure one later in Settings.'),
        actions,
      );
      return;
    }
    pickDefaultPlugin();
    const hasConn = connectedProvider() !== null;
    const hasOpenKeyEditor = providers.some((rep) => {
      const secrets = rep.secrets ?? [];
      const secret = secrets.find((s) => !s.optional) ?? secrets[0];
      return selectedPlugin === rep.plugin && Boolean(secret) && !isProviderConnected(rep) && !detectedSourceLabel(rep);
    });
    let primaryUsed = hasConn;
    const list = mkEl('div', 'imp-wb-ob-list');
    list.dataset['part'] = 'onboarding-providers';
    for (const rep of providers) {
      const title = providerTitle(rep, opts.getMeta?.(rep.plugin));
      const connected = isProviderConnected(rep);
      const det = detectedSourceLabel(rep);
      const card = mkEl('div', 'imp-wb-ob-card');
      card.dataset['provider'] = rep.plugin;
      const row = mkEl('div', 'imp-wb-ob-row');
      const left = mkEl('div', 'imp-wb-ob-row');
      left.append(mkEl('strong', undefined, title));
      if (connected) left.append(mkBadge('Connected', 'ok'));
      else {
        if (det) left.append(mkBadge('Detected', 'info'));
        if (rep.state === 'needs_binary') left.append(mkBadge(rep.custom_command ? 'Needs command' : 'Needs CLI', 'warn'));
        else if (rep.state === 'outdated') left.append(mkBadge('Update CLI', 'warn'));
        else if (rep.state === 'error') left.append(mkBadge('Error', 'danger'));
      }
      const right = mkEl('div', 'imp-wb-ob-row');
      const secrets = rep.secrets ?? [];
      if (det && !connected && !rep.enabled) {
        const usePrimary = !primaryUsed && !hasOpenKeyEditor;
        if (usePrimary) primaryUsed = true;
        const useBtn = mkBtn('Use detected', usePrimary ? 'primary' : 'secondary', 'onboarding-use-detected', () => { void handleUseDetected(rep); }, busy);
        useBtn.dataset['provider'] = rep.plugin;
        right.append(useBtn);
      } else if (!connected && !det && secrets.length > 0 && selectedPlugin !== rep.plugin) {
        const selBtn = mkBtn('Add key', 'secondary', 'onboarding-select-provider', () => {
          wipeSecret();
          selectedPlugin = rep.plugin;
          statusNotice = null;
          render();
        }, busy);
        selBtn.dataset['provider'] = rep.plugin;
        right.append(selBtn);
      }
      row.append(left, right);
      card.append(row);
      if (det) card.append(mkEl('p', 'imp-wb-ob-sub', det));

      const secret = secrets.find((s) => !s.optional) ?? secrets[0];
      if (selectedPlugin === rep.plugin && secret && !connected && !det) {
        const keyRow = mkEl('div', 'imp-wb-ob-row');
        const inp = doc.createElement('imp-input') as ImpInput;
        inp.type = 'password';
        inp.size = 'sm';
        inp.disabled = busy;
        inp.placeholder = secret.placeholder || 'Paste API key\u2026';
        Object.assign(inp.dataset, { impSecret: '1', secret: '1', part: 'onboarding-key-input', secretKey: secret.key });
        inp.setAttribute('autocomplete', 'off');
        inp.setAttribute('aria-label', secret.label || `${title} API key`);
        if (keyDraft) inp.value = keyDraft;
        const hintEl = mkEl('p', 'imp-wb-prov-hint');
        const syncHint = (val: string): void => {
          const fb = checkKeyFormatHint(secret, val);
          hintEl.hidden = !fb;
          hintEl.textContent = fb?.text ?? '';
          if (fb) hintEl.dataset['tone'] = fb.tone;
        };
        syncHint(keyDraft);
        inp.addEventListener('imp-input', () => { keyDraft = inp.value; syncHint(keyDraft); }, { signal: sig });
        inp.addEventListener('keydown', (ev) => {
          if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && !busy) {
            ev.preventDefault();
            void handleSaveKey(rep, secret);
          }
        }, { signal: sig });
        activeKeyInput = inp;
        const savePrimary = !primaryUsed;
        if (savePrimary) primaryUsed = true;
        const saveBtn = mkBtn('Save & verify', savePrimary ? 'primary' : 'secondary', 'onboarding-save-key', () => { void handleSaveKey(rep, secret); }, busy);
        saveBtn.dataset['provider'] = rep.plugin;
        keyRow.append(inp, saveBtn);
        card.append(keyRow, hintEl);
      }
      list.append(card);
    }
    body.append(list);
  };

  const renderStep2 = (): void => {
    body.append(
      mkEl('h3', 'imp-wb-ob-title', 'Choose how updates work'),
      mkEl('p', 'imp-wb-ob-sub', 'Pick when Impromptu checks for and installs updates. You can change this anytime in Settings.'),
    );
    renderNotice();
    const group = mkEl('div', 'imp-wb-ob-list');
    group.dataset['part'] = 'onboarding-policy-group';
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', 'Update policy');
    const optBtns: HTMLButtonElement[] = [];
    UPDATE_POLICY_OPTIONS.forEach((o, idx) => {
      const b = mkEl('button', 'imp-wb-ob-opt');
      b.type = 'button';
      b.dataset['policy'] = o.id;
      const sel = policy === o.id;
      b.setAttribute('aria-pressed', sel ? 'true' : 'false');
      b.dataset['selected'] = sel ? 'true' : 'false';
      const head = mkEl('span', 'imp-wb-ob-opt-head');
      head.append(mkEl('span', undefined, o.title));
      if (o.badge) head.append(mkBadge(o.badge, 'info'));
      b.append(head, mkEl('span', 'imp-wb-ob-opt-desc', o.description));
      b.addEventListener('click', () => {
        if (busy) return;
        policy = o.id;
        statusNotice = null;
        render();
        body.querySelector<HTMLButtonElement>(`[data-policy="${o.id}"]`)?.focus({ preventScroll: true });
      }, { signal: sig });
      b.addEventListener('keydown', (ev) => {
        if (ev.isComposing || ev.altKey || ev.ctrlKey || ev.metaKey) return;
        const delta = ev.key === 'ArrowDown' || ev.key === 'ArrowRight' ? 1 : ev.key === 'ArrowUp' || ev.key === 'ArrowLeft' ? -1 : 0;
        if (!delta) return;
        ev.preventDefault();
        const nextOpt = UPDATE_POLICY_OPTIONS[(idx + delta + UPDATE_POLICY_OPTIONS.length) % UPDATE_POLICY_OPTIONS.length]!;
        policy = nextOpt.id;
        render();
        body.querySelector<HTMLButtonElement>(`[data-policy="${nextOpt.id}"]`)?.focus({ preventScroll: true });
      }, { signal: sig });
      optBtns.push(b);
      group.append(b);
    });
    body.append(group);
  };

  let profileMod: typeof ProfileSettingsModule | null = null;
  let profileApi: ProfileSettingsApi | null = null;
  let profileSnap: UserProfileSnapshot | null = null;
  let profileCtrl: MountedCompactProfileFields | null = null;
  let profileLoading: Promise<void> | null = null;
  let profilePrefilled = false;
  let profileReadOnlyReason = '';
  const profileCard = mkEl('div', 'imp-wb-ob-card');
  profileCard.dataset['part'] = 'onboarding-profile';

  const syncProfileLock = (): void => {
    if (!profileCtrl) return;
    if (profileReadOnlyReason) {
      profileCtrl.setDisabled(true, profileReadOnlyReason);
    } else if (opts.isReadOnly?.()) {
      profileCtrl.setDisabled(true, 'Your profile is read-only for this session.');
    } else {
      profileCtrl.setDisabled(busy);
    }
  };

  const refreshOnboardingProfile = async (): Promise<void> => {
    if (!profileApi || !profileCtrl || sig.aborted || opts.isOffline?.()) return;
    try {
      const snap = await profileApi.load(sig);
      if (sig.aborted || disposed || !profileCtrl) return;
      profileSnap = snap;
      const viewer = opts.getProfileViewer?.()?.trim() || snap.principal;
      if (profileCtrl.setInitial(snap.profile, viewer)) profilePrefilled = true;
      profileReadOnlyReason = snap.writable ? '' : 'Your profile is read-only for this session.';
      syncProfileLock();
    } catch {
      // Keep the optional profile form non-blocking if initial prefill fails; save retries load.
    }
  };

  const ensureOnboardingProfile = (): void => {
    if (!opts.getProfileApi || profileCtrl || profileLoading || sig.aborted || disposed) return;
    profileLoading = Promise.all([
      import('./profile_settings.js'),
      Promise.resolve(opts.getProfileApi()),
    ])
      .then(async ([mod, api]) => {
        if (sig.aborted || disposed || !api) return;
        profileMod = mod;
        profileApi = api;
        const viewer = opts.getProfileViewer?.()?.trim() ?? '';
        profileCtrl = mod.mountCompactProfileFields(profileCard, {
          idPrefix: 'imp-wb-ob-profile',
          heading: 'Your profile (optional)',
          displayNameHint: 'Shown in Chat and threads. Change anytime in Settings.',
          ...(viewer ? { fallbackName: viewer } : {}),
          ...(api.uploadAvatar ? { uploadAvatar: (file, s) => api.uploadAvatar!(file, s) } : {}),
          ...(opts.isOffline ? { isOffline: opts.isOffline } : {}),
          signal: sig,
        });
        syncProfileLock();
        if (step === 3 && !profileCard.isConnected) render();
        await refreshOnboardingProfile();
      })
      .catch(() => {
        profileLoading = null;
      });
  };

  const finishOnboarding = (after?: () => void): void => {
    if (busy || sig.aborted || disposed) return;
    const ctrl = profileCtrl;
    const api = profileApi;
    const mod = profileMod;
    if (!ctrl || !api || !mod || profileReadOnlyReason || opts.isReadOnly?.()) {
      close('complete');
      after?.();
      return;
    }
    if (ctrl.isUploading()) {
      statusNotice = { tone: 'warning', text: 'Wait for your profile photo upload to finish.' };
      render();
      return;
    }
    if (!ctrl.isDirty()) {
      close('complete');
      after?.();
      return;
    }
    const checked = ctrl.validate({ focusInvalid: true });
    if (!checked.ok) {
      statusNotice = { tone: 'warning', text: 'Fix the highlighted profile field before continuing.' };
      render();
      ctrl.validate({ focusInvalid: true });
      return;
    }
    if (opts.isOffline?.()) {
      statusNotice = { tone: 'warning', text: 'Reconnect to save your profile, or clear the changes to continue.' };
      render();
      return;
    }
    busy = true;
    statusNotice = null;
    render();
    void (async () => {
      try {
        const viewer = opts.getProfileViewer?.()?.trim();
        const saved = await mod.saveSignupProfile(api, checked.value, {
          base: profileSnap,
          mergeOnly: profileSnap === null || !profilePrefilled,
          doc,
          ...(viewer ? { ownerAlias: viewer } : {}),
          signal: sig,
        });
        if (sig.aborted || disposed) return;
        if (saved) {
          profileSnap = saved;
          profilePrefilled = true;
          ctrl.reset(saved.profile);
          opts.onProfileSaved?.(saved);
        }
        busy = false;
        syncProfileLock();
        close('complete');
        after?.();
      } catch (err) {
        if (sig.aborted || disposed) return;
        if (isObj(err) && err['status'] === 409) profileSnap = null;
        statusNotice = { tone: 'danger', text: errMsg(err) || 'Could not save your profile.' };
        busy = false;
        render();
      }
    })();
  };

  const renderStep3 = (): void => {
    const conn = connectedProvider();
    const pol = UPDATE_POLICY_OPTIONS.find((o) => o.id === policy) ?? UPDATE_POLICY_OPTIONS[0]!;
    body.append(
      mkEl('h3', 'imp-wb-ob-title', 'You are ready to go'),
      mkEl('p', 'imp-wb-ob-sub', 'Your local workspace is set up. Revisit this guide anytime from Settings.'),
    );
    renderNotice();
    if (opts.getProfileApi) {
      ensureOnboardingProfile();
      if (profileCtrl) {
        syncProfileLock();
        body.append(profileCard);
      }
    }
    const card = mkEl('div', 'imp-wb-ob-card');
    card.dataset['part'] = 'onboarding-summary';
    const addLine = (label: string, value: string, tone: BadgeTone): void => {
      const r = mkEl('div', 'imp-wb-ob-row');
      r.append(mkEl('span', undefined, label), mkBadge(value, tone));
      card.append(r);
    };
    addLine(
      'Model provider',
      conn ? providerTitle(conn, opts.getMeta?.(conn.plugin)) : 'Set up later',
      conn ? 'ok' : 'neutral',
    );
    addLine('Update policy', pol.title, 'info');
    addLine('Local workspace', 'Active', 'ok');
    body.append(card);

    if (opts.onOpenUpdates || opts.onOpenRemoteAccess) {
      const links = mkEl('div', 'imp-wb-ob-row');
      if (opts.onOpenUpdates) {
        links.append(mkBtn('Open Updates', 'ghost', 'onboarding-open-updates', () => {
          finishOnboarding(() => opts.onOpenUpdates?.());
        }, busy));
      }
      if (opts.onOpenRemoteAccess) {
        links.append(mkBtn('Set up phone access', 'ghost', 'onboarding-open-remote', () => {
          finishOnboarding(() => opts.onOpenRemoteAccess?.());
        }, busy));
      }
      body.append(links);
    }
  };

  const render = (): void => {
    if (disposed) return;
    activeKeyInput = null;
    sheet.dataset['step'] = String(step);
    stepBtns.forEach((b, i) => {
      const n = (i + 1) as FirstRunOnboardingStep;
      const st = n === step ? 'active' : n < step ? 'done' : 'pending';
      b.dataset['state'] = st;
      if (n === step) b.setAttribute('aria-current', 'step');
      else b.removeAttribute('aria-current');
    });
    body.replaceChildren();
    if (step === 1) renderStep1();
    else if (step === 2) renderStep2();
    else renderStep3();

    foot.replaceChildren();
    const dismissBtn = mkBtn('Dismiss', 'ghost', 'onboarding-dismiss', () => close('dismiss'), busy);
    const end = mkEl('div', 'imp-wb-ob-foot-end');
    if (step > 1) {
      end.append(mkBtn('Back', 'secondary', 'onboarding-back', () => {
        statusNotice = null;
        step = (step - 1) as FirstRunOnboardingStep;
        render();
      }, busy));
    }
    if (step === 1) {
      const hasConn = connectedProvider() !== null;
      end.append(mkBtn(hasConn ? 'Continue' : 'Skip for now', hasConn ? 'primary' : 'secondary', 'onboarding-next', () => {
        wipeSecret();
        statusNotice = null;
        step = 2;
        render();
      }, busy));
    } else if (step === 2) {
      end.append(mkBtn('Continue', 'primary', 'onboarding-next', () => { void savePolicyAndAdvance(); }, busy));
    } else {
      end.append(mkBtn('Start Chatting', 'primary', 'onboarding-finish', () => finishOnboarding(), busy));
    }
    foot.append(dismissBtn, end);
  };

  const close = (reason: 'dismiss' | 'complete' = 'dismiss'): void => {
    if (disposed) return;
    closeReason = reason;
    wipeSecret();
    writeObStore(opts.storage, doneKey, reason === 'complete' ? 'done' : 'dismissed');
    if (reason === 'complete') {
      writeObStore(opts.storage, policyKey, policy);
      opts.onComplete?.({ policy, connectedProvider: connectedProvider()?.plugin ?? null });
    } else {
      opts.onDismiss?.();
    }
    if (sheet.open) sheet.close('programmatic');
    else sheet.hidden = true;
  };

  sheet.addEventListener('imp-close', () => {
    wipeSecret();
    if (closeReason === null) {
      writeObStore(opts.storage, doneKey, 'dismissed');
      opts.onDismiss?.();
    }
    closeReason = null;
  }, { signal: sig });

  const open = (initialStep: FirstRunOnboardingStep = 1): void => {
    if (disposed || sig.aborted) return;
    closeReason = null;
    statusNotice = null;
    step = initialStep;
    policy = resolveInitialPolicy();
    sheet.hidden = false;
    render();
    sheet.show();
    if (!loaded || !providers.length) void loadProviders();
    if (profileCtrl && !profileCtrl.isDirty()) void refreshOnboardingProfile();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    wipeSecret();
    profileCtrl?.dispose();
    profileCtrl = null;
    opts.signal.removeEventListener('abort', onParentAbort);
    ac.abort();
    sheet.remove();
  };

  if (opts.signal.aborted) dispose();

  return {
    element: sheet,
    open,
    close,
    setStep(next) {
      if (disposed) return;
      statusNotice = null;
      step = next;
      render();
    },
    getStep: () => step,
    getPolicy: () => policy,
    isOpen: () => !disposed && sheet.open,
    dispose,
  };
}
