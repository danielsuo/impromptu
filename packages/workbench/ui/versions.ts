// Lazy Settings Versions & Updates section + unified self-update catalog/controller (U5).
import type { ImpClient } from '@imp/core/host/client';
import { MISSING_VALUE, formatRelativeTime } from '@imp/core/format';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpCallout, defineCallout } from '@imp/components/callout';
import { type ConfirmGateTone, type ImpConfirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { type ImpRow, defineRow } from '@imp/components/row';
import { type ImpSection, defineSection } from '@imp/components/section';
import { type ImpToast, type WorkingToastScope, createWorkingToasts, toast } from '@imp/components/toast';

export const VERSIONS_SECTION_ID = 'versions' as const;
export const SYSTEM_UPDATE_STATUS_NODE_ID = 'system_update_status' as const;
export const SYSTEM_MAINTENANCE_NODE_ID = 'system:maintenance' as const;
export const UPDATE_ROLLED_BACK_ATTENTION = 'attention:update_rolled_back' as const;
export const UPDATE_ROLLED_BACK_TAG = 'update_rolled_back' as const;
export const DISMISSED_UPDATE_REVISION_KEY = 'imp-ui-v2:dismissedUpdateRevision' as const;
export const SKIPPED_UPDATE_REVISION_KEY = 'imp-ui-v2:skippedUpdateRevision' as const;
export const UPDATE_RECONNECTING_LABEL = 'Updating server \u2014 reconnecting...' as const;
export const UPDATE_CATALOG_SCHEMA_VERSION = 1 as const;
/** Maximum detailed pending changes retained in a server update delta. */
export const MAX_PENDING_CHANGES = 20 as const;
/** Number of pending changes shown before expanding the full bounded list. */
export const PREVIEW_PENDING_CHANGES = 4 as const;
const MAX_PENDING_AREA_COUNTS = 16;
const MAX_VISIBLE_AREA_CHIPS = 6;
const MAX_PLUGINS = 256;
const MAX_URL_LEN = 512;
const MAX_UPDATE_LOGS = 200;
const MAX_LOG_LINE_LEN = 1024;
const PLUGIN_ID_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;
const SLOT_ID_RE = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/;
const REV_TOKEN_RE = /^[a-zA-Z0-9][a-zA-Z0-9._+:/-]{0,63}$/;
const AREA_LABEL_RE = /^[a-zA-Z0-9][a-zA-Z0-9 _/+-]{0,23}$/;
const PRIVATE_IP_RE = /^(?:127\.|10\.|0\.|169\.254\.|192\.168\.|172\.(?:1[6-9]|2\d|3[01])\.)/;
const PRIVATE_V6_RE = /^\[?(?:::1|::|f[cd][0-9a-f]{2}:|fe[89ab][0-9a-f]:)/;
const LONG_HEX_RE = /^[0-9a-f]{12,}$/i;
const FULL_SECTIONS = new Set(['', 'versions', 'version', 'updates', 'update', 'about', 'general']);
const STATES = new Set<VersionUpdateState>(['unconfigured', 'unknown', 'up_to_date', 'update_available', 'updating', 'error']);
const TIERS = new Set<UpdateInvasivenessTier>(['seamless_ui_reload', 'package_slot_reload', 'invasive_server_restart']);
const MODES = new Set<UpdateSourceMode>(['source_checkout', 'release_artifact']);
const SOURCE_KINDS = new Set<SourceUpdateKind>(['local_dirty', 'local_ahead', 'remote_behind', 'release_manifest']);
const STAGE_KINDS = new Set<UpdateStageKind>([
  'acquiring_lock', 'staging', 'building', 'canary', 'backing_up',
  'draining', 'stopping', 'swapping', 'restarting', 'soaking',
  'rolling_back', 'complete', 'failed',
]);
const RECONNECTING_STAGES = new Set<UpdateStageKind>(['draining', 'stopping', 'swapping', 'restarting', 'rolling_back']);
const RESOLVED_TAGS = new Set(['status:resolved', 'status:dismissed', 'status:closed', 'status:archived', 'status:cancelled']);
const OFFLINE_MSG = 'Unavailable offline';
const REDACTED = '<redacted>';
const ROLLBACK_CLI_HINT = 'Manual rollback required: run `imp upgrade rollback`.';
const HOST_COMMAND_TARGET = 'agent:lead';
const LEAD_ACTOR_LEASE_NODE_ID = 'lease:actor:lead';
// Covers colocated `imp ui`'s 10s fallback poll plus commit/claim latency before failing fast.
const UPGRADE_APPLY_CLAIM_TIMEOUT_MS = 20_000;
const UPGRADE_APPLY_TIMEOUT_MS = 300_000;
const UPGRADE_APPLY_WAIT_MS = 310_000;
// Matches `MAX_COMMAND_TIMEOUT_MS` (600s) for `head`-channel source builds.
const UPGRADE_APPLY_SOURCE_TIMEOUT_MS = 600_000;
const UPGRADE_APPLY_SOURCE_WAIT_MS = 615_000;
const UPGRADE_APPLY_POLL_INTERVAL_MS = 1_000;
const TERMINAL_COMMAND_STATUSES = new Set(['succeeded', 'failed', 'expired', 'cancelled']);
const ACTIVE_COMMAND_STATUSES = new Set(['claimed', 'running']);
const GENERIC_HOST_TIMEOUT_RE = /timed out waiting for the host agent/i;
const MAX_ERROR_LOG_LINES = 64;

const PEM_RE = /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g;
const URL_CRED_RE = /\b(https?:\/\/)(?!<redacted>@)([^\s/@:]+:[^\s/@]+)@/gi;
const QUERY_SECRET_RE = /([?&](?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|token|secret|password|passwd|sig|session|code)=)(?!<redacted>)([^&#\s]+)/gi;
const AUTH_HDR_RE = /\b((?:authorization|proxy-authorization|x-api-key|x-goog-api-key|cookie|set-cookie)\s*[=:]\s*)(?!<redacted>)(?:(?:Bearer|Basic|Digest|Token)\s+)?[^\s,;}\]]+/gi;
const BEARER_RE = /\b(Bearer|Basic)\s+(?!<redacted>)[A-Za-z0-9._~+/=-]{6,}/gi;
const KV_SECRET_RE = /\b([a-z0-9_.-]*(?:api[_-]?key|auth[_-]?token|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|password|passwd|secret|token))\s*([=:])\s*(?!<redacted>)(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)/gi;
const PREFIXED_KEY_RE = /\b(?:(?:sk|pk|rk|ghp|gho|ghs|ghu|ghr|github_pat|glpat|xox[baprs])[-_][A-Za-z0-9_-]{7,}|AIza[A-Za-z0-9_-]{8,}|ya29\.[0-9A-Za-z_-]{16,}|AKIA[0-9A-Z]{16}|imp_(?:live|test|sess|tok|dev)_[A-Za-z0-9_-]{12,})\b/g;

export type VersionUpdateState = 'unconfigured' | 'unknown' | 'up_to_date' | 'update_available' | 'updating' | 'error';
export type VersionRowStatus = VersionUpdateState | 'offline';
export type UpdateInvasivenessTier = 'seamless_ui_reload' | 'package_slot_reload' | 'invasive_server_restart';
export type UpdateSourceMode = 'source_checkout' | 'release_artifact';
export type SourceUpdateKind = 'local_dirty' | 'local_ahead' | 'remote_behind' | 'release_manifest';
export type UpdateStageKind =
  | 'acquiring_lock'
  | 'staging'
  | 'building'
  | 'canary'
  | 'backing_up'
  | 'draining'
  | 'stopping'
  | 'swapping'
  | 'restarting'
  | 'soaking'
  | 'rolling_back'
  | 'complete'
  | 'failed';
export type UpdatePhase = 'staging' | 'draining' | 'restarting' | 'rehydrating';
export type MaintenanceMode = 'live' | 'draining';
export type UpdateStorageLike = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

export const UPDATE_PHASES: readonly { readonly id: UpdatePhase; readonly label: string }[] = [
  { id: 'staging', label: 'Building/Staging' },
  { id: 'draining', label: 'Draining' },
  { id: 'restarting', label: 'Restarting' },
  { id: 'rehydrating', label: 'Rehydrating' },
];

export interface UpdateBuildInfo {
  readonly version: string;
  readonly gitSha: string | null;
  readonly dirtySha256: string | null;
  readonly schemaVersion: number;
  readonly uiBundleDigest: string | null;
}

export interface ActiveUpdateRun {
  readonly runId: string;
  readonly stage: string;
  readonly startedAtMs: number;
}

export interface UiUpdateCatalogEntry {
  readonly status: VersionUpdateState;
  readonly loadedBuildId: string | null;
  readonly availableBuildId: string | null;
  readonly cssOnly: boolean;
  readonly staged: boolean;
  readonly canApply: boolean;
  readonly invasiveness: UpdateInvasivenessTier;
}

/** Single pending revision or commit between the running build and target HEAD. */
export interface PendingUpdateChange {
  readonly id: string;
  readonly summary: string;
  readonly area: string;
}

/** Grouped count of pending changes sharing a deterministic area label. */
export interface PendingChangeAreaCount {
  readonly area: string;
  readonly count: number;
}

/** Normalized, scannable pending-change delta projected for update UI surfaces. */
export interface UpdateChangeScope {
  readonly headline: string;
  readonly rangeLabel: string;
  readonly totalCount: number;
  readonly changes: readonly PendingUpdateChange[];
  readonly areaCounts: readonly PendingChangeAreaCount[];
  readonly earlierCount: number;
  readonly fallbackSummary: string | null;
  readonly restartNote: string;
  readonly scopeKey: string;
}

export interface ServerUpdateCatalogEntry {
  readonly configured: boolean;
  readonly status: VersionUpdateState;
  readonly currentVersion: string | null;
  readonly currentRev: string | null;
  readonly availableVersion: string | null;
  readonly availableRev: string | null;
  readonly sourceKind: SourceUpdateKind | null;
  readonly channel: string;
  readonly summary: string | null;
  readonly pendingChanges?: readonly PendingUpdateChange[];
  readonly totalPendingCount?: number | null;
  readonly areaCounts?: readonly PendingChangeAreaCount[];
  readonly releaseUrl: string | null;
  readonly invasiveness: UpdateInvasivenessTier;
  readonly activeTurns: number;
  readonly canCheck: boolean;
  readonly canApply: boolean;
  readonly disabledReason: string | null;
}

export interface PackageUpdateCatalogEntry {
  readonly name: string;
  readonly enabled: boolean;
  readonly version: string | null;
  readonly availableVersion: string | null;
  readonly status: VersionUpdateState;
  readonly reloadTier: UpdateInvasivenessTier;
  readonly summary: string | null;
}

export interface UpdateCatalogSnapshot {
  readonly schemaVersion: 1;
  readonly checkedAtMs: number;
  readonly mode: UpdateSourceMode;
  readonly readOnly: boolean;
  readonly buildInfo: UpdateBuildInfo;
  readonly highestTier: UpdateInvasivenessTier | null;
  readonly activeRun: ActiveUpdateRun | null;
  readonly ui: UiUpdateCatalogEntry;
  readonly server: ServerUpdateCatalogEntry;
  readonly packages: readonly PackageUpdateCatalogEntry[];
}

export interface UpdateStageEvent {
  readonly runId: string;
  readonly stage: UpdateStageKind;
  readonly message: string;
  readonly timestampMs: number;
  readonly slotId: string | null;
}

export interface MaintenanceState {
  readonly mode: MaintenanceMode;
  readonly runId: string | null;
  readonly targetSlot: string | null;
  readonly startedAtMs: number | null;
}

export interface UpdateRollbackAlert {
  readonly id: string;
  readonly attention: typeof UPDATE_ROLLED_BACK_ATTENTION;
  readonly title: string;
  readonly runId: string | null;
  readonly failedSlot: string | null;
  readonly restoredSlot: string | null;
  readonly reason: string;
  readonly quarantined: boolean;
  readonly createdAtMs: number | null;
}

export interface UpdateLogEntry {
  readonly stage: UpdateStageKind | null;
  readonly message: string;
  readonly timestampMs: number;
  readonly runId: string | null;
}

export type UnifiedUpdateActionKind = 'refresh_ui' | 'update_package' | 'review_server' | 'open_settings' | 'none';

export interface UnifiedUpdatePromptSpec {
  readonly revisionKey: string;
  readonly tier: UpdateInvasivenessTier;
  readonly tone: 'info' | 'warn';
  readonly title: string;
  readonly description: string;
  readonly actionKind: UnifiedUpdateActionKind;
  readonly actionLabel: string | null;
  readonly dismissLabel: string;
  readonly skipLabel: string;
  readonly packageName: string | null;
  readonly uiBuildId: string | null;
  readonly serverRev: string | null;
  readonly totalUpdates: number;
  readonly readOnlyNotice: boolean;
}

export interface UnifiedUpdateState {
  readonly catalog: UpdateCatalogSnapshot | null;
  readonly uiBuildId: string | null;
  readonly loadedUiBuildId: string | null;
  readonly revisionKey: string;
  readonly totalUpdates: number;
  readonly hasNonUiUpdate: boolean;
  readonly highestTier: UpdateInvasivenessTier | null;
  readonly activeRun: ActiveUpdateRun | null;
  readonly stage: UpdateStageKind | null;
  readonly phase: UpdatePhase | null;
  readonly running: boolean;
  readonly maintenance: MaintenanceState | null;
  readonly reconnecting: boolean;
  readonly logs: readonly UpdateLogEntry[];
  readonly lastError: string | null;
  readonly lastErrorTone: 'warn' | 'danger' | null;
  readonly rollbackAlert: UpdateRollbackAlert | null;
  readonly currentSlot: string | null;
  readonly lkgSlot: string | null;
  readonly prompt: UnifiedUpdatePromptSpec | null;
  readonly dismissedRevision: string | null;
}

export interface UpdateStoreNodeLike {
  readonly id: string;
  readonly tags?: readonly string[];
  readonly body?: unknown;
  readonly deleted?: boolean;
}

export interface UnifiedUpdateControllerOptions {
  readonly loadedUiBuildId?: string | null;
  readonly getLoadedUiBuildId?: () => string | null;
  readonly storage?: UpdateStorageLike | null;
  readonly persistentStorage?: UpdateStorageLike | null;
  readonly storageKey?: string;
  readonly skipStorageKey?: string;
  readonly isOffline?: () => boolean;
  readonly isOwner?: () => boolean;
  readonly isReadOnly?: () => boolean;
  readonly now?: () => number;
  readonly onPrompt?: (spec: UnifiedUpdatePromptSpec) => void;
  readonly onClearPrompt?: () => void;
  readonly onDismissUiBuild?: (buildId: string) => void;
  readonly onCssOnlyUpdate?: (buildId: string) => void;
  readonly onServerBuild?: (buildId: string, cssOnly: boolean) => void;
}

export interface UnifiedUpdateController {
  readonly state: ReadonlySignal<UnifiedUpdateState>;
  applyCatalog(raw: unknown): UpdateCatalogSnapshot | null;
  applyVersionPayload(raw: unknown): void;
  setUiUpdate(buildId: string | null, opts?: { readonly cssOnly?: boolean; readonly loadedBuildId?: string | null }): void;
  setSlots(slots: { readonly currentSlot?: string | null; readonly lkgSlot?: string | null }): void;
  handleStageEvent(raw: unknown): UpdateStageEvent | null;
  handleMaintenance(raw: unknown): MaintenanceState | null;
  handleRollbackAlert(raw: unknown, id?: string, tags?: readonly string[]): UpdateRollbackAlert | null;
  handleEvent(kind: string, payload: unknown, target?: string): void;
  handleNode(node: UpdateStoreNodeLike): void;
  handleNodeDeleted(id: string): void;
  handleReconnectHello(uiBuildId?: string | null): void;
  handleOffline(): void;
  appendLog(line: string, stage?: UpdateStageKind | null, runId?: string | null): void;
  setError(message: string | null): void;
  dismissPrompt(opts?: { readonly revisionKey?: string; readonly skip?: boolean }): void;
  dismissRollbackAlert(id?: string): void;
  refreshPrompt(): void;
}

/** Progress snapshot emitted once a host agent claims or starts running `upgrade.apply`. */
export interface ApplyServerUpdateProgress {
  readonly status: 'claimed' | 'running';
  readonly claimedBy?: string;
  readonly elapsedMs: number;
}

export interface ApplyServerUpdateRequest {
  readonly targetRev?: string | null;
  readonly force?: boolean;
  readonly mode?: UpdateSourceMode;
  readonly expectedVersion?: string | null;
  readonly approvedBy?: string | null;
  readonly onProgress?: (info: ApplyServerUpdateProgress) => void;
}

/** Optional timing overrides for Direct-Store `upgrade.apply` claim and execution waits. */
export interface HttpVersionsApiOptions {
  readonly claimTimeoutMs?: number;
  readonly applyWaitTimeoutMs?: number;
  readonly pollIntervalMs?: number;
}

export interface ApplyPackageUpdateRequest {
  readonly name: string;
  readonly targetVersion?: string | null;
  readonly reloadTier?: UpdateInvasivenessTier;
  readonly approvedBy?: string | null;
}

export interface RollbackUpdateRequest {
  readonly targetSlot: string;
  readonly approvedBy?: string | null;
}

export interface UpdateConfirmRequest {
  readonly title: string;
  readonly description: string;
  readonly confirmLabel: string;
  readonly cancelLabel?: string;
  readonly tone: ConfirmGateTone;
  readonly releaseUrl?: string | null;
  readonly changeScope?: UpdateChangeScope | null;
  readonly host?: HTMLElement;
  readonly signal?: AbortSignal;
}

export interface ServerUpdateView {
  readonly configured: boolean;
  readonly available: boolean;
  readonly status: VersionUpdateState;
  readonly currentVersion: string | null;
  readonly availableVersion: string | null;
  readonly summary: string | null;
  readonly channel: string;
  readonly stage: string | null;
  readonly canCheck: boolean;
  readonly canApply: boolean;
  readonly currentRev?: string | null;
  readonly availableRev?: string | null;
  readonly pendingChanges?: readonly PendingUpdateChange[];
  readonly totalPendingCount?: number | null;
  readonly areaCounts?: readonly PendingChangeAreaCount[];
  readonly sourceKind?: SourceUpdateKind | null;
  readonly releaseUrl?: string | null;
  readonly activeTurns?: number;
  readonly disabledReason?: string | null;
}

export interface PluginVersionEntry {
  readonly name: string;
  readonly label: string | null;
  readonly enabled: boolean;
  readonly source: string;
  readonly version: string | null;
  readonly availableVersion: string | null;
  readonly updateAvailable: boolean;
  readonly status: VersionUpdateState;
  readonly summary: string | null;
  readonly channel: string | null;
  readonly releaseUrl: string | null;
  readonly registered: boolean;
  readonly reloadTier?: UpdateInvasivenessTier;
}

export interface VersionSnapshot {
  readonly buildId: string | null;
  readonly serverVersion: string | null;
  readonly serverUpdate: ServerUpdateView | null;
  readonly uiVersion: string | null;
  readonly assetManifestHash: string | null;
  readonly readOnly: boolean;
  readonly plugins: readonly PluginVersionEntry[];
  readonly catalog?: UpdateCatalogSnapshot | null;
  readonly currentSlot?: string | null;
  readonly lkgSlot?: string | null;
  readonly checkedAtMs?: number | null;
}

export interface VersionBadgeSpec {
  readonly status: VersionRowStatus;
  readonly badge: string;
  readonly tone: BadgeTone;
  readonly dot: boolean;
  readonly subtitle: string;
}

export interface UiVersionRowView extends VersionBadgeSpec {
  readonly candidate: string | null;
  readonly staged: boolean;
  readonly canReload: boolean;
  readonly reloadEnabled: boolean;
}

export interface VersionsView {
  readonly loaded: boolean;
  readonly server: VersionBadgeSpec;
  readonly ui: UiVersionRowView;
  readonly updatedPlugins: readonly PluginVersionEntry[];
  readonly otherPlugins: readonly PluginVersionEntry[];
  readonly totalUpdates: number;
  readonly readOnly: boolean;
}

export interface ComputeVersionsInput {
  readonly snapshot: VersionSnapshot | null;
  readonly snapshotLive?: boolean;
  readonly loadedUiVersion?: string | null;
  readonly loadedManifestHash?: string | null;
  readonly updateAvailable?: string | null;
  readonly swReadyVersion?: string | null;
  readonly iosReadyVersion?: string | null;
  readonly offline: boolean;
  readonly loadError: boolean;
  readonly readOnly: boolean;
}

export interface FilteredVersionsView {
  readonly visible: boolean;
  readonly showServer: boolean;
  readonly showUi: boolean;
  readonly showPlugins: boolean;
  readonly updatedPlugins: readonly PluginVersionEntry[];
  readonly otherPlugins: readonly PluginVersionEntry[];
  readonly autoExpandPlugins: boolean;
}

export interface VersionsApi {
  getVersion(signal?: AbortSignal): Promise<unknown>;
  checkUpdates?(signal?: AbortSignal): Promise<unknown>;
  getUpdateLogs?(signal?: AbortSignal): Promise<unknown>;
  applyServerUpdate?(req: ApplyServerUpdateRequest, signal?: AbortSignal): Promise<unknown>;
  applyPackageUpdate?(req: ApplyPackageUpdateRequest, signal?: AbortSignal): Promise<unknown>;
  rollbackToLkg?(req: RollbackUpdateRequest, signal?: AbortSignal): Promise<unknown>;
}

export interface WorkbenchVersionsOptions extends Partial<VersionsApi> {
  readonly getLoadedUiVersion?: () => string | null;
  readonly getStagedUiVersion?: () => string | null;
  readonly loadedManifestHash?: string | null;
  readonly updateAvailable?: ReadonlySignal<string | null>;
  readonly swState?: ReadonlySignal<{ readonly phase: string; readonly uiVersion: string | null }>;
  readonly iosShellState?: ReadonlySignal<{ readonly phase: string; readonly warmedUiVersion: string | null }>;
  readonly reloadUi?: () => Promise<boolean | void>;
  readonly peekCached?: () => unknown;
  readonly readCached?: () => Promise<unknown>;
  readonly writeCached?: (raw: unknown) => void;
  readonly onAuthRequired?: () => void;
  readonly updates?: UnifiedUpdateController;
  readonly getUpdates?: () => UnifiedUpdateController | null;
  readonly isOwner?: () => boolean;
  readonly getApprovedBy?: () => string | null;
  readonly confirm?: (req: UpdateConfirmRequest) => Promise<boolean>;
  readonly onVersionPayload?: (raw: unknown) => void;
  /** Optional host-lifetime signal keeping a confirmed server update poll alive if Settings hibernates. */
  readonly applySignal?: AbortSignal;
  readonly now?: () => number;
}

/** Summary counts reported to a host disclosure header. */
export interface VersionsSummary {
  readonly loaded: boolean;
  readonly totalUpdates: number;
  readonly plugins: number;
}

export interface MountVersionsOptions {
  readonly api: VersionsApi;
  readonly config: WorkbenchVersionsOptions;
  readonly getFilter: () => { readonly query: string; readonly modifiedOnly: boolean; readonly section: string };
  readonly isOffline: () => boolean;
  readonly isReadOnly: () => boolean;
  readonly isOwner?: () => boolean;
  readonly toasts?: WorkingToastScope;
  readonly onVisibilityChange?: () => void;
  readonly container?: HTMLElement;
  readonly isExpanded?: () => boolean;
  readonly onSummaryChange?: (summary: VersionsSummary) => void;
  readonly signal: AbortSignal;
}

export interface MountedVersionsSection {
  sync(): void;
  refresh(force?: boolean): Promise<void>;
  check(): Promise<void>;
  applyServerUpdate(): Promise<boolean>;
  applyPackageUpdate(name: string): Promise<boolean>;
  rollbackToLkg(): Promise<boolean>;
  openLogs(open?: boolean): void;
  readonly updates: UnifiedUpdateController;
}

export interface VersionsModule {
  readonly createHttpVersionsApi: typeof createHttpVersionsApi;
  readonly mountVersionsSection: typeof mountVersionsSection;
  readonly createUnifiedUpdateController?: typeof createUnifiedUpdateController;
}

const STYLES = `@layer widgets{
.imp-wb-ver{container-type:inline-size;inline-size:100%;box-sizing:border-box;gap:var(--imp-space-2);content-visibility:visible}
.imp-wb-ver[data-disc-level]{gap:0}
.imp-wb-ver>.imp-wb-disc-panel{gap:var(--imp-space-1);padding-block-start:var(--imp-space-1)}
.imp-wb-ver>.imp-wb-disc-panel>.imp-wb-ver-head{justify-content:flex-end;margin-block-start:0}
.imp-wb-ver-head{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0;min-block-size:var(--imp-control-sm)}
.imp-wb-ver-head>.imp-wb-settings-cat-title{min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.imp-wb-ver-head>imp-button{flex:0 0 auto}
.imp-wb-ver-head>imp-button[data-spinning='true']{opacity:1;cursor:progress}
.imp-wb-ver-head>imp-button[data-spinning='true']>[data-part='update-refresh-icon']{transform-origin:center;animation:imp-wb-spin 0.8s linear infinite}
:root:is([data-motion='reduce'],[data-motion='reduced'],[data-motion='none']) .imp-wb-ver-head>imp-button[data-spinning='true']>[data-part='update-refresh-icon']{animation:none}
@media (prefers-reduced-motion:reduce){:root:not([data-motion='full']) .imp-wb-ver-head>imp-button[data-spinning='true']>[data-part='update-refresh-icon']{animation:none}}
.imp-wb-ver-list{display:flex;flex-direction:column;min-inline-size:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);overflow:clip}
.imp-wb-ver-list:has(.imp-wb-ver-disc[open]){overflow:visible}
.imp-wb-ver-list:has(.imp-wb-ver-disc[open])>:first-child{border-start-start-radius:calc(var(--imp-radius-md) - var(--imp-border-width));border-start-end-radius:calc(var(--imp-radius-md) - var(--imp-border-width))}
.imp-wb-ver-list:has(.imp-wb-ver-disc[open]) .imp-wb-ver-others>:last-child{border-end-start-radius:calc(var(--imp-radius-md) - var(--imp-border-width));border-end-end-radius:calc(var(--imp-radius-md) - var(--imp-border-width))}
.imp-wb-ver-updates,.imp-wb-ver-others{display:flex;flex-direction:column;min-inline-size:0}
.imp-wb-ver-row{min-block-size:var(--imp-control-lg);padding-block:var(--imp-space-0h);padding-inline:var(--imp-space-3);border-width:0;border-radius:0;overflow:visible;box-shadow:inset 0 var(--imp-border-width) 0 0 var(--imp-border-subtle)}
.imp-wb-ver-row[data-first='1']{box-shadow:none}
.imp-wb-ver-disc[data-first='1']{border-block-start-width:0}
.imp-wb-ver-row>[data-part='body']{flex-direction:row;align-items:baseline;justify-content:flex-start;gap:var(--imp-space-2);min-inline-size:0;overflow:hidden}
.imp-wb-ver-row [data-part='title']{flex:0 0 auto;max-inline-size:45%}
.imp-wb-ver-row [data-part='subtitle']{flex:1 1 auto;font-family:var(--imp-font-mono);font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-row>[data-slot='trailing']{max-inline-size:72%;overflow:visible;gap:var(--imp-space-2)}
.imp-wb-ver-row imp-badge,.imp-wb-ver-disc imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box}
.imp-wb-ver-link{display:inline-flex;align-items:center;justify-content:center;padding-inline:var(--imp-space-1);color:var(--imp-accent);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);text-decoration:underline;text-underline-offset:2px;white-space:nowrap;border-radius:var(--imp-radius-sm)}
.imp-wb-ver-list :is(imp-button,button,a):focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc){border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);--_sticky-bg:var(--imp-surface-1)}
.imp-wb-ver-disc[sticky][open]>[data-part='header'][data-imp-sticky-stuck='true']{border-radius:0}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='header']{padding-inline-end:var(--imp-space-3)}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='header']>[data-part='heading']{font-weight:var(--imp-fw-medium)}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='header']>[data-part='heading']>[data-part='trigger']{padding-inline:var(--imp-space-3);min-block-size:var(--imp-control-md);border-radius:0;font-variant-numeric:tabular-nums lining-nums}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='panel']>[data-part='body'],:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='panel']:is([data-state='entering'],[data-state='open'],[data-state='exiting'])>[data-part='body']{padding:0}
.imp-wb-ver-checked{margin-inline-end:auto;min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);font-variant-numeric:tabular-nums}
.imp-wb-ver-pill{display:inline-flex;align-items:center;gap:var(--imp-space-2);align-self:flex-start;max-inline-size:100%;min-inline-size:0;padding:var(--imp-space-1) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-warn);border-radius:var(--imp-radius-full);background:var(--imp-warn-soft);color:var(--imp-on-warn-soft);font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);box-sizing:border-box}
.imp-wb-ver-pill-dot{flex:0 0 auto;inline-size:8px;block-size:8px;border-radius:var(--imp-radius-full);background:var(--imp-warn)}
.imp-wb-ver-pill-text{min-inline-size:0;overflow-wrap:anywhere}
.imp-wb-ver-banner{min-inline-size:0;max-inline-size:100%}
.imp-wb-ver-banner-body{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0;font-size:var(--imp-fs-xs);overflow-wrap:anywhere}
.imp-wb-ver-banner-msg{margin:0;overflow-wrap:anywhere}
.imp-wb-ver-banner-acts{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2)}
.imp-wb-ver-bar{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0;padding:var(--imp-space-2) var(--imp-space-3);background:var(--imp-surface-2);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-bar-meta,.imp-wb-ver-bar-btns{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);min-inline-size:0;max-inline-size:100%}
.imp-wb-ver-bar-btns{margin-inline-start:auto}
.imp-wb-ver-bar imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box}
.imp-wb-ver-note{color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);overflow-wrap:anywhere}
.imp-wb-ver-progress{display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0;padding-block-start:var(--imp-space-2);background:var(--imp-surface-2);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-stepper{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:var(--imp-space-2);list-style:none;margin:0;padding:0 var(--imp-space-3);min-inline-size:0}
.imp-wb-ver-step{display:flex;align-items:center;gap:var(--imp-space-1);min-inline-size:0;padding:var(--imp-space-1) var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);overflow-wrap:anywhere}
.imp-wb-ver-step[data-state='active']{border-color:var(--imp-warn);background:var(--imp-warn-soft);color:var(--imp-on-warn-soft)}
.imp-wb-ver-step[data-state='done']{border-color:var(--imp-ok);background:var(--imp-ok-soft);color:var(--imp-on-ok-soft)}
.imp-wb-ver-step[data-state='error']{border-color:var(--imp-danger);background:var(--imp-danger-soft);color:var(--imp-on-danger-soft)}
.imp-wb-ver-logs{margin:0;padding:var(--imp-space-2) var(--imp-space-3);max-block-size:14rem;overflow:auto;overscroll-behavior:contain;scroll-margin-block:var(--imp-space-4);background:var(--imp-surface-1);color:var(--imp-fg);font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);line-height:1.45;white-space:pre-wrap;overflow-wrap:anywhere;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-logs:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
.imp-wb-ver-cg-link{display:inline-flex;align-items:center;align-self:flex-start;color:var(--imp-accent-text);font-size:var(--imp-fs-xs);text-decoration:underline;text-underline-offset:2px}
.imp-wb-ver-delta{container-type:inline-size;display:flex;flex-direction:column;gap:var(--imp-space-2);min-inline-size:0;max-inline-size:100%;box-sizing:border-box}
.imp-wb-ver-delta[data-variant='inline']{padding:var(--imp-space-3) var(--imp-space-3) var(--imp-space-2);background:var(--imp-surface-2);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-delta[data-variant='inline']:not([hidden])+.imp-wb-ver-bar{border-block-start-width:0;padding-block-start:var(--imp-space-1)}
.imp-wb-ver-delta-head{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;column-gap:var(--imp-space-3);row-gap:var(--imp-space-0h);min-inline-size:0}
.imp-wb-ver-delta-title{color:var(--imp-fg);font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-delta-range{color:var(--imp-fg-muted);font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);font-variant-numeric:tabular-nums lining-nums;overflow-wrap:anywhere}
.imp-wb-ver-delta-areas{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-1);min-inline-size:0}
.imp-wb-ver-delta-areas imp-badge{flex:0 0 auto;max-block-size:24px;box-sizing:border-box;font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-delta-list{list-style:none;margin:0;padding:0;min-inline-size:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);overflow:hidden}
.imp-wb-ver-delta-list[data-expanded='true']{max-block-size:15rem;overflow-y:auto;overscroll-behavior:contain}
.imp-wb-ver-delta-item{display:grid;grid-template-columns:4.25rem minmax(0,1fr) auto;align-items:center;column-gap:var(--imp-space-2);min-inline-size:0;min-block-size:1.75rem;padding:var(--imp-space-1) var(--imp-space-2);box-sizing:border-box}
.imp-wb-ver-delta-item+.imp-wb-ver-delta-item{border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.imp-wb-ver-delta-area{justify-self:start;max-inline-size:100%;padding:0 var(--imp-space-1);border-radius:var(--imp-radius-sm);background:var(--imp-surface-2);border:var(--imp-border-width) solid var(--imp-border-subtle);color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);font-weight:var(--imp-fw-medium);line-height:1.45;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;box-sizing:border-box}
.imp-wb-ver-delta-sum{min-inline-size:0;color:var(--imp-fg);font-size:var(--imp-fs-xs);line-height:1.35;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.imp-wb-ver-delta-id{color:var(--imp-fg-muted);font-family:var(--imp-font-mono);font-size:var(--imp-fs-2xs);font-variant-numeric:tabular-nums lining-nums;white-space:nowrap}
.imp-wb-ver-delta-fallback{margin:0;padding:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-1);color:var(--imp-fg);font-size:var(--imp-fs-xs);overflow-wrap:anywhere}
.imp-wb-ver-delta-foot{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0}
.imp-wb-ver-delta-toggle{display:inline-flex;align-items:center;min-block-size:0;padding:var(--imp-space-0h) var(--imp-space-1);margin-inline-start:calc(-1 * var(--imp-space-1));border:0;border-radius:var(--imp-radius-sm);background:transparent;color:var(--imp-accent-text);font:inherit;font-size:var(--imp-fs-xs);font-weight:var(--imp-fw-medium);font-variant-numeric:tabular-nums lining-nums;cursor:pointer;text-decoration:underline;text-underline-offset:2px}
.imp-wb-ver-delta-toggle:hover{background:var(--imp-surface-3)}
.imp-wb-ver-delta-toggle:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:1px}
.imp-wb-ver-delta-more{margin-inline-start:auto;color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);font-variant-numeric:tabular-nums lining-nums}
.imp-wb-ver-delta-impact{margin:0;color:var(--imp-fg-muted);font-size:var(--imp-fs-2xs);line-height:1.4;overflow-wrap:anywhere}
imp-confirm-gate[data-part='update-confirm-gate'][data-has-delta='true'] imp-dialog .imp-dialog-surface{inline-size:min(42rem,calc(100vi - 2 * (var(--imp-space-4) + max(var(--imp-inset-left),var(--imp-inset-right)))))}
imp-confirm-gate[data-part='update-confirm-gate'][data-has-delta='true'] imp-dialog .imp-dialog-desc{font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs);font-variant-numeric:tabular-nums lining-nums;overflow-wrap:anywhere}
@container (max-inline-size:26rem){
.imp-wb-ver-delta-item{grid-template-columns:minmax(0,1fr) auto;row-gap:var(--imp-space-0h)}
.imp-wb-ver-delta-sum{grid-column:1 / -1;grid-row:1}
.imp-wb-ver-delta-area{grid-column:1;grid-row:2}
.imp-wb-ver-delta-id{grid-column:2;grid-row:2}
}
imp-toast[data-imp-update-toast='true']{flex-wrap:wrap;row-gap:var(--imp-space-2)}
imp-toast[data-imp-update-toast='true'] .imp-toast-copy{flex:1 1 12rem}
imp-toast[data-imp-update-toast='true'] .imp-toast-actions{flex-wrap:wrap;margin-inline-start:auto;max-inline-size:100%}
imp-toast[data-imp-update-toast='true'] .imp-toast-btn[data-kind='later'],imp-toast[data-imp-update-toast='true'] .imp-toast-btn[data-kind='skip']{background:transparent;color:var(--imp-fg-muted);border-color:var(--imp-border-subtle);font-weight:var(--imp-fw-medium)}
@media (max-width:767.98px){
.imp-wb-ver,.imp-wb-ver>.imp-wb-disc-panel{gap:0;padding-block-start:0}
.imp-wb-ver-head{margin-block-start:calc(-1 * var(--imp-space-2))}
.imp-wb-ver-row{padding-block:var(--imp-border-width)}
.imp-wb-ver-row>[data-part='body']{flex-direction:column;align-items:stretch;justify-content:center;gap:0}
.imp-wb-ver-row [data-part='title']{max-inline-size:100%}
.imp-wb-ver-row [data-part='subtitle']{flex:0 0 auto;font-size:var(--imp-fs-2xs)}
.imp-wb-ver-bar-btns{margin-inline-start:0}
.imp-wb-ver-stepper{grid-template-columns:repeat(2,minmax(0,1fr))}
.imp-wb-ver-pill,.imp-wb-ver-banner{margin-block-end:var(--imp-space-2)}
}
@container (max-inline-size:40rem){
.imp-wb-ver-row{padding-block:var(--imp-border-width)}
.imp-wb-ver-row>[data-part='body']{flex-direction:column;align-items:stretch;justify-content:center;gap:0}
.imp-wb-ver-row [data-part='title']{max-inline-size:100%}
.imp-wb-ver-row [data-part='subtitle']{flex:0 0 auto;font-size:var(--imp-fs-2xs)}
.imp-wb-ver-bar-btns{margin-inline-start:0}
.imp-wb-ver-stepper{grid-template-columns:repeat(2,minmax(0,1fr))}
}
@media (any-pointer:coarse){
.imp-wb-ver{gap:0}
.imp-wb-ver-head{min-block-size:var(--imp-touch-min)}
.imp-wb-ver-row{min-block-size:var(--imp-touch-min);padding-block:0}
.imp-wb-ver-link,.imp-wb-ver-cg-link,.imp-wb-ver-delta-toggle,.imp-wb-ver-bar imp-button,.imp-wb-ver-banner imp-button{min-block-size:var(--imp-touch-min);min-inline-size:var(--imp-touch-min)}
:is(.imp-wb-ver-disc,.imp-wb-ver-log-disc)>[data-part='header']>[data-part='heading']>[data-part='trigger']{min-block-size:var(--imp-touch-min)}
}
@media (forced-colors:active){.imp-wb-ver-list,.imp-wb-ver-pill,.imp-wb-ver-step,.imp-wb-ver-delta-list,.imp-wb-ver-delta-area{border-color:CanvasText}.imp-wb-ver-row:not([data-first='1']){border-block-start:var(--imp-border-width) solid CanvasText;box-shadow:none}.imp-wb-ver-link,.imp-wb-ver-cg-link,.imp-wb-ver-delta-toggle{color:LinkText}}
}`;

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
  } catch { /* ignore non-browser DOM shims */ }
}

