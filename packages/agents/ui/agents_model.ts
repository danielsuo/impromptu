// Typed client & pure view-model contracts for `packages/agents/ui/` over `/api/agents/*` and
// write-only `/api/plugins/setup` + `/api/plugins/{name}/secrets` (zero plaintext secret reads,
// zero fabricated `reset_at_ms` countdowns, zero cross-plugin imports).

import { type EventSourceLike, type ImpClient, getDefaultImpClient } from '@imp/core/host/client';

export type PluginSetupState =
  | 'ready'
  | 'needs_binary'
  | 'outdated'
  | 'needs_auth'
  | 'needs_secret'
  | 'error';

export type DoorClass = 'read' | 'two_way' | 'two-way' | 'one_way' | 'one-way';
export type StatusTone = 'ok' | 'warn' | 'danger' | 'info' | 'accent' | 'neutral';

export interface SetupRecipeView {
  readonly id: string;
  readonly label?: string;
  readonly manager?: string;
  readonly command: string;
  readonly uses_shell: boolean;
  readonly door: DoorClass;
  readonly requires_bin?: string;
  readonly prerequisite_present: boolean;
  readonly docs_url?: string;
}

export interface BinarySetupStatus {
  readonly name: string;
  readonly binary: string;
  readonly optional: boolean;
  readonly any_of?: string;
  readonly state: PluginSetupState;
  readonly resolved_path?: string;
  readonly detected_version?: string;
  readonly min_version?: string;
  readonly docs_url?: string;
  readonly manual_uninstall_instructions?: string;
  readonly installed_by_imp?: boolean;
  readonly installed_recipe_id?: string;
  readonly diagnostic?: string;
  readonly install_recipes?: readonly SetupRecipeView[];
  readonly uninstall_recipes?: readonly SetupRecipeView[];
}

export interface AuthSetupStatus {
  readonly label?: string;
  readonly authenticated: boolean;
  readonly satisfied_by_secret: boolean;
  readonly login_cmd?: readonly string[];
  readonly device_login_cmd?: readonly string[];
  readonly logout_cmd?: readonly string[];
  readonly satisfies_secrets?: readonly string[];
  readonly docs_url?: string;
  readonly help?: string;
  readonly diagnostic?: string;
}

/** Write-only secret presence summary (never carries plaintext secret material). */
export interface PluginSecretStatus {
  readonly key: string;
  readonly env_var: string;
  readonly optional: boolean;
  readonly present: boolean;
  readonly backend?: string;
  readonly fingerprint?: string;
  readonly grant_required?: boolean;
  readonly shareable_from?: string;
  readonly description?: string;
  readonly help_url?: string;
  readonly placeholder?: string;
}

export type CredentialMode = 'auto' | 'cli_login' | 'api_key' | 'subscription' | 'enterprise';
export type EffectiveAccess = 'cli_login' | 'api_key' | 'unconfigured';
export type SetupVerifyTarget = 'auth' | 'secret' | 'both';
export type SetupAuthAction = 'login' | 'device_login' | 'logout' | 'cancel';
export type SetupAuthSessionState =
  | 'running'
  | 'awaiting_user'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'timed_out';

export interface CliAccessStatus {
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

export interface ApiAccessStatus {
  readonly declared: boolean;
  readonly configured: boolean;
  readonly configured_keys?: readonly string[];
  readonly backends?: readonly string[];
  readonly has_stored_key?: boolean;
  readonly has_env_key?: boolean;
  readonly ungranted_shareable_keys?: readonly string[];
  readonly shareable_from?: Readonly<Record<string, string>>;
}

export interface DualTrackView {
  readonly cli_access: CliAccessStatus;
  readonly api_access: ApiAccessStatus;
  readonly both_configured: boolean;
  readonly credential_mode: CredentialMode;
  readonly effective_access: EffectiveAccess;
  readonly precedence_note?: string;
}

export interface SetupAuthChallenge {
  readonly verification_url?: string;
  readonly user_code?: string;
}

export interface SetupAuthSession {
  readonly session_id: string;
  readonly plugin: string;
  readonly action: SetupAuthAction;
  readonly effective_action: SetupAuthAction;
  readonly state: SetupAuthSessionState;
  readonly command?: string;
  readonly challenge?: SetupAuthChallenge;
  readonly message?: string;
  readonly guidance?: string;
}

export interface SetupAuthRequest {
  readonly action: SetupAuthAction;
  readonly confirmed: boolean;
  readonly session_id?: string;
  readonly headless?: boolean;
}

export interface SetupAuthResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly session?: SetupAuthSession;
  readonly message?: string;
  readonly guidance?: string;
  readonly setup?: PluginSetupReport;
}

export interface SetupVerifyCheck {
  readonly ok: boolean;
  readonly status: string;
  readonly track?: 'cli' | 'api';
  readonly secret_key?: string;
  readonly latency_ms: number;
  readonly message: string;
  readonly recovery?: string;
}

export interface SetupVerifyResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly status: string;
  readonly target?: SetupVerifyTarget;
  readonly secret_key?: string;
  readonly latency_ms: number;
  readonly message: string;
  readonly recovery?: string;
  readonly checks?: readonly SetupVerifyCheck[];
  readonly setup?: PluginSetupReport;
}

export interface PluginSetupReport {
  readonly plugin: string;
  readonly enabled: boolean;
  readonly has_setup: boolean;
  readonly state: PluginSetupState;
  readonly badge: string;
  readonly summary: string;
  readonly next_action?: string;
  readonly require_any_binary?: boolean;
  readonly binaries?: readonly BinarySetupStatus[];
  readonly auth?: AuthSetupStatus;
  readonly secrets?: readonly PluginSecretStatus[];
  readonly cli_access?: CliAccessStatus;
  readonly api_access?: ApiAccessStatus;
  readonly both_configured?: boolean;
  readonly credential_mode?: CredentialMode;
  readonly effective_access?: EffectiveAccess;
  readonly precedence_note?: string;
  readonly checked_at_ms: number;
}

export interface RuntimeCapabilities {
  readonly resume?: boolean;
  readonly fork?: boolean;
  readonly revert?: boolean;
  readonly steer?: boolean;
  readonly cancel?: boolean;
  readonly mcp_attach?: boolean;
  readonly hooks?: boolean;
  readonly interactive_permissions?: boolean;
  readonly interactive_questions?: boolean;
  readonly interactive_elicitation?: boolean;
  readonly subagents?: boolean;
  readonly live_usage?: boolean;
  readonly live_quota?: boolean;
}

export interface RuntimeCatalogItem {
  readonly runtime_id: string;
  readonly plugin_id: string;
  readonly display_name: string;
  readonly description: string;
  readonly provider_family: string;
  readonly runtime_version?: string;
  readonly contract_version: number;
  readonly contract_group: string;
  readonly contract_group_title: string;
  readonly enabled: boolean;
  readonly registered: boolean;
  readonly running: boolean;
  readonly models: readonly string[];
  readonly presets: readonly string[];
  readonly capabilities: RuntimeCapabilities;
  readonly default_preset?: Readonly<Record<string, unknown>>;
  readonly config_schema?: Readonly<Record<string, unknown>>;
  readonly setup?: PluginSetupReport;
}

export interface AgentProfileItem {
  readonly id: string;
  readonly runtime: string;
  readonly enabled: boolean;
  readonly display_name?: string;
  readonly model?: string;
  readonly workspace_root?: string;
}

export interface RuntimesCatalogResponse {
  readonly ok: boolean;
  readonly agents_plugin_running: boolean;
  readonly contract_group: string;
  readonly contract_group_title: string;
  readonly coordinator?: Readonly<Record<string, unknown>>;
  readonly runtimes: readonly RuntimeCatalogItem[];
  readonly profiles: readonly AgentProfileItem[];
  readonly warnings: readonly string[];
}

export type SessionStatus =
  | 'creating'
  | 'ready'
  | 'running'
  | 'waiting_interaction'
  | 'interrupted'
  | 'failed'
  | 'disconnected'
  | 'closed';

export interface SessionCheckpoint {
  readonly checkpoint_id: string;
  readonly label?: string;
  readonly runtime_ref?: string;
  readonly created_at_ms?: number;
}

export interface DiffFileSummary {
  readonly path: string;
  readonly status?: string;
  readonly additions?: number;
  readonly deletions?: number;
}

export interface FileCheckpointEntry {
  readonly path: string;
  readonly existed: boolean;
  readonly sha256?: string;
  readonly size_bytes: number;
  readonly executable: boolean;
}

export interface FileCheckpointManifest {
  readonly checkpoint_id: string;
  readonly session_id: string;
  readonly turn_seq: number;
  readonly turn_id: string;
  readonly workspace_ref: string;
  readonly runtime_ref?: string;
  readonly label?: string;
  readonly files: readonly FileCheckpointEntry[];
  readonly changes: readonly DiffFileSummary[];
  readonly truncated: boolean;
  readonly superseded_by?: string;
  readonly created_at_ms?: number;
}

export interface FileRevertOutcome {
  readonly session_id: string;
  readonly checkpoint_id: string;
  readonly workspace_ref: string;
  readonly restored_files: readonly string[];
  readonly deleted_files: readonly string[];
  readonly unchanged_files: readonly string[];
}

export interface TurnFailure {
  readonly code: string;
  readonly message: string;
  readonly retryable?: boolean;
  readonly reset_at_ms?: number;
}

export interface AgentSessionRecord {
  readonly session_id: string;
  readonly agent_id: string;
  readonly runtime_id: string;
  readonly runtime_session_id?: string;
  readonly status: SessionStatus;
  readonly title?: string;
  readonly model?: string;
  readonly cwd?: string;
  readonly parent_session_id?: string;
  readonly active_turn_id?: string;
  readonly turn_count?: number;
  readonly reverted_to_checkpoint?: string;
  readonly checkpoints?: readonly SessionCheckpoint[];
  readonly last_error?: TurnFailure;
  readonly created_at_ms?: number;
  readonly updated_at_ms?: number;
}

export interface QuestionOption {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
}

export interface QuestionPrompt {
  readonly id: string;
  readonly prompt: string;
  readonly options?: readonly QuestionOption[];
  readonly multi_select?: boolean;
  readonly allow_free_text?: boolean;
}

export type InteractionPayload =
  | {
      readonly kind: 'permission';
      readonly tool_name: string;
      readonly door?: DoorClass;
      readonly scope?: string;
      readonly input_preview?: Readonly<Record<string, unknown>>;
      readonly reason?: string;
    }
  | {
      readonly kind: 'question';
      readonly questions: readonly QuestionPrompt[];
    }
  | {
      readonly kind: 'elicitation';
      readonly server_name: string;
      readonly message: string;
      readonly mode?: 'form' | 'url';
      readonly requested_schema?: Readonly<Record<string, unknown>>;
      readonly url?: string;
    };

export interface InteractionRequest {
  readonly interaction_id: string;
  readonly title: string;
  readonly payload: InteractionPayload;
  readonly timeout_ms?: number;
}

export type InteractionVerdict =
  | 'allow_once'
  | 'always_allow'
  | 'answer'
  | 'accept'
  | 'decline'
  | 'deny'
  | 'cancel';

export interface InteractionDecision {
  readonly interaction_id: string;
  readonly verdict: InteractionVerdict;
  readonly answers?: Readonly<Record<string, readonly string[]>>;
  readonly content?: Readonly<Record<string, unknown>>;
  readonly reason?: string;
}

export interface PendingInteractionInfo {
  readonly interaction_id: string;
  readonly inbox_node_id: string;
  readonly inbox_kind: string;
  readonly session_id: string;
  readonly agent_id: string;
  readonly runtime_id: string;
  readonly turn_id?: string;
  readonly request: InteractionRequest;
  readonly timeout_ms: number;
  readonly created_at_ms: number;
}

export interface AgentEventEnvelope {
  readonly seq: number;
  readonly session_id: string;
  readonly runtime_id: string;
  readonly origin: string;
  readonly turn_id?: string;
  readonly ts_ms: number;
  readonly event: Readonly<Record<string, unknown>>;
}

export interface DisjointTokenUsage {
  readonly uncached_input_tokens?: number;
  readonly cache_read_tokens?: number;
  readonly cache_write_5m_tokens?: number;
  readonly cache_write_1h_tokens?: number;
  readonly output_tokens?: number;
  readonly thinking_tokens?: number;
  readonly tool_input_tokens?: number;
  readonly total_tokens?: number;
  readonly service_units?: number;
}

export interface QuotaSnapshotView {
  readonly id: string;
  readonly bucket_key: string;
  readonly constraint_id: string;
  readonly ts_ms: number;
  readonly remaining_fraction?: number;
  readonly remaining_units?: number;
  readonly limit_units?: number;
  readonly reset_at_ms?: number;
  readonly errors_429?: number;
}

export interface BucketUsageSummary {
  readonly effective_bucket_key: string;
  readonly is_subscription: boolean;
  readonly event_count: number;
  readonly totals: DisjointTokenUsage;
  readonly billed_usd: number;
  readonly shadow_usd: number;
  readonly by_runtime?: Readonly<Record<string, unknown>>;
  readonly latest_quota?: QuotaSnapshotView;
}