const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const str = (v: unknown, max = 240): string | null => {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  return t ? (t.length > max ? `${t.slice(0, max - 1)}\u2026` : t) : null;
};
const parseState = (v: unknown): VersionUpdateState =>
  typeof v === 'string' && STATES.has(v as VersionUpdateState) ? (v as VersionUpdateState) : 'unconfigured';
const setTxt = (el: { textContent: string | null }, v: string): void => { if (el.textContent !== v) el.textContent = v; };
const errStatus = (e: unknown): number | null =>
  isRec(e) && typeof e['status'] === 'number' ? e['status'] : null;
const errCode = (e: unknown): string | null =>
  isRec(e) && typeof e['code'] === 'string' ? e['code'] : null;
const errMessage = (e: unknown, fallback: string): string => {
  const raw = e instanceof Error ? e.message : isRec(e) && typeof e['message'] === 'string' ? e['message'] : '';
  return redactUpdateText(raw, 280) || fallback;
};
const nonNegInt = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : null;
const parseTier = (v: unknown, fallback: UpdateInvasivenessTier): UpdateInvasivenessTier =>
  typeof v === 'string' && TIERS.has(v as UpdateInvasivenessTier) ? (v as UpdateInvasivenessTier) : fallback;
const parseSourceKind = (v: unknown): SourceUpdateKind | null =>
  typeof v === 'string' && SOURCE_KINDS.has(v as SourceUpdateKind) ? (v as SourceUpdateKind) : null;
const parseStageKind = (v: unknown): UpdateStageKind | null =>
  typeof v === 'string' && STAGE_KINDS.has(v as UpdateStageKind) ? (v as UpdateStageKind) : null;
const parseSlotId = (v: unknown): string | null => {
  const s = str(v, 128);
  return s && SLOT_ID_RE.test(s) ? s : null;
};
const tierRank = (t: UpdateInvasivenessTier): number =>
  t === 'invasive_server_restart' ? 3 : t === 'package_slot_reload' ? 2 : 1;
const maxTier = (a: UpdateInvasivenessTier | null, b: UpdateInvasivenessTier): UpdateInvasivenessTier =>
  !a || tierRank(b) > tierRank(a) ? b : a;
const readStore = (s: UpdateStorageLike | null | undefined, k: string): string | null => {
  try { return s?.getItem(k) ?? null; } catch { return null; }
};
const writeStore = (s: UpdateStorageLike | null | undefined, k: string, v: string): void => {
  try { s?.setItem(k, v); } catch { /* ignore quota/private-mode errors */ }
};
const stripControl = (raw: string): string => {
  let out = '';
  for (let i = 0; i < raw.length; i++) {
    const c = raw.charCodeAt(i);
    out += (c < 0x20 && c !== 0x09) || c === 0x7f ? ' ' : raw[i]!;
  }
  return out;
};

/** Scrubs secrets, URL credentials, and control chars from update logs and summaries (`INV-UPD-07`). */
export function redactUpdateText(raw: string, maxLen = MAX_LOG_LINE_LEN): string {
  if (!raw) return '';
  const scrubbed = stripControl(raw)
    .replace(PEM_RE, REDACTED)
    .replace(URL_CRED_RE, `$1${REDACTED}@`)
    .replace(QUERY_SECRET_RE, `$1${REDACTED}`)
    .replace(AUTH_HDR_RE, `$1${REDACTED}`)
    .replace(BEARER_RE, `$1 ${REDACTED}`)
    .replace(KV_SECRET_RE, `$1$2${REDACTED}`)
    .replace(PREFIXED_KEY_RE, REDACTED)
    .trim();
  return scrubbed.length > maxLen ? `${scrubbed.slice(0, maxLen - 1)}\u2026` : scrubbed;
}

const cleanStr = (v: unknown, max = 240): string | null => {
  if (typeof v !== 'string') return null;
  const t = redactUpdateText(v, max);
  return t || null;
};

/** Shortens long hex build/commit digests to 8 chars for crisp UI display. */
export function shortUpdateRev(raw: string | null | undefined): string {
  const t = (raw ?? '').trim();
  return LONG_HEX_RE.test(t) ? t.slice(0, 8) : t;
}

/** Maps a supervisor `UpdateStageKind` onto the 4-step `Settings -> Updates` progress stepper. */
export function stageToUpdatePhase(stage: UpdateStageKind | string | null | undefined): UpdatePhase | null {
  switch (stage) {
    case 'acquiring_lock':
    case 'staging':
    case 'building':
    case 'canary':
    case 'backing_up':
    case 'syncing':
      return 'staging';
    case 'draining':
    case 'stopping':
      return 'draining';
    case 'swapping':
    case 'restarting':
    case 'rolling_back':
      return 'restarting';
    case 'soaking':
    case 'rehydrating':
      return 'rehydrating';
    default:
      return null;
  }
}

/** Returns the human-readable reload-tier label for a package entry. */
export function formatReloadTierLabel(tier: UpdateInvasivenessTier): string {
  if (tier === 'seamless_ui_reload') return 'Live View';
  if (tier === 'invasive_server_restart') return 'Core Rebuild';
  return 'Slot Restart';
}

/** Returns the primary server-update action label for the active delivery mode. */
export function serverUpdateActionLabel(mode: UpdateSourceMode | null | undefined): string {
  return mode === 'release_artifact' ? 'Update & Restart Server' : 'Rebuild & Restart Server';
}

/** Returns concise origin copy for a server `SourceUpdateKind`. */
export function formatSourceKindLabel(kind: SourceUpdateKind | null | undefined, rev?: string | null): string | null {
  const r = shortUpdateRev(rev);
  switch (kind) {
    case 'local_dirty': return 'Local changes ready to rebuild';
    case 'local_ahead': return r ? `Rebuild local commit ${r}` : 'Rebuild local commit';
    case 'remote_behind': return r ? `Sync & rebuild ${r}` : 'Sync & rebuild upstream';
    case 'release_manifest': return r ? `Signed release ${r}` : 'Signed release';
    default: return null;
  }
}

/** Formats the live active-turn drain impact line for the server-update confirmation gate. */
export function formatActiveTurnsImpact(activeTurns: number): string {
  const n = Math.max(0, Math.trunc(Number.isFinite(activeTurns) ? activeTurns : 0));
  if (n === 0) return 'No active agent turns right now; new turns pause briefly while the server restarts.';
  return `${n} active agent turn${n === 1 ? '' : 's'} will be safely paused, checkpointed, and resumed after restart.`;
}

/** Formats the concise restart expectation footer for the server-update delta view. */
export function formatServerRestartNote(mode: UpdateSourceMode | null | undefined, activeTurns = 0): string {
  const base = mode === 'release_artifact'
    ? 'Installs update and restarts server (~15s); live Store data preserved.'
    : 'Rebuilds binary and restarts server (~15s); live Store data preserved.';
  const n = Math.max(0, Math.trunc(Number.isFinite(activeTurns) ? activeTurns : 0));
  return n === 0 ? `${base} No active agent turns.` : `${base} ${formatActiveTurnsImpact(n)}`;
}

function parseRevToken(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  if (!t || !REV_TOKEN_RE.test(t) || t.endsWith('/') || t.includes('..') || t.includes(':/')) return null;
  const firstSlash = t.indexOf('/');
  if (firstSlash !== -1 && t.indexOf('/', firstSlash + 1) !== -1) return null;
  return redactUpdateText(t, 64) === t ? t : null;
}

function parseAreaLabel(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const t = v.trim();
  if (!t || !AREA_LABEL_RE.test(t)) return null;
  return redactUpdateText(t, 24) === t ? t : null;
}

interface ParsedPendingDelta {
  readonly pendingChanges: readonly PendingUpdateChange[];
  readonly totalPendingCount: number | null;
  readonly areaCounts: readonly PendingChangeAreaCount[];
}

const EMPTY_DELTA: ParsedPendingDelta = { pendingChanges: [], totalPendingCount: null, areaCounts: [] };

function normalizePendingDelta(
  rawChanges: unknown,
  rawTotal: unknown,
  rawAreas: unknown,
  active = true,
): ParsedPendingDelta {
  if (!active) return EMPTY_DELTA;
  const cleaned: PendingUpdateChange[] = [];
  if (Array.isArray(rawChanges)) {
    const seen = new Set<string>();
    for (const item of rawChanges) {
      if (!isRec(item)) continue;
      const id = parseRevToken(item['id']);
      if (!id || seen.has(id)) continue;
      const summary = cleanStr(item['summary'], 240);
      if (!summary) continue;
      seen.add(id);
      cleaned.push({ id, summary, area: parseAreaLabel(item['area']) ?? 'Other' });
    }
  }
  const counts = new Map<string, number>();
  if (Array.isArray(rawAreas)) {
    for (const item of rawAreas) {
      if (!isRec(item)) continue;
      const area = parseAreaLabel(item['area']);
      const count = nonNegInt(item['count']);
      if (!area || !count || count < 1) continue;
      counts.set(area, (counts.get(area) ?? 0) + count);
    }
  }
  if (counts.size === 0 && cleaned.length > 0) {
    for (const ch of cleaned) counts.set(ch.area, (counts.get(ch.area) ?? 0) + 1);
  }
  const total = Math.max(nonNegInt(rawTotal) ?? 0, cleaned.length);
  if (total === 0) return EMPTY_DELTA;
  const areaCounts = [...counts.entries()]
    .map(([area, count]) => ({ area, count }))
    .sort((a, b) => (b.count - a.count) || (a.area < b.area ? -1 : a.area > b.area ? 1 : 0))
    .slice(0, MAX_PENDING_AREA_COUNTS);
  return {
    pendingChanges: cleaned.slice(0, MAX_PENDING_CHANGES),
    totalPendingCount: total,
    areaCounts,
  };
}

/** Returns a normalized public `https://` release URL without credentials, else null. */
export function safeReleaseUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const s = raw.trim();
  if (!s.startsWith('https://') || s.length > MAX_URL_LEN || /[\s\\]/.test(s)) return null;
  try {
    const u = new URL(s);
    const h = u.hostname.toLowerCase().replace(/\.+$/, '');
    if (
      u.protocol !== 'https:' || u.username || u.password || !h ||
      h === 'localhost' || !h.includes('.') ||
      /\.(?:localhost|local|localdomain|internal)$/.test(h) ||
      PRIVATE_IP_RE.test(h) || PRIVATE_V6_RE.test(h)
    ) return null;
    return u.toString();
  } catch {
    return null;
  }
}