export type QuotaWakeStatus = 'active' | 'paused' | 'completed' | 'cancelled' | 'failed';

export interface QuotaAutoResumeRecord {
  readonly trigger_id: string;
  readonly session_id: string;
  readonly agent_id?: string;
  readonly runtime_id?: string;
  readonly effective_bucket_key: string;
  readonly constraint_id?: string;
  readonly reset_at_ms: number;
  readonly jitter_ms: number;
  readonly wake_at_ms: number;
  readonly attempt: number;
  readonly attempts_used: number;
  readonly max_retries: number;
  readonly status: QuotaWakeStatus;
  readonly stop_reason?: string;
}

export interface QuotaAutoResumePolicy {
  readonly enabled: boolean;
  readonly max_retries: number;
  readonly min_jitter_ms: number;
  readonly max_jitter_ms: number;
  readonly resume_prompt: string;
}

export interface QuotaOverviewResponse {
  readonly ok: boolean;
  readonly now_ms: number;
  readonly total_events: number;
  readonly billed_usd: number;
  readonly shadow_usd: number;
  readonly buckets: readonly BucketUsageSummary[];
  readonly quota_profiles: readonly Readonly<Record<string, unknown>>[];
  readonly quota_snapshots: readonly QuotaSnapshotView[];
  readonly quota_wakes: readonly QuotaAutoResumeRecord[];
  readonly auto_resume_policy?: QuotaAutoResumePolicy | null;
}

export interface SessionsListResponse {
  readonly ok: boolean;
  readonly sessions: readonly AgentSessionRecord[];
  readonly pending_interactions: readonly PendingInteractionInfo[];
  readonly quota_wakes: readonly QuotaAutoResumeRecord[];
}

export interface SessionDetailResponse {
  readonly ok: boolean;
  readonly session: AgentSessionRecord;
  readonly file_checkpoints: readonly FileCheckpointManifest[];
  readonly pending_interactions: readonly PendingInteractionInfo[];
  readonly quota_wakes: readonly QuotaAutoResumeRecord[];
}

export interface SessionCreateRequest {
  readonly mode: 'open' | 'resume' | 'fork';
  readonly agent_id?: string;
  readonly cwd?: string;
  readonly cwd_override?: string;
  readonly session_id?: string;
  readonly parent_session_id?: string;
  readonly at_turn?: number;
  readonly model_override?: string;
  readonly effort_override?: string;
  readonly runtime_config_override?: Readonly<Record<string, unknown>>;
}

export interface SessionRevertResponse {
  readonly ok: boolean;
  readonly session: AgentSessionRecord;
  readonly checkpoint: SessionCheckpoint;
  readonly file_revert?: FileRevertOutcome | null;
}

export interface SecretWriteRequest {
  readonly key: string;
  readonly value?: string;
  readonly global?: boolean;
  readonly grant_existing?: boolean;
  readonly confirmed?: boolean;
}

export interface SecretWriteResponse {
  readonly ok: boolean;
  readonly plugin: string;
  readonly key: string;
  readonly present?: boolean;
  readonly fingerprint?: string;
  readonly backend?: string;
}

export interface BinaryRecipeRequest {
  readonly binary: string;
  readonly recipe_id?: string;
  readonly confirmed: boolean;
  readonly dry_run?: boolean;
}

export interface BinaryRecipeResponse {
  readonly ok?: boolean;
  readonly executed: boolean;
  readonly command?: string;
  readonly report?: PluginSetupReport;
}

export interface PluginsSetupListResponse {
  readonly ok: boolean;
  readonly plugins: readonly PluginSetupReport[];
  readonly secret_backend?: Readonly<Record<string, unknown>>;
}

export interface AgentsTransport {
  fetchRuntimes(signal?: AbortSignal): Promise<RuntimesCatalogResponse>;
  fetchPluginsSetup(signal?: AbortSignal): Promise<PluginsSetupListResponse>;
  togglePlugin(plugin: string, enabled: boolean): Promise<void>;
  installBinary(plugin: string, req: BinaryRecipeRequest): Promise<BinaryRecipeResponse>;
  uninstallBinary(plugin: string, req: BinaryRecipeRequest): Promise<BinaryRecipeResponse>;
  putSecret(plugin: string, req: SecretWriteRequest): Promise<SecretWriteResponse>;
  deleteSecret(plugin: string, key: string, global?: boolean): Promise<SecretWriteResponse>;
  startAuth?(plugin: string, req: SetupAuthRequest): Promise<SetupAuthResponse>;
  getAuthStatus?(plugin: string, refresh?: boolean): Promise<SetupAuthResponse>;
  cancelAuth?(plugin: string, sessionId?: string): Promise<SetupAuthResponse>;
  verifySetup?(plugin: string, opts?: { readonly target?: SetupVerifyTarget; readonly secretKey?: string }): Promise<SetupVerifyResponse>;
  setCredentialMode?(plugin: string, mode: CredentialMode): Promise<void>;
  fetchSessions(signal?: AbortSignal): Promise<SessionsListResponse>;
  fetchSession(sessionId: string, signal?: AbortSignal): Promise<SessionDetailResponse>;
  fetchTape(sessionId: string, afterSeq?: number, signal?: AbortSignal): Promise<readonly AgentEventEnvelope[]>;
  createSession(req: SessionCreateRequest): Promise<AgentSessionRecord>;
  startTurn(sessionId: string, prompt: string, model?: string): Promise<{ readonly turn_id?: string }>;
  steerTurn(sessionId: string, prompt: string, turnId?: string): Promise<void>;
  cancelTurn(sessionId: string, reason?: string): Promise<AgentSessionRecord>;
  revertSession(sessionId: string, checkpointId: string): Promise<SessionRevertResponse>;
  closeSession(sessionId: string): Promise<AgentSessionRecord>;
  cancelQuotaWake(sessionId: string): Promise<number>;
  replyInteraction(interactionId: string, decision: InteractionDecision): Promise<void>;
  fetchQuota(sessionId?: string, signal?: AbortSignal): Promise<QuotaOverviewResponse>;
  openEvents?(sessionId: string, afterSeq: number, signal: AbortSignal): EventSourceLike;
}

const str = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
const strArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
const fin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const pct = (v: number): number => Math.max(0, Math.min(100, Math.round(v * 100)));
const posSeq = (n: number): number => Math.max(0, Math.trunc(n));

async function requestJson<T>(client: ImpClient, path: string, init: RequestInit): Promise<T> {
  const res = await client.fetch(path, init);
  const text = await res.text();
  let parsed: unknown = null;
  if (text.trim()) {
    try { parsed = JSON.parse(text) as unknown; } catch { /* non-JSON body */ }
  }
  if (!res.ok) {
    const o = isPlainRecord(parsed) ? parsed : null;
    const msg = str(o?.['error']);
    throw new AgentsApiError(res.status, str(o?.['code']) || 'http_error', msg.trim() ? msg : `HTTP ${res.status}`);
  }
  return (parsed ?? {}) as T;
}

export class AgentsApiError extends Error {
  readonly status: number;
  readonly code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = 'AgentsApiError';
    this.status = status;
    this.code = code;
  }
}

export const AGENTS_OFFLINE_CODE = 'E_OFFLINE_ONE_WAY' as const;

export type AgentsErrorKind = 'abort' | 'auth' | 'offline' | 'conflict' | 'taint' | 'not_found' | 'error';

export interface AgentsErrorInfo {
  readonly kind: AgentsErrorKind;
  readonly code: string;
  readonly message: string;
}

const CONFLICTS = new Set(['conflict', 'E_CAS_CONFLICT', 'E_CONFIG_CHANGED', 'superseded', 'invalid_session_state']);

export function classifyAgentsError(err: unknown): AgentsErrorInfo {
  const r = isPlainRecord(err) ? err : null;
  const st = r?.['status'], code = str(r?.['code']), name = str(r?.['name']);
  const message = err instanceof Error && err.message.trim() ? err.message : String(err);
  const kind: AgentsErrorKind =
    name === 'AbortError' || code === 'E_ABORTED' ? 'abort'
    : st === 401 || code === 'auth_required' || name === 'AuthRequiredError' ? 'auth'
    : code === AGENTS_OFFLINE_CODE ? 'offline'
    : st === 409 || CONFLICTS.has(code) ? 'conflict'
    : code === 'E_TAINT_BLOCKED' ? 'taint'
    : st === 404 ? 'not_found'
    : 'error';
  return { kind, code, message };
}

export function isAgentsSyncAuthRequired(sync: unknown): boolean {
  return isPlainRecord(sync) && (sync['authRequired'] === true || sync['phase'] === 'paused_auth');
}

export function isAgentsSyncOffline(sync: unknown): boolean {
  if (!isPlainRecord(sync)) return false;
  const p = sync['phase'] ?? sync['state'];
  return p === 'offline' || p === 'reconnecting' || isAgentsSyncAuthRequired(sync);
}

export function isPlainRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

export interface AgentsDirectStoreConfig {
  readonly mode?: 'direct' | 'legacy';
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly principal?: string;
  readonly autoDetect?: boolean;
}

export interface AgentsTransportOptions {
  readonly directStore?: boolean | AgentsDirectStoreConfig;
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly principal?: string;
  readonly autoDetect?: boolean;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
}

export interface AgentsDirectCommandOptions {
  readonly clientOpId?: string;
  readonly assignedTo?: string;
  readonly approvalRef?: string;
  readonly approvedBy?: string;
  readonly expiresInMs?: number;
  readonly timeoutMs?: number;
}

export interface AgentsDirectCommandResult {
  readonly commandId: string;
  readonly clientOpId: string;
  readonly headSeq: number;
  readonly deduped: boolean;
  readonly approvalRef?: string;
}

export interface AgentsDirectOpStatus {
  readonly status: 'pending' | 'committed' | 'rejected' | 'unknown' | 'not_found';
  readonly committed: boolean;
  readonly headSeq?: number;
  readonly bootId?: string;
  readonly code?: string;
  readonly error?: string;
  readonly outcome?: unknown;
}

export interface AgentsResolvedDirectStore {
  readonly storeId: string;
  readonly storeBaseUrl: string;
  readonly principal: string | null;
}

const AG_PANEL_SPEC = './agents_panel.js';
let cachedDirectPanel: Promise<typeof import('./agents_panel.js')> | null = null;
const loadDirectPanel = (): Promise<typeof import('./agents_panel.js')> =>
  cachedDirectPanel ?? (cachedDirectPanel = import(AG_PANEL_SPEC));

function hasStaticShellWithoutInstance(): boolean {
  try {
    if (typeof document === 'undefined') return false;
    if (!document.querySelector?.('meta[name="imp-static-shell"][content="1"]')) return false;
    const inst = document.querySelector?.('meta[name="imp-instance-id"]')?.getAttribute('content')?.trim() ?? '';
    return inst.length === 0;
  } catch {
    return false;
  }
}