/** Parses an untrusted U2 `UpdateCatalogSnapshot` payload fail-closed. */
export function parseUpdateCatalogSnapshot(raw: unknown): UpdateCatalogSnapshot | null {
  if (!isRec(raw)) return null;
  if (raw['schema_version'] !== UPDATE_CATALOG_SCHEMA_VERSION) return null;
  const checkedAtMs = nonNegInt(raw['checked_at_ms']);
  if (checkedAtMs === null) return null;
  const modeRaw = raw['mode'];
  if (typeof modeRaw !== 'string' || !MODES.has(modeRaw as UpdateSourceMode)) return null;
  const mode = modeRaw as UpdateSourceMode;
  const readOnly = raw['read_only'] === true;

  const biRaw = isRec(raw['build_info']) ? raw['build_info'] : null;
  const biVer = biRaw ? str(biRaw['version'], 64) : null;
  const biSchema = biRaw ? nonNegInt(biRaw['schema_version']) : null;
  if (!biRaw || !biVer || biSchema === null || biSchema < 1) return null;
  const buildInfo: UpdateBuildInfo = {
    version: biVer,
    gitSha: str(biRaw['git_sha'], 64),
    dirtySha256: str(biRaw['dirty_sha256'], 64),
    schemaVersion: biSchema,
    uiBundleDigest: str(biRaw['ui_bundle_digest'], 64),
  };

  const uiRaw = raw['ui'];
  const srvRaw = raw['server'];
  if (!isRec(uiRaw) || !isRec(srvRaw)) return null;

  let activeRun: ActiveUpdateRun | null = null;
  if (isRec(raw['active_run'])) {
    const runId = str(raw['active_run']['run_id'], 128);
    const stage = str(raw['active_run']['stage'], 64);
    const startedAtMs = nonNegInt(raw['active_run']['started_at_ms']);
    if (runId && stage && startedAtMs !== null) activeRun = { runId, stage, startedAtMs };
  }

  const loadedBuildId = str(uiRaw['loaded_build_id'], 64);
  const availableBuildId = str(uiRaw['available_build_id'], 64);
  let uiStatus = parseState(uiRaw['status']);
  if (uiStatus === 'update_available' && loadedBuildId && availableBuildId && loadedBuildId === availableBuildId) {
    uiStatus = 'up_to_date';
  }
  const ui: UiUpdateCatalogEntry = {
    status: uiStatus,
    loadedBuildId,
    availableBuildId,
    cssOnly: uiRaw['css_only'] === true,
    staged: uiRaw['staged'] === true,
    canApply: uiRaw['can_apply'] === true,
    invasiveness: parseTier(uiRaw['invasiveness'], 'seamless_ui_reload'),
  };

  const currentVersion = str(srvRaw['current_version'], 64);
  const currentRev = str(srvRaw['current_rev'], 64);
  const availableVersion = str(srvRaw['available_version'], 64);
  const availableRev = str(srvRaw['available_rev'], 64);
  const sourceKind = parseSourceKind(srvRaw['source_kind']);
  let srvStatus = parseState(srvRaw['status']);
  if (
    srvStatus === 'update_available' &&
    sourceKind !== 'local_dirty' &&
    currentVersion &&
    currentVersion === availableVersion &&
    (!availableRev || availableRev === currentRev)
  ) {
    srvStatus = 'up_to_date';
  }
  const srvDelta = normalizePendingDelta(
    srvRaw['pending_changes'],
    srvRaw['total_pending_count'],
    srvRaw['area_counts'],
    srvStatus === 'update_available' || srvStatus === 'updating',
  );
  const server: ServerUpdateCatalogEntry = {
    configured: srvRaw['configured'] === true,
    status: srvStatus,
    currentVersion,
    currentRev,
    availableVersion,
    availableRev,
    sourceKind,
    channel: str(srvRaw['channel'], 32) ?? 'default',
    summary: cleanStr(srvRaw['summary'], 240),
    ...(srvDelta.totalPendingCount !== null ? {
      pendingChanges: srvDelta.pendingChanges,
      totalPendingCount: srvDelta.totalPendingCount,
      areaCounts: srvDelta.areaCounts,
    } : {}),
    releaseUrl: typeof srvRaw['release_url'] === 'string' ? safeReleaseUrl(srvRaw['release_url']) : null,
    invasiveness: parseTier(srvRaw['invasiveness'], 'invasive_server_restart'),
    activeTurns: nonNegInt(srvRaw['active_turns']) ?? 0,
    canCheck: !readOnly && srvRaw['can_check'] === true,
    canApply: !readOnly && srvRaw['can_apply'] === true,
    disabledReason: cleanStr(srvRaw['disabled_reason'], 240),
  };

  const packages: PackageUpdateCatalogEntry[] = [];
  if (raw['packages'] !== undefined && !Array.isArray(raw['packages'])) return null;
  if (Array.isArray(raw['packages'])) {
    if (raw['packages'].length > MAX_PLUGINS) return null;
    const seen = new Set<string>();
    for (const item of raw['packages']) {
      if (!isRec(item)) continue;
      const name = str(item['name'], 64);
      if (!name || !PLUGIN_ID_RE.test(name) || seen.has(name)) continue;
      seen.add(name);
      const enabled = item['enabled'] !== false;
      const version = str(item['version'], 64);
      const pkgAvail = enabled ? str(item['available_version'], 64) : null;
      let status: VersionUpdateState = enabled ? parseState(item['status']) : 'unconfigured';
      if (status === 'update_available') {
        if (!pkgAvail) status = 'unknown';
        else if (version && version === pkgAvail) status = 'up_to_date';
      }
      packages.push({
        name,
        enabled,
        version,
        availableVersion: pkgAvail,
        status,
        reloadTier: parseTier(item['reload_tier'], 'package_slot_reload'),
        summary: enabled ? cleanStr(item['summary'], 240) : null,
      });
    }
  }

  let highestTier: UpdateInvasivenessTier | null = null;
  if (ui.status === 'update_available' && !ui.cssOnly) highestTier = maxTier(highestTier, ui.invasiveness);
  for (const p of packages) {
    if (p.enabled && p.status === 'update_available') highestTier = maxTier(highestTier, p.reloadTier);
  }
  if (server.status === 'update_available') highestTier = maxTier(highestTier, server.invasiveness);

  return { schemaVersion: 1, checkedAtMs, mode, readOnly, buildInfo, highestTier, activeRun, ui, server, packages };
}

/** Parses an untrusted U3 `UpdateStageEvent` payload fail-closed and scrubs its message. */
export function parseUpdateStageEvent(raw: unknown, fallbackNowMs = Date.now()): UpdateStageEvent | null {
  if (!isRec(raw)) return null;
  const stage = parseStageKind(raw['stage']);
  if (!stage) return null;
  const runId = str(raw['run_id'], 128) ?? 'update';
  const message = cleanStr(raw['message'], MAX_LOG_LINE_LEN) ?? stage.replace(/_/g, ' ');
  const timestampMs = nonNegInt(raw['timestamp_ms']) ?? Math.max(0, Math.trunc(fallbackNowMs));
  return { runId, stage, message, timestampMs, slotId: parseSlotId(raw['slot_id']) };
}

/** Parses an untrusted U4 `system:maintenance` node body fail-closed. */
export function parseMaintenanceState(raw: unknown): MaintenanceState | null {
  if (!isRec(raw)) return null;
  const modeRaw = typeof raw['mode'] === 'string' ? raw['mode'].trim().toLowerCase() : '';
  if (modeRaw !== 'live' && modeRaw !== 'draining') return null;
  return {
    mode: modeRaw,
    runId: str(raw['run_id'], 128),
    targetSlot: parseSlotId(raw['target_slot']),
    startedAtMs: nonNegInt(raw['started_at_ms']),
  };
}

/** Parses a U3 `attention:update_rolled_back` `InboxNode` or `update.rolled_back` event payload. */
export function parseRollbackAlert(raw: unknown, id?: string, tags?: readonly string[]): UpdateRollbackAlert | null {
  if (tags?.some((t) => RESOLVED_TAGS.has(t))) return null;
  if (!isRec(raw)) return null;
  const status = typeof raw['status'] === 'string' ? raw['status'].trim().toLowerCase() : '';
  if (status === 'resolved' || status === 'dismissed' || status === 'closed' || status === 'archived') return null;
  const payload = isRec(raw['payload']) ? raw['payload'] : raw;
  const tagged = Boolean(tags?.includes(UPDATE_ROLLED_BACK_ATTENTION) || tags?.includes(UPDATE_ROLLED_BACK_TAG));
  const blocked = raw['blocked_kind'] === UPDATE_ROLLED_BACK_TAG || payload['blocked_kind'] === UPDATE_ROLLED_BACK_TAG;
  const attn = payload['attention'] === UPDATE_ROLLED_BACK_ATTENTION || raw['attention'] === UPDATE_ROLLED_BACK_ATTENTION;
  if (!tagged && !blocked && !attn) return null;
  const failedSlot = parseSlotId(payload['failed_slot']) ?? str(payload['failed_slot'], 64);
  const restoredSlot = parseSlotId(payload['restored_slot']) ?? str(payload['restored_slot'], 64);
  const runId = str(payload['run_id'], 128);
  const title = cleanStr(payload['title'], 160)
    ?? (restoredSlot ? `Self-update rolled back to ${restoredSlot}` : 'Self-update rolled back to last known good');
  const reason = cleanStr(payload['reason'], 280) ?? 'Candidate failed health checks and was rolled back.';
  return {
    id: str(id ?? raw['id'] ?? runId, 128) ?? 'update_rolled_back',
    attention: UPDATE_ROLLED_BACK_ATTENTION,
    title,
    runId,
    failedSlot,
    restoredSlot,
    reason,
    quarantined: payload['quarantined'] === true,
    createdAtMs: nonNegInt(payload['created_at'] ?? payload['created_at_ms']),
  };
}

const cleanRevTok = (v: string | null | undefined): string => (v ?? '').trim().replace(/[|,\s]+/g, '_');

function fnv1aHex(input: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, '0');
}

/** Computes a deterministic package-update fingerprint segment for sticky dismissal keys. */
export function computePackageRevisionSegment(
  packages: readonly Pick<PackageUpdateCatalogEntry, 'name' | 'enabled' | 'status' | 'availableVersion'>[],
): string {
  const parts = packages
    .filter((p) => p.enabled && p.status === 'update_available')
    .map((p) => `${cleanRevTok(p.name)}@${cleanRevTok(p.availableVersion) || 'next'}`)
    .sort();
  if (!parts.length) return '';
  const joined = parts.join(',');
  return joined.length <= 512 ? joined : `h:${fnv1aHex(joined)}`;
}

/** Computes the canonical `"{ui_id}|{server_rev}|{pkg_hash}"` sticky dismissal key (`""` if no updates). */
export function computeUpdateRevisionKey(inp: {
  readonly uiBuildId?: string | null;
  readonly serverRev?: string | null;
  readonly packages?: readonly Pick<PackageUpdateCatalogEntry, 'name' | 'enabled' | 'status' | 'availableVersion'>[];
}): string {
  const ui = cleanRevTok(inp.uiBuildId);
  const srv = cleanRevTok(inp.serverRev);
  const pkg = inp.packages ? computePackageRevisionSegment(inp.packages) : '';
  return ui || srv || pkg ? `${ui}|${srv}|${pkg}` : '';
}

/** True when `dismissed` covers every pending component of `current` (only a newer rev re-prompts). */
export function isUpdateRevisionDismissed(current: string, dismissed: string | null | undefined): boolean {
  if (!current || !dismissed) return false;
  if (current === dismissed) return true;
  const c = current.split('|');
  const d = dismissed.split('|');
  if (c.length !== 3 || d.length !== 3) return false;
  if (c[0] && c[0] !== d[0]) return false;
  if (c[1] && c[1] !== d[1]) return false;
  if (c[2]) {
    if (!d[2]) return false;
    if (c[2] !== d[2]) {
      if (c[2].startsWith('h:') || d[2].startsWith('h:')) return false;
      const dSet = new Set(d[2].split(','));
      for (const tok of c[2].split(',')) if (!dSet.has(tok)) return false;
    }
  }
  return true;
}

function serverTargetRev(s: ServerUpdateCatalogEntry | null): string | null {
  if (!s || s.status !== 'update_available') return null;
  return s.availableRev ?? s.availableVersion ?? (s.sourceKind === 'local_dirty' ? 'local_dirty' : 'server');
}

function formatServerRevPair(s: Pick<ServerUpdateCatalogEntry, 'currentVersion' | 'currentRev' | 'availableVersion' | 'availableRev' | 'sourceKind'>): { readonly cur: string; readonly next: string } {
  const cur = shortUpdateRev(s.currentRev) || s.currentVersion || 'current';
  const next = shortUpdateRev(s.availableRev) || s.availableVersion || (s.sourceKind === 'local_dirty' ? 'local' : 'latest');
  return { cur, next };
}

function formatServerRangeLabel(s: Pick<ServerUpdateCatalogEntry, 'currentVersion' | 'currentRev' | 'availableVersion' | 'availableRev' | 'sourceKind'>): string {
  const { cur, next } = formatServerRevPair(s);
  const revPair = `${cur} \u2192 ${next}`;
  const availIsRev = Boolean(
    s.availableVersion && (
      (s.availableRev && s.availableVersion === s.availableRev)
      || LONG_HEX_RE.test(s.availableVersion.trim())
    ),
  );
  if (
    s.currentVersion &&
    s.availableVersion &&
    !availIsRev &&
    s.currentVersion !== s.availableVersion &&
    (s.currentVersion !== cur || s.availableVersion !== next)
  ) {
    return `${revPair} \u00b7 ${s.currentVersion} \u2192 ${s.availableVersion}`;
  }
  return revPair;
}

/** Projects a bounded, scannable `UpdateChangeScope` (or `null` when no pending-change delta is available). */
export function buildUpdateChangeScope(inp: {
  readonly mode: UpdateSourceMode;
  readonly status?: VersionUpdateState;
  readonly currentVersion?: string | null;
  readonly currentRev?: string | null;
  readonly availableVersion?: string | null;
  readonly availableRev?: string | null;
  readonly sourceKind?: SourceUpdateKind | null;
  readonly summary?: string | null;
  readonly pendingChanges?: readonly PendingUpdateChange[];
  readonly totalPendingCount?: number | null;
  readonly areaCounts?: readonly PendingChangeAreaCount[];
  readonly activeTurns?: number;
}): UpdateChangeScope | null {
  const active = inp.status === undefined || inp.status === 'update_available' || inp.status === 'updating';
  const delta = normalizePendingDelta(inp.pendingChanges, inp.totalPendingCount, inp.areaCounts, active);
  if (delta.totalPendingCount === null) return null;
  const total = delta.totalPendingCount;
  const pairInp = {
    currentVersion: inp.currentVersion ?? null,
    currentRev: inp.currentRev ?? null,
    availableVersion: inp.availableVersion ?? null,
    availableRev: inp.availableRev ?? null,
    sourceKind: inp.sourceKind ?? null,
  };
  const { cur, next } = formatServerRevPair(pairInp);
  const noun = total === 1 ? 'change' : 'changes';
  const headline = inp.status === 'updating'
    ? `${total} ${noun} deploying`
    : `${total} ${noun} ready to deploy`;
  const fallbackSummary = delta.pendingChanges.length === 0 ? cleanStr(inp.summary, 240) : null;
  return {
    headline,
    rangeLabel: formatServerRangeLabel(pairInp),
    totalCount: total,
    changes: delta.pendingChanges,
    areaCounts: delta.areaCounts,
    earlierCount: Math.max(0, total - delta.pendingChanges.length),
    fallbackSummary,
    restartNote: formatServerRestartNote(inp.mode, inp.activeTurns ?? 0),
    scopeKey: `${cur}|${next}|${total}|${delta.pendingChanges.map((c) => c.id).join(',')}`,
  };
}

/** Builds the single coalesced opt-in update prompt spec (or `null` when nothing should prompt). */
export function buildUnifiedUpdatePrompt(inp: {
  readonly catalog: UpdateCatalogSnapshot | null;
  readonly uiBuildId?: string | null;
  readonly loadedUiBuildId?: string | null;
  readonly isOwner: boolean;
  readonly readOnly: boolean;
  readonly running?: boolean;
}): UnifiedUpdatePromptSpec | null {
  const cat = inp.catalog;
  const loadedUi = str(inp.loadedUiBuildId, 64) ?? cat?.ui.loadedBuildId ?? null;
  const catUi = cat && cat.ui.status === 'update_available' && !cat.ui.cssOnly ? cat.ui.availableBuildId : null;
  const rawUi = str(inp.uiBuildId, 64) ?? catUi;
  const uiId = rawUi && (!loadedUi || rawUi !== loadedUi) ? rawUi : null;
  const srv = cat?.server ?? null;
  const srvPending = srv?.status === 'update_available';
  const srvRev = serverTargetRev(srv);
  const updPkgs = (cat?.packages ?? []).filter((p) => p.enabled && p.status === 'update_available');
  const totalUpdates = (uiId ? 1 : 0) + (srvPending ? 1 : 0) + updPkgs.length;
  const canMutate = inp.isOwner && !inp.readOnly && cat?.readOnly !== true;
  const srvRunning = Boolean(inp.running || cat?.activeRun || srv?.status === 'updating');

  if (!canMutate && srvRunning) {
    const runKey = cat?.activeRun?.runId ?? srv?.availableRev ?? srv?.availableVersion ?? 'active';
    return {
      revisionKey: `|running:${cleanRevTok(runKey)}|`,
      tier: 'invasive_server_restart',
      tone: 'info',
      title: 'Server update staged by owner',
      description: 'An update is in progress. Your drafts stay saved locally.',
      actionKind: 'open_settings',
      actionLabel: 'View in Settings',
      dismissLabel: 'Later',
      skipLabel: 'Skip this revision',
      packageName: null,
      uiBuildId: null,
      serverRev: null,
      totalUpdates,
      readOnlyNotice: true,
    };
  }

  if (canMutate && srvPending && srv) {
    const { cur, next } = formatServerRevPair(srv);
    const revKey = computeUpdateRevisionKey({ uiBuildId: uiId, serverRev: srvRev, packages: updPkgs });
    const mode: UpdateSourceMode = cat?.mode ?? 'source_checkout';
    const isSource = mode !== 'release_artifact';
    const note = isSource
      ? 'invasive: rebuilds, drains & pauses active turns, restarts server'
      : 'invasive: drains & pauses active turns, restarts server';
    const scope = buildUpdateChangeScope({ mode, ...srv });
    const areaHint = scope && scope.areaCounts.length > 0
      ? ` \u00b7 ${scope.areaCounts.slice(0, 3).map((a) => `${a.area} (${a.count})`).join(', ')}${scope.areaCounts.length > 3 ? ` +${scope.areaCounts.length - 3} more` : ''}`
      : '';
    return {
      revisionKey: revKey,
      tier: 'invasive_server_restart',
      tone: 'warn',
      title: scope ? scope.headline : 'Server update available',
      description: `${cur} -> ${next}${areaHint} (${note})`,
      actionKind: srv.canApply ? 'review_server' : 'open_settings',
      actionLabel: srv.canApply ? 'Review & Update' : 'View in Settings',
      dismissLabel: 'Later',
      skipLabel: 'Skip this revision',
      packageName: null,
      uiBuildId: uiId,
      serverRev: srvRev,
      totalUpdates,
      readOnlyNotice: false,
    };
  }

  if (updPkgs.length > 0) {
    const first = updPkgs[0]!;
    const revKey = computeUpdateRevisionKey({ uiBuildId: uiId, serverRev: null, packages: updPkgs });
    const single = updPkgs.length === 1;
    const cur = first.version ?? 'current';
    const next = first.availableVersion ?? 'latest';
    const names = updPkgs.slice(0, 3).map((p) => p.name).join(', ');
    return {
      revisionKey: revKey,
      tier: 'package_slot_reload',
      tone: 'info',
      title: single ? `Package update available (${first.name})` : `Package updates available (${updPkgs.length})`,
      description: single
        ? `${cur} -> ${next} (hot-reloads ${first.name} plugin slot)`
        : `${names} (hot-reloads package slots, server stays up)`,
      actionKind: canMutate && single ? 'update_package' : 'open_settings',
      actionLabel: canMutate && single ? 'Update Package' : 'View in Settings',
      dismissLabel: 'Later',
      skipLabel: 'Skip this revision',
      packageName: single ? first.name : null,
      uiBuildId: uiId,
      serverRev: null,
      totalUpdates,
      readOnlyNotice: !canMutate,
    };
  }

  if (uiId) {
    const cur = shortUpdateRev(loadedUi);
    const next = shortUpdateRev(uiId);
    return {
      revisionKey: computeUpdateRevisionKey({ uiBuildId: uiId }),
      tier: 'seamless_ui_reload',
      tone: 'info',
      title: 'UI update available',
      description: cur ? `${cur} -> ${next} (instant refresh, chats stay live)` : 'Instant refresh, chats stay live',
      actionKind: 'refresh_ui',
      actionLabel: 'Refresh UI',
      dismissLabel: 'Later',
      skipLabel: 'Skip this revision',
      packageName: null,
      uiBuildId: uiId,
      serverRev: null,
      totalUpdates,
      readOnlyNotice: false,
    };
  }

  return null;
}

function readSlotsFromPayload(raw: Record<string, unknown>): { readonly currentSlot: string | null; readonly lkgSlot: string | null; readonly hasAny: boolean } {
  const box = isRec(raw['slots']) ? raw['slots'] : raw;
  const hasCur = 'current_slot' in box;
  const hasLkg = 'lkg_slot' in box || 'rollback_target' in box;
  return {
    currentSlot: parseSlotId(box['current_slot']),
    lkgSlot: parseSlotId(box['lkg_slot'] ?? box['rollback_target']),
    hasAny: hasCur || hasLkg,
  };
}

/** Synthesizes a minimal `UpdateCatalogSnapshot` from a legacy `/api/version` snapshot when no `catalog` is embedded. */
function synthesizeCatalogFromVersion(snap: VersionSnapshot, nowMs: number): UpdateCatalogSnapshot | null {
  const su = snap.serverUpdate;
  const hasPkgUpd = snap.plugins.some((p) => p.enabled && p.updateAvailable);
  if (!su && !hasPkgUpd) return null;
  const mode: UpdateSourceMode = su?.channel === 'release' || su?.channel === 'github' ? 'release_artifact' : 'source_checkout';
  const server: ServerUpdateCatalogEntry = su
    ? {
        configured: su.configured,
        status: su.status,
        currentVersion: su.currentVersion ?? snap.serverVersion,
        currentRev: su.currentRev ?? null,
        availableVersion: su.availableVersion,
        availableRev: su.availableRev ?? null,
        sourceKind: su.sourceKind ?? null,
        channel: su.channel,
        summary: su.summary,
        ...(su.pendingChanges ? { pendingChanges: su.pendingChanges } : {}),
        ...(su.totalPendingCount !== undefined ? { totalPendingCount: su.totalPendingCount } : {}),
        ...(su.areaCounts ? { areaCounts: su.areaCounts } : {}),
        releaseUrl: su.releaseUrl ?? null,
        invasiveness: 'invasive_server_restart',
        activeTurns: su.activeTurns ?? 0,
        canCheck: !snap.readOnly && su.canCheck,
        canApply: !snap.readOnly && su.canApply,
        disabledReason: su.disabledReason ?? null,
      }
    : {
        configured: false,
        status: 'unconfigured',
        currentVersion: snap.serverVersion,
        currentRev: null,
        availableVersion: null,
        availableRev: null,
        sourceKind: null,
        channel: 'default',
        summary: null,
        releaseUrl: null,
        invasiveness: 'invasive_server_restart',
        activeTurns: 0,
        canCheck: false,
        canApply: false,
        disabledReason: null,
      };
  const packages: PackageUpdateCatalogEntry[] = snap.plugins.map((p) => ({
    name: p.name,
    enabled: p.enabled,
    version: p.version,
    availableVersion: p.availableVersion,
    status: p.status,
    reloadTier: p.reloadTier ?? 'package_slot_reload',
    summary: p.summary,
  }));
  let highestTier: UpdateInvasivenessTier | null = null;
  for (const p of packages) if (p.enabled && p.status === 'update_available') highestTier = maxTier(highestTier, p.reloadTier);
  if (server.status === 'update_available') highestTier = maxTier(highestTier, 'invasive_server_restart');
  return {
    schemaVersion: 1,
    checkedAtMs: snap.checkedAtMs ?? Math.max(0, Math.trunc(nowMs)),
    mode,
    readOnly: snap.readOnly,
    buildInfo: { version: snap.serverVersion ?? '0.0.0', gitSha: null, dirtySha256: null, schemaVersion: 1, uiBundleDigest: snap.uiVersion },
    highestTier,
    activeRun: su?.status === 'updating' ? { runId: 'server', stage: su.stage ?? 'staging', startedAtMs: Math.max(0, Math.trunc(nowMs)) } : null,
    ui: { status: 'up_to_date', loadedBuildId: null, availableBuildId: snap.uiVersion, cssOnly: false, staged: false, canApply: false, invasiveness: 'seamless_ui_reload' },
    server,
    packages,
  };
}

/** Creates the unified client controller coordinating UI, package, and server updates (`INV-UPD-08`). */
export function createUnifiedUpdateController(opts: UnifiedUpdateControllerOptions = {}): UnifiedUpdateController {
  const nowFn = opts.now ?? (() => Date.now());
  const storageKey = opts.storageKey?.trim() || DISMISSED_UPDATE_REVISION_KEY;
  const skipKey = opts.skipStorageKey?.trim() || SKIPPED_UPDATE_REVISION_KEY;
  const dismissedInMem = new Set<string>();
  const dismissedAlerts = new Set<string>();
  let catalog: UpdateCatalogSnapshot | null = null;
  let uiBuildId: string | null = null;
  let loadedUiBuildId: string | null = str(opts.loadedUiBuildId, 64);
  let activeRun: ActiveUpdateRun | null = null;
  let stage: UpdateStageKind | null = null;
  let lastActivePhase: UpdatePhase | null = null;
  let maintenance: MaintenanceState | null = null;
  let restartSignal = false;
  let logs: UpdateLogEntry[] = [];
  let lastError: string | null = null;
  let lastErrorWarn = false;
  let failedServerRev: string | null = null;
  let rollbackAlert: UpdateRollbackAlert | null = null;
  let currentSlot: string | null = null;
  let lkgSlot: string | null = null;
  let lastPromptSig = '';
  let lastDismissed: string | null = readStore(opts.storage, storageKey) ?? readStore(opts.persistentStorage, skipKey);

  const getLoaded = (): string | null => str(opts.getLoadedUiBuildId?.(), 64) ?? loadedUiBuildId;

  const isDismissed = (rev: string): boolean => {
    if (!rev) return false;
    for (const d of dismissedInMem) if (isUpdateRevisionDismissed(rev, d)) return true;
    return (
      isUpdateRevisionDismissed(rev, readStore(opts.storage, storageKey)) ||
      isUpdateRevisionDismissed(rev, readStore(opts.persistentStorage, skipKey))
    );
  };

  const pushLog = (rawLine: string, st: UpdateStageKind | null, runId: string | null, ts: number): void => {
    const message = redactUpdateText(rawLine, MAX_LOG_LINE_LEN);
    if (!message) return;
    const entry: UpdateLogEntry = { stage: st, message, timestampMs: ts, runId };
    logs = logs.length >= MAX_UPDATE_LOGS ? [...logs.slice(logs.length - MAX_UPDATE_LOGS + 1), entry] : [...logs, entry];
  };

  const compute = (): UnifiedUpdateState => {
    const loaded = getLoaded();
    const catUi = catalog && catalog.ui.status === 'update_available' && !catalog.ui.cssOnly ? catalog.ui.availableBuildId : null;
    const effUiRaw = uiBuildId ?? catUi;
    const effUi = effUiRaw && (!loaded || effUiRaw !== loaded) ? effUiRaw : null;
    const srv = catalog?.server ?? null;
    const srvPending = srv?.status === 'update_available';
    const srvRev = serverTargetRev(srv);
    const updPkgs = (catalog?.packages ?? []).filter((p) => p.enabled && p.status === 'update_available');
    const hasNonUiUpdate = srvPending || updPkgs.length > 0;
    const totalUpdates = (effUi ? 1 : 0) + (srvPending ? 1 : 0) + updPkgs.length;
    let highestTier: UpdateInvasivenessTier | null = null;
    if (effUi) highestTier = 'seamless_ui_reload';
    for (const p of updPkgs) highestTier = maxTier(highestTier, p.reloadTier);
    if (srvPending && srv) highestTier = maxTier(highestTier, srv.invasiveness);

    const effRun = activeRun ?? catalog?.activeRun ?? null;
    const draining = maintenance?.mode === 'draining';
    const stageRunning = stage !== null && stage !== 'complete' && stage !== 'failed';
    const running = stageRunning || effRun !== null || draining || restartSignal || srv?.status === 'updating';
    const phase = stageToUpdatePhase(stage)
      ?? (restartSignal ? 'restarting' : null)
      ?? (draining ? 'draining' : null)
      ?? stageToUpdatePhase(effRun?.stage)
      ?? (stage === 'failed' || lastErrorWarn ? lastActivePhase : null);
    if (phase && stage !== 'failed') lastActivePhase = phase;
    const reconnecting = draining || restartSignal || (stage !== null && RECONNECTING_STAGES.has(stage));
    const revisionKey = computeUpdateRevisionKey({ uiBuildId: effUi, serverRev: srvRev, packages: updPkgs });
    const offline = opts.isOffline?.() === true;
    const isOwner = opts.isOwner ? opts.isOwner() : true;
    const readOnly = (opts.isReadOnly?.() === true) || catalog?.readOnly === true;
    const candidate = offline
      ? null
      : buildUnifiedUpdatePrompt({ catalog, uiBuildId: effUi, loadedUiBuildId: loaded, isOwner, readOnly, running });
    const suppressServerPrompt = candidate?.actionKind === 'review_server'
      && (running || (lastError !== null && failedServerRev !== null && failedServerRev === srvRev));
    const prompt = candidate && !suppressServerPrompt && !isDismissed(candidate.revisionKey) ? candidate : null;
    return {
      catalog,
      uiBuildId: effUi,
      loadedUiBuildId: loaded,
      revisionKey,
      totalUpdates,
      hasNonUiUpdate,
      highestTier,
      activeRun: effRun,
      stage,
      phase,
      running,
      maintenance,
      reconnecting,
      logs,
      lastError,
      lastErrorTone: lastError ? (lastErrorWarn ? 'warn' : 'danger') : null,
      rollbackAlert,
      currentSlot,
      lkgSlot,
      prompt,
      dismissedRevision: lastDismissed,
    };
  };

  const stateSig = signal<UnifiedUpdateState>(compute());

  const commit = (): void => {
    const next = compute();
    stateSig.value = next;
    const p = next.prompt;
    const sig = p ? `${p.revisionKey}\0${p.tier}\0${p.title}\0${p.description}\0${p.actionKind}\0${p.actionLabel ?? ''}` : '';
    if (sig === lastPromptSig) return;
    lastPromptSig = sig;
    if (p) opts.onPrompt?.(p);
    else opts.onClearPrompt?.();
  };

  const applyCatalog = (raw: unknown): UpdateCatalogSnapshot | null => {
    const parsed = parseUpdateCatalogSnapshot(raw);
    if (!parsed) return null;
    const prevCatRunId = catalog?.activeRun?.runId ?? null;
    catalog = parsed;
    if (parsed.activeRun) {
      activeRun = parsed.activeRun;
      const st = parseStageKind(parsed.activeRun.stage);
      if (st) stage = st;
    } else if (stage === 'complete' || stage === 'failed') {
      activeRun = null;
    } else if (prevCatRunId && activeRun?.runId === prevCatRunId && parsed.server.status !== 'updating') {
      activeRun = null;
      if (stage && !restartSignal && maintenance?.mode !== 'draining') {
        stage = parsed.server.status === 'up_to_date' ? 'complete' : null;
      }
    }
    if (lastErrorWarn && !parsed.activeRun && parsed.server.status === 'up_to_date') {
      lastError = null;
      lastErrorWarn = false;
      failedServerRev = null;
    }
    if (parsed.ui.status === 'update_available' && parsed.ui.availableBuildId) {
      if (parsed.ui.cssOnly) {
        opts.onCssOnlyUpdate?.(parsed.ui.availableBuildId);
      }
      opts.onServerBuild?.(parsed.ui.availableBuildId, parsed.ui.cssOnly);
    }
    commit();
    return parsed;
  };

  const handleStageEvent = (raw: unknown): UpdateStageEvent | null => {
    const ev = parseUpdateStageEvent(raw, nowFn());
    if (!ev) return null;
    stage = ev.stage;
    lastErrorWarn = false;
    pushLog(`[${ev.stage}] ${ev.message}`, ev.stage, ev.runId, ev.timestampMs);
    if (ev.stage === 'complete') {
      activeRun = null;
      restartSignal = false;
      lastError = null;
      failedServerRev = null;
    } else if (ev.stage === 'failed') {
      activeRun = null;
      restartSignal = false;
      lastError = ev.message;
      failedServerRev = serverTargetRev(catalog?.server ?? null);
    } else {
      lastError = null;
      failedServerRev = null;
      activeRun = {
        runId: ev.runId,
        stage: ev.stage,
        startedAtMs: activeRun?.runId === ev.runId ? activeRun.startedAtMs : ev.timestampMs,
      };
      if (ev.stage === 'restarting' || ev.stage === 'swapping') restartSignal = true;
      if (ev.stage === 'soaking') restartSignal = false;
    }
    commit();
    return ev;
  };

  const handleMaintenance = (raw: unknown): MaintenanceState | null => {
    const m = parseMaintenanceState(raw);
    if (!m) return null;
    const prevMode = maintenance?.mode;
    maintenance = m;
    if (m.mode === 'draining') {
      if (!stage || stage === 'complete' || stage === 'failed' || stageToUpdatePhase(stage) === 'staging') {
        stage = 'draining';
      }
      if (prevMode !== 'draining') {
        const note = m.targetSlot ? `Draining active turns for slot ${m.targetSlot}` : 'Draining active turns for server update';
        pushLog(`[draining] ${note}`, 'draining', m.runId, m.startedAtMs ?? nowFn());
      }
    } else {
      restartSignal = false;
      if (stage && RECONNECTING_STAGES.has(stage)) {
        stage = 'complete';
        activeRun = null;
      }
      if (prevMode === 'draining') {
        pushLog('[complete] Server maintenance cleared; live', 'complete', m.runId, nowFn());
      }
    }
    commit();
    return m;
  };

  const handleRollbackAlert = (raw: unknown, id?: string, tags?: readonly string[]): UpdateRollbackAlert | null => {
    const alert = parseRollbackAlert(raw, id, tags);
    if (!alert) {
      if (id && rollbackAlert?.id === id) {
        rollbackAlert = null;
        commit();
      }
      return null;
    }
    if (dismissedAlerts.has(alert.id)) return null;
    rollbackAlert = alert;
    restartSignal = false;
    activeRun = null;
    if (maintenance?.mode === 'draining') maintenance = { ...maintenance, mode: 'live' };
    if (stage && stage !== 'failed') stage = 'failed';
    pushLog(`[rolling_back] ${alert.title}: ${alert.reason}`, 'rolling_back', alert.runId, alert.createdAtMs ?? nowFn());
    commit();
    return alert;
  };

  const applyVersionPayload = (raw: unknown): void => {
    if (!isRec(raw)) return;
    const slots = readSlotsFromPayload(raw);
    if (slots.hasAny) {
      if (slots.currentSlot !== null || 'current_slot' in raw || (isRec(raw['slots']) && 'current_slot' in raw['slots'])) {
        currentSlot = slots.currentSlot;
      }
      if (slots.lkgSlot !== null || 'lkg_slot' in raw || 'rollback_target' in raw || (isRec(raw['slots']) && 'lkg_slot' in raw['slots'])) {
        lkgSlot = slots.lkgSlot;
      }
    }
    if (isRec(raw['maintenance'])) handleMaintenance(raw['maintenance']);
    if (isRec(raw['rollback_alert'])) handleRollbackAlert(raw['rollback_alert']);
    if (isRec(raw['catalog']) && applyCatalog(raw['catalog'])) return;
    const snap = parseVersionPayload(raw);
    if (snap) {
      const synth = synthesizeCatalogFromVersion(snap, nowFn());
      if (synth) {
        catalog = synth;
      } else if (catalog) {
        catalog = null;
      }
    }
    commit();
  };

  const handleEvent = (kind: string, payload: unknown, target?: string): void => {
    if (kind === 'update_stage' || kind === 'update.stage') {
      handleStageEvent(payload);
      return;
    }
    if (kind === 'update_available' || kind === 'update.available') {
      if (isRec(payload) && isRec(payload['catalog'])) applyCatalog(payload['catalog']);
      else if (!applyCatalog(payload) && isRec(payload)) applyVersionPayload(payload);
      return;
    }
    if (kind === 'upgrade_log') {
      if (isRec(payload) && typeof payload['line'] === 'string') {
        const st = parseStageKind(payload['stage']) ?? stage ?? 'building';
        if (!stage || stage === 'complete' || stage === 'failed') stage = st;
        pushLog(payload['line'], st, str(payload['run_id'], 128) ?? activeRun?.runId ?? null, nowFn());
        commit();
      } else {
        handleStageEvent(payload);
      }
      return;
    }
    if (kind === 'upgrade_done') {
      const restarting = isRec(payload) && payload['restarting'] === true;
      if (isRec(payload) && Array.isArray(payload['logs'])) {
        for (const l of payload['logs']) if (typeof l === 'string') pushLog(l, restarting ? 'restarting' : 'complete', activeRun?.runId ?? null, nowFn());
      }
      lastError = null;
      lastErrorWarn = false;
      failedServerRev = null;
      if (restarting) {
        stage = 'restarting';
        restartSignal = true;
      } else {
        stage = 'complete';
        activeRun = null;
        restartSignal = false;
      }
      commit();
      return;
    }
    if (kind === 'upgrade_deferred') {
      const msg = isRec(payload) ? cleanStr(payload['message'], 280) : null;
      if (isRec(payload) && Array.isArray(payload['logs'])) {
        for (const l of payload['logs']) if (typeof l === 'string') pushLog(l, 'staging', activeRun?.runId ?? null, nowFn());
      }
      if (msg) pushLog(`[staging] ${msg}`, 'staging', activeRun?.runId ?? null, nowFn());
      stage = null;
      activeRun = null;
      restartSignal = false;
      lastError = null;
      lastErrorWarn = false;
      commit();
      return;
    }
    if (kind === 'upgrade_failed') {
      const still = isRec(payload) && payload['still_running'] === true;
      const logStage: UpdateStageKind | null = still ? null : 'failed';
      const msg = isRec(payload) ? cleanStr(payload['error'] ?? payload['message'], 280) : null;
      if (isRec(payload) && Array.isArray(payload['logs'])) {
        for (const l of payload['logs']) if (typeof l === 'string') pushLog(l, logStage, activeRun?.runId ?? null, nowFn());
      }
      stage = still ? null : 'failed';
      activeRun = null;
      restartSignal = false;
      lastError = msg ?? (still
        ? 'Server update is still running. Check View Logs or refresh before retrying.'
        : 'Server update failed. Live processes were left untouched.');
      lastErrorWarn = still;
      failedServerRev = serverTargetRev(catalog?.server ?? null);
      pushLog(`[${still ? 'running' : 'failed'}] ${lastError}`, logStage, null, nowFn());
      commit();
      return;
    }
    if (kind === 'server_restarting') {
      restartSignal = true;
      stage = 'restarting';
      const rev = isRec(payload) ? str(payload['target_rev'], 64) : null;
      pushLog(rev ? `[restarting] Restarting server onto ${shortUpdateRev(rev)}` : '[restarting] Restarting server', 'restarting', activeRun?.runId ?? null, nowFn());
      commit();
      return;
    }
    if (kind === 'update.rolled_back' || kind === 'update_rolled_back') {
      handleRollbackAlert(payload, target, [UPDATE_ROLLED_BACK_ATTENTION, UPDATE_ROLLED_BACK_TAG]);
      return;
    }
    if (kind === 'system_maintenance' || kind === 'system:maintenance') {
      handleMaintenance(payload);
    }
  };

  const handleNode = (node: UpdateStoreNodeLike): void => {
    if (node.deleted) {
      handleNodeDeleted(node.id);
      return;
    }
    if (node.id === SYSTEM_UPDATE_STATUS_NODE_ID || node.tags?.includes(SYSTEM_UPDATE_STATUS_NODE_ID)) {
      applyCatalog(node.body);
      return;
    }
    if (node.id === SYSTEM_MAINTENANCE_NODE_ID || node.tags?.includes('system_maintenance')) {
      handleMaintenance(node.body);
      return;
    }
    if (
      node.tags?.includes(UPDATE_ROLLED_BACK_ATTENTION) ||
      node.tags?.includes(UPDATE_ROLLED_BACK_TAG) ||
      node.id === rollbackAlert?.id ||
      (isRec(node.body) && (node.body['blocked_kind'] === UPDATE_ROLLED_BACK_TAG || (isRec(node.body['payload']) && node.body['payload']['attention'] === UPDATE_ROLLED_BACK_ATTENTION)))
    ) {
      handleRollbackAlert(node.body, node.id, node.tags);
    }
  };

  const handleNodeDeleted = (id: string): void => {
    if (id === SYSTEM_MAINTENANCE_NODE_ID && maintenance) {
      handleMaintenance({ mode: 'live' });
    } else if (rollbackAlert?.id === id) {
      rollbackAlert = null;
      commit();
    }
  };

  return {
    state: stateSig,
    applyCatalog,
    applyVersionPayload,
    setUiUpdate(buildId, o) {
      if (o?.loadedBuildId !== undefined) loadedUiBuildId = str(o.loadedBuildId, 64);
      const clean = str(buildId, 64);
      if (o?.cssOnly && clean) {
        opts.onCssOnlyUpdate?.(clean);
        return;
      }
      uiBuildId = clean;
      commit();
    },
    setSlots(slots) {
      if (slots.currentSlot !== undefined) currentSlot = parseSlotId(slots.currentSlot);
      if (slots.lkgSlot !== undefined) lkgSlot = parseSlotId(slots.lkgSlot);
      commit();
    },
    handleStageEvent,
    handleMaintenance,
    handleRollbackAlert,
    handleEvent,
    handleNode,
    handleNodeDeleted,
    handleReconnectHello(nextUiBuildId) {
      const wasReconnecting = restartSignal || maintenance?.mode === 'draining' || (stage !== null && RECONNECTING_STAGES.has(stage));
      if (wasReconnecting) {
        restartSignal = false;
        if (maintenance?.mode === 'draining') maintenance = { ...maintenance, mode: 'live' };
        if (stage && RECONNECTING_STAGES.has(stage)) {
          stage = 'complete';
          activeRun = null;
        }
        pushLog('[complete] Reconnected to server', 'complete', null, nowFn());
      }
      const cleanUi = str(nextUiBuildId, 64);
      if (cleanUi) {
        const loaded = getLoaded();
        if (loaded && cleanUi !== loaded) uiBuildId = cleanUi;
        else if (loaded && cleanUi === loaded) uiBuildId = null;
      }
      if (wasReconnecting || cleanUi) commit();
    },
    handleOffline() {
      if (lastPromptSig) {
        lastPromptSig = '';
        stateSig.value = { ...stateSig.peek(), prompt: null };
        opts.onClearPrompt?.();
      }
    },
    appendLog(line, st = null, runId = null) {
      pushLog(line, st, runId, nowFn());
      commit();
    },
    setError(message) {
      lastError = message ? redactUpdateText(message, 280) : null;
      lastErrorWarn = false;
      if (!lastError) failedServerRev = null;
      commit();
    },
    dismissPrompt(o) {
      const cur = stateSig.peek();
      const target = (o?.revisionKey ?? cur.prompt?.revisionKey ?? cur.revisionKey).trim();
      if (!target) return;
      dismissedInMem.add(target);
      lastDismissed = target;
      writeStore(opts.storage, storageKey, target);
      if (o?.skip) writeStore(opts.persistentStorage ?? opts.storage, skipKey, target);
      const uiPart = target.split('|')[0]?.trim();
      if (uiPart) opts.onDismissUiBuild?.(uiPart);
      commit();
    },
    dismissRollbackAlert(id) {
      const target = id ?? rollbackAlert?.id;
      if (!target) return;
      dismissedAlerts.add(target);
      if (rollbackAlert?.id === target) {
        rollbackAlert = null;
        commit();
      }
    },
    refreshPrompt: commit,
  };
}

let deltaListSeq = 0;

interface UpdateDeltaView {
  readonly el: HTMLDivElement;
  render(scope: UpdateChangeScope | null): void;
}

/** Shared scannable pending-change delta block for the confirm dialog and Settings card. */
function createUpdateDeltaView(
  doc: Document,
  opts: { readonly showHeader: boolean; readonly part: string; readonly signal?: AbortSignal },
): UpdateDeltaView {
  defineBadge();
  const root = doc.createElement('div');
  root.className = 'imp-wb-ver-delta';
  root.dataset['part'] = opts.part;
  root.dataset['variant'] = opts.showHeader ? 'inline' : 'dialog';
  root.hidden = true;

  const head = doc.createElement('div');
  head.className = 'imp-wb-ver-delta-head';
  head.dataset['part'] = 'update-delta-head';
  head.hidden = !opts.showHeader;
  const titleEl = doc.createElement('span');
  titleEl.className = 'imp-wb-ver-delta-title';
  titleEl.dataset['part'] = 'update-delta-title';
  const rangeEl = doc.createElement('span');
  rangeEl.className = 'imp-wb-ver-delta-range';
  rangeEl.dataset['part'] = 'update-delta-range';
  head.append(titleEl, rangeEl);

  const areasEl = doc.createElement('div');
  areasEl.className = 'imp-wb-ver-delta-areas';
  areasEl.dataset['part'] = 'update-delta-areas';
  areasEl.setAttribute('role', 'list');
  areasEl.setAttribute('aria-label', 'Changed areas');
  areasEl.hidden = true;

  const listEl = doc.createElement('ul');
  listEl.className = 'imp-wb-ver-delta-list';
  listEl.dataset['part'] = 'update-delta-list';
  listEl.id = `imp-wb-ver-delta-list-${++deltaListSeq}`;
  listEl.hidden = true;

  const fallbackEl = doc.createElement('p');
  fallbackEl.className = 'imp-wb-ver-delta-fallback';
  fallbackEl.dataset['part'] = 'update-delta-fallback';
  fallbackEl.hidden = true;

  const footEl = doc.createElement('div');
  footEl.className = 'imp-wb-ver-delta-foot';
  footEl.dataset['part'] = 'update-delta-foot';
  footEl.hidden = true;
  const toggleBtn = doc.createElement('button');
  toggleBtn.type = 'button';
  toggleBtn.className = 'imp-wb-ver-delta-toggle';
  toggleBtn.dataset['action'] = 'toggle-pending-changes';
  toggleBtn.setAttribute('aria-expanded', 'false');
  toggleBtn.setAttribute('aria-controls', listEl.id);
  toggleBtn.hidden = true;
  const moreEl = doc.createElement('span');
  moreEl.className = 'imp-wb-ver-delta-more';
  moreEl.dataset['part'] = 'update-delta-more';
  moreEl.hidden = true;
  footEl.append(toggleBtn, moreEl);

  const impactEl = doc.createElement('p');
  impactEl.className = 'imp-wb-ver-delta-impact';
  impactEl.dataset['part'] = 'update-delta-impact';

  root.append(head, areasEl, listEl, fallbackEl, footEl, impactEl);

  let currentScope: UpdateChangeScope | null = null;
  let lastScopeKey = '';
  let lastAreaKey = '';
  let expanded = false;
  let itemEls: HTMLLIElement[] = [];

  const syncExpanded = (): void => {
    const scope = currentScope;
    if (!scope) return;
    const listed = scope.changes.length;
    const canExpand = listed > PREVIEW_PENDING_CHANGES;
    const isOpen = canExpand && expanded;
    listEl.dataset['expanded'] = isOpen ? 'true' : 'false';
    for (let i = 0; i < itemEls.length; i++) {
      itemEls[i]!.hidden = !isOpen && i >= PREVIEW_PENDING_CHANGES;
    }
    toggleBtn.hidden = !canExpand;
    toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
    if (canExpand) {
      const collapsedLabel = scope.earlierCount > 0
        ? `Show latest ${listed} changes`
        : `Show all ${listed} changes`;
      setTxt(toggleBtn, isOpen ? 'Show fewer' : collapsedLabel);
    }
    moreEl.hidden = scope.earlierCount === 0;
    if (scope.earlierCount > 0) {
      setTxt(moreEl, `+${scope.earlierCount} earlier change${scope.earlierCount === 1 ? '' : 's'}`);
    }
    footEl.hidden = toggleBtn.hidden && moreEl.hidden;
  };

  toggleBtn.addEventListener('click', () => {
    if (!currentScope || currentScope.changes.length <= PREVIEW_PENDING_CHANGES) return;
    expanded = !expanded;
    syncExpanded();
  }, opts.signal ? { signal: opts.signal } : undefined);

  const render = (scope: UpdateChangeScope | null): void => {
    currentScope = scope;
    if (!scope) {
      root.hidden = true;
      lastScopeKey = '';
      lastAreaKey = '';
      expanded = false;
      return;
    }
    root.hidden = false;
    head.hidden = !opts.showHeader;
    if (opts.showHeader) {
      setTxt(titleEl, scope.headline);
      setTxt(rangeEl, scope.rangeLabel);
    }

    const showAreas = scope.areaCounts.length > 0 && !(scope.totalCount === 1 && scope.changes.length === 1);
    areasEl.hidden = !showAreas;
    if (showAreas) {
      const areaSum = scope.areaCounts.reduce((acc, a) => acc + a.count, 0);
      const areaKey = `${scope.totalCount}|${scope.areaCounts.map((a) => `${a.area}:${a.count}`).join(',')}`;
      if (areaKey !== lastAreaKey) {
        lastAreaKey = areaKey;
        const chips: ImpBadge[] = [];
        const visible = scope.areaCounts.slice(0, MAX_VISIBLE_AREA_CHIPS);
        for (const bucket of visible) {
          const b = doc.createElement('imp-badge') as ImpBadge;
          b.size = 'sm';
          b.variant = 'soft';
          b.tone = 'neutral';
          b.setAttribute('role', 'listitem');
          b.dataset['area'] = bucket.area;
          b.textContent = `${bucket.area} (${bucket.count})`;
          chips.push(b);
        }
        const extra = scope.areaCounts.slice(MAX_VISIBLE_AREA_CHIPS);
        if (extra.length > 0) {
          const b = doc.createElement('imp-badge') as ImpBadge;
          b.size = 'sm';
          b.variant = 'outline';
          b.tone = 'neutral';
          b.setAttribute('role', 'listitem');
          b.textContent = `+${extra.length} more`;
          b.title = extra.map((a) => `${a.area} (${a.count})`).join(', ');
          chips.push(b);
        }
        areasEl.replaceChildren(...chips);
      }
      if (areaSum < scope.totalCount) {
        areasEl.dataset['partial'] = 'true';
        areasEl.title = `Area counts across latest ${areaSum} of ${scope.totalCount} changes`;
      } else {
        delete areasEl.dataset['partial'];
        areasEl.title = '';
      }
    }

    if (scope.scopeKey !== lastScopeKey) {
      lastScopeKey = scope.scopeKey;
      expanded = false;
      itemEls = scope.changes.map((ch) => {
        const li = doc.createElement('li');
        li.className = 'imp-wb-ver-delta-item';
        li.dataset['part'] = 'update-delta-item';
        li.dataset['area'] = ch.area;
        const area = doc.createElement('span');
        area.className = 'imp-wb-ver-delta-area';
        area.dataset['part'] = 'update-delta-area';
        area.textContent = ch.area;
        const sum = doc.createElement('span');
        sum.className = 'imp-wb-ver-delta-sum';
        sum.dataset['part'] = 'update-delta-summary';
        sum.textContent = ch.summary;
        sum.title = ch.summary;
        const id = doc.createElement('span');
        id.className = 'imp-wb-ver-delta-id';
        id.dataset['part'] = 'update-delta-id';
        id.textContent = shortUpdateRev(ch.id);
        li.append(area, sum, id);
        return li;
      });
      listEl.replaceChildren(...itemEls);
    }
    listEl.hidden = scope.changes.length === 0;
    fallbackEl.hidden = scope.changes.length > 0 || !scope.fallbackSummary;
    if (scope.fallbackSummary) setTxt(fallbackEl, scope.fallbackSummary);
    syncExpanded();
    setTxt(impactEl, scope.restartNote);
  };

  return { el: root, render };
}

/** Builds the `<imp-confirm-gate>` prompt request for a Tier 3 server rebuild/restart. */
export function buildServerUpdateConfirmRequest(inp: {
  readonly mode: UpdateSourceMode;
  readonly currentVersion?: string | null;
  readonly currentRev?: string | null;
  readonly availableVersion?: string | null;
  readonly availableRev?: string | null;
  readonly sourceKind?: SourceUpdateKind | null;
  readonly summary?: string | null;
  readonly pendingChanges?: readonly PendingUpdateChange[];
  readonly totalPendingCount?: number | null;
  readonly areaCounts?: readonly PendingChangeAreaCount[];
  readonly releaseUrl?: string | null;
  readonly activeTurns?: number;
}): UpdateConfirmRequest {
  const label = serverUpdateActionLabel(inp.mode);
  const scope = buildUpdateChangeScope(inp);
  if (scope) {
    return {
      title: scope.headline,
      description: scope.rangeLabel,
      confirmLabel: label,
      cancelLabel: 'Later',
      tone: 'warn',
      releaseUrl: safeReleaseUrl(inp.releaseUrl),
      changeScope: scope,
    };
  }
  const { cur, next } = formatServerRevPair({
    currentVersion: inp.currentVersion ?? null,
    currentRev: inp.currentRev ?? null,
    availableVersion: inp.availableVersion ?? null,
    availableRev: inp.availableRev ?? null,
    sourceKind: inp.sourceKind ?? null,
  });
  const lines = [`Update ${cur} \u2192 ${next}.`];
  const origin = formatSourceKindLabel(inp.sourceKind, inp.availableRev ?? inp.availableVersion);
  if (origin) lines.push(`${origin}.`);
  const sum = inp.summary ? redactUpdateText(inp.summary, 240) : '';
  if (sum) lines.push(sum);
  lines.push(formatActiveTurnsImpact(inp.activeTurns ?? 0));
  return {
    title: label,
    description: lines.join(' '),
    confirmLabel: label,
    cancelLabel: 'Cancel',
    tone: 'warn',
    releaseUrl: safeReleaseUrl(inp.releaseUrl),
  };
}