function hasDirectHint(client: ImpClient, opts: AgentsTransportOptions): boolean {
  const c = client as unknown as Record<string, unknown>;
  const raw = opts.directStore ?? c['directStore'];
  if (raw === false) return false;
  if (typeof raw === 'object' && raw && (raw as AgentsDirectStoreConfig).mode === 'legacy') return false;
  if (raw || opts.storeBaseUrl || opts.autoDetect) return true;
  if (c['mode'] === 'direct') return true;
  if (/\/stores\/[^/?#]+$/.test(str(client.baseUrl).trim().replace(/\/+$/, ''))) return true;
  return hasStaticShellWithoutInstance();
}

export async function resolveAgentsDirectStore(
  client: ImpClient = getDefaultImpClient(),
  opts?: AgentsTransportOptions,
): Promise<AgentsResolvedDirectStore | null> {
  return (await loadDirectPanel()).resolveAgentsDirectStore(client, opts);
}

export async function dispatchAgentsDirectCommand(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  op: string,
  door: 'read' | 'two_way' | 'one_way',
  params: Record<string, unknown>,
  opts: AgentsDirectCommandOptions = {},
): Promise<AgentsDirectCommandResult> {
  return (await loadDirectPanel()).dispatchAgentsDirectCommand(client, cfg, op, door, params, opts);
}

export async function probeAgentsDirectOp(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  clientOpId: string,
  signal?: AbortSignal,
): Promise<AgentsDirectOpStatus> {
  return (await loadDirectPanel()).probeAgentsDirectOp(client, cfg, clientOpId, signal);
}

export function createHttpAgentsTransport(
  client: ImpClient = getDefaultImpClient(),
  opts: AgentsTransportOptions = {},
): AgentsTransport {
  const e = encodeURIComponent;
  const sp = (id: string, tail = ''): string => `/api/agents/sessions/${e(id)}${tail}`;
  const pp = (p: string, tail: string): string => `/api/plugins/${e(p)}${tail}`;
  const get = <T>(u: string, signal?: AbortSignal): Promise<T> =>
    requestJson<T>(client, u, signal ? { method: 'GET', signal } : { method: 'GET' });
  const send = <T>(u: string, body: unknown, method: 'POST' | 'PUT' | 'PATCH' = 'POST'): Promise<T> =>
    requestJson<T>(client, u, { method, headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  const postSess = async (u: string, body: unknown): Promise<AgentSessionRecord> =>
    (await send<{ readonly session: AgentSessionRecord }>(u, body)).session;

  let resolvedDirectTransport: Promise<AgentsTransport | null> | null = null;
  let syncPanel: typeof import('./agents_panel.js') | null = null;
  const getDirectTr = (): Promise<AgentsTransport | null> => {
    if (!hasDirectHint(client, opts)) return Promise.resolve(null);
    const p = resolvedDirectTransport ?? (resolvedDirectTransport = loadDirectPanel().then(async (m) => {
      syncPanel = m;
      const ds = await m.resolveAgentsDirectStore(client, opts);
      if (!ds && !m.hasSettledAgentsDirectProbe(client)) resolvedDirectTransport = null;
      return ds ? m.createDirectAgentsTransport(client, ds) : null;
    }, () => {
      resolvedDirectTransport = null;
      return null;
    }));
    return p;
  };

  const legacy: AgentsTransport = {
    fetchRuntimes: (s) => get('/api/agents/runtimes', s),
    fetchPluginsSetup: (s) => get('/api/plugins/setup', s),
    togglePlugin: async (p, enabled) => { await send(pp(p, '/toggle'), { enabled }); },
    installBinary: (p, req) => send(pp(p, '/setup/install'), req),
    uninstallBinary: (p, req) => send(pp(p, '/setup/uninstall'), req),
    // Strictly write-only: sends secret over PUT and never reads or caches plaintext.
    putSecret: (p, req) => send(pp(p, '/secrets'), req, 'PUT'),
    deleteSecret: (p, key, global = false) =>
      requestJson(client, pp(p, `/secrets?key=${e(key)}${global ? '&global=true' : ''}`), { method: 'DELETE' }),
    startAuth: (p, req) => send(pp(p, '/setup/auth'), req),
    getAuthStatus: (p, refresh = false) =>
      requestJson(client, pp(p, refresh ? '/setup/auth?refresh=1' : '/setup/auth'), { method: 'GET', cache: 'no-store' }),
    cancelAuth: (p, sid) => send(pp(p, '/setup/auth/cancel'), { confirmed: true, ...(sid ? { session_id: sid } : {}) }),
    verifySetup: (p, o) =>
      send(pp(p, '/setup/verify'), {
        ...(o?.target ? { target: o.target } : {}),
        ...(o?.secretKey ? { secret_key: o.secretKey } : {}),
      }),
    async setCredentialMode(p, mode) {
      const snap = await get<{ readonly file?: { readonly baseHash?: string } }>('/api/settings?view=values');
      const baseHash = snap.file?.baseHash;
      if (!baseHash) throw new Error('Settings baseHash unavailable.');
      const res = await send<{ readonly ok?: boolean; readonly error?: string }>('/api/settings', {
        clientOpId: `ag-mode-${p}-${Date.now().toString(36)}`,
        baseHash,
        ops: [{ op: 'set', path: `plugins.${p}.credential_mode`, value: mode }],
      }, 'PATCH');
      if (res.ok === false) throw new Error(res.error || 'Could not update credential mode.');
    },
    fetchSessions: (s) => get('/api/agents/sessions', s),
    fetchSession: (id, s) => get(sp(id), s),
    fetchTape: async (id, after = 0, s) =>
      (await get<{ readonly events?: readonly AgentEventEnvelope[] }>(sp(id, `/tape?after_seq=${posSeq(after)}&limit=300`), s)).events ?? [],
    createSession: (req) => postSess('/api/agents/sessions', req),
    startTurn: (id, prompt, model) => send(sp(id, '/turn'), model ? { prompt, model_override: model } : { prompt }),
    steerTurn: async (id, prompt, turnId) => { await send(sp(id, '/steer'), turnId ? { prompt, turn_id: turnId } : { prompt }); },
    cancelTurn: (id, reason) => postSess(sp(id, '/cancel'), reason ? { reason } : {}),
    revertSession: (id, checkpoint_id) => send(sp(id, '/revert'), { checkpoint_id }),
    closeSession: (id) => postSess(sp(id, '/close'), {}),
    cancelQuotaWake: async (id) => {
      const c = (await send<{ readonly cancelled?: number }>(sp(id, '/quota-wake/cancel'), {})).cancelled;
      return typeof c === 'number' ? c : 0;
    },
    replyInteraction: async (id, d) => { await send(`/api/agents/interactions/${e(id)}/reply`, d); },
    fetchQuota: (sid, s) => get(sid ? `/api/agents/quota?session_id=${e(sid)}` : '/api/agents/quota', s),
    openEvents: (id, after, signal) => client.openSse(sp(id, `/events?after_seq=${posSeq(after)}`), { signal }),
  };

  if (!hasDirectHint(client, opts)) return legacy;

  const route = <K extends keyof AgentsTransport>(k: K) =>
    async (...args: Parameters<NonNullable<AgentsTransport[K]>>) => {
      const d = await getDirectTr();
      const fn = (d?.[k] ?? legacy[k]) as (...a: unknown[]) => Promise<unknown>;
      return fn(...args);
    };

  return {
    fetchRuntimes: route('fetchRuntimes') as AgentsTransport['fetchRuntimes'],
    fetchPluginsSetup: route('fetchPluginsSetup') as AgentsTransport['fetchPluginsSetup'],
    togglePlugin: route('togglePlugin') as AgentsTransport['togglePlugin'],
    installBinary: route('installBinary') as AgentsTransport['installBinary'],
    uninstallBinary: route('uninstallBinary') as AgentsTransport['uninstallBinary'],
    putSecret: route('putSecret') as AgentsTransport['putSecret'],
    deleteSecret: route('deleteSecret') as AgentsTransport['deleteSecret'],
    startAuth: route('startAuth') as NonNullable<AgentsTransport['startAuth']>,
    getAuthStatus: route('getAuthStatus') as NonNullable<AgentsTransport['getAuthStatus']>,
    cancelAuth: route('cancelAuth') as NonNullable<AgentsTransport['cancelAuth']>,
    verifySetup: route('verifySetup') as NonNullable<AgentsTransport['verifySetup']>,
    setCredentialMode: route('setCredentialMode') as NonNullable<AgentsTransport['setCredentialMode']>,
    fetchSessions: route('fetchSessions') as AgentsTransport['fetchSessions'],
    fetchSession: route('fetchSession') as AgentsTransport['fetchSession'],
    fetchTape: route('fetchTape') as AgentsTransport['fetchTape'],
    createSession: route('createSession') as AgentsTransport['createSession'],
    startTurn: route('startTurn') as AgentsTransport['startTurn'],
    steerTurn: route('steerTurn') as AgentsTransport['steerTurn'],
    cancelTurn: route('cancelTurn') as AgentsTransport['cancelTurn'],
    revertSession: route('revertSession') as AgentsTransport['revertSession'],
    closeSession: route('closeSession') as AgentsTransport['closeSession'],
    cancelQuotaWake: route('cancelQuotaWake') as AgentsTransport['cancelQuotaWake'],
    replyInteraction: route('replyInteraction') as AgentsTransport['replyInteraction'],
    fetchQuota: route('fetchQuota') as AgentsTransport['fetchQuota'],
    openEvents(id, after, signal) {
      const ds = syncPanel?.resolveAgentsDirectStoreSync(client, opts);
      if (ds && syncPanel) return client.openSse(syncPanel.agentsV1Url(client, ds, `events?since_seq=${posSeq(after)}`), { signal });
      let inner: ReturnType<ImpClient['openSse']> | null = null;
      let closed = Boolean(signal?.aborted);
      const listeners = new Map<string, Set<(ev: MessageEvent) => void>>();
      const wrapper: ReturnType<ImpClient['openSse']> = {
        onopen: null,
        onerror: null,
        addEventListener(t, fn) {
          if (inner) { inner.addEventListener(t, fn); return; }
          const set = listeners.get(t) ?? new Set();
          set.add(fn);
          listeners.set(t, set);
        },
        close() {
          closed = true;
          listeners.clear();
          inner?.close();
        },
      };
      void getDirectTr().then((d) => {
        if (closed || signal?.aborted) return;
        const target = d?.openEvents ? d.openEvents(id, after, signal) : legacy.openEvents!(id, after, signal);
        inner = target;
        target.onopen = wrapper.onopen;
        target.onerror = wrapper.onerror;
        for (const [t, set] of listeners) {
          for (const fn of set) target.addEventListener(t, fn);
        }
        listeners.clear();
      }, () => {
        if (!closed && !signal?.aborted) wrapper.onerror?.(new Event('error'));
      });
      return wrapper;
    },
  };
}

export interface SetupBadgeMeta {
  readonly state: PluginSetupState;
  readonly label: string;
  readonly tone: StatusTone;
  readonly needsAttention: boolean;
  readonly optInDisabled: boolean;
}

const SETUP_META: Record<PluginSetupState, readonly [string, StatusTone]> = {
  ready: ['Ready', 'ok'],
  needs_binary: ['Needs CLI', 'warn'],
  outdated: ['Outdated CLI', 'warn'],
  needs_auth: ['Needs Auth', 'warn'],
  needs_secret: ['Needs API Key', 'warn'],
  error: ['Setup Error', 'danger'],
};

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

const isStoredBe = (b?: string): boolean => b === 'vault' || b === 'keychain';

export function resolveDualTrack(rep: PluginSetupReport): DualTrackView {
  const ca = rep.cli_access, a = rep.auth, cs = ca ?? a, aa = rep.api_access, secs = rep.secrets ?? [];
  const hl = ca?.has_login ?? !!cs?.login_cmd?.length;
  const hd = ca?.has_device_login ?? !!cs?.device_login_cmd?.length;
  const ho = ca?.has_logout ?? !!cs?.logout_cmd?.length;
  const cli: CliAccessStatus = ca
    ? { ...ca, has_login: hl, has_device_login: hd, has_logout: ho }
    : {
        ...a,
        declared: !!a,
        authenticated: !!a?.authenticated,
        has_login: hl,
        has_device_login: hd,
        has_logout: ho,
        device_auth_recommended: hd && !hl,
      };
  const pres = secs.filter((s) => s.present);
  const be = aa ? aa.backends ?? [] : [...new Set(pres.flatMap((s) => (s.backend ? [s.backend] : [])))];
  const hs = aa?.has_stored_key ?? be.some(isStoredBe), he = aa?.has_env_key ?? be.includes('environment');
  const api: ApiAccessStatus = aa
    ? { ...aa, has_stored_key: hs, has_env_key: he }
    : { declared: secs.length > 0, configured: pres.length > 0, configured_keys: pres.map((s) => s.key), backends: be, has_stored_key: hs, has_env_key: he };
  const mode: CredentialMode = rep.credential_mode ?? 'auto', cOk = cli.authenticated, aOk = api.configured;
  const eff: EffectiveAccess = rep.effective_access ?? (
    mode === 'cli_login' || mode === 'subscription' ? (cOk ? 'cli_login' : 'unconfigured')
    : mode === 'api_key' ? (aOk ? 'api_key' : 'unconfigured')
    : hs ? 'api_key' : cOk ? 'cli_login' : aOk ? 'api_key' : 'unconfigured'
  );
  return {
    cli_access: cli,
    api_access: api,
    both_configured: rep.both_configured ?? (cOk && aOk),
    credential_mode: mode,
    effective_access: eff,
    ...(rep.precedence_note ? { precedence_note: rep.precedence_note } : {}),
  };
}

export function dualTrackBadgeMeta(
  dual: DualTrackView,
  state: PluginSetupState | undefined,
  enabled: boolean,
): SetupBadgeMeta {
  const base = setupStateMeta(state, enabled);
  if (!enabled || base.state !== 'ready') return base;
  const label = dual.both_configured
    ? 'CLI + API ready'
    : dual.cli_access.authenticated
      ? 'CLI signed in'
      : dual.api_access.configured
        ? (dual.api_access.has_stored_key ? 'API key saved' : 'API key (env)')
        : base.label;
  return { ...base, label };
}

export function setupStateMeta(state: PluginSetupState | undefined, enabled: boolean): SetupBadgeMeta {
  const s: PluginSetupState = state ?? 'ready';
  const [label, tone] = SETUP_META[s];
  return { state: s, label, tone: !enabled && s === 'ready' ? 'neutral' : tone, needsAttention: s !== 'ready', optInDisabled: !enabled };
}

const STATUS_META: Partial<Record<SessionStatus, readonly [string, StatusTone]>> = {
  creating: ['Creating', 'accent'],
  running: ['Running', 'accent'],
  waiting_interaction: ['Needs Input', 'warn'],
  interrupted: ['Interrupted', 'info'],
  disconnected: ['Disconnected', 'warn'],
  failed: ['Failed', 'danger'],
  closed: ['Closed', 'neutral'],
  ready: ['Ready', 'ok'],
};

export function sessionStatusMeta(status: SessionStatus): { readonly label: string; readonly tone: StatusTone } {
  const [label, tone] = (Object.hasOwn(STATUS_META, status) ? STATUS_META[status] : undefined) ?? ['Unknown', 'neutral'];
  return { label, tone };
}

/**
 * Formats a `reset_at_ms` epoch timestamp relative to `nowMs`.
 * Returns `null` whenever `resetAtMs` is null/undefined/non-finite/<=0 so the UI never fabricates
 * a countdown when a runtime reports quota pressure without a known reset timestamp.
 */
export function formatResetCountdown(resetAtMs: number | null | undefined, nowMs: number): string | null {
  if (!fin(resetAtMs) || resetAtMs <= 0 || !Number.isFinite(nowMs)) return null;
  const d = resetAtMs - nowMs;
  if (d <= 0) return 'due now';
  const s = Math.ceil(d / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60), h = Math.floor(m / 60), pair = (a: number, au: string, b: number, bu: string) => (b ? `${a}${au} ${b}${bu}` : `${a}${au}`);
  return m < 60 ? pair(m, 'm', s % 60, 's') : h < 24 ? pair(h, 'h', m % 60, 'm') : pair(Math.floor(h / 24), 'd', h % 24, 'h');
}

export function formatCompactTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0';
  return n < 1e3 ? `${Math.round(n)}` : n < 1e6 ? `${(n / 1e3).toFixed(n < 1e4 ? 1 : 0)}k` : `${(n / 1e6).toFixed(2)}M`;
}

export function formatBytes(b: number): string {
  if (!Number.isFinite(b) || b <= 0) return '0 B';
  return b < 1024 ? `${Math.round(b)} B` : b < 1048576 ? `${(b / 1024).toFixed(1)} KB` : `${(b / 1048576).toFixed(2)} MB`;
}

export function sumDisjointTokens(t: DisjointTokenUsage | undefined): number {
  if (!t) return 0;
  if (fin(t.total_tokens)) return t.total_tokens;
  return (t.uncached_input_tokens ?? 0) + (t.cache_read_tokens ?? 0) + (t.cache_write_5m_tokens ?? 0)
    + (t.cache_write_1h_tokens ?? 0) + (t.output_tokens ?? 0) + (t.thinking_tokens ?? 0) + (t.tool_input_tokens ?? 0);
}

export interface QuotaPillViewModel {
  readonly bucketKey: string;
  readonly shortLabel: string;
  readonly isSubscription: boolean;
  readonly constraintId: string | null;
  readonly remainingPct: number | null;
  readonly exhausted: boolean;
  readonly totalTokens: number;
  readonly billedUsd: number;
  readonly shadowUsd: number;
  readonly resetAtMs: number | null;
  readonly resetCountdown: string | null;
  readonly activeWake: QuotaAutoResumeRecord | null;
  readonly wakeCountdown: string | null;
  readonly tone: StatusTone;
}

export function shortenBucketKey(key: string): string {
  const parts = key.split(':').filter((p) => p.length > 0);
  if (parts.length <= 2) return key;
  const tail = parts.slice(2).join(':');
  const compactTail = tail.length > 14 ? `${tail.slice(0, 12)}…` : tail;
  return `${parts[0]}:${parts[1]}:${compactTail}`;
}

export function mergeQuotaPills(
  overview: QuotaOverviewResponse | null | undefined,
  nowMs: number,
): readonly QuotaPillViewModel[] {
  if (!overview) return [];
  const bMap = new Map<string, BucketUsageSummary>();
  const sMap = new Map<string, QuotaSnapshotView>();
  const wMap = new Map<string, QuotaAutoResumeRecord>();
  for (const b of overview.buckets ?? []) if (b.effective_bucket_key) bMap.set(b.effective_bucket_key, b);
  for (const s of overview.quota_snapshots ?? []) {
    const p = s.bucket_key ? sMap.get(s.bucket_key) : undefined;
    if (s.bucket_key && (!p || s.ts_ms >= p.ts_ms)) sMap.set(s.bucket_key, s);
  }
  for (const w of overview.quota_wakes ?? []) {
    const k = w.effective_bucket_key, p = k ? wMap.get(k) : undefined;
    if (k && w.status === 'active' && (!p || w.wake_at_ms < p.wake_at_ms)) wMap.set(k, w);
  }
  return [...new Set([...bMap.keys(), ...sMap.keys(), ...wMap.keys()])].sort().map((key) => {
    const b = bMap.get(key), snap = sMap.get(key) ?? b?.latest_quota, wake = wMap.get(key) ?? null;
    const remainingPct = fin(snap?.remaining_fraction)
      ? pct(snap.remaining_fraction)
      : fin(snap?.remaining_units) && fin(snap?.limit_units) && snap.limit_units > 0
        ? pct(snap.remaining_units / snap.limit_units)
        : null;
    const exhausted = (fin(snap?.errors_429) && snap.errors_429 > 0) || remainingPct === 0 || wake !== null;
    const resetAtMs = fin(snap?.reset_at_ms) && snap.reset_at_ms > 0
      ? snap.reset_at_ms
      : wake && fin(wake.reset_at_ms) && wake.reset_at_ms > 0 ? wake.reset_at_ms : null;
    return {
      bucketKey: key,
      shortLabel: shortenBucketKey(key),
      isSubscription: b?.is_subscription ?? /:(subscription|oauth|enterprise):/.test(key),
      constraintId: snap?.constraint_id ?? wake?.constraint_id ?? null,
      remainingPct,
      exhausted,
      totalTokens: sumDisjointTokens(b?.totals),
      billedUsd: b?.billed_usd ?? 0,
      shadowUsd: b?.shadow_usd ?? 0,
      resetAtMs,
      resetCountdown: formatResetCountdown(resetAtMs, nowMs),
      activeWake: wake,
      wakeCountdown: wake ? formatResetCountdown(wake.wake_at_ms, nowMs) : null,
      tone: exhausted ? 'danger' : remainingPct !== null && remainingPct <= 20 ? 'warn' : 'ok',
    };
  });
}

export function buildPermissionDecision(
  interactionId: string,
  verdict: 'allow_once' | 'always_allow' | 'deny',
  reason?: string,
): InteractionDecision {
  const trimmed = reason?.trim() ?? '';
  return trimmed
    ? { interaction_id: interactionId, verdict, reason: trimmed }
    : { interaction_id: interactionId, verdict };
}

export function buildQuestionDecision(
  interactionId: string,
  questions: readonly QuestionPrompt[],
  selected: Readonly<Record<string, readonly string[]>>,
  freeText: Readonly<Record<string, string>>,
): InteractionDecision {
  const answers: Record<string, string[]> = {};
  for (const q of questions) {
    const vals: string[] = [];
    for (const opt of selected[q.id] ?? []) {
      const t = opt.trim();
      if (t && !vals.includes(t)) vals.push(t);
    }
    const extra = (freeText[q.id] ?? '').trim();
    if (extra && !vals.includes(extra)) vals.push(extra);
    if (vals.length === 0) {
      throw new Error(`Answer required for "${q.prompt}"`);
    }
    answers[q.id] = vals;
  }
  return { interaction_id: interactionId, verdict: 'answer', answers };
}

export interface ElicitationFieldSpec {
  readonly key: string;
  readonly label: string;
  readonly description: string;
  readonly kind: 'string' | 'number' | 'integer' | 'boolean' | 'enum';
  readonly enumValues: readonly string[];
  readonly required: boolean;
}

export function extractElicitationFields(
  schema: Readonly<Record<string, unknown>> | undefined,
): readonly ElicitationFieldSpec[] {
  if (!schema || !isPlainRecord(schema['properties'])) return [];
  const req = new Set(strArr(schema['required']));
  const out: ElicitationFieldSpec[] = [];
  for (const [key, raw] of Object.entries(schema['properties'])) {
    if (!isPlainRecord(raw)) continue;
    const enumValues = strArr(raw['enum']), ty = str(raw['type'], 'string'), title = str(raw['title']);
    const kind: ElicitationFieldSpec['kind'] =
      enumValues.length ? 'enum' : ty === 'boolean' || ty === 'integer' || ty === 'number' ? ty : 'string';
    out.push({ key, label: title.trim() ? title : key, description: str(raw['description']), kind, enumValues, required: req.has(key) });
  }
  return out;
}

export function buildElicitationDecision(
  interactionId: string,
  verdict: 'accept' | 'decline' | 'cancel',
  fields: readonly ElicitationFieldSpec[],
  values: Readonly<Record<string, string | boolean>>,
): InteractionDecision {
  if (verdict !== 'accept') {
    return { interaction_id: interactionId, verdict };
  }
  const content: Record<string, unknown> = {};
  for (const f of fields) {
    const raw = values[f.key];
    if (f.kind === 'boolean') {
      content[f.key] = Boolean(raw);
      continue;
    }
    const str = typeof raw === 'string' ? raw.trim() : '';
    if (!str) {
      if (f.required) throw new Error(`Field "${f.label}" is required`);
      continue;
    }
    if (f.kind === 'integer') {
      const n = Number(str);
      if (!Number.isInteger(n)) throw new Error(`Field "${f.label}" must be an integer`);
      content[f.key] = n;
    } else if (f.kind === 'number') {
      const n = Number(str);
      if (!Number.isFinite(n)) throw new Error(`Field "${f.label}" must be a number`);
      content[f.key] = n;
    } else {
      content[f.key] = str;
    }
  }
  return { interaction_id: interactionId, verdict: 'accept', content };
}

export function buildSecretWriteRequest(
  key: string,
  rawValue: string,
  opts?: { readonly global?: boolean; readonly grantExisting?: boolean },
): SecretWriteRequest {
  const cleanKey = key.trim();
  if (!cleanKey) throw new Error('Secret key is required');
  if (opts?.grantExisting) {
    return { key: cleanKey, global: true, grant_existing: true, confirmed: true };
  }
  const trimmed = rawValue.trim();
  if (!trimmed) throw new Error(`Enter a value for ${cleanKey} before saving`);
  return opts?.global
    ? { key: cleanKey, value: trimmed, global: true, confirmed: true }
    : { key: cleanKey, value: trimmed };
}

/** Merges a new `AgentEventEnvelope` into a session tape ordered strictly by `seq` without duplicates. */
export function mergeTapeEnvelopes(
  existing: readonly AgentEventEnvelope[],
  incoming: readonly AgentEventEnvelope[],
  maxEntries = 300,
): readonly AgentEventEnvelope[] {
  if (incoming.length === 0) return existing;
  const bySeq = new Map<number, AgentEventEnvelope>();
  for (const e of existing) bySeq.set(e.seq, e);
  for (const e of incoming) {
    if (typeof e.seq === 'number' && e.seq > 0) bySeq.set(e.seq, e);
  }
  const sorted = [...bySeq.values()].sort((a, b) => a.seq - b.seq);
  return sorted.length > maxEntries ? sorted.slice(sorted.length - maxEntries) : sorted;
}

export interface TapeItemSummary {
  readonly seq: number;
  readonly kind: string;
  readonly badge: string;
  readonly tone: StatusTone;
  readonly body: string;
}

/** Coalesces contiguous `message_delta` / `thought_delta` runs into readable transcript items. */
export function summarizeTape(envelopes: readonly AgentEventEnvelope[]): readonly TapeItemSummary[] {
  const out: TapeItemSummary[] = [];
  for (const { seq, event: ev } of envelopes) {
    const kind = str(ev['kind'], 'event');
    const push = (badge: string, tone: StatusTone, body: string): void => { out.push({ seq, kind, badge, tone, body }); };
    if (kind === 'message_delta' || kind === 'thought_delta') {
      const delta = str(ev['delta']);
      if (!delta) continue;
      const role = kind === 'thought_delta' ? 'thought' : str(ev['role'], 'assistant');
      const badge = role === 'user' ? 'User' : role === 'thought' ? 'Thinking' : 'Assistant';
      const last = out[out.length - 1];
      if (last && last.kind === kind && last.badge === badge) out[out.length - 1] = { ...last, body: last.body + delta };
      else push(badge, role === 'user' ? 'info' : role === 'thought' ? 'neutral' : 'accent', delta);
    } else if (kind === 'tool_call') {
      const err = Boolean(ev['is_error']);
      push('Tool', err ? 'danger' : 'neutral', `${str(ev['tool_name'], 'tool')} · ${str(ev['phase'], 'call')}${err ? ' (error)' : ''}`);
    } else if (kind === 'diff_updated') {
      const cp = str(ev['checkpoint_id']);
      push('Diff', 'info', `${Array.isArray(ev['files']) ? ev['files'].length : 0} file(s) updated${cp ? ` · ${cp}` : ''}`);
    } else if (kind === 'interaction_requested') {
      push('Action', 'warn', str(isPlainRecord(ev['request']) ? ev['request']['title'] : null, 'Interaction requested'));
    } else if (kind === 'turn_completed') {
      const st = str(ev['status'], 'completed');
      const errMsg = str(isPlainRecord(ev['error']) ? ev['error']['message'] : '');
      push(`Turn ${st}`, st === 'completed' ? 'ok' : st === 'interrupted' ? 'neutral' : 'danger', errMsg || str(ev['message']).trim() || `Turn finished (${st})`);
    } else if (kind === 'subagent_updated') {
      push('Subagent', 'info', `${str(ev['name']) || str(ev['subagent_id'], 'subagent')} · ${str(ev['status'], 'updated')}`);
    } else if (kind === 'hook_fired') {
      const blk = Boolean(ev['blocked']);
      push('Hook', blk ? 'warn' : 'neutral', `${str(ev['hook_name'], 'hook')}${blk ? ' (blocked)' : ''}`);
    }
  }
  return out;
}