/** Opens a human-only `<imp-confirm-gate>` (`one-way`, `requireTrusted: true`) with optional delta scope and safe release link. */
export function openUpdateConfirmGate(req: UpdateConfirmRequest): Promise<boolean> {
  const host = req.host ?? (typeof document !== 'undefined' ? document.body : null);
  if (!host || req.signal?.aborted) return Promise.resolve(false);
  const doc = host.ownerDocument;
  defineConfirmGate();
  ensureStyles(doc);
  const gate = doc.createElement('imp-confirm-gate') as ImpConfirmGate;
  gate.dataset['part'] = 'update-confirm-gate';
  if (req.changeScope) gate.dataset['hasDelta'] = 'true';
  gate.title = req.title;
  gate.description = req.description;
  gate.confirmLabel = req.confirmLabel;
  gate.cancelLabel = req.cancelLabel ?? 'Cancel';
  gate.tone = req.tone;
  gate.reversibility = 'one-way';
  gate.requireTrusted = true;
  const decision = gate.waitForDecision();
  const onAbort = (): void => { if (gate.isConnected) gate.remove(); };
  req.signal?.addEventListener('abort', onAbort, { once: true });
  host.appendChild(gate);
  const body = gate.querySelector<HTMLElement>('.imp-cg-body') ?? gate.querySelector<HTMLElement>('[data-part="body"]');
  const acts = body?.querySelector<HTMLElement>('[data-slot="actions"]') ?? null;
  const insertIntoBody = (node: HTMLElement): void => {
    if (!body) return;
    if (acts && acts.parentElement === body) body.insertBefore(node, acts);
    else body.append(node);
  };
  if (req.changeScope && body) {
    const deltaView = createUpdateDeltaView(doc, {
      showHeader: false,
      part: 'confirm-update-delta',
      ...(req.signal ? { signal: req.signal } : {}),
    });
    deltaView.render(req.changeScope);
    insertIntoBody(deltaView.el);
  }
  const href = safeReleaseUrl(req.releaseUrl);
  if (href && body) {
    const a = doc.createElement('a');
    a.className = 'imp-wb-ver-cg-link';
    a.dataset['part'] = 'confirm-release-link';
    a.href = href;
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
    a.textContent = 'View release notes';
    insertIntoBody(a);
  }
  gate.open = true;
  return decision.finally(() => {
    req.signal?.removeEventListener('abort', onAbort);
    if (gate.isConnected) gate.remove();
  });
}

const toastBindings = new WeakMap<ImpToast, {
  spec: UnifiedUpdatePromptSpec;
  skipped: boolean;
  onDismiss: (spec: UnifiedUpdatePromptSpec, skip: boolean) => void;
}>();

/** Renders or updates the unified opt-in `<imp-toast>` with `Later` and `Skip this revision` controls. */
export function showUnifiedUpdateToast(opts: {
  readonly document: Document;
  readonly spec: UnifiedUpdatePromptSpec;
  readonly existing?: ImpToast | null;
  readonly onAction: (spec: UnifiedUpdatePromptSpec) => void;
  readonly onDismiss: (spec: UnifiedUpdatePromptSpec, skip: boolean) => void;
  readonly signal?: AbortSignal;
}): ImpToast | null {
  const { document: doc, spec } = opts;
  if (!doc.body || opts.signal?.aborted) return null;
  ensureStyles(doc);
  let el = opts.existing && !opts.existing.dismissed && opts.existing.isConnected ? opts.existing : null;
  const attachMeta = (t: ImpToast): void => {
    const hadBinding = toastBindings.has(t);
    toastBindings.set(t, { spec, skipped: false, onDismiss: opts.onDismiss });
    t.dataset['impUpdateToast'] = 'true';
    t.dataset['impUpdateTier'] = spec.tier;
    t.dataset['impUpdateRevision'] = spec.revisionKey;
    if (spec.uiBuildId) t.dataset['impUpdateBuildId'] = spec.uiBuildId;
    else delete t.dataset['impUpdateBuildId'];
    const acts = t.querySelector<HTMLElement>('.imp-toast-actions');
    const actBtn = acts?.querySelector<HTMLElement>('[data-kind="action"]') ?? null;
    if (acts) {
      const ensureBtn = (kind: 'later' | 'skip', action: string, label: string, isSkip: boolean): void => {
        let b = acts.querySelector<HTMLButtonElement>(`[data-kind="${kind}"]`);
        if (!b) {
          b = doc.createElement('button');
          b.type = 'button';
          b.className = 'imp-toast-btn';
          b.dataset['kind'] = kind;
          b.dataset['action'] = action;
          b.addEventListener('click', () => {
            const cur = toastBindings.get(t);
            if (cur) cur.skipped = isSkip;
            t.dismiss('close-button');
          }, opts.signal ? { signal: opts.signal } : undefined);
          acts.insertBefore(b, actBtn);
        }
        b.textContent = label;
      };
      ensureBtn('later', 'dismiss-update-later', spec.dismissLabel, false);
      if (!spec.readOnlyNotice) {
        ensureBtn('skip', 'skip-update-revision', spec.skipLabel, true);
      } else {
        acts.querySelector('[data-kind="skip"]')?.remove();
      }
    }
    if (!hadBinding) {
      t.addEventListener(
        'imp-dismiss',
        (ev: Event) => {
          const reason = (ev as CustomEvent<{ readonly reason?: string }>).detail?.reason;
          const cur = toastBindings.get(t);
          toastBindings.delete(t);
          delete t.dataset['impUpdateToast'];
          if (cur && reason !== 'action' && reason !== 'evict' && reason !== 'programmatic') {
            cur.onDismiss(cur.spec, cur.skipped);
          }
        },
        { once: true, ...(opts.signal ? { signal: opts.signal } : {}) },
      );
    }
  };
  if (el) {
    el.tone = spec.tone;
    el.message = spec.title;
    el.description = spec.description;
    el.action = spec.actionLabel ?? '';
    el.onAction = spec.actionLabel ? () => opts.onAction(spec) : null;
    attachMeta(el);
    return el;
  }
  try {
    el = toast({
      title: spec.title,
      description: spec.description,
      tone: spec.tone,
      durationMs: 0,
      ...(spec.actionLabel ? { action: { label: spec.actionLabel, onAction: () => opts.onAction(spec) } } : {}),
      document: doc,
    });
  } catch {
    return null;
  }
  attachMeta(el);
  return el;
}

/** Parses an untrusted `/api/version` JSON payload fail-closed. */
export function parseVersionPayload(raw: unknown): VersionSnapshot | null {
  if (!isRec(raw)) return null;
  const buildId = str(raw['build_id'], 128);
  const serverVersion = str(raw['server_version'], 64);
  const assetManifestHash = str(raw['asset_manifest_hash'], 64);
  const uiVersion = str(raw['ui_version'], 64) ?? str(raw['ui_build_id'], 64) ?? assetManifestHash;
  if (!buildId && !serverVersion && !uiVersion) return null;

  let serverUpdate: ServerUpdateView | null = null;
  const su = raw['server_update'];
  if (isRec(su)) {
    const currentVersion = str(su['current_version'], 64);
    const availableVersion = str(su['available_version'], 64);
    const currentRev = parseRevToken(su['current_rev']);
    const availableRev = parseRevToken(su['available_rev']);
    let status = parseState(su['status']);
    if (
      status === 'update_available' &&
      currentVersion &&
      currentVersion === availableVersion &&
      (!availableRev || availableRev === currentRev)
    ) status = 'up_to_date';
    const available = status === 'update_available' || (status === 'updating' && su['available'] === true);
    const delta = normalizePendingDelta(su['pending_changes'], su['total_pending_count'], su['area_counts'], available);
    serverUpdate = {
      configured: su['configured'] !== false,
      available,
      status,
      currentVersion,
      availableVersion,
      summary: str(su['summary'], 240),
      channel: str(su['channel'], 32) ?? 'default',
      stage: str(su['stage'], 32),
      canCheck: su['can_check'] === true,
      canApply: su['can_apply'] === true,
      ...(currentRev ? { currentRev } : {}),
      ...(availableRev ? { availableRev } : {}),
      ...(delta.totalPendingCount !== null ? {
        pendingChanges: delta.pendingChanges,
        totalPendingCount: delta.totalPendingCount,
        areaCounts: delta.areaCounts,
      } : {}),
    };
  }

  const plugins: PluginVersionEntry[] = [];
  if (Array.isArray(raw['plugins'])) {
    const seen = new Set<string>();
    for (const item of raw['plugins']) {
      if (plugins.length >= MAX_PLUGINS) break;
      if (!isRec(item)) continue;
      const name = str(item['name'], 64);
      if (!name || !PLUGIN_ID_RE.test(name) || seen.has(name)) continue;
      seen.add(name);
      const enabled = item['enabled'] !== false;
      const version = str(item['version'], 64);
      const label = str(item['label'], 64);
      const source = str(item['source'], 32) ?? 'external';
      if (!enabled) {
        plugins.push({
          name, label, enabled: false, source, version,
          availableVersion: null, updateAvailable: false, status: 'unconfigured',
          summary: null, channel: null, releaseUrl: null, registered: false,
        });
        continue;
      }
      const availableVersion = str(item['available_version'], 64);
      let status = parseState(item['status']);
      if (status === 'update_available') {
        if (!availableVersion) status = 'unknown';
        else if (version && version === availableVersion) status = 'up_to_date';
      }
      plugins.push({
        name, label, enabled: true, source, version, availableVersion,
        updateAvailable: status === 'update_available',
        status,
        summary: str(item['summary'], 240),
        channel: str(item['channel'], 32),
        releaseUrl: typeof item['release_url'] === 'string' ? safeReleaseUrl(item['release_url']) : null,
        registered: item['registered'] === true,
      });
    }
  }
  const catalog = isRec(raw['catalog']) ? parseUpdateCatalogSnapshot(raw['catalog']) : null;
  const slots = readSlotsFromPayload(raw);
  const checkedAtMs = nonNegInt(raw['checked_at_ms']) ?? catalog?.checkedAtMs ?? null;
  return {
    buildId,
    serverVersion,
    serverUpdate,
    uiVersion,
    assetManifestHash,
    readOnly: raw['read_only'] === true,
    plugins,
    ...(catalog ? { catalog } : {}),
    ...(slots.currentSlot ? { currentSlot: slots.currentSlot } : {}),
    ...(slots.lkgSlot ? { lkgSlot: slots.lkgSlot } : {}),
    ...(checkedAtMs !== null ? { checkedAtMs } : {}),
  };
}

/** Merges a live `UpdateCatalogSnapshot` onto a `VersionSnapshot` for `Settings -> Updates` display. */
export function mergeCatalogIntoSnapshot(
  snap: VersionSnapshot | null,
  cat: UpdateCatalogSnapshot | null,
): VersionSnapshot | null {
  if (!cat) return snap;
  const s = cat.server;
  const serverUpdate: ServerUpdateView = {
    configured: s.configured,
    available: s.status === 'update_available' || s.status === 'updating',
    status: s.status,
    currentVersion: s.currentVersion ?? snap?.serverUpdate?.currentVersion ?? null,
    availableVersion: s.availableVersion ?? snap?.serverUpdate?.availableVersion ?? null,
    summary: s.summary,
    channel: s.channel,
    stage: cat.activeRun?.stage ?? snap?.serverUpdate?.stage ?? null,
    canCheck: s.canCheck,
    canApply: s.canApply,
    currentRev: s.currentRev,
    availableRev: s.availableRev,
    ...(s.pendingChanges ? { pendingChanges: s.pendingChanges } : {}),
    ...(s.totalPendingCount !== undefined ? { totalPendingCount: s.totalPendingCount } : {}),
    ...(s.areaCounts ? { areaCounts: s.areaCounts } : {}),
    sourceKind: s.sourceKind,
    releaseUrl: s.releaseUrl,
    activeTurns: s.activeTurns,
    disabledReason: s.disabledReason,
  };
  const byName = new Map<string, PluginVersionEntry>();
  for (const p of snap?.plugins ?? []) byName.set(p.name, p);
  for (const pkg of cat.packages) {
    const prev = byName.get(pkg.name);
    byName.set(pkg.name, {
      name: pkg.name,
      label: prev?.label ?? null,
      enabled: pkg.enabled,
      source: prev?.source ?? 'package',
      version: pkg.version ?? prev?.version ?? null,
      availableVersion: pkg.enabled ? pkg.availableVersion : null,
      updateAvailable: pkg.enabled && pkg.status === 'update_available',
      status: pkg.enabled ? pkg.status : 'unconfigured',
      summary: pkg.enabled ? (pkg.summary ?? prev?.summary ?? null) : null,
      channel: prev?.channel ?? null,
      releaseUrl: pkg.enabled ? (prev?.releaseUrl ?? null) : null,
      registered: prev?.registered ?? true,
      reloadTier: pkg.reloadTier,
    });
  }
  const catUi = cat.ui.status === 'update_available' && !cat.ui.cssOnly ? cat.ui.availableBuildId : null;
  return {
    buildId: snap?.buildId ?? cat.buildInfo.gitSha ?? cat.buildInfo.version,
    serverVersion: snap?.serverVersion ?? cat.buildInfo.version,
    serverUpdate,
    uiVersion: catUi ?? snap?.uiVersion ?? cat.ui.loadedBuildId ?? cat.buildInfo.uiBundleDigest,
    assetManifestHash: snap?.assetManifestHash ?? null,
    readOnly: Boolean(snap?.readOnly || cat.readOnly),
    plugins: [...byName.values()],
    catalog: cat,
    ...(snap?.currentSlot ? { currentSlot: snap.currentSlot } : {}),
    ...(snap?.lkgSlot ? { lkgSlot: snap.lkgSlot } : {}),
    checkedAtMs: cat.checkedAtMs,
  };
}

function badgeForState(status: VersionUpdateState, uncfgLabel: string): { badge: string; tone: BadgeTone; dot: boolean } {
  switch (status) {
    case 'update_available': return { badge: 'Update available', tone: 'warn', dot: true };
    case 'updating': return { badge: 'Updating', tone: 'info', dot: true };
    case 'up_to_date': return { badge: 'Up to date', tone: 'ok', dot: true };
    case 'error': return { badge: 'Check failed', tone: 'danger', dot: true };
    case 'unknown': return { badge: 'Not checked', tone: 'neutral', dot: false };
    default: return { badge: uncfgLabel, tone: 'neutral', dot: false };
  }
}

/** Projects server, loaded-vs-live/staged UI, and plugin version rows without side effects. */
export function computeVersionsView(inp: ComputeVersionsInput): VersionsView {
  const snap = inp.snapshot;
  const su = snap?.serverUpdate ?? null;
  const sv = snap?.serverVersion ?? null;
  const curSrv = su?.currentVersion && su.currentVersion !== sv
    ? (sv ? `${sv} \u00b7 ${su.currentVersion}` : su.currentVersion)
    : (sv ?? su?.currentVersion ?? null);

  let server: VersionBadgeSpec;
  if (inp.offline) {
    server = { status: 'offline', badge: 'Offline', tone: 'neutral', dot: false, subtitle: curSrv ?? MISSING_VALUE };
  } else if (!snap) {
    server = inp.loadError
      ? { status: 'error', badge: 'Unavailable', tone: 'warn', dot: false, subtitle: MISSING_VALUE }
      : { status: 'unknown', badge: MISSING_VALUE, tone: 'neutral', dot: false, subtitle: MISSING_VALUE };
  } else if (!su) {
    server = { status: 'unconfigured', badge: 'No checker', tone: 'neutral', dot: false, subtitle: curSrv ?? MISSING_VALUE };
  } else {
    let sub = curSrv ?? MISSING_VALUE;
    const curRev = shortUpdateRev(su.currentRev);
    const availRev = shortUpdateRev(su.availableRev);
    if (curRev && !sub.includes(curRev)) sub = sub === MISSING_VALUE ? curRev : `${sub} (${curRev})`;
    if (su.status === 'update_available' || su.status === 'updating') {
      const nextVer = su.availableVersion && su.availableVersion !== su.currentVersion ? su.availableVersion : null;
      const nextRev = availRev && availRev !== curRev ? availRev : null;
      if (nextVer && nextRev && !nextVer.includes(nextRev)) sub = `${sub} \u2192 ${nextVer} (${nextRev})`;
      else if (nextVer) sub = `${sub} \u2192 ${nextVer}`;
      else if (nextRev) sub = `${sub} \u2192 ${nextRev}`;
      else if (su.sourceKind === 'local_dirty') sub = `${sub} \u2192 local`;
    }
    const pendingTotal = typeof su.totalPendingCount === 'number' && su.totalPendingCount > 0
      ? su.totalPendingCount
      : (su.pendingChanges?.length ?? 0);
    const pendingNote = pendingTotal > 0
      ? `${pendingTotal} change${pendingTotal === 1 ? '' : 's'} ready`
      : null;
    const note = su.status === 'updating'
      ? (su.stage ?? pendingNote ?? su.summary)
      : (su.status === 'update_available' ? (pendingNote ?? su.summary) : su.summary);
    if (note) sub = `${sub} \u00b7 ${note}`;
    server = { status: su.status, ...badgeForState(su.status, 'No checker'), subtitle: sub };
  }

  const loadedUi = str(inp.loadedUiVersion, 64);
  const loadedMh = str(inp.loadedManifestHash, 64);
  const cachedUi = snap?.uiVersion ?? null;
  const liveUi = inp.snapshotLive === false ? (cachedUi === loadedUi ? cachedUi : null) : cachedUi;
  const sigUi = str(inp.updateAvailable, 64);
  const differs = (v: string | null): boolean => Boolean(v && loadedUi && v !== loadedUi && (!loadedMh || v !== loadedMh));
  const candidate = differs(sigUi) ? sigUi : differs(liveUi) ? liveUi : null;
  const staged = Boolean(candidate && (str(inp.swReadyVersion, 64) === candidate || str(inp.iosReadyVersion, 64) === candidate));
  const canReload = candidate !== null;
  const reloadEnabled = canReload && !inp.offline;

  let uiBase: VersionBadgeSpec;
  if (candidate) {
    uiBase = { status: 'update_available', badge: 'Update available', tone: 'warn', dot: true, subtitle: `${loadedUi} \u2192 ${candidate}` };
  } else if (inp.offline) {
    uiBase = { status: 'offline', badge: 'Offline', tone: 'neutral', dot: false, subtitle: loadedUi ?? cachedUi ?? MISSING_VALUE };
  } else if (liveUi) {
    uiBase = { status: 'up_to_date', badge: 'Up to date', tone: 'ok', dot: true, subtitle: loadedUi ?? liveUi };
  } else if (inp.loadError) {
    uiBase = { status: 'error', badge: 'Unavailable', tone: 'warn', dot: false, subtitle: loadedUi ?? MISSING_VALUE };
  } else {
    uiBase = { status: 'unknown', badge: MISSING_VALUE, tone: 'neutral', dot: false, subtitle: loadedUi ?? MISSING_VALUE };
  }

  const updatedPlugins: PluginVersionEntry[] = [];
  const otherPlugins: PluginVersionEntry[] = [];
  for (const p of snap?.plugins ?? []) (p.enabled && p.updateAvailable ? updatedPlugins : otherPlugins).push(p);

  return {
    loaded: snap !== null,
    server,
    ui: { ...uiBase, candidate, staged, canReload, reloadEnabled },
    updatedPlugins,
    otherPlugins,
    totalUpdates: (server.status === 'update_available' ? 1 : 0) + (uiBase.status === 'update_available' ? 1 : 0) + updatedPlugins.length,
    readOnly: inp.readOnly || snap?.readOnly === true,
  };
}

const matchesPlugin = (p: PluginVersionEntry, q: string): boolean =>
  [p.name, p.label, p.version, p.availableVersion, p.summary, p.channel, p.status, p.enabled ? '' : 'disabled']
    .some((v) => Boolean(v && v.toLowerCase().includes(q)));

/** Applies Settings `?q=`, `modifiedOnly`, and `?section=` filters to a projected view. */
export function filterVersionsView(view: VersionsView, query: string, modifiedOnly: boolean, sectionFilter = ''): FilteredVersionsView {
  const none: FilteredVersionsView = { visible: false, showServer: false, showUi: false, showPlugins: false, updatedPlugins: [], otherPlugins: [], autoExpandPlugins: false };
  if (modifiedOnly) return none;
  const sec = sectionFilter.trim().toLowerCase();
  const q = query.trim().toLowerCase();
  const isFullSec = FULL_SECTIONS.has(sec);
  const isPluginsSec = sec === 'plugins';
  const pluginSec = !isFullSec && !isPluginsSec ? (sec.startsWith('plugins.') ? sec.slice(8) : sec) : '';

  let upd = view.updatedPlugins;
  let oth = view.otherPlugins;
  if (pluginSec) {
    upd = upd.filter((p) => p.name.toLowerCase() === pluginSec);
    oth = oth.filter((p) => p.name.toLowerCase() === pluginSec);
    if (!upd.length && !oth.length) return none;
  }

  let showServer = isFullSec;
  let showUi = isFullSec;
  let showPlugins = isFullSec || isPluginsSec || Boolean(pluginSec);
  let autoExpandPlugins = Boolean(pluginSec && oth.length);

  if (q) {
    const broad = 'versions & updates version update build release'.includes(q);
    if (!broad) {
      showServer = showServer && `server ${view.server.subtitle} ${view.server.badge}`.toLowerCase().includes(q);
      showUi = showUi && `ui client shell reload ${view.ui.subtitle} ${view.ui.badge}`.toLowerCase().includes(q);
      const plugWord = 'plugins plugin packages package'.includes(q);
      if (!plugWord) {
        upd = upd.filter((p) => matchesPlugin(p, q));
        oth = oth.filter((p) => matchesPlugin(p, q));
        autoExpandPlugins = oth.length > 0;
      }
      showPlugins = showPlugins && (plugWord || upd.length > 0 || oth.length > 0);
    }
  }
  return { visible: showServer || showUi || showPlugins, showServer, showUi, showPlugins, updatedPlugins: upd, otherPlugins: oth, autoExpandPlugins };
}

function normalizeHumanApprover(raw: string | null | undefined): string {
  const t = (raw ?? '').trim();
  const user = t.replace(/^human:/, '').trim();
  if (!t || /^(?:agent|role|node|store):/i.test(t) || !user) {
    throw Object.assign(new Error('Owner human approval identity is required for this update.'), {
      status: 403,
      code: 'E_APPROVAL_REQUIRED',
    });
  }
  return `human:${user}`;
}

async function resolveDirectStore(client: ImpClient, sig?: AbortSignal) {
  const g = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
  if (!g && !isStatic) return null;
  const ds = await import('./direct_store.js');
  const binding = ds.getDirectStoreBinding(client)
    ?? (isStatic ? await ds.resolveDirectStoreBinding(client, { probe: true, basePath: client.baseUrl }, sig) : null);
  return binding ? { ds, binding } : null;
}

async function resolveDirectApprover(
  ctx: NonNullable<Awaited<ReturnType<typeof resolveDirectStore>>>,
  client: ImpClient,
  raw: string | null | undefined,
  sig?: AbortSignal,
): Promise<string> {
  const t = (raw ?? '').trim();
  if (/^(?:agent|role|node|store):/i.test(t)) return normalizeHumanApprover(t);
  const authPrincipal = await ctx.ds.resolveDirectHumanPrincipal(client, ctx.binding, undefined, sig);
  return normalizeHumanApprover(authPrincipal ?? t);
}

type DirectStoreCtx = NonNullable<Awaited<ReturnType<typeof resolveDirectStore>>>;

interface CommandNodeSnapshot {
  readonly status: string | undefined;
  readonly claimedBy: string | undefined;
  readonly version: number | null;
  readonly body: Record<string, unknown> | null;
  readonly bodyTruncated: boolean;
}

function formatWaitDuration(ms: number): string {
  const secs = Math.max(1, Math.round(ms / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.round(secs / 60);
  return `${mins} min`;
}

function sleepWithAbort(ms: number, sig?: AbortSignal): Promise<void> {
  if (sig?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
  return new Promise((resolve, reject) => {
    const tm = setTimeout(() => {
      sig?.removeEventListener('abort', onAbort);
      resolve();
    }, Math.max(1, ms));
    const onAbort = () => {
      clearTimeout(tm);
      reject(new DOMException('Aborted', 'AbortError'));
    };
    sig?.addEventListener('abort', onAbort, { once: true });
  });
}

async function readDirectNode(
  ctx: DirectStoreCtx,
  client: ImpClient,
  id: string,
  sig?: AbortSignal,
): Promise<{ readonly node: Record<string, unknown> | null; readonly bodyTruncated: boolean }> {
  const res = await ctx.ds.directStoreRead<Record<string, unknown>>(
    client,
    ctx.binding,
    { Node: { id } },
    { max_body_bytes: ctx.ds.TRANSPORT_NODE_MAX_BODY_BYTES, ...(sig ? { signal: sig } : {}) },
  );
  const raw = isRec(res.result) && 'Node' in res.result ? res.result['Node'] : res.result;
  const node = isRec(raw) && raw['deleted'] !== true ? raw : null;
  const bodyTruncated = res.bodyTruncated === true
    || (node !== null && isRec(node['body']) && node['body']['body_truncated'] === true);
  return { node, bodyTruncated };
}

function parseCommandNodeSnapshot(
  node: Record<string, unknown> | null,
  bodyTruncated: boolean,
): CommandNodeSnapshot {
  if (!node) return { status: undefined, claimedBy: undefined, version: null, body: null, bodyTruncated };
  const tags = Array.isArray(node['tags']) ? node['tags'] : [];
  const statusTag = tags.find((t): t is string => typeof t === 'string' && t.startsWith('status:'));
  const body = isRec(node['body']) ? node['body'] : null;
  const status = statusTag ? statusTag.slice(7) : (str(body?.['status'], 32) ?? undefined);
  const claimedBy = str(body?.['claimed_by'], 64) ?? undefined;
  const version = nonNegInt(node['version']);
  return { status, claimedBy, version, body, bodyTruncated };
}

function settleCommandSnapshot(snap: CommandNodeSnapshot, op: string, commandId: string): unknown {
  const status = snap.status ?? 'failed';
  const body = snap.body;
  if (status !== 'succeeded') {
    const errObj = isRec(body?.['error']) ? body['error'] : null;
    const rawErrStr = typeof body?.['error'] === 'string' && body['error'] ? body['error'] : '';
    const errMsg = (typeof errObj?.['message'] === 'string' && errObj['message'])
      || (typeof errObj?.['error'] === 'string' && errObj['error'])
      || rawErrStr
      || (snap.bodyTruncated ? `Command ${op} ${status} (response body was truncated)` : `Command ${op} ${status}`);
    const code = (typeof errObj?.['code'] === 'string' && errObj['code'])
      || (typeof body?.['code'] === 'string' && body['code'])
      || 'E_AGENT_COMMAND_FAILED';
    const httpStatus = code === 'E_UPDATE_IN_PROGRESS' ? 409 : code === 'E_APPROVAL_REQUIRED' ? 403 : 500;
    const details = isRec(errObj?.['details']) ? errObj['details'] : undefined;
    const logs = Array.isArray(details?.['logs'])
      ? details['logs'].filter((l): l is string => typeof l === 'string')
      : undefined;
    throw Object.assign(new Error(errMsg), {
      status: httpStatus,
      code,
      commandId,
      commandStatus: status,
      ...(details ? { details } : {}),
      ...(logs?.length ? { logs } : {}),
    });
  }
  if (snap.bodyTruncated) {
    const bytes = nonNegInt(body?.['body_bytes']);
    throw Object.assign(new Error(`Command ${op} result was truncated${bytes !== null ? ` (${bytes} bytes)` : ''}.`), {
      status: 409,
      code: 'E_BODY_TRUNCATED',
    });
  }
  return body && body['result'] !== undefined ? body['result'] : (body ?? {});
}

async function diagnoseUnclaimedHostAgent(
  ctx: DirectStoreCtx,
  client: ImpClient,
  claimWaitMs: number,
  sig?: AbortSignal,
): Promise<string> {
  const [maint, lease] = await Promise.all([
    readDirectNode(ctx, client, SYSTEM_MAINTENANCE_NODE_ID, sig).catch(() => null),
    readDirectNode(ctx, client, LEAD_ACTOR_LEASE_NODE_ID, sig).catch(() => null),
  ]);
  if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
  const maintBody = maint?.node && isRec(maint.node['body']) ? maint.node['body'] : null;
  if (maintBody?.['mode'] === 'draining' || maintBody?.['active'] === true) {
    return 'Server is currently draining for maintenance; wait for it to finish and retry.';
  }
  const leaseBody = lease?.node && isRec(lease.node['body']) ? lease.node['body'] : null;
  const expiresAt = typeof leaseBody?.['expires_at_ms'] === 'number' ? leaseBody['expires_at_ms'] : null;
  if (expiresAt !== null && Number.isFinite(expiresAt) && expiresAt > Date.now()) {
    return `Host agent (${HOST_COMMAND_TARGET}) is online but did not claim upgrade.apply within ${formatWaitDuration(claimWaitMs)}. Check agent logs or run \`imp upgrade\` on the host.`;
  }
  return `No active host agent (${HOST_COMMAND_TARGET}) is attached to claim updates on this server. Run \`imp upgrade\` on the host (or start/restart with \`imp up\`).`;
}

async function waitForUpgradeApplyAfterClaim(
  ctx: DirectStoreCtx,
  client: ImpClient,
  commandId: string,
  fallbackStatus: string | undefined,
  fallbackClaimedBy: string | undefined,
  timing: { readonly startedAt: number; readonly claimWaitMs: number; readonly totalWaitMs: number; readonly pollMs: number },
  onProgress: ApplyServerUpdateRequest['onProgress'],
  sig?: AbortSignal,
): Promise<unknown> {
  const readSnap = async (): Promise<CommandNodeSnapshot | null> => {
    try {
      const { node, bodyTruncated } = await readDirectNode(ctx, client, commandId, sig);
      return parseCommandNodeSnapshot(node, bodyTruncated);
    } catch {
      if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
      return null;
    }
  };

  // Fresh read handles last-millisecond claims and suspended mobile WebView timers.
  let snap = await readSnap();
  let curStatus = snap?.status ?? fallbackStatus;
  let curClaimedBy = snap?.claimedBy ?? fallbackClaimedBy;
  if (snap && curStatus && TERMINAL_COMMAND_STATUSES.has(curStatus)) {
    return settleCommandSnapshot(snap, 'upgrade.apply', commandId);
  }

  if (!curStatus || !ACTIVE_COMMAND_STATUSES.has(curStatus)) {
    // Best-effort CAS cancel so a late-starting agent cannot silently execute an abandoned update.
    if (curStatus === 'queued' && snap?.version !== null && snap?.version !== undefined) {
      const cancel = await ctx.ds.directStoreCommit(client, ctx.binding, {
        preconditions: [{ NodeVersion: { id: commandId, expected: snap.version } }],
        ops: [
          { RemoveTags: { id: commandId, tags: ['status:queued'] } },
          { AddTags: { id: commandId, tags: ['status:cancelled'] } },
        ],
        maxRetries: 0,
        ...(sig ? { signal: sig } : {}),
      }).catch(() => null);
      if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
      if (cancel && !cancel.ok && (cancel.status === 409 || cancel.kind === 'precondition')) {
        const refreshed = await readSnap();
        if (refreshed) {
          snap = refreshed;
          curStatus = refreshed.status ?? curStatus;
          curClaimedBy = refreshed.claimedBy ?? curClaimedBy;
          if (curStatus && TERMINAL_COMMAND_STATUSES.has(curStatus)) {
            return settleCommandSnapshot(refreshed, 'upgrade.apply', commandId);
          }
        }
      }
    }
    if (!curStatus || !ACTIVE_COMMAND_STATUSES.has(curStatus)) {
      const detail = await diagnoseUnclaimedHostAgent(ctx, client, timing.claimWaitMs, sig);
      throw Object.assign(new Error(detail), {
        status: 504,
        code: 'E_COMMAND_TIMEOUT',
        commandId,
        commandStatus: curStatus ?? 'queued',
        targetActor: HOST_COMMAND_TARGET,
        waitTimeoutMs: timing.claimWaitMs,
        unclaimed: true,
      });
    }
  }

  let lastProgressKey = '';
  const emitProgress = (status: string, claimedBy: string | undefined) => {
    if (status !== 'claimed' && status !== 'running') return;
    const key = `${status}:${claimedBy ?? ''}`;
    if (key === lastProgressKey) return;
    lastProgressKey = key;
    onProgress?.({
      status,
      ...(claimedBy ? { claimedBy } : {}),
      elapsedMs: Math.max(0, Date.now() - timing.startedAt),
    });
  };
  emitProgress(curStatus, curClaimedBy);

  const deadline = timing.startedAt + timing.totalWaitMs;
  while (Date.now() < deadline) {
    await sleepWithAbort(Math.min(timing.pollMs, deadline - Date.now()), sig);
    const next = await readSnap();
    if (!next) continue;
    if (next.status) curStatus = next.status;
    if (next.claimedBy) curClaimedBy = next.claimedBy;
    if (next.status && TERMINAL_COMMAND_STATUSES.has(next.status)) {
      return settleCommandSnapshot(next, 'upgrade.apply', commandId);
    }
    emitProgress(curStatus, curClaimedBy);
  }

  const finalSnap = await readSnap();
  if (finalSnap) {
    if (finalSnap.status) curStatus = finalSnap.status;
    if (finalSnap.claimedBy) curClaimedBy = finalSnap.claimedBy;
    if (finalSnap.status && TERMINAL_COMMAND_STATUSES.has(finalSnap.status)) {
      return settleCommandSnapshot(finalSnap, 'upgrade.apply', commandId);
    }
  }
  const who = curClaimedBy ?? HOST_COMMAND_TARGET;
  const elapsed = formatWaitDuration(Date.now() - timing.startedAt);
  throw Object.assign(
    new Error(`Update is still ${curStatus} on ${who} after ${elapsed} (it may still be building, soaking, or restarting). Check View Logs or refresh before retrying.`),
    {
      status: 504,
      code: 'E_COMMAND_TIMEOUT',
      commandId,
      commandStatus: curStatus,
      ...(curClaimedBy ? { claimedBy: curClaimedBy } : {}),
      targetActor: HOST_COMMAND_TARGET,
      waitTimeoutMs: timing.totalWaitMs,
      stillRunning: true,
    },
  );
}

/** Creates `no-store` HTTP / Direct-Store callers for version checks and self-update actions. */
export function createHttpVersionsApi(client: ImpClient, apiOpts?: HttpVersionsApiOptions): VersionsApi {
  return {
    getVersion: (sig) => client.json<unknown>('/api/version', { method: 'GET', cache: 'no-store', ...(sig ? { signal: sig } : {}) }),
    async checkUpdates(sig) {
      const ctx = await resolveDirectStore(client, sig);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.binding, {
          op: 'upgrade.status',
          door: 'read',
          params: { probe: true },
          targetActor: HOST_COMMAND_TARGET,
          ...(sig ? { signal: sig } : {}),
        });
        return out.result;
      }
      return client.json<unknown>('/api/update/check', {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json' },
        body: '{}',
        ...(sig ? { signal: sig } : {}),
      });
    },
    async getUpdateLogs(sig) {
      const ctx = await resolveDirectStore(client, sig);
      if (!ctx) return null;
      const out = await ctx.ds.dispatchAgentCommand(client, ctx.binding, {
        op: 'upgrade.status',
        door: 'read',
        params: { probe: false },
        targetActor: HOST_COMMAND_TARGET,
        waitTimeoutMs: 5_000,
        ...(sig ? { signal: sig } : {}),
      });
      return out.result;
    },
    async applyServerUpdate(req, sig) {
      const ctx = await resolveDirectStore(client, sig);
      if (ctx) {
        const approvedBy = await resolveDirectApprover(ctx, client, req.approvedBy, sig);
        const targetRev = str(req.targetRev, 64);
        const isSource = req.mode === 'source_checkout';
        const timeoutMs = isSource ? UPGRADE_APPLY_SOURCE_TIMEOUT_MS : UPGRADE_APPLY_TIMEOUT_MS;
        const defaultWaitMs = isSource ? UPGRADE_APPLY_SOURCE_WAIT_MS : UPGRADE_APPLY_WAIT_MS;
        const totalWaitMs = Math.max(500, apiOpts?.applyWaitTimeoutMs ?? defaultWaitMs);
        const claimWaitMs = Math.min(totalWaitMs, Math.max(500, apiOpts?.claimTimeoutMs ?? UPGRADE_APPLY_CLAIM_TIMEOUT_MS));
        const pollMs = Math.max(25, apiOpts?.pollIntervalMs ?? UPGRADE_APPLY_POLL_INTERVAL_MS);
        const startedAt = Date.now();
        try {
          const out = await ctx.ds.dispatchAgentCommand(client, ctx.binding, {
            op: 'upgrade.apply',
            door: 'one_way',
            params: { ...(targetRev ? { target_rev: targetRev } : {}), force: req.force === true },
            targetActor: HOST_COMMAND_TARGET,
            approval: { approvedBy },
            timeoutMs,
            ttlMs: timeoutMs,
            waitTimeoutMs: claimWaitMs,
            ...(sig ? { signal: sig } : {}),
          });
          return out.result;
        } catch (err) {
          if (sig?.aborted || errCode(err) !== 'E_COMMAND_TIMEOUT') throw err;
          const rec = isRec(err) ? err : null;
          const commandId = str(rec?.['commandId'], 128);
          if (!commandId) throw err;
          return waitForUpgradeApplyAfterClaim(
            ctx,
            client,
            commandId,
            str(rec?.['commandStatus'], 32) ?? undefined,
            str(rec?.['claimedBy'], 64) ?? undefined,
            { startedAt, claimWaitMs, totalWaitMs, pollMs },
            req.onProgress,
            sig,
          );
        }
      }
      return client.json<unknown>('/api/upgrade', {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json' },
        body: '{}',
        ...(sig ? { signal: sig } : {}),
      });
    },
    async applyPackageUpdate(req, sig) {
      const name = req.name.trim();
      if (!PLUGIN_ID_RE.test(name)) {
        throw Object.assign(new Error('Invalid package name.'), { status: 400, code: 'E_INVALID_PACKAGE' });
      }
      const ctx = await resolveDirectStore(client, sig);
      if (ctx) {
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.binding, {
          op: 'plugin.restart',
          door: 'two_way',
          params: { name },
          targetActor: HOST_COMMAND_TARGET,
          ...(sig ? { signal: sig } : {}),
        });
        return out.result;
      }
      return client.json<unknown>(`/api/plugins/${encodeURIComponent(name)}/restart`, {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json' },
        body: '{}',
        ...(sig ? { signal: sig } : {}),
      });
    },
    async rollbackToLkg(req, sig) {
      const targetSlot = parseSlotId(req.targetSlot);
      if (!targetSlot) {
        throw Object.assign(new Error('Invalid rollback slot.'), { status: 400, code: 'E_INVALID_SLOT' });
      }
      const ctx = await resolveDirectStore(client, sig);
      if (ctx) {
        const approvedBy = await resolveDirectApprover(ctx, client, req.approvedBy, sig);
        const out = await ctx.ds.dispatchAgentCommand(client, ctx.binding, {
          op: 'upgrade.rollback',
          door: 'one_way',
          params: { target_slot: targetSlot },
          targetActor: HOST_COMMAND_TARGET,
          approval: { approvedBy },
          ttlMs: 120_000,
          waitTimeoutMs: 60_000,
          ...(sig ? { signal: sig } : {}),
        });
        return out.result;
      }
      throw Object.assign(new Error(ROLLBACK_CLI_HINT), { status: 501, code: 'E_ROLLBACK_CLI_ONLY' });
    },
  };
}

/** Formats an action failure into a calm, redacted user-facing title and message. */
function classifyUpdateError(
  err: unknown,
  fallback: string,
  isRollback = false,
): { readonly status: number | null; readonly title: string; readonly detail: string; readonly tone: 'warn' | 'danger'; readonly stillRunning?: boolean } {
  const st = errStatus(err);
  const code = errCode(err);
  if (st === 409 || code === 'E_UPDATE_IN_PROGRESS') {
    return { status: 409, title: 'Update already in progress', detail: 'Another update is currently running. Wait for it to finish.', tone: 'warn' };
  }
  if (st === 403 || code === 'E_APPROVAL_REQUIRED') {
    return { status: 403, title: 'Owner permission required', detail: errMessage(err, 'Only the workspace owner can apply server or package updates.'), tone: 'danger' };
  }
  if (st === 501 || code === 'E_ROLLBACK_CLI_ONLY' || code === 'E_UNKNOWN_COMMAND' || (isRollback && code === 'E_UNKNOWN_OP')) {
    return { status: st ?? 501, title: 'Manual rollback required', detail: ROLLBACK_CLI_HINT, tone: 'warn' };
  }
  if (code === 'E_COMMAND_TIMEOUT') {
    const rec = isRec(err) ? err : null;
    const cmdState = str(rec?.['commandStatus'], 32);
    const target = str(rec?.['targetActor'], 64) ?? HOST_COMMAND_TARGET;
    const claimedBy = str(rec?.['claimedBy'], 64) ?? target;
    const msg = errMessage(err, fallback);
    if ((cmdState && ACTIVE_COMMAND_STATUSES.has(cmdState)) || rec?.['stillRunning'] === true) {
      const stateWord = cmdState ?? 'running';
      const detail = GENERIC_HOST_TIMEOUT_RE.test(msg)
        ? `Update is still ${stateWord} on ${claimedBy} (it may still be building, soaking, or restarting). Check View Logs or refresh before retrying.`
        : msg;
      return { status: st ?? 504, title: 'Update still running', detail, tone: 'warn', stillRunning: true };
    }
    if (cmdState === 'queued') {
      const detail = GENERIC_HOST_TIMEOUT_RE.test(msg)
        ? `No host agent (${target}) claimed the update. Verify ${target} is running (\`imp up\`) or run \`imp upgrade\` on the host.`
        : msg;
      return { status: st ?? 504, title: 'Host agent did not claim update', detail, tone: 'danger' };
    }
  }
  return { status: st, title: fallback, detail: errMessage(err, fallback), tone: 'danger' };
}

/** Extracts bounded, redacted server log lines and command diagnostics from a failed update error. */
function extractUpdateErrorLogs(err: unknown, op: string, summary: string): string[] {
  const out: string[] = [];
  const rec = isRec(err) ? err : null;
  const details = rec && isRec(rec['details']) ? rec['details'] : null;
  const rawLogs = Array.isArray(rec?.['logs'])
    ? rec['logs']
    : Array.isArray(details?.['logs'])
      ? details['logs']
      : null;
  if (rawLogs) {
    for (const line of rawLogs.slice(-MAX_ERROR_LOG_LINES)) {
      if (typeof line !== 'string') continue;
      const clean = redactUpdateText(line, MAX_LOG_LINE_LEN);
      if (clean) out.push(clean);
    }
  }
  const rawMsg = err instanceof Error ? err.message : typeof rec?.['message'] === 'string' ? rec['message'] : '';
  const fullMsg = redactUpdateText(rawMsg, MAX_LOG_LINE_LEN);
  if (fullMsg && fullMsg !== summary) out.push(`[detail] ${fullMsg}`);

  const code = errCode(err);
  const st = errStatus(err);
  const cmdState = str(rec?.['commandStatus'], 32);
  const target = str(rec?.['targetActor'], 64);
  const claimedBy = str(rec?.['claimedBy'], 64);
  const waitMs = nonNegInt(rec?.['waitTimeoutMs']);
  const cmdId = str(rec?.['commandId'], 128);
  const parts = [`op=${op}`];
  if (code) parts.push(`code=${code}`);
  if (st !== null) parts.push(`status=${st}`);
  if (cmdState) parts.push(`state=${cmdState}`);
  if (target) parts.push(`target=${target}`);
  if (claimedBy) parts.push(`claimed_by=${claimedBy}`);
  if (waitMs !== null) parts.push(`timeout_ms=${waitMs}`);
  if (cmdId) parts.push(`command=${cmdId}`);
  if (parts.length > 1) out.push(`[diag] ${parts.join(' ')}`);
  if (code === 'E_COMMAND_TIMEOUT' && cmdState === 'queued') {
    out.push(`[diag] Command stayed unclaimed in status:queued; verify ${target ?? HOST_COMMAND_TARGET} is running or run \`imp upgrade\`.`);
  } else if (code === 'E_COMMAND_TIMEOUT' && cmdState && ACTIVE_COMMAND_STATUSES.has(cmdState)) {
    out.push(`[diag] Command was claimed and remained in status:${cmdState} on ${claimedBy ?? target ?? HOST_COMMAND_TARGET}; check logs or refresh before retrying.`);
  }
  return out;
}

/** Runs the `<imp-confirm-gate>`-gated Tier 3 server update flow (shared by toast & Settings panel). */
export async function runConfirmedServerUpdate(opts: {
  readonly api: Pick<VersionsApi, 'applyServerUpdate'>;
  readonly updates: UnifiedUpdateController;
  readonly mode: UpdateSourceMode;
  readonly server: {
    readonly currentVersion?: string | null;
    readonly currentRev?: string | null;
    readonly availableVersion?: string | null;
    readonly availableRev?: string | null;
    readonly sourceKind?: SourceUpdateKind | null;
    readonly summary?: string | null;
    readonly pendingChanges?: readonly PendingUpdateChange[];
    readonly totalPendingCount?: number | null;
    readonly areaCounts?: readonly PendingChangeAreaCount[];
    readonly releaseUrl?: string | null;
    readonly activeTurns?: number;
  };
  readonly approvedBy?: string | null;
  readonly confirm?: (req: UpdateConfirmRequest) => Promise<boolean>;
  readonly toasts?: WorkingToastScope;
  readonly host?: HTMLElement;
  readonly onAuthRequired?: () => void;
  readonly signal?: AbortSignal;
  /** Optional longer-lived signal for polling after confirmation (defaults to `signal`). */
  readonly applySignal?: AbortSignal;
}): Promise<boolean> {
  const runSig = opts.applySignal ?? opts.signal;
  if (!opts.api.applyServerUpdate || opts.signal?.aborted || runSig?.aborted) return false;
  const req: UpdateConfirmRequest = {
    ...buildServerUpdateConfirmRequest({ mode: opts.mode, ...opts.server }),
    ...(opts.host ? { host: opts.host } : {}),
    ...(opts.signal ? { signal: opts.signal } : {}),
  };
  const ok = await (opts.confirm ?? openUpdateConfirmGate)(req);
  if (!ok || opts.signal?.aborted || runSig?.aborted) return false;
  const targetRev = opts.server.availableRev ?? opts.server.availableVersion ?? null;
  const runId = `ui-${Date.now()}`;
  const clearAbortedRun = (): void => {
    const cur = opts.updates.state.peek();
    if (cur.activeRun?.runId === runId && !cur.reconnecting) {
      opts.updates.handleEvent('upgrade_deferred', {});
    }
  };
  opts.updates.setError(null);
  opts.updates.handleStageEvent({
    run_id: runId,
    stage: 'staging',
    message: targetRev ? `Starting server update to ${shortUpdateRev(targetRev)}` : 'Starting server update',
  });
  const wt = opts.toasts?.open('Staging server update\u2026') ?? null;
  try {
    const res = await opts.api.applyServerUpdate({
      targetRev,
      force: false,
      mode: opts.mode,
      expectedVersion: opts.server.availableVersion ?? null,
      approvedBy: opts.approvedBy ?? null,
      onProgress: (info) => {
        if (runSig?.aborted) return;
        const who = info.claimedBy ?? HOST_COMMAND_TARGET;
        const nextStage: UpdateStageKind = opts.mode === 'source_checkout' && info.status === 'running'
          ? 'building'
          : 'staging';
        const message = info.status === 'running'
          ? (opts.mode === 'source_checkout'
            ? `Building server update on ${who}\u2026`
            : `Downloading and staging server update on ${who}\u2026`)
          : `Update claimed by ${who}\u2026`;
        opts.updates.handleStageEvent({ run_id: runId, stage: nextStage, message });
      },
    }, runSig);
    if (runSig?.aborted) { clearAbortedRun(); opts.toasts?.dismiss(wt); return false; }
    const restarting = isRec(res) && res['restarting'] === true;
    const restartRequired = !restarting && isRec(res) && res['restart_required'] === true;
    if (isRec(res) && res['ok'] === false) {
      const msg = cleanStr(res['error'], 280) ?? 'Server update failed.';
      opts.updates.handleEvent('upgrade_failed', { error: msg, logs: res['logs'] });
      opts.toasts?.settle(wt, { title: 'Server update failed', description: msg, tone: 'danger', durationMs: 5000 });
      return false;
    }
    const report = isRec(res) && isRec(res['report']) ? res['report'] : null;
    if (report && report['deferred_busy'] === true) {
      const busy = Array.isArray(report['busy_agents'])
        ? report['busy_agents'].map((a) => cleanStr(a, 64)).filter((a): a is string => Boolean(a)).slice(0, 5)
        : [];
      const desc = busy.length
        ? `Deferred while agents are busy (${busy.join(', ')}). Retry once idle.`
        : 'Deferred while agents are busy. Retry once idle.';
      opts.updates.handleEvent('upgrade_deferred', { message: desc, ...(isRec(res) && Array.isArray(res['logs']) ? { logs: res['logs'] } : {}) });
      opts.toasts?.settle(wt, { title: 'Server update deferred', description: desc, tone: 'warn', durationMs: 5000 });
      return false;
    }
    opts.updates.handleEvent('upgrade_done', { restarting, ...(isRec(res) && Array.isArray(res['logs']) ? { logs: res['logs'] } : {}) });
    opts.toasts?.settle(wt, restarting
      ? { title: UPDATE_RECONNECTING_LABEL, tone: 'warn', durationMs: 4000 }
      : restartRequired
        ? { title: 'Server update installed', description: 'Restart the server to load the new version.', tone: 'ok', durationMs: 5000 }
        : { title: 'Server update complete', tone: 'ok', durationMs: 3000 });
    return true;
  } catch (err) {
    if (runSig?.aborted) { clearAbortedRun(); opts.toasts?.dismiss(wt); return false; }
    const info = classifyUpdateError(err, 'Server update failed');
    if (info.status === 401) {
      opts.updates.handleEvent('upgrade_failed', { error: 'Authentication required.', logs: extractUpdateErrorLogs(err, 'upgrade.apply', 'Authentication required.') });
      opts.toasts?.dismiss(wt);
      opts.onAuthRequired?.();
      return false;
    }
    if (info.status === 409) {
      opts.updates.appendLog(`[staging] ${info.detail}`, 'staging', runId);
    } else {
      opts.updates.handleEvent('upgrade_failed', {
        error: info.detail,
        logs: extractUpdateErrorLogs(err, 'upgrade.apply', info.detail),
        ...(info.stillRunning ? { still_running: true } : {}),
      });
    }
    opts.toasts?.settle(wt, { title: info.title, description: info.detail, tone: info.tone, durationMs: 5000 });
    return false;
  }
}

/** Runs the `<imp-confirm-gate>`-gated Tier 2 package update flow (shared by toast & Settings panel). */
export async function runConfirmedPackageUpdate(opts: {
  readonly api: Pick<VersionsApi, 'applyPackageUpdate'>;
  readonly updates: UnifiedUpdateController;
  readonly pkg: {
    readonly name: string;
    readonly label?: string | null;
    readonly version?: string | null;
    readonly availableVersion?: string | null;
    readonly reloadTier?: UpdateInvasivenessTier;
    readonly summary?: string | null;
  };
  readonly approvedBy?: string | null;
  readonly confirm?: (req: UpdateConfirmRequest) => Promise<boolean>;
  readonly toasts?: WorkingToastScope;
  readonly host?: HTMLElement;
  readonly onAuthRequired?: () => void;
  readonly signal?: AbortSignal;
}): Promise<boolean> {
  if (!opts.api.applyPackageUpdate || opts.signal?.aborted) return false;
  const tier = opts.pkg.reloadTier ?? 'package_slot_reload';
  const titleName = opts.pkg.label ?? opts.pkg.name;
  if (tier !== 'seamless_ui_reload') {
    const cur = opts.pkg.version ?? 'current';
    const next = opts.pkg.availableVersion ?? 'latest';
    const impact = tier === 'invasive_server_restart'
      ? 'Requires a core rebuild and brief server restart.'
      : `Drains in-flight calls and hot-reloads only the ${opts.pkg.name} package slot; the server stays up.`;
    const ok = await (opts.confirm ?? openUpdateConfirmGate)({
      title: `Update ${titleName}`,
      description: `Update ${cur} \u2192 ${next}. ${impact}`,
      confirmLabel: 'Update Package',
      cancelLabel: 'Cancel',
      tone: 'warn',
      ...(opts.host ? { host: opts.host } : {}),
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    if (!ok || opts.signal?.aborted) return false;
  }
  const wt = opts.toasts?.open(`Updating ${titleName}\u2026`) ?? null;
  try {
    await opts.api.applyPackageUpdate({
      name: opts.pkg.name,
      targetVersion: opts.pkg.availableVersion ?? null,
      reloadTier: tier,
      approvedBy: opts.approvedBy ?? null,
    }, opts.signal);
    if (opts.signal?.aborted) { opts.toasts?.dismiss(wt); return false; }
    opts.updates.appendLog(`[complete] Reloaded package ${opts.pkg.name}`, 'complete', null);
    opts.toasts?.settle(wt, { title: `Updated ${titleName}`, tone: 'ok', durationMs: 3000 });
    return true;
  } catch (err) {
    if (opts.signal?.aborted) { opts.toasts?.dismiss(wt); return false; }
    const info = classifyUpdateError(err, `Could not update ${titleName}`);
    if (info.status === 401) { opts.toasts?.dismiss(wt); opts.onAuthRequired?.(); return false; }
    opts.updates.setError(info.detail);
    for (const line of extractUpdateErrorLogs(err, 'plugin.restart', info.detail)) {
      opts.updates.appendLog(line, 'failed', null);
    }
    opts.updates.appendLog(`[failed] ${opts.pkg.name}: ${info.detail}`, 'failed', null);
    opts.toasts?.settle(wt, { title: info.title, description: info.detail, tone: info.tone, durationMs: 5000 });
    return false;
  }
}

interface RowNodes {
  readonly row: ImpRow;
  readonly trail: HTMLElement;
  readonly badge: ImpBadge;
  link?: HTMLAnchorElement;
  readonly btn?: ImpButton;
  pkgBar?: HTMLDivElement;
  pkgTierBadge?: ImpBadge;
  pkgUpdateBtn?: ImpButton;
}

function syncBadge(b: ImpBadge, text: string, tone: BadgeTone, dot: boolean): void {
  if (b.tone !== tone) b.tone = tone;
  if (b.dot !== dot) b.dot = dot;
  setTxt(b, text);
}

function syncRowText(row: ImpRow, title: string, subtitle: string): void {
  if (row.title !== title) row.title = title;
  if (row.subtitle !== subtitle) row.subtitle = subtitle;
  const subEl = row.querySelector?.<HTMLElement>('[data-part="subtitle"]');
  if (subEl && subEl.title !== subtitle) subEl.title = subtitle;
}

function mkRow(doc: Document, opts: { part?: string; badgePart?: string; plugin?: string; btn?: ImpButton }): RowNodes {
  const row = doc.createElement('imp-row') as ImpRow;
  row.className = 'imp-wb-ver-row';
  if (opts.part) row.dataset['part'] = opts.part;
  if (opts.plugin) row.dataset['plugin'] = opts.plugin;
  const trail = doc.createElement('div');
  trail.dataset['slot'] = 'trailing';
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.size = 'sm';
  badge.variant = 'soft';
  if (opts.badgePart) badge.dataset['part'] = opts.badgePart;
  trail.append(badge);
  if (opts.btn) trail.append(opts.btn);
  row.append(trail);
  return { row, trail, badge, ...(opts.btn ? { btn: opts.btn } : {}) };
}

function readMeta(doc: Document, name: string): string | null {
  return str(doc.querySelector?.(`meta[name="${name}"]`)?.getAttribute('content'), 64);
}

/** Mounts the compact Versions & Updates section into `section`. */
export function mountVersionsSection(section: HTMLElement, opts: MountVersionsOptions): MountedVersionsSection {
  const doc = section.ownerDocument;
  defineBadge();
  defineButton();
  defineCallout();
  defineIcon();
  defineRow();
  defineSection();
  ensureStyles(doc);

  const nowFn = opts.config.now ?? (() => Date.now());
  const isOwnerNow = (): boolean => (opts.config.isOwner ? opts.config.isOwner() : opts.isOwner ? opts.isOwner() : true);
  const toasts = opts.toasts ?? createWorkingToasts(doc, opts.signal);
  const metaBuild = readMeta(doc, 'imp-ui-build-id');
  const metaManifest = readMeta(doc, 'imp-asset-manifest');
  const getLoadedUi = (): string | null => opts.config.getLoadedUiVersion?.() ?? metaBuild ?? metaManifest;
  const updates = opts.config.updates ?? opts.config.getUpdates?.() ?? createUnifiedUpdateController({
    getLoadedUiBuildId: getLoadedUi,
    isOffline: opts.isOffline,
    isOwner: isOwnerNow,
    isReadOnly: opts.isReadOnly,
    now: nowFn,
  });

  const mkBtn = (label: string, variant: ImpButton['variant'], action: string): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.size = 'sm';
    b.variant = variant;
    b.dataset['action'] = action;
    b.textContent = label;
    return b;
  };
  const mkBadge = (part?: string): ImpBadge => {
    const b = doc.createElement('imp-badge') as ImpBadge;
    b.size = 'sm';
    b.variant = 'soft';
    if (part) b.dataset['part'] = part;
    return b;
  };

  section.className = 'imp-wb-settings-cat imp-wb-ver';
  delete section.dataset['category'];
  section.dataset['part'] = 'versions-updates';
  section.dataset['sectionId'] = VERSIONS_SECTION_ID;
  section.dataset['near'] = 'true';

  const head = doc.createElement('div');
  head.className = 'imp-wb-ver-head';
  const lastCheckedEl = doc.createElement('span');
  lastCheckedEl.className = 'imp-wb-ver-checked';
  lastCheckedEl.dataset['part'] = 'last-checked';
  lastCheckedEl.hidden = true;
  const checkBtn = mkBtn('Check Now', 'ghost', 'check-updates');
  const checkIcon = doc.createElement('imp-icon') as ImpIcon;
  checkIcon.name = 'refresh-cw';
  checkIcon.size = 'sm';
  checkIcon.dataset['slot'] = 'leading';
  checkIcon.dataset['part'] = 'update-refresh-icon';
  checkIcon.setAttribute('aria-hidden', 'true');
  checkBtn.append(checkIcon);
  if (!opts.container) {
    const title = doc.createElement('h2');
    title.className = 'imp-wb-settings-cat-title';
    title.textContent = 'Versions & Updates';
    head.append(title);
  }
  head.append(lastCheckedEl, checkBtn);

  // Subtle inline reconnecting pill during server drain/swap/restart (hidden when idle -> 0px CLS).
  const reconnectPill = doc.createElement('div');
  reconnectPill.className = 'imp-wb-ver-pill';
  reconnectPill.dataset['part'] = 'update-reconnecting-pill';
  reconnectPill.setAttribute('role', 'status');
  reconnectPill.setAttribute('aria-live', 'polite');
  reconnectPill.hidden = true;
  const pillDot = doc.createElement('span');
  pillDot.className = 'imp-wb-ver-pill-dot';
  pillDot.setAttribute('aria-hidden', 'true');
  const pillText = doc.createElement('span');
  pillText.className = 'imp-wb-ver-pill-text';
  pillText.textContent = UPDATE_RECONNECTING_LABEL;
  reconnectPill.append(pillDot, pillText);

  // Automatic LKG rollback alert banner (`attention:update_rolled_back`).
  const rbBanner = doc.createElement('imp-callout') as ImpCallout;
  rbBanner.className = 'imp-wb-ver-banner';
  rbBanner.tone = 'danger';
  rbBanner.dataset['part'] = 'update-rollback-banner';
  rbBanner.dataset['attention'] = UPDATE_ROLLED_BACK_ATTENTION;
  rbBanner.hidden = true;
  const rbBody = doc.createElement('div');
  rbBody.className = 'imp-wb-ver-banner-body';
  const rbMsg = doc.createElement('p');
  rbMsg.className = 'imp-wb-ver-banner-msg';
  rbMsg.dataset['part'] = 'update-rollback-message';
  const rbActs = doc.createElement('div');
  rbActs.className = 'imp-wb-ver-banner-acts';
  const rbRetryBtn = mkBtn('Retry', 'secondary', 'retry-server-update');
  const rbLogsBtn = mkBtn('View Logs', 'ghost', 'view-rollback-logs');
  rbLogsBtn.setAttribute('aria-expanded', 'false');
  const rbDismissBtn = mkBtn('Dismiss', 'ghost', 'dismiss-rollback-alert');
  rbActs.append(rbRetryBtn, rbLogsBtn, rbDismissBtn);
  rbBody.append(rbMsg, rbActs);
  rbBanner.append(rbBody);

  // Prior failed update callout.
  const errBanner = doc.createElement('imp-callout') as ImpCallout;
  errBanner.className = 'imp-wb-ver-banner';
  errBanner.tone = 'danger';
  errBanner.title = 'Update failed';
  errBanner.dataset['part'] = 'update-error-banner';
  errBanner.hidden = true;
  const errBody = doc.createElement('div');
  errBody.className = 'imp-wb-ver-banner-body';
  const errMsgEl = doc.createElement('p');
  errMsgEl.className = 'imp-wb-ver-banner-msg';
  errMsgEl.dataset['part'] = 'update-error-message';
  const errActs = doc.createElement('div');
  errActs.className = 'imp-wb-ver-banner-acts';
  const errRetryBtn = mkBtn('Retry', 'secondary', 'retry-failed-update');
  const errLogsBtn = mkBtn('View Logs', 'ghost', 'view-error-logs');
  errLogsBtn.setAttribute('aria-expanded', 'false');
  errActs.append(errRetryBtn, errLogsBtn);
  errBody.append(errMsgEl, errActs);
  errBanner.append(errBody);

  const reloadBtn = mkBtn('Update UI', 'secondary', 'reload-ui-version');
  reloadBtn.hidden = true;

  const srv = mkRow(doc, { part: 'version-server', badgePart: 'version-server-badge' });
  const srvDelta = createUpdateDeltaView(doc, { showHeader: true, part: 'version-server-delta', signal: opts.signal });

  // Server action/metadata strip (hidden when no catalog update, apply/rollback action, or logs -> 0px CLS).
  const srvBar = doc.createElement('div');
  srvBar.className = 'imp-wb-ver-bar';
  srvBar.dataset['part'] = 'version-server-actions';
  srvBar.hidden = true;
  const srvMeta = doc.createElement('div');
  srvMeta.className = 'imp-wb-ver-bar-meta';
  const srvChannelBadge = mkBadge('version-server-channel');
  const srvInvasiveBadge = mkBadge('version-server-invasiveness');
  syncBadge(srvInvasiveBadge, 'Restarts server', 'warn', false);
  const srvNote = doc.createElement('span');
  srvNote.className = 'imp-wb-ver-note';
  srvNote.dataset['part'] = 'version-server-note';
  const srvLink = doc.createElement('a');
  srvLink.className = 'imp-wb-ver-link';
  srvLink.dataset['part'] = 'server-release-link';
  srvLink.target = '_blank';
  srvLink.rel = 'noopener noreferrer';
  srvLink.textContent = 'Notes';
  srvLink.setAttribute('aria-label', 'Server release notes');
  srvLink.hidden = true;
  srvMeta.append(srvChannelBadge, srvInvasiveBadge, srvNote);
  const srvBtns = doc.createElement('div');
  srvBtns.className = 'imp-wb-ver-bar-btns';
  const logsToggleBtn = mkBtn('View Logs', 'ghost', 'toggle-update-logs');
  logsToggleBtn.setAttribute('aria-expanded', 'false');
  logsToggleBtn.hidden = true;
  const rollbackBtn = mkBtn('Rollback to LKG', 'secondary', 'rollback-lkg');
  rollbackBtn.hidden = true;
  const applySrvBtn = mkBtn('Rebuild & Restart Server', 'primary', 'apply-server-update');
  applySrvBtn.hidden = true;
  srvBtns.append(srvLink, logsToggleBtn, rollbackBtn, applySrvBtn);
  srvBar.append(srvMeta, srvBtns);

  // Live 4-phase progress stepper + collapsible redacted log drawer.
  const progressDrawer = doc.createElement('div');
  progressDrawer.className = 'imp-wb-ver-progress';
  progressDrawer.dataset['part'] = 'update-progress-drawer';
  progressDrawer.hidden = true;
  const stepper = doc.createElement('ol');
  stepper.className = 'imp-wb-ver-stepper';
  stepper.dataset['part'] = 'update-phase-stepper';
  stepper.setAttribute('aria-label', 'Update progress');
  const stepEls = UPDATE_PHASES.map((ph, idx) => {
    const li = doc.createElement('li');
    li.className = 'imp-wb-ver-step';
    li.dataset['phase'] = ph.id;
    li.dataset['state'] = 'pending';
    li.textContent = `${idx + 1}. ${ph.label}`;
    stepper.append(li);
    return li;
  });
  const logOut = doc.createElement('pre');
  logOut.className = 'imp-wb-ver-logs';
  logOut.dataset['part'] = 'update-log-output';
  logOut.setAttribute('role', 'log');
  logOut.setAttribute('aria-live', 'polite');
  logOut.tabIndex = -1;
  const logDisc = doc.createElement('imp-section') as ImpSection;
  logDisc.className = 'imp-wb-ver-log-disc';
  logDisc.dataset['part'] = 'update-log-disclosure';
  logDisc.title = 'Update logs (0)';
  logDisc.append(logOut);
  progressDrawer.append(stepper, logDisc);

  const ui = mkRow(doc, { part: 'version-ui', badgePart: 'version-ui-badge', btn: reloadBtn });
  const updList = doc.createElement('div');
  updList.className = 'imp-wb-ver-updates';
  updList.dataset['part'] = 'version-plugin-updates';
  updList.hidden = true;

  const othList = doc.createElement('div');
  othList.className = 'imp-wb-ver-others';
  othList.dataset['part'] = 'version-plugins-list';
  const disc = doc.createElement('imp-section') as ImpSection;
  disc.className = 'imp-wb-ver-disc';
  disc.dataset['part'] = 'version-plugins-disclosure';
  disc.lazy = true;
  disc.sticky = true;
  const discBadge = mkBadge('version-plugins-badge');
  discBadge.dataset['slot'] = 'actions';
  disc.append(discBadge);

  const list = doc.createElement('div');
  list.className = 'imp-wb-ver-list';
  list.append(srv.row, srvDelta.el, srvBar, progressDrawer, ui.row, updList, disc);
  (opts.container ?? section).replaceChildren(head, reconnectPill, rbBanner, errBanner, list);

  let snapshot = parseVersionPayload(opts.config.peekCached?.());
  let hasLive = false;
  let loadError = false;
  let authCleared = false;
  let checking = false;
  let reloading = false;
  let applyingServer = false;
  let rollingBack = false;
  const applyingPkgs = new Set<string>();
  let userDiscOpen = false;
  let discMounted = false;
  let logsOpen = false;
  let logsFetchInflight = false;
  let lastHidden = section.hidden;
  let lastOther: readonly PluginVersionEntry[] = [];
  let inflight: Promise<number | null> | null = null;
  let fetchGen = 0;
  const updRows = new Map<string, RowNodes>();
  const othRows = new Map<string, RowNodes>();

  const effectiveSnapshot = (): VersionSnapshot | null => {
    const us = updates.state.peek();
    return mergeCatalogIntoSnapshot(snapshot, us.catalog ?? snapshot?.catalog ?? null);
  };

  const syncPluginList = (
    host: HTMLElement,
    pool: Map<string, RowNodes>,
    items: readonly PluginVersionEntry[],
    allowActions: boolean,
    canMutate: boolean,
    off: boolean,
  ): void => {
    const keep = new Set<string>();
    const ordered: HTMLElement[] = [];
    for (const p of items) {
      keep.add(p.name);
      let n = pool.get(p.name);
      if (!n) {
        n = mkRow(doc, { plugin: p.name });
        pool.set(p.name, n);
      }
      n.row.dataset['enabled'] = p.enabled ? 'true' : 'false';
      n.row.dataset['status'] = p.status;
      let sub = p.version ?? MISSING_VALUE;
      if (p.updateAvailable && p.availableVersion) sub = `${sub} \u2192 ${p.availableVersion}`;
      if (p.summary) sub = `${sub} \u00b7 ${p.summary}`;
      syncRowText(n.row, p.label ?? p.name, sub);
      const spec = p.enabled ? badgeForState(p.status, 'Installed') : { badge: 'Disabled', tone: 'neutral' as BadgeTone, dot: false };
      syncBadge(n.badge, spec.badge, spec.tone, spec.dot);
      if (p.releaseUrl) {
        if (!n.link) {
          const a = doc.createElement('a');
          a.className = 'imp-wb-ver-link';
          a.dataset['part'] = 'release-link';
          a.target = '_blank';
          a.rel = 'noopener noreferrer';
          a.textContent = 'Notes';
          n.trail.append(a);
          n.link = a;
        }
        if (n.link.href !== p.releaseUrl) n.link.href = p.releaseUrl;
        n.link.setAttribute('aria-label', `${p.label ?? p.name} release notes`);
      } else if (n.link) {
        n.link.remove();
        delete n.link;
      }
      ordered.push(n.row);

      const showPkgBtn = allowActions && p.enabled && p.updateAvailable && canMutate && Boolean(opts.api.applyPackageUpdate);
      const showPkgBar = allowActions && p.enabled && p.updateAvailable && (showPkgBtn || p.reloadTier !== undefined);
      if (showPkgBar) {
        if (!n.pkgBar) {
          const bar = doc.createElement('div');
          bar.className = 'imp-wb-ver-bar';
          bar.dataset['part'] = 'package-update-actions';
          bar.dataset['package'] = p.name;
          const meta = doc.createElement('div');
          meta.className = 'imp-wb-ver-bar-meta';
          const tb = mkBadge('package-reload-tier');
          meta.append(tb);
          const btns = doc.createElement('div');
          btns.className = 'imp-wb-ver-bar-btns';
          const ub = mkBtn('Update Package', 'secondary', 'update-package');
          ub.dataset['package'] = p.name;
          const pkgName = p.name;
          ub.addEventListener('click', () => { void applyPackageUpdate(pkgName); }, { signal: opts.signal });
          btns.append(ub);
          bar.append(meta, btns);
          n.pkgBar = bar;
          n.pkgTierBadge = tb;
          n.pkgUpdateBtn = ub;
        }
        const tier = p.reloadTier ?? 'package_slot_reload';
        syncBadge(
          n.pkgTierBadge!,
          formatReloadTierLabel(tier),
          tier === 'invasive_server_restart' ? 'warn' : 'neutral',
          false,
        );
        const busy = applyingPkgs.has(p.name);
        n.pkgUpdateBtn!.hidden = !showPkgBtn;
        n.pkgUpdateBtn!.disabled = off || busy;
        n.pkgUpdateBtn!.title = off ? OFFLINE_MSG : '';
        if (busy) n.pkgUpdateBtn!.setAttribute('aria-busy', 'true');
        else n.pkgUpdateBtn!.removeAttribute('aria-busy');
        ordered.push(n.pkgBar);
      } else if (n.pkgBar) {
        n.pkgBar.remove();
      }
    }
    for (const [k, n] of pool) {
      if (!keep.has(k)) { n.row.remove(); n.pkgBar?.remove(); pool.delete(k); }
    }
    for (let i = 0; i < ordered.length; i++) {
      const r = ordered[i]!;
      if (host.children[i] !== r) host.insertBefore(r, host.children[i] ?? null);
    }
  };

  disc.renderBody = () => {
    discMounted = true;
    syncPluginList(othList, othRows, lastOther, false, false, opts.isOffline());
    return othList;
  };
  disc.addEventListener('imp-open-change', (ev: Event) => {
    const open = (ev as CustomEvent<{ open?: boolean }>).detail?.open;
    if (typeof open === 'boolean') userDiscOpen = open;
  }, { signal: opts.signal });
  const syncLogBtns = (open: boolean): void => {
    const exp = open ? 'true' : 'false';
    const label = open ? 'Hide Logs' : 'View Logs';
    for (const btn of [logsToggleBtn, errLogsBtn, rbLogsBtn]) {
      btn.setAttribute('aria-expanded', exp);
      setTxt(btn, label);
    }
  };

  logDisc.addEventListener('imp-open-change', (ev: Event) => {
    const open = (ev as CustomEvent<{ open?: boolean }>).detail?.open;
    if (typeof open === 'boolean') {
      logsOpen = open;
      syncLogBtns(open);
    }
  }, { signal: opts.signal });

  const project = (): VersionsView => {
    const sw = opts.config.swState?.peek();
    const ios = opts.config.iosShellState?.peek();
    const us = updates.state.peek();
    const effSnap = effectiveSnapshot();
    return computeVersionsView({
      snapshot: effSnap,
      snapshotLive: hasLive || us.catalog !== null,
      loadedUiVersion: getLoadedUi(),
      loadedManifestHash: opts.config.loadedManifestHash ?? metaManifest,
      updateAvailable: opts.config.updateAvailable?.peek() ?? us.uiBuildId ?? null,
      swReadyVersion: opts.config.getStagedUiVersion?.() ?? (sw?.phase === 'ready' ? sw.uiVersion : null),
      iosReadyVersion: ios?.phase === 'ready' ? ios.warmedUiVersion : null,
      offline: opts.isOffline(),
      loadError,
      readOnly: opts.isReadOnly(),
    });
  };

  let lastSumKey = '';
  const emitSummary = (view: VersionsView): void => {
    if (!opts.onSummaryChange) return;
    const plugins = view.updatedPlugins.length + view.otherPlugins.length;
    const k = `${view.loaded ? 1 : 0}:${view.totalUpdates}:${plugins}`;
    if (k === lastSumKey) return;
    lastSumKey = k;
    opts.onSummaryChange({ loaded: view.loaded, totalUpdates: view.totalUpdates, plugins });
  };

  const sync = (): void => {
    if (opts.signal.aborted) return;
    const off = opts.isOffline();
    const us = updates.state.peek();
    const effSnap = effectiveSnapshot();
    const cat = effSnap?.catalog ?? null;
    const su = effSnap?.serverUpdate ?? null;
    const view = project();
    const canMutate = isOwnerNow() && !view.readOnly;
    const { query, modifiedOnly, section: secFilter } = opts.getFilter();
    const f = filterVersionsView(view, query, modifiedOnly, secFilter);
    section.hidden = !f.visible;
    section.dataset['readOnly'] = view.readOnly ? 'true' : 'false';
    emitSummary(view);
    if (section.hidden !== lastHidden) {
      lastHidden = section.hidden;
      opts.onVisibilityChange?.();
    }
    if (!f.visible || (opts.isExpanded && !opts.isExpanded())) return;

    const checkedAt = effSnap?.checkedAtMs ?? null;
    if (checkedAt !== null) {
      const rel = formatRelativeTime(checkedAt, { now: nowFn(), style: 'short' });
      setTxt(lastCheckedEl, `Last checked: ${rel && rel !== MISSING_VALUE ? rel : 'just now'}`);
      lastCheckedEl.hidden = false;
    } else {
      lastCheckedEl.hidden = true;
    }

    const srvWorking = us.running || us.reconnecting || (su?.status === 'updating' && !off);
    const refreshBusy = checking || srvWorking;
    checkBtn.disabled = off || checking;
    if (refreshBusy) {
      if (checkBtn.dataset['spinning'] !== 'true') checkBtn.dataset['spinning'] = 'true';
      if (checkBtn.getAttribute('aria-busy') !== 'true') checkBtn.setAttribute('aria-busy', 'true');
    } else {
      delete checkBtn.dataset['spinning'];
      checkBtn.removeAttribute('aria-busy');
    }
    checkBtn.title = off
      ? OFFLINE_MSG
      : checking
        ? 'Checking for updates\u2026'
        : srvWorking
          ? 'Updating server\u2026'
          : view.readOnly
            ? 'Read-only device: refreshes live UI and cached server versions.'
            : '';
    const checkLabel = checking
      ? 'Checking for updates\u2026'
      : srvWorking
        ? 'Check Now (updating server)'
        : view.readOnly
          ? 'Check Now (read-only refresh)'
          : '';
    if (checkLabel) {
      if (checkBtn.getAttribute('aria-label') !== checkLabel) checkBtn.setAttribute('aria-label', checkLabel);
    } else {
      checkBtn.removeAttribute('aria-label');
    }

    reconnectPill.hidden = !us.reconnecting;

    const mode: UpdateSourceMode = cat?.mode ?? (su?.channel === 'release' || su?.channel === 'github' ? 'release_artifact' : 'source_checkout');
    const canApplySrv = Boolean(canMutate && su?.canApply && opts.api.applyServerUpdate && !us.running);
    const showApplySrv = Boolean(canApplySrv && su?.status === 'update_available');
    const curSlot = us.currentSlot ?? effSnap?.currentSlot ?? null;
    const lkgSlot = us.lkgSlot ?? effSnap?.lkgSlot ?? null;
    const rollbackTarget = lkgSlot && lkgSlot !== curSlot ? lkgSlot : null;
    const showRollback = Boolean(canMutate && rollbackTarget && !us.running);
    const hasLogs = us.logs.length > 0;

    // Rollback alert banner (`attention:update_rolled_back`).
    const rb = us.rollbackAlert;
    rbBanner.hidden = !rb;
    if (rb) {
      if (rbBanner.title !== rb.title) rbBanner.title = rb.title;
      const parts: string[] = [];
      if (rb.failedSlot && rb.restoredSlot) parts.push(`Restored ${rb.restoredSlot} after ${rb.failedSlot} failed.`);
      else if (rb.restoredSlot) parts.push(`Restored ${rb.restoredSlot}.`);
      parts.push(rb.reason);
      if (rb.quarantined) parts.push('Failed slot quarantined.');
      setTxt(rbMsg, parts.join(' '));
      rbRetryBtn.hidden = !canApplySrv;
      rbRetryBtn.disabled = off || applyingServer;
      rbLogsBtn.hidden = false;
    }

    // Failure or still-running timeout callout (distinct from rollback banner).
    const showErr = Boolean(us.lastError && !us.running && !rb);
    const errWarn = showErr && us.lastErrorTone === 'warn';
    errBanner.hidden = !showErr;
    if (showErr && us.lastError) {
      const wantTone = errWarn ? 'warning' : 'danger';
      const wantTitle = errWarn ? 'Update still running' : 'Update failed';
      if (errBanner.tone !== wantTone) errBanner.tone = wantTone;
      if (errBanner.title !== wantTitle) errBanner.title = wantTitle;
      setTxt(errMsgEl, us.lastError);
      errRetryBtn.hidden = !canApplySrv;
      errRetryBtn.disabled = off || applyingServer;
      errLogsBtn.hidden = false;
    }
    syncLogBtns(logsOpen);

    const srvDeltaScope = f.showServer && !off && su && (su.status === 'update_available' || su.status === 'updating')
      ? buildUpdateChangeScope({
          mode,
          status: us.running ? 'updating' : su.status,
          currentVersion: su.currentVersion ?? effSnap?.serverVersion ?? null,
          currentRev: su.currentRev ?? null,
          availableVersion: su.availableVersion,
          availableRev: su.availableRev ?? null,
          sourceKind: su.sourceKind ?? null,
          summary: su.summary,
          ...(su.pendingChanges ? { pendingChanges: su.pendingChanges } : {}),
          ...(su.totalPendingCount !== undefined ? { totalPendingCount: su.totalPendingCount } : {}),
          ...(su.areaCounts ? { areaCounts: su.areaCounts } : {}),
          activeTurns: su.activeTurns ?? 0,
        })
      : null;
    srv.row.hidden = !f.showServer;
    const srvStatus: VersionRowStatus = us.running && !off ? 'updating' : view.server.status;
    srv.row.dataset['status'] = srvStatus;
    const srvRowSubtitle = srvDeltaScope
      ? (su?.currentVersion ?? effSnap?.serverVersion ?? (shortUpdateRev(su?.currentRev) || MISSING_VALUE))
      : view.server.subtitle;
    syncRowText(srv.row, 'Server', srvRowSubtitle);
    if (us.running && !off) syncBadge(srv.badge, 'Updating', 'info', true);
    else syncBadge(srv.badge, view.server.badge, view.server.tone, view.server.dot);
    srvDelta.render(srvDeltaScope);

    const showSrvCatalogMeta = Boolean(cat && (su?.status === 'update_available' || us.running));
    const showLogsBtn = us.running || hasLogs;
    const showSrvBar = f.showServer && (showApplySrv || showRollback || showSrvCatalogMeta || showLogsBtn);
    srvBar.hidden = !showSrvBar;
    if (showSrvBar) {
      srvChannelBadge.hidden = !cat;
      if (cat) syncBadge(srvChannelBadge, cat.mode === 'release_artifact' ? 'GitHub Release' : 'Git Source', 'neutral', false);
      srvInvasiveBadge.hidden = su?.status !== 'update_available';
      const notes: string[] = [];
      if (!srvDeltaScope && su?.status === 'update_available' && typeof su.activeTurns === 'number' && su.activeTurns > 0) {
        notes.push(`${su.activeTurns} active turn${su.activeTurns === 1 ? '' : 's'}`);
      }
      if (rollbackTarget) notes.push(`LKG: ${rollbackTarget}`);
      if (!canMutate && su?.status === 'update_available') notes.push('Owner required to apply');
      else if (su?.disabledReason && su.status === 'update_available' && !su.canApply) notes.push(su.disabledReason);
      setTxt(srvNote, notes.join(' \u00b7 '));
      srvNote.hidden = notes.length === 0;
      const href = safeReleaseUrl(su?.releaseUrl);
      srvLink.hidden = !href;
      if (href && srvLink.href !== href) srvLink.href = href;

      setTxt(applySrvBtn, serverUpdateActionLabel(mode));
      applySrvBtn.hidden = !showApplySrv;
      applySrvBtn.disabled = off || applyingServer || rollingBack;
      applySrvBtn.title = off ? OFFLINE_MSG : '';
      if (applyingServer) applySrvBtn.setAttribute('aria-busy', 'true');
      else applySrvBtn.removeAttribute('aria-busy');

      rollbackBtn.hidden = !showRollback;
      rollbackBtn.disabled = off || rollingBack || applyingServer;
      rollbackBtn.title = off ? OFFLINE_MSG : rollbackTarget ? `Restore last-known-good slot ${rollbackTarget}` : '';
      if (rollbackTarget) rollbackBtn.dataset['targetSlot'] = rollbackTarget;
      else delete rollbackBtn.dataset['targetSlot'];
      if (rollingBack) rollbackBtn.setAttribute('aria-busy', 'true');
      else rollbackBtn.removeAttribute('aria-busy');

      logsToggleBtn.hidden = !showLogsBtn;
    }

    const showProgress = (f.showServer && (us.running || logsOpen)) || (logsOpen && (showErr || Boolean(rb)));
    progressDrawer.hidden = !showProgress;
    if (showProgress) {
      const activeIdx = us.phase ? UPDATE_PHASES.findIndex((p) => p.id === us.phase) : -1;
      for (let i = 0; i < stepEls.length; i++) {
        const li = stepEls[i]!;
        let st: 'pending' | 'active' | 'done' | 'error' = 'pending';
        if (us.stage === 'complete') st = 'done';
        else if (us.stage === 'failed' || (showErr && !errWarn)) st = i < activeIdx ? 'done' : (i === activeIdx || (activeIdx < 0 && i === 0)) ? 'error' : 'pending';
        else if (activeIdx >= 0) st = i < activeIdx ? 'done' : i === activeIdx ? 'active' : 'pending';
        li.dataset['state'] = st;
        if (st === 'active') li.setAttribute('aria-current', 'step');
        else li.removeAttribute('aria-current');
      }
      const displayLogs = us.logs.map((l) => l.message);
      if (us.lastError && !displayLogs.some((m) => m.includes(us.lastError!))) {
        displayLogs.push(`[${us.lastErrorTone === 'warn' ? 'running' : 'failed'}] ${us.lastError}`);
      } else if (!displayLogs.length && rb) {
        displayLogs.push(`[rolling_back] ${rb.title}: ${rb.reason}`);
      }
      const logTitle = `Update logs (${displayLogs.length})`;
      if (logDisc.title !== logTitle) logDisc.title = logTitle;
      if (logDisc.open !== logsOpen) {
        logDisc.open = logsOpen;
        if (typeof CustomEvent === 'function' && typeof list.dispatchEvent === 'function') {
          list.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, detail: { open: logsOpen } }));
        }
      }
      setTxt(logOut, displayLogs.length ? displayLogs.join('\n') : 'No log output yet.');
    }

    ui.row.hidden = !f.showUi;
    ui.row.dataset['status'] = view.ui.status;
    syncRowText(ui.row, 'UI', view.ui.subtitle);
    syncBadge(ui.badge, view.ui.badge, view.ui.tone, view.ui.dot);
    reloadBtn.hidden = !view.ui.canReload;
    reloadBtn.disabled = !view.ui.reloadEnabled || reloading;
    reloadBtn.title = !view.ui.reloadEnabled && off ? (view.ui.staged ? 'Staged; reconnect to reload' : OFFLINE_MSG) : '';
    if (reloading) reloadBtn.setAttribute('aria-busy', 'true');
    else reloadBtn.removeAttribute('aria-busy');

    const showUpd = f.showPlugins && f.updatedPlugins.length > 0;
    updList.hidden = !showUpd;
    syncPluginList(updList, updRows, showUpd ? f.updatedPlugins : [], true, canMutate, off);

    lastOther = f.otherPlugins;
    const showDisc = f.showPlugins && (f.otherPlugins.length > 0 || !showUpd);
    disc.hidden = !showDisc;
    if (showDisc) {
      const n = f.otherPlugins.length;
      const u = f.updatedPlugins.length;
      const nextTitle = !view.loaded ? 'Plugins' : u > 0 ? `Other plugins (${n})` : `Plugins (${n})`;
      if (disc.title !== nextTitle) disc.title = nextTitle;
      disc.disabled = n === 0;
      if (!view.loaded) syncBadge(discBadge, off ? 'Offline' : MISSING_VALUE, 'neutral', false);
      else if (u > 0) syncBadge(discBadge, `${u} update${u === 1 ? '' : 's'} above`, 'warn', true);
      else if (n === 0) syncBadge(discBadge, 'None', 'neutral', false);
      else {
        const allOk = f.otherPlugins.every((p) => !p.enabled || p.status === 'up_to_date') && f.otherPlugins.some((p) => p.enabled);
        syncBadge(discBadge, allOk ? 'Up to date' : `${n} installed`, allOk ? 'ok' : 'neutral', allOk);
      }
      const wantOpen = n > 0 && (userDiscOpen || f.autoExpandPlugins);
      if (disc.open !== wantOpen) {
        disc.open = wantOpen;
        if (typeof CustomEvent === 'function' && typeof list.dispatchEvent === 'function') {
          list.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, detail: { open: wantOpen } }));
        }
      }
      if (discMounted) syncPluginList(othList, othRows, lastOther, false, false, off);
    }

    let seenFirst = false;
    const mark = (el: HTMLElement, vis: boolean): void => {
      if (vis && !seenFirst) { el.dataset['first'] = '1'; seenFirst = true; }
      else delete el.dataset['first'];
    };
    mark(srv.row, f.showServer);
    mark(ui.row, f.showUi);
    for (const ch of Array.from(updList.children)) mark(ch as HTMLElement, showUpd);
    mark(disc, showDisc);
  };

  const ingestRichPayload = (raw: unknown): void => {
    if (!isRec(raw)) return;
    const slots = readSlotsFromPayload(raw);
    if (slots.hasAny) updates.setSlots({ currentSlot: slots.currentSlot, lkgSlot: slots.lkgSlot });
    if (isRec(raw['maintenance'])) updates.handleMaintenance(raw['maintenance']);
    if (isRec(raw['rollback_alert'])) updates.handleRollbackAlert(raw['rollback_alert']);
    if (isRec(raw['catalog'])) updates.applyCatalog(raw['catalog']);
  };

  const fetchOnce = (force = false): Promise<number | null> => {
    if (opts.signal.aborted) return Promise.resolve(0);
    if (inflight && !force) return inflight;
    if (opts.isOffline()) { sync(); return Promise.resolve(0); }
    const gen = ++fetchGen;
    const run = (async (): Promise<number | null> => {
      try {
        const raw = await opts.api.getVersion(opts.signal);
        if (opts.signal.aborted || gen !== fetchGen) return 0;
        const parsed = parseVersionPayload(raw);
        if (!parsed) { loadError = true; return 500; }
        snapshot = parsed;
        hasLive = true;
        loadError = false;
        authCleared = false;
        ingestRichPayload(raw);
        opts.config.onVersionPayload?.(raw);
        opts.config.writeCached?.(raw);
        return null;
      } catch (err) {
        if (opts.signal.aborted || gen !== fetchGen) return 0;
        const st = errStatus(err);
        if (st === 401) { snapshot = null; hasLive = false; authCleared = true; opts.config.onAuthRequired?.(); return 401; }
        if (!opts.isOffline()) loadError = true;
        return st ?? 500;
      } finally {
        if (gen === fetchGen) {
          inflight = null;
          sync();
        }
      }
    })();
    inflight = run;
    return run;
  };

  const check = async (): Promise<void> => {
    if (checking || opts.signal.aborted) return;
    if (opts.isOffline()) {
      toasts.emit({ title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 });
      return;
    }
    checking = true;
    sync();
    const wt = toasts.open('Checking for updates\u2026');
    const effBefore = effectiveSnapshot();
    let ro = opts.isReadOnly() || effBefore?.readOnly === true;
    let checkErr: number | null = null;
    try {
      if (!ro && effBefore?.serverUpdate?.canCheck && opts.api.checkUpdates) {
        try {
          const res = await opts.api.checkUpdates(opts.signal);
          if (!opts.signal.aborted) ingestRichPayload(res);
        } catch (err) {
          const st = errStatus(err);
          if (st === 403) ro = true;
          else if (st === 401) { snapshot = null; hasLive = false; authCleared = true; opts.config.onAuthRequired?.(); checkErr = 401; }
          else checkErr = st ?? 500;
        }
      }
      const getErr = checkErr === 401 || opts.signal.aborted ? checkErr : await fetchOnce(true);
      if (opts.signal.aborted || checkErr === 401 || getErr === 401) {
        toasts.dismiss(wt);
        return;
      }
      if (getErr !== null || checkErr !== null) {
        toasts.settle(wt, { title: 'Could not check for updates', tone: 'danger', durationMs: 4500 });
        return;
      }
      const view = project();
      const effAfter = effectiveSnapshot();
      const roDesc = (ro || view.readOnly) && effAfter?.serverUpdate ? 'Read-only device; skipped upstream server check.' : undefined;
      if (view.totalUpdates > 0) {
        const n = view.totalUpdates;
        toasts.settle(wt, { title: `${n} update${n === 1 ? '' : 's'} available`, ...(roDesc ? { description: roDesc } : {}), tone: 'warn', durationMs: 4000 });
      } else if (view.server.status === 'error') {
        toasts.settle(wt, { title: 'Server update check failed', tone: 'warn', durationMs: 4000 });
      } else {
        const uncfg = view.server.status === 'unconfigured';
        const desc = roDesc ?? (uncfg ? 'No server update checker configured.' : undefined);
        toasts.settle(wt, { title: uncfg ? 'UI is up to date' : 'Everything is up to date', ...(desc ? { description: desc } : {}), tone: 'ok', durationMs: 2800 });
      }
    } finally {
      checking = false;
      sync();
    }
  };

  const applyServerUpdate = async (): Promise<boolean> => {
    if (applyingServer || rollingBack || opts.signal.aborted) return false;
    if (opts.isOffline()) { toasts.emit({ title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 }); return false; }
    const eff = effectiveSnapshot();
    const su = eff?.serverUpdate;
    if (!su || !su.canApply || !isOwnerNow() || opts.isReadOnly() || eff?.readOnly || !opts.api.applyServerUpdate) return false;
    const mode: UpdateSourceMode = eff?.catalog?.mode ?? (su.channel === 'release' || su.channel === 'github' ? 'release_artifact' : 'source_checkout');
    applyingServer = true;
    sync();
    try {
      const ok = await runConfirmedServerUpdate({
        api: opts.api,
        updates,
        mode,
        server: {
          currentVersion: su.currentVersion ?? eff?.serverVersion ?? null,
          currentRev: su.currentRev ?? null,
          availableVersion: su.availableVersion,
          availableRev: su.availableRev ?? null,
          sourceKind: su.sourceKind ?? null,
          summary: su.summary,
          ...(su.pendingChanges ? { pendingChanges: su.pendingChanges } : {}),
          ...(su.totalPendingCount !== undefined ? { totalPendingCount: su.totalPendingCount } : {}),
          ...(su.areaCounts ? { areaCounts: su.areaCounts } : {}),
          releaseUrl: su.releaseUrl ?? null,
          activeTurns: su.activeTurns ?? 0,
        },
        approvedBy: opts.config.getApprovedBy?.() ?? null,
        ...(opts.config.confirm ? { confirm: opts.config.confirm } : {}),
        toasts,
        ...(doc.body ? { host: doc.body } : {}),
        ...(opts.config.onAuthRequired ? { onAuthRequired: opts.config.onAuthRequired } : {}),
        signal: opts.signal,
        ...(opts.config.applySignal ? { applySignal: opts.config.applySignal } : {}),
      });
      if (ok && !updates.state.peek().reconnecting && !opts.signal.aborted) void fetchOnce(true);
      return ok;
    } finally {
      applyingServer = false;
      sync();
    }
  };

  const applyPackageUpdate = async (name: string): Promise<boolean> => {
    if (applyingPkgs.has(name) || opts.signal.aborted) return false;
    if (opts.isOffline()) { toasts.emit({ title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 }); return false; }
    const eff = effectiveSnapshot();
    const pkg = eff?.plugins.find((p) => p.name === name && p.enabled && p.updateAvailable);
    if (!pkg || !isOwnerNow() || opts.isReadOnly() || eff?.readOnly || !opts.api.applyPackageUpdate) return false;
    applyingPkgs.add(name);
    sync();
    try {
      const ok = await runConfirmedPackageUpdate({
        api: opts.api,
        updates,
        pkg,
        approvedBy: opts.config.getApprovedBy?.() ?? null,
        ...(opts.config.confirm ? { confirm: opts.config.confirm } : {}),
        toasts,
        ...(doc.body ? { host: doc.body } : {}),
        ...(opts.config.onAuthRequired ? { onAuthRequired: opts.config.onAuthRequired } : {}),
        signal: opts.signal,
      });
      if (ok && !opts.signal.aborted) void fetchOnce(true);
      return ok;
    } finally {
      applyingPkgs.delete(name);
      sync();
    }
  };

  const rollbackToLkg = async (): Promise<boolean> => {
    if (rollingBack || applyingServer || opts.signal.aborted) return false;
    if (opts.isOffline()) { toasts.emit({ title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 }); return false; }
    const us = updates.state.peek();
    const eff = effectiveSnapshot();
    const curSlot = us.currentSlot ?? eff?.currentSlot ?? null;
    const lkgSlot = us.lkgSlot ?? eff?.lkgSlot ?? null;
    const targetSlot = lkgSlot && lkgSlot !== curSlot ? lkgSlot : null;
    if (!targetSlot || !isOwnerNow() || opts.isReadOnly() || eff?.readOnly) return false;
    rollingBack = true;
    sync();
    try {
      const ok = await (opts.config.confirm ?? openUpdateConfirmGate)({
        title: 'Rollback to LKG',
        description: `Restore last-known-good slot ${targetSlot}${curSlot ? ` (replacing ${curSlot})` : ''}. Active turns pause briefly while the server restarts.`,
        confirmLabel: 'Rollback to LKG',
        cancelLabel: 'Cancel',
        tone: 'danger',
        ...(doc.body ? { host: doc.body } : {}),
        signal: opts.signal,
      });
      if (!ok || opts.signal.aborted) return false;
      if (!opts.api.rollbackToLkg) {
        updates.setError(ROLLBACK_CLI_HINT);
        toasts.emit({ title: 'Manual rollback required', description: ROLLBACK_CLI_HINT, tone: 'warn', durationMs: 5000 });
        return false;
      }
      const wt = toasts.open(`Rolling back to ${targetSlot}\u2026`);
      updates.handleStageEvent({ run_id: `rb-${Date.now()}`, stage: 'rolling_back', slot_id: targetSlot, message: `Rolling back to LKG slot ${targetSlot}` });
      try {
        const res = await opts.api.rollbackToLkg({ targetSlot, approvedBy: opts.config.getApprovedBy?.() ?? null }, opts.signal);
        if (opts.signal.aborted) { toasts.dismiss(wt); return false; }
        const restarting = isRec(res) && res['restarting'] === true;
        updates.handleEvent('upgrade_done', { restarting });
        toasts.settle(wt, restarting
          ? { title: UPDATE_RECONNECTING_LABEL, tone: 'warn', durationMs: 4000 }
          : { title: `Rolled back to ${targetSlot}`, tone: 'ok', durationMs: 3500 });
        if (!restarting) void fetchOnce(true);
        return true;
      } catch (err) {
        if (opts.signal.aborted) { toasts.dismiss(wt); return false; }
        const info = classifyUpdateError(err, 'Rollback failed', true);
        if (info.status === 401) {
          updates.handleEvent('upgrade_failed', { error: 'Authentication required.', logs: extractUpdateErrorLogs(err, 'upgrade.rollback', 'Authentication required.') });
          toasts.dismiss(wt);
          opts.config.onAuthRequired?.();
          return false;
        }
        updates.handleEvent('upgrade_failed', { error: info.detail, logs: extractUpdateErrorLogs(err, 'upgrade.rollback', info.detail) });
        toasts.settle(wt, { title: info.title, description: info.detail, tone: info.tone, durationMs: 5000 });
        return false;
      }
    } finally {
      rollingBack = false;
      sync();
    }
  };

  const revealLogOutput = (): void => {
    if (opts.signal.aborted || !logsOpen || progressDrawer.hidden) return;
    logOut.scrollIntoView?.({ block: 'nearest', inline: 'nearest', behavior: 'auto' });
    logOut.focus?.({ preventScroll: true });
  };

  const appendServerLogTail = (raw: unknown): boolean => {
    if (!isRec(raw) || !Array.isArray(raw['logs'])) return false;
    const seen = new Set(updates.state.peek().logs.map((l) => l.message));
    let added = false;
    for (const line of raw['logs'].slice(-MAX_ERROR_LOG_LINES)) {
      if (typeof line !== 'string') continue;
      const clean = redactUpdateText(line, MAX_LOG_LINE_LEN);
      if (!clean || seen.has(clean)) continue;
      seen.add(clean);
      updates.appendLog(clean, null, null);
      added = true;
    }
    return added;
  };

  const openLogs = (open = true): void => {
    logsOpen = open;
    sync();
    if (!open || opts.signal.aborted) return;
    revealLogOutput();
    // Re-run once after the <imp-section> panel lays out at 1fr so mobile viewports scroll past the fold.
    doc.defaultView?.requestAnimationFrame?.(() => { revealLogOutput(); });
    const us = updates.state.peek();
    if ((us.lastError || us.rollbackAlert) && opts.api.getUpdateLogs && !logsFetchInflight && !opts.isOffline() && !opts.isReadOnly()) {
      logsFetchInflight = true;
      void opts.api.getUpdateLogs(opts.signal).then(
        (raw) => {
          if (opts.signal.aborted) return;
          if (appendServerLogTail(raw) && logsOpen) {
            doc.defaultView?.requestAnimationFrame?.(() => {
              if (!opts.signal.aborted && logsOpen && !progressDrawer.hidden) {
                logOut.scrollIntoView?.({ block: 'nearest', inline: 'nearest', behavior: 'auto' });
              }
            });
          }
        },
        () => undefined,
      ).finally(() => { logsFetchInflight = false; });
    }
  };

  const bindLogToggle = (btn: ImpButton): void => {
    btn.addEventListener('click', () => { openLogs(!logsOpen); }, { signal: opts.signal });
    btn.addEventListener('imp-action', (ev: Event) => {
      if ((ev as CustomEvent<{ modality?: string }>).detail?.modality === 'keyboard') openLogs(!logsOpen);
    }, { signal: opts.signal });
  };

  checkBtn.addEventListener('click', () => { void check(); }, { signal: opts.signal });
  applySrvBtn.addEventListener('click', () => { void applyServerUpdate(); }, { signal: opts.signal });
  rbRetryBtn.addEventListener('click', () => { void applyServerUpdate(); }, { signal: opts.signal });
  errRetryBtn.addEventListener('click', () => { void applyServerUpdate(); }, { signal: opts.signal });
  rollbackBtn.addEventListener('click', () => { void rollbackToLkg(); }, { signal: opts.signal });
  bindLogToggle(logsToggleBtn);
  bindLogToggle(rbLogsBtn);
  bindLogToggle(errLogsBtn);
  rbDismissBtn.addEventListener('click', () => { updates.dismissRollbackAlert(); }, { signal: opts.signal });
  reloadBtn.addEventListener('click', () => {
    if (reloading || opts.signal.aborted || !project().ui.reloadEnabled) return;
    reloading = true;
    sync();
    const wt = toasts.open('Reloading UI\u2026');
    const doReload = opts.config.reloadUi ?? (async () => { doc.defaultView?.location.reload(); });
    void doReload().then(
      (ok) => {
        reloading = false;
        if (ok === false) toasts.settle(wt, { title: OFFLINE_MSG, tone: 'warn', durationMs: 2600 });
        else toasts.dismiss(wt);
        sync();
      },
      () => { reloading = false; toasts.settle(wt, { title: 'Could not reload UI', tone: 'danger', durationMs: 4500 }); sync(); },
    );
  }, { signal: opts.signal });

  let booted = false;
  const stopSig = effect(() => {
    void opts.config.updateAvailable?.value;
    void opts.config.swState?.value;
    void opts.config.iosShellState?.value;
    void updates.state.value;
    if (!booted) { booted = true; return; }
    untrack(sync);
  });
  opts.signal.addEventListener('abort', () => { stopSig(); }, { once: true });

  sync();
  if (!snapshot && opts.config.readCached) {
    void opts.config.readCached().then((raw) => {
      if (opts.signal.aborted || hasLive || snapshot || authCleared) return;
      const parsed = parseVersionPayload(raw);
      if (parsed) { snapshot = parsed; sync(); }
    }).catch(() => undefined);
  }
  if (!opts.isOffline()) void fetchOnce(false);

  return {
    sync,
    refresh: async (force) => { await fetchOnce(force); },
    check,
    applyServerUpdate,
    applyPackageUpdate,
    rollbackToLkg,
    openLogs,
    updates,
  };
}
