// Headless Zone A companion shell controller (specs/mobile-native.md).
// Owns cold-boot routing, mandatory origin confirmation, spoofed-ID fail-closed guards,
// single-attempt loop-free offline fallback, and UI bundle updates.

import {
  DEFAULT_PROBE_TIMEOUT_MS,
  DEVICE_PAIR_DISABLED_HINT,
  type DiscoveryHandshake,
  type NormalizedServerUrl,
  type ProtocolCompatibility,
  evaluateProtocolCompatibility,
  isTailscaleHostKind,
  normalizeServerUrl,
  resolveTailscaleHint,
  scrubPairingSecrets,
  scrubPairingUrl,
} from './discovery.js';
import {
  type InstanceOpenResult,
  type InstanceRoute,
  type PostWakeItemSummary,
  type StorageLike,
  type UiBundleCheckResult,
  type UiBundleStatus,
  type ZoneAHostBridge,
  type ZoneANativeEvent,
  ZoneABridgeError,
  fetchPostWakeStoresAll,
  purgeScopedSpaceKeys,
} from './host_bridge.js';
import {
  DEFAULT_PAIR_TTL_MS,
  type DecryptedPushPlaintext,
  type OidcExchangeResult,
  type OidcExchangeSuccess,
  type OidcPkceRequest,
  type OriginConfirmation,
  type PairErrorCode,
  type PairingCodeKind,
  type PushRelayEnvelope,
  buildOriginConfirmation,
  buildWorkbenchDeepLinkUrl,
  createOidcPkceRequest,
  describePairError,
  exchangeOidcPkceCode,
  formatShortCodeInput,
  isPairErrorCode,
  isPairingUriCandidate,
  isValidWorkbenchSpaceId,
  normalizeDeviceLabel,
  normalizeShortCode,
  parseDecryptedPushPlaintext,
  parsePairingUri,
  parseWorkbenchDeepLinkUrl,
  validateOuterPushEnvelope,
} from './pairing.js';
import {
  type InstanceRegistry,
  type InstanceStatus,
  type PushMode,
  type PushRegistrationMeta,
  type RegistryPrefs,
  type SavedInstance,
  type ZoneBLinkedWorkbenchInput,
  type ZoneBSpaceInput,
  alignInstanceWithZoneB,
  clearOfflineShell,
  computePrincipalHash,
  createEmptyPushMeta,
  createEmptyRegistry,
  findDuplicatePairing,
  findPairingByAccount,
  mintPairingId,
  normalizePrincipalHandle,
  purgeRevokedSpaceFromInstance,
  reconcileLinkedWorkbenches,
  reconcileRegistryCredentials,
  removeInstance,
  renameInstanceAlias,
  resolvedPrincipalHash,
  setInstancePushMode,
  toCachedHandshake,
  updateInstance,
  updatePrefs,
  upsertInstance,
} from './registry.js';

export type ZoneAView =
  | 'loading'
  | 'locked'
  | 'onboarding'
  | 'confirm_origin'
  | 'switcher'
  | 'status'
  | 'settings';

export type ProbeUiState =
  | { readonly kind: 'idle' }
  | { readonly kind: 'probing'; readonly url: NormalizedServerUrl }
  | {
      readonly kind: 'verified';
      readonly url: NormalizedServerUrl;
      readonly handshake: DiscoveryHandshake;
      readonly compatibility: ProtocolCompatibility;
      readonly duplicatePairingId: string | null;
    }
  | {
      readonly kind: 'sso_required';
      readonly url: NormalizedServerUrl;
      readonly httpStatus: number;
      readonly location?: string;
    }
  | { readonly kind: 'legacy'; readonly url: NormalizedServerUrl; readonly httpStatus: number }
  | {
      readonly kind: 'unreachable';
      readonly url: NormalizedServerUrl;
      readonly error: string;
      readonly tlsFailed: boolean;
    };

export type StatusCardKind =
  | 'offline'
  | 'tls_failed'
  | 'repair_required'
  | 'identity_changed'
  | 'update_needed'
  | 'legacy'
  | 'sso_required';

export interface StatusCardState {
  readonly pairingId: string;
  readonly kind: StatusCardKind;
  readonly badge: InstanceStatus;
  readonly title: string;
  readonly message: string;
  readonly queuedOutboxCount: number;
  readonly observedInstanceId?: string;
  readonly compatibility?: Exclude<ProtocolCompatibility, { readonly status: 'compatible' }>;
  readonly location?: string;
  readonly tailscaleHint: string | null;
  readonly canRetry: boolean;
  readonly canOpenBrowser: boolean;
  readonly canOpenSso: boolean;
  readonly canRepair: boolean;
  readonly canDisconnect: boolean;
}

export interface ZoneANotice {
  readonly tone: 'info' | 'success' | 'warning' | 'danger';
  readonly message: string;
}

/** Secret-free UI metadata for an unconsumed pairing code held in memory while a Tailscale host is unreachable. */
export interface TailscaleRetryState {
  readonly url: NormalizedServerUrl;
  readonly source: 'qr' | 'code';
  readonly codeKind: PairingCodeKind;
  readonly error: string;
  readonly expiresAt: number;
  readonly retrying: boolean;
}

/** Look requested by the Workbench page that embeds the Servers view (`switcher_presentation`). */
export interface EmbedPresentation {
  readonly theme: string | null;
  readonly scheme: 'light' | 'dark' | null;
  readonly backgroundColor: string | null;
}

interface HeldTailscalePairing {
  readonly url: NormalizedServerUrl;
  readonly source: 'qr' | 'code';
  readonly code: string;
  readonly codeKind: PairingCodeKind;
  readonly expectedInstanceId: string | null;
  readonly expiresAt: number;
}

const MAX_PAIR_TTL_MS = 3_600_000;

export interface OnboardingDraft {
  readonly urlInput: string;
  readonly urlError: string | null;
  readonly tailscaleHint: string | null;
  readonly codeInput: string;
  readonly codeError: string | null;
  readonly pairErrorCode: PairErrorCode | null;
  readonly pairErrorMessage: string | null;
  readonly deviceLabel: string;
  readonly qrUriInput: string;
  readonly qrError: string | null;
  readonly probe: ProbeUiState;
  readonly tailscaleRetry: TailscaleRetryState | null;
  readonly replacingPairingId: string | null;
  readonly busy: boolean;
}

export interface ZoneAState {
  readonly view: ZoneAView;
  readonly registry: InstanceRegistry;
  readonly credentialPairingIds: readonly string[];
  readonly statuses: Readonly<Record<string, InstanceStatus>>;
  readonly offlineBootFailedIds: readonly string[];
  readonly openedPairingId: string | null;
  readonly openedMode: 'online' | 'offline' | null;
  readonly openingPairingId: string | null;
  readonly biometricUnlocked: boolean;
  readonly onboarding: OnboardingDraft;
  readonly pendingConfirmation: OriginConfirmation | null;
  readonly statusCard: StatusCardState | null;
  readonly uiBundle: UiBundleStatus | null;
  readonly uiBundleBusy: boolean;
  readonly notice: ZoneANotice | null;
  readonly bridgeKind: 'webkit' | 'unavailable';
  /** Non-null while shown inside a server's Workbench instead of filling the window. */
  readonly embed: EmbedPresentation | null;
}

export interface SpaceRevokedWipeArgs {
  readonly pairingId: string;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
}

export type PushNotificationDispatchResult =
  | {
      readonly ok: true;
      readonly mode: 'e2ee';
      readonly pairingId: string;
      readonly route: InstanceRoute;
      readonly plaintext: DecryptedPushPlaintext;
      readonly deepLinkUrl: string;
    }
  | {
      readonly ok: true;
      readonly mode: 'wake';
      readonly pairingId: string;
      readonly items: readonly PostWakeItemSummary[];
      readonly revokedStores: readonly string[];
      readonly deepLinkUrl: string | null;
    }
  | {
      readonly ok: false;
      readonly reason: string;
    };

export interface ZoneAControllerOptions {
  readonly bridge: ZoneAHostBridge;
  readonly now?: () => number;
  readonly probeTimeoutMs?: number;
  readonly pairTtlMs?: number;
  readonly mintId?: (existing: ReadonlySet<string>) => string;
  readonly autoOpenOnBoot?: boolean;
  readonly signal?: AbortSignal;
  readonly storage?: StorageLike | null;
  readonly fetch?: typeof fetch;
  readonly onWipeSpacePartition?: (
    args: SpaceRevokedWipeArgs,
  ) => Promise<{ readonly wiped: boolean } | void> | { readonly wiped: boolean } | void;
  readonly onRegisterOidcCredential?: (pairingId: string, exchange: OidcExchangeSuccess) => Promise<void> | void;
}

function emptyOnboarding(replacingPairingId: string | null = null, urlInput = ''): OnboardingDraft {
  return Object.freeze({
    urlInput,
    urlError: null,
    tailscaleHint: null,
    codeInput: '',
    codeError: null,
    pairErrorCode: null,
    pairErrorMessage: null,
    deviceLabel: 'Phone',
    qrUriInput: '',
    qrError: null,
    probe: Object.freeze({ kind: 'idle' }),
    tailscaleRetry: null,
    replacingPairingId,
    busy: false,
  });
}

function parseSavedUrl(baseUrl: string): NormalizedServerUrl | null {
  const res = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  return res.ok ? res.value : null;
}

function isBlockedForOfflineBoot(status: InstanceStatus | undefined): boolean {
  return status === 'Re-pair required' || status === 'Identity changed' || status === 'Update needed';
}

/**
 * Resolves the active, unblocked paired server workspace that the Servers view's
 * Back/exit control should return to, or `null` when none exists (e.g. first-run
 * onboarding or when the active server requires re-pairing/update).
 */
export function resolveActiveBackInstance(
  state: Pick<ZoneAState, 'registry' | 'openedPairingId' | 'statuses'>,
): SavedInstance | null {
  const candidates = [state.openedPairingId, state.registry.active_pairing_id];
  for (const raw of candidates) {
    if (!raw) continue;
    const id = raw.toLowerCase();
    const inst = state.registry.instances.find((i) => i.pairing_id === id);
    if (inst && !isBlockedForOfflineBoot(state.statuses[inst.pairing_id])) {
      return inst;
    }
  }
  return null;
}

const OPEN_CANCELLED_REASON = 'Open request was cancelled.';

export class ZoneAController {
  readonly #bridge: ZoneAHostBridge;
  readonly #now: () => number;
  readonly #probeTimeoutMs: number;
  readonly #pairTtlMs: number;
  readonly #mintId: (existing: ReadonlySet<string>) => string;
  readonly #autoOpenOnBoot: boolean;
  readonly #storage: StorageLike | null;
  readonly #fetch: typeof fetch | undefined;
  readonly #onWipeSpacePartition: (
    args: SpaceRevokedWipeArgs,
  ) => Promise<{ readonly wiped: boolean } | void> | { readonly wiped: boolean } | void;
  readonly #onRegisterOidcCredential: ((pairingId: string, exchange: OidcExchangeSuccess) => Promise<void> | void) | undefined;
  readonly #listeners = new Set<(state: ZoneAState) => void>();
  readonly #credentialIds = new Set<string>();
  readonly #missingCredentialIds = new Set<string>();
  readonly #statuses = new Map<string, InstanceStatus>();
  readonly #offlineBootFailed = new Set<string>();
  readonly #revokedStoresByPairing = new Map<string, Set<string>>();
  readonly #wakeDeltaSinceByPairing = new Map<string, number>();
  readonly #unsubscribeBridge: () => void;

  #pendingOidc: {
    readonly request: OidcPkceRequest;
    readonly handshake: DiscoveryHandshake;
    readonly pairingId?: string;
    readonly deviceLabel: string;
  } | null = null;

  #view: ZoneAView = 'loading';
  #registry: InstanceRegistry = createEmptyRegistry();
  #openedPairingId: string | null = null;
  #openedMode: 'online' | 'offline' | null = null;
  #openingPairingId: string | null = null;
  #biometricUnlocked = false;
  #onboarding: OnboardingDraft = emptyOnboarding();
  #pendingConfirmation: OriginConfirmation | null = null;
  #statusCard: StatusCardState | null = null;
  #uiBundle: UiBundleStatus | null = null;
  #uiBundleBusy = false;
  #notice: ZoneANotice | null = null;
  // Transient in-memory pairing code held only during Tailscale-unreachable retry (never persisted or exposed in state).
  #heldPairing: HeldTailscalePairing | null = null;
  #heldPairingTimer: ReturnType<typeof setTimeout> | null = null;
  #heldPairingGen = 0;
  #probeGen = 0;
  #openGen = 0;
  #booting = false;
  #pendingSwitcherOpen: { readonly activePairingId: string | null } | null = null;
  #embed: EmbedPresentation | null = null;
  #overlayOpen = false;
  #embedFullscreen = false;
  #pushModeGen = new Map<string, number>();
  #pushModeBase = new Map<string, PushRegistrationMeta>();
  #disposed = false;

  constructor(opts: ZoneAControllerOptions) {
    this.#bridge = opts.bridge;
    this.#now = opts.now ?? Date.now;
    this.#probeTimeoutMs = opts.probeTimeoutMs ?? DEFAULT_PROBE_TIMEOUT_MS;
    this.#pairTtlMs =
      opts.pairTtlMs !== undefined && Number.isFinite(opts.pairTtlMs) && opts.pairTtlMs > 0
        ? Math.max(1, Math.min(Math.trunc(opts.pairTtlMs), MAX_PAIR_TTL_MS))
        : DEFAULT_PAIR_TTL_MS;
    this.#mintId = opts.mintId ?? mintPairingId;
    this.#autoOpenOnBoot = opts.autoOpenOnBoot ?? true;
    this.#storage = opts.storage ?? null;
    this.#fetch = opts.fetch;
    this.#onWipeSpacePartition =
      opts.onWipeSpacePartition ??
      ((args) => this.#bridge.wipeInstanceSpace(args.pairingId, args.storeId));
    this.#onRegisterOidcCredential = opts.onRegisterOidcCredential;
    this.#unsubscribeBridge = this.#bridge.onEvent(
      (ev) => {
        void this.handleNativeEvent(ev);
      },
      opts.signal,
    );
    opts.signal?.addEventListener('abort', () => this.dispose(), { once: true });
  }

  get state(): ZoneAState {
    this.#expireHeldPairing(false);
    const statusObj: Record<string, InstanceStatus> = {};
    for (const inst of this.#registry.instances) {
      statusObj[inst.pairing_id] = this.#computeStatus(inst);
    }
    return Object.freeze({
      view: this.#view,
      registry: this.#registry,
      credentialPairingIds: Object.freeze(Array.from(this.#credentialIds).sort()),
      statuses: Object.freeze(statusObj),
      offlineBootFailedIds: Object.freeze(Array.from(this.#offlineBootFailed).sort()),
      openedPairingId: this.#openedPairingId,
      openedMode: this.#openedMode,
      openingPairingId: this.#openingPairingId,
      biometricUnlocked: this.#biometricUnlocked,
      onboarding: this.#onboarding,
      pendingConfirmation: this.#pendingConfirmation,
      statusCard: this.#statusCard,
      uiBundle: this.#uiBundle,
      uiBundleBusy: this.#uiBundleBusy,
      notice: this.#notice,
      bridgeKind: this.#bridge.kind,
      embed: this.#embed,
    });
  }

  /**
   * Ask the native host to expand the embedded Servers view to the full window while a dialog,
   * menu, or sheet is open, and to return it afterwards. Returns whether it is now expanded.
   * Never emits: a re-render would detach the element the open menu is anchored to.
   */
  setOverlayOpen(open: boolean): boolean {
    this.#overlayOpen = open;
    this.#syncFullscreen();
    return this.#embedFullscreen;
  }

  #syncFullscreen(): void {
    const want = this.#embed !== null && this.#overlayOpen;
    if (want === this.#embedFullscreen || this.#disposed) return;
    this.#embedFullscreen = want;
    // Leaving the embed already restores the native layout; only tell the host while embedded.
    if (this.#embed === null) return;
    void this.#bridge.setSwitcherFullscreen(want).catch(() => {});
  }

  subscribe(listener: (state: ZoneAState) => void): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#clearHeldPairing();
    this.#pendingConfirmation = null;
    this.#unsubscribeBridge();
    this.#listeners.clear();
  }

  #clearHeldPairingTimer(): void {
    if (this.#heldPairingTimer !== null) {
      clearTimeout(this.#heldPairingTimer);
      this.#heldPairingTimer = null;
    }
  }

  #clearHeldPairing(): void {
    this.#clearHeldPairingTimer();
    this.#heldPairing = null;
    this.#heldPairingGen += 1;
  }

  #discardHeldPairing(): void {
    const hadRetry = this.#onboarding.tailscaleRetry !== null;
    const wasProbing = this.#onboarding.probe.kind === 'probing';
    this.#clearHeldPairing();
    if (hadRetry || wasProbing) {
      this.#probeGen += 1;
    }
    if (hadRetry) {
      this.#patchOnboarding({
        tailscaleRetry: null,
        codeInput: '',
        qrUriInput: '',
        ...(wasProbing ? { probe: Object.freeze({ kind: 'idle' }), busy: false } : {}),
      });
    } else if (wasProbing) {
      this.#patchOnboarding({ probe: Object.freeze({ kind: 'idle' }), busy: false });
    }
  }

  #scheduleHeldPairingExpiry(delayMs: number): void {
    this.#clearHeldPairingTimer();
    if (this.#disposed) return;
    const waitMs = Math.max(1, Math.min(Math.ceil(delayMs), MAX_PAIR_TTL_MS));
    this.#heldPairingTimer = setTimeout(() => {
      this.#heldPairingTimer = null;
      if (this.#disposed || !this.#heldPairing) return;
      const remaining = this.#heldPairing.expiresAt - this.#now();
      if (remaining <= 0) {
        this.#expireHeldPairing(true);
      } else {
        this.#scheduleHeldPairingExpiry(remaining);
      }
    }, waitMs);
  }

  #expireHeldPairing(emit: boolean): boolean {
    if (!this.#heldPairing || this.#now() < this.#heldPairing.expiresAt) return false;
    const wasProbing = this.#onboarding.probe.kind === 'probing';
    this.#clearHeldPairing();
    this.#probeGen += 1;
    this.#patchOnboarding({
      codeInput: '',
      qrUriInput: '',
      tailscaleRetry: null,
      pairErrorCode: 'code_expired',
      pairErrorMessage: describePairError('code_expired'),
      busy: false,
      ...(wasProbing ? { probe: Object.freeze({ kind: 'idle' }) } : {}),
    });
    if (emit) this.#emit();
    return true;
  }

  /** Scrub an expired in-memory Tailscale-retry pairing code (for example after resuming from sleep). */
  expireHeldPairingIfNeeded(): boolean {
    if (this.#disposed) return false;
    return this.#expireHeldPairing(true);
  }

  #emit(): void {
    if (this.#disposed) return;
    const snap = this.state;
    for (const fn of [...this.#listeners]) fn(snap);
  }

  #computeStatus(inst: SavedInstance): InstanceStatus {
    if (!this.#credentialIds.has(inst.pairing_id)) return 'Re-pair required';
    const explicit = this.#statuses.get(inst.pairing_id);
    if (explicit) return explicit;
    if (evaluateProtocolCompatibility(inst.handshake).status !== 'compatible') {
      return 'Update needed';
    }
    return 'Offline';
  }

  #applyRegistry(
    registry: InstanceRegistry,
    credentialIds?: Iterable<string>,
  ): { readonly changed: boolean; readonly missing: readonly string[] } {
    if (credentialIds !== undefined) {
      this.#credentialIds.clear();
      for (const id of credentialIds) this.#credentialIds.add(id.toLowerCase());
    }
    const rec = reconcileRegistryCredentials(registry, this.#credentialIds);
    this.#registry = rec.registry;
    const validIds = new Set(this.#registry.instances.map((i) => i.pairing_id));
    for (const id of [...this.#statuses.keys()]) {
      if (!validIds.has(id)) this.#statuses.delete(id);
    }
    for (const id of [...this.#offlineBootFailed]) {
      if (!validIds.has(id)) this.#offlineBootFailed.delete(id);
    }
    for (const id of [...this.#wakeDeltaSinceByPairing.keys()]) {
      if (!validIds.has(id)) this.#wakeDeltaSinceByPairing.delete(id);
    }
    for (const id of [...this.#missingCredentialIds]) {
      if (!validIds.has(id)) {
        this.#missingCredentialIds.delete(id);
      } else if (credentialIds !== undefined && this.#credentialIds.has(id)) {
        this.#missingCredentialIds.delete(id);
        if (this.#statuses.get(id) === 'Re-pair required') {
          this.#statuses.delete(id);
        }
      }
    }
    for (const missingId of rec.missingCredentialIds) {
      if (this.#statuses.get(missingId) !== 'Re-pair required') {
        this.#missingCredentialIds.add(missingId);
      }
      this.#statuses.set(missingId, 'Re-pair required');
      if (this.#openedPairingId === missingId) {
        this.#openedPairingId = null;
        this.#openedMode = null;
      }
    }
    if (this.#openedPairingId && !validIds.has(this.#openedPairingId)) {
      this.#openedPairingId = null;
      this.#openedMode = null;
    }
    return { changed: rec.changed, missing: rec.missingCredentialIds };
  }

  async #persistRegistry(next: InstanceRegistry): Promise<void> {
    this.#applyRegistry(next);
    await this.#bridge.saveRegistry(this.#registry);
  }

  #patchOnboarding(patch: Partial<OnboardingDraft>): void {
    this.#onboarding = Object.freeze({ ...this.#onboarding, ...patch });
  }

  #setStatusCard(card: StatusCardState): void {
    this.#statusCard = Object.freeze(card);
    this.#view = 'status';
    this.#emit();
  }

  #buildOfflineCard(inst: SavedInstance, message: string): StatusCardState {
    return {
      pairingId: inst.pairing_id,
      kind: 'offline',
      badge: 'Offline',
      title: 'Server offline',
      message,
      queuedOutboxCount: inst.queued_outbox_count,
      tailscaleHint: resolveTailscaleHint(parseSavedUrl(inst.base_url), true),
      canRetry: true,
      canOpenBrowser: false,
      canOpenSso: false,
      canRepair: false,
      canDisconnect: true,
    };
  }

  #buildRepairCard(inst: SavedInstance, message: string): StatusCardState {
    return {
      pairingId: inst.pairing_id,
      kind: 'repair_required',
      badge: 'Re-pair required',
      title: 'Re-pair required',
      message,
      queuedOutboxCount: inst.queued_outbox_count,
      tailscaleHint: null,
      canRetry: false,
      canOpenBrowser: false,
      canOpenSso: false,
      canRepair: true,
      canDisconnect: true,
    };
  }

  #buildIdentityCard(inst: SavedInstance, observedInstanceId?: string): StatusCardState {
    return {
      pairingId: inst.pairing_id,
      kind: 'identity_changed',
      badge: 'Identity changed',
      title: 'Identity changed',
      message:
        'This server reported a different instance_id than the paired server. Connection was blocked and no credentials were sent. Disconnect and re-pair only after verifying the server.',
      queuedOutboxCount: inst.queued_outbox_count,
      ...(observedInstanceId !== undefined ? { observedInstanceId } : {}),
      tailscaleHint: null,
      canRetry: true,
      canOpenBrowser: false,
      canOpenSso: false,
      canRepair: false,
      canDisconnect: true,
    };
  }

  #buildSkewCard(
    inst: SavedInstance,
    compat: Exclude<ProtocolCompatibility, { readonly status: 'compatible' }>,
  ): StatusCardState {
    const title =
      compat.status === 'server_too_new'
        ? 'Update Impromptu app'
        : compat.status === 'server_too_old'
          ? 'Upgrade server required'
          : 'Update needed';
    return {
      pairingId: inst.pairing_id,
      kind: 'update_needed',
      badge: 'Update needed',
      title,
      message: compat.message,
      queuedOutboxCount: inst.queued_outbox_count,
      compatibility: compat,
      tailscaleHint: null,
      canRetry: true,
      canOpenBrowser: compat.status !== 'server_too_new',
      canOpenSso: false,
      canRepair: false,
      canDisconnect: true,
    };
  }

  /** Cold-boot Zone A: load Tier 2 registry, reconcile Tier 1 slots, and route (§2.4). */
  async boot(): Promise<void> {
    this.#booting = true;
    this.#pendingSwitcherOpen = null;
    this.#view = 'loading';
    this.#emit();
    try {
      const loaded = await this.#bridge.loadRegistry();
      const { changed } = this.#applyRegistry(loaded.registry, loaded.credentialPairingIds);
      if (changed) {
        await this.#bridge.saveRegistry(this.#registry);
      }
    } catch (err) {
      this.#booting = false;
      this.#pendingSwitcherOpen = null;
      this.#registry = createEmptyRegistry();
      this.#credentialIds.clear();
      this.#missingCredentialIds.clear();
      this.#notice = {
        tone: 'danger',
        message: `Could not read saved servers: ${err instanceof Error ? err.message : String(err)}`,
      };
      this.#view = 'onboarding';
      this.#emit();
      return;
    }
    this.#booting = false;
    const pendingSwitcher = this.#takePendingSwitcherOpen();
    if (pendingSwitcher !== null) {
      this.#applySwitcherOpened(pendingSwitcher.activePairingId);
      return;
    }

    if (this.#registry.instances.length === 0) {
      this.#view = 'onboarding';
      this.#emit();
      return;
    }

    const activeId = this.#registry.active_pairing_id;
    if (this.#autoOpenOnBoot && activeId && this.#registry.prefs.auto_open_last_instance) {
      await this.openInstance(activeId);
      return;
    }

    this.#view = 'switcher';
    this.#emit();
  }

  clearNotice(): void {
    if (!this.#notice) return;
    this.#notice = null;
    this.#emit();
  }

  showSwitcher(): void {
    this.#discardHeldPairing();
    this.#pendingConfirmation = null;
    this.#statusCard = null;
    this.#view = this.#registry.instances.length > 0 ? 'switcher' : 'onboarding';
    this.#emit();
  }

  showAddServer(opts: { readonly replacingPairingId?: string; readonly url?: string } = {}): void {
    this.#clearHeldPairing();
    this.#probeGen += 1;
    this.#pendingConfirmation = null;
    this.#statusCard = null;
    const replacing = opts.replacingPairingId?.toLowerCase() ?? null;
    const inst = replacing ? this.#registry.instances.find((i) => i.pairing_id === replacing) : undefined;
    const url = opts.url ?? inst?.base_url ?? '';
    this.#onboarding = emptyOnboarding(replacing, url);
    this.#view = 'onboarding';
    this.#emit();
  }

  showSettings(): void {
    this.#discardHeldPairing();
    this.#pendingConfirmation = null;
    this.#view = 'settings';
    this.#emit();
    void this.refreshUiBundleStatus();
  }

  async unlockBiometric(reason = 'Unlock Impromptu servers'): Promise<boolean> {
    let res: { readonly unlocked: boolean };
    try {
      res = await this.#bridge.unlockBiometric(reason);
    } catch (err) {
      this.#biometricUnlocked = false;
      this.#view = 'locked';
      this.#notice = {
        tone: 'warning',
        message: err instanceof ZoneABridgeError ? err.message : 'Biometric unlock is unavailable.',
      };
      this.#emit();
      return false;
    }
    this.#biometricUnlocked = res.unlocked;
    if (!res.unlocked) {
      this.#view = 'locked';
      this.#notice = { tone: 'warning', message: 'Biometric unlock is required to open a paired server.' };
      this.#emit();
      return false;
    }
    this.#notice = null;
    this.#emit();
    return true;
  }

  setUrlInput(raw: string): void {
    const trimmed = raw.trim();
    let hint: string | null = null;
    if (trimmed) {
      if (isPairingUriCandidate(trimmed)) {
        const parsed = parsePairingUri(trimmed);
        hint = parsed.ok ? parsed.value.url.tailscaleHint : (parsed.tailscaleHint ?? null);
      } else {
        const norm = normalizeServerUrl(trimmed);
        hint = norm.ok ? norm.value.tailscaleHint : (norm.tailscaleHint ?? null);
      }
    }
    const changed = raw !== this.#onboarding.urlInput;
    const hadHeld = this.#heldPairing !== null || this.#onboarding.tailscaleRetry !== null;
    const wasProbing = this.#onboarding.probe.kind === 'probing';
    if (changed && (hadHeld || wasProbing)) {
      this.#clearHeldPairing();
      this.#probeGen += 1;
    }
    this.#patchOnboarding({
      urlInput: raw,
      urlError: null,
      tailscaleHint: hint,
      pairErrorCode: null,
      pairErrorMessage: null,
      probe: Object.freeze({ kind: 'idle' }),
      ...(changed && hadHeld ? { tailscaleRetry: null, codeInput: '', qrUriInput: '', busy: false } : {}),
      ...(changed && !hadHeld && wasProbing ? { busy: false } : {}),
    });
    this.#emit();
  }

  setCodeInput(raw: string): void {
    const hadHeld = this.#heldPairing !== null || this.#onboarding.tailscaleRetry !== null;
    const wasProbing = this.#onboarding.probe.kind === 'probing';
    if (hadHeld) {
      this.#clearHeldPairing();
      this.#probeGen += 1;
    }
    this.#patchOnboarding({
      codeInput: formatShortCodeInput(raw),
      codeError: null,
      pairErrorCode: null,
      pairErrorMessage: null,
      ...(hadHeld
        ? {
            tailscaleRetry: null,
            qrUriInput: '',
            busy: false,
            ...(wasProbing ? { probe: Object.freeze({ kind: 'idle' }) } : {}),
          }
        : {}),
    });
    this.#emit();
  }

  setDeviceLabel(raw: string): void {
    this.#patchOnboarding({ deviceLabel: raw });
    this.#emit();
  }

  setQrUriInput(raw: string): void {
    this.#patchOnboarding({ qrUriInput: raw, qrError: null });
    this.#emit();
  }

  /** Normalize and probe the server URL via `server.probe` (or route a pasted pairing link without camera access). */
  async probeUrl(rawOverride?: string): Promise<ProbeUiState> {
    const raw = rawOverride ?? this.#onboarding.urlInput;
    if (isPairingUriCandidate(raw)) {
      this.#patchOnboarding({ urlInput: scrubPairingUrl(raw), urlError: null });
      await this.handlePairingUri(raw);
      return this.#onboarding.probe;
    }
    this.#clearHeldPairing();
    const norm = normalizeServerUrl(raw);
    if (!norm.ok) {
      this.#probeGen += 1;
      this.#patchOnboarding({
        urlInput: scrubPairingUrl(raw),
        urlError: scrubPairingSecrets(norm.error),
        tailscaleHint: norm.tailscaleHint ?? null,
        probe: Object.freeze({ kind: 'idle' }),
        tailscaleRetry: null,
        busy: false,
      });
      this.#emit();
      return this.#onboarding.probe;
    }

    const { probe, stale } = await this.#runProbe(norm.value, [], false);
    if (!stale) this.#emit();
    return probe;
  }

  async #runProbe(
    url: NormalizedServerUrl,
    extraSecrets: readonly string[],
    preserveRetry: boolean,
  ): Promise<{ readonly probe: ProbeUiState; readonly stale: boolean }> {
    const gen = ++this.#probeGen;
    const activeRetry =
      preserveRetry && this.#onboarding.tailscaleRetry
        ? Object.freeze({ ...this.#onboarding.tailscaleRetry, retrying: true })
        : null;
    this.#patchOnboarding({
      urlInput: url.baseUrl,
      urlError: null,
      tailscaleHint: url.tailscaleHint,
      pairErrorCode: null,
      pairErrorMessage: null,
      probe: Object.freeze({ kind: 'probing', url }),
      tailscaleRetry: activeRetry,
      busy: true,
    });
    this.#emit();

    let nextProbe: ProbeUiState;
    let hint = url.tailscaleHint;
    try {
      const res = await this.#bridge.probeServer({
        baseUrl: url.baseUrl,
        timeoutMs: this.#probeTimeoutMs,
      });
      if (this.#disposed || gen !== this.#probeGen) {
        return { probe: this.#onboarding.probe, stale: true };
      }
      if (res.status === 'ok') {
        const compatibility = evaluateProtocolCompatibility(res.handshake);
        const dup = findDuplicatePairing(this.#registry, url.baseUrl, res.handshake.instance_id);
        const duplicatePairingId =
          dup && dup.pairing_id !== this.#onboarding.replacingPairingId ? dup.pairing_id : null;
        nextProbe = Object.freeze({
          kind: 'verified',
          url,
          handshake: res.handshake,
          compatibility,
          duplicatePairingId,
        });
      } else if (res.status === 'sso_required') {
        nextProbe = Object.freeze({
          kind: 'sso_required',
          url,
          httpStatus: res.httpStatus,
          ...(res.location !== undefined ? { location: scrubPairingSecrets(res.location, extraSecrets) } : {}),
        });
      } else if (res.status === 'legacy') {
        nextProbe = Object.freeze({ kind: 'legacy', url, httpStatus: res.httpStatus });
      } else {
        hint = resolveTailscaleHint(url, true);
        nextProbe = Object.freeze({
          kind: 'unreachable',
          url,
          error: scrubPairingSecrets(res.error, extraSecrets),
          tlsFailed: res.tlsFailed === true,
        });
      }
    } catch (err) {
      if (this.#disposed || gen !== this.#probeGen) {
        return { probe: this.#onboarding.probe, stale: true };
      }
      hint = resolveTailscaleHint(url, true);
      const rawErr = err instanceof Error ? err.message : 'Discovery probe failed.';
      nextProbe = Object.freeze({
        kind: 'unreachable',
        url,
        error: scrubPairingSecrets(rawErr, extraSecrets),
        tlsFailed: false,
      });
    }

    this.#patchOnboarding({ probe: nextProbe, tailscaleHint: hint, busy: false });
    return { probe: nextProbe, stale: false };
  }

  async #probeForPairing(candidate: HeldTailscalePairing, isRetry: boolean): Promise<boolean> {
    if (!isRetry) {
      this.#clearHeldPairing();
    }
    const heldGen = this.#heldPairingGen;
    const { probe, stale } = await this.#runProbe(candidate.url, [candidate.code], isRetry);
    if (this.#disposed || stale || heldGen !== this.#heldPairingGen) return false;

    const remaining = candidate.expiresAt - this.#now();
    if (remaining <= 0) {
      this.#clearHeldPairing();
      this.#patchOnboarding({
        codeInput: '',
        qrUriInput: '',
        tailscaleRetry: null,
        pairErrorCode: 'code_expired',
        pairErrorMessage: describePairError('code_expired'),
        busy: false,
      });
      this.#emit();
      return false;
    }

    if (probe.kind === 'verified') {
      this.#clearHeldPairing();
      this.#patchOnboarding({ tailscaleRetry: null });
      return this.#enterOriginConfirmation({
        probe,
        source: candidate.source,
        code: candidate.code,
        codeKind: candidate.codeKind,
        expectedInstanceId: candidate.expectedInstanceId,
      });
    }

    if (probe.kind === 'unreachable' && !probe.tlsFailed && isTailscaleHostKind(probe.url.hostKind)) {
      this.#heldPairing = Object.freeze(candidate);
      this.#scheduleHeldPairingExpiry(remaining);
      this.#patchOnboarding({
        codeInput: '',
        qrUriInput: '',
        tailscaleRetry: Object.freeze({
          url: probe.url,
          source: candidate.source,
          codeKind: candidate.codeKind,
          error: probe.error,
          expiresAt: candidate.expiresAt,
          retrying: false,
        }),
      });
      this.#emit();
      return false;
    }

    this.#clearHeldPairing();
    this.#patchOnboarding({ tailscaleRetry: null });
    this.#emit();
    return false;
  }

  /** Retry discovery for an unconsumed pairing code held in memory after a Tailscale-unreachable failure. */
  async retryTailscalePairing(): Promise<boolean> {
    if (this.#disposed) return false;
    if (this.#expireHeldPairing(true)) return false;
    const held = this.#heldPairing;
    if (!held || this.#onboarding.busy || this.#onboarding.tailscaleRetry?.retrying) return false;
    return this.#probeForPairing(held, true);
  }

  /** Cancel a pending Tailscale-unreachable retry and immediately wipe the held pairing code from memory. */
  cancelTailscaleRetry(): void {
    if (!this.#heldPairing && !this.#onboarding.tailscaleRetry) return;
    this.#clearHeldPairing();
    this.#probeGen += 1;
    this.#patchOnboarding({
      codeInput: '',
      qrUriInput: '',
      tailscaleRetry: null,
      probe: Object.freeze({ kind: 'idle' }),
      pairErrorCode: null,
      pairErrorMessage: null,
      busy: false,
    });
    this.#emit();
  }

  /** Validate URL + 8-char Crockford code and pause on mandatory origin confirmation. */
  async prepareCodePairing(): Promise<boolean> {
    if (!this.#onboarding.codeInput.trim() && isPairingUriCandidate(this.#onboarding.urlInput)) {
      const rawLink = this.#onboarding.urlInput;
      this.#patchOnboarding({ urlInput: scrubPairingUrl(rawLink), urlError: null });
      return this.handlePairingUri(rawLink);
    }
    const canonical = normalizeShortCode(this.#onboarding.codeInput);
    if (!canonical) {
      this.#patchOnboarding({
        codeError: 'Enter a valid 8-character pairing code (for example K7M4-P9Q2; "U" is not used).',
        pairErrorCode: 'code_invalid',
        pairErrorMessage: null,
      });
      this.#emit();
      return false;
    }
    const formatted = `${canonical.slice(0, 4)}-${canonical.slice(4)}`;
    this.#patchOnboarding({ codeInput: formatted, codeError: null });

    if (this.#onboarding.probe.kind === 'verified') {
      this.#clearHeldPairing();
      this.#patchOnboarding({ tailscaleRetry: null });
      return this.#enterOriginConfirmation({
        probe: this.#onboarding.probe,
        source: 'code',
        code: formatted,
        codeKind: 'short_code',
        expectedInstanceId: null,
      });
    }

    const rawUrl = this.#onboarding.urlInput;
    const norm = normalizeServerUrl(rawUrl);
    if (!norm.ok) {
      this.#clearHeldPairing();
      this.#probeGen += 1;
      this.#patchOnboarding({
        urlInput: scrubPairingUrl(rawUrl),
        urlError: scrubPairingSecrets(norm.error, [formatted]),
        tailscaleHint: norm.tailscaleHint ?? null,
        probe: Object.freeze({ kind: 'idle' }),
        tailscaleRetry: null,
        busy: false,
      });
      this.#emit();
      return false;
    }

    return this.#probeForPairing(
      {
        url: norm.value,
        source: 'code',
        code: formatted,
        codeKind: 'short_code',
        expectedInstanceId: null,
        expiresAt: this.#now() + this.#pairTtlMs,
      },
      false,
    );
  }

  /** Trigger native QR scan and pause on mandatory origin confirmation (never auto-exchanges). */
  async scanQr(): Promise<boolean> {
    this.#patchOnboarding({ qrError: null, busy: true });
    this.#emit();
    let uri: string | null;
    try {
      const res = await this.#bridge.scanQr();
      uri = res.uri;
    } catch (err) {
      this.#patchOnboarding({
        busy: false,
        qrError: scrubPairingSecrets(err instanceof Error ? err.message : 'QR scanner is unavailable.'),
      });
      this.#emit();
      return false;
    }
    this.#patchOnboarding({ busy: false });
    if (uri === null) {
      this.#emit();
      return false;
    }
    return this.handlePairingUri(uri);
  }

  /** Parse an `impromptu://pair?v=1&...` or `https://.../pair#code=...` link, probe, and gate on origin confirmation. */
  async handlePairingUri(rawUri: string): Promise<boolean> {
    this.#pendingConfirmation = null;
    this.#clearHeldPairing();
    this.#probeGen += 1;
    this.#view = 'onboarding';
    const parsed = parsePairingUri(rawUri);
    if (!parsed.ok) {
      this.#patchOnboarding({
        qrUriInput: scrubPairingUrl(rawUri),
        qrError: scrubPairingSecrets(parsed.error),
        tailscaleHint: parsed.tailscaleHint ?? this.#onboarding.tailscaleHint,
        tailscaleRetry: null,
        busy: false,
        ...(this.#onboarding.probe.kind === 'probing' ? { probe: Object.freeze({ kind: 'idle' }) } : {}),
      });
      this.#emit();
      return false;
    }

    this.#patchOnboarding({
      qrUriInput: '',
      qrError: null,
      codeInput: parsed.value.codeKind === 'short_code' ? parsed.value.code : '',
      codeError: null,
      pairErrorCode: null,
      pairErrorMessage: null,
      urlInput: parsed.value.url.baseUrl,
      tailscaleHint: parsed.value.url.tailscaleHint,
      tailscaleRetry: null,
    });
    return this.#probeForPairing(
      {
        url: parsed.value.url,
        source: 'qr',
        code: parsed.value.code,
        codeKind: parsed.value.codeKind,
        expectedInstanceId: parsed.value.expectedInstanceId,
        expiresAt: this.#now() + this.#pairTtlMs,
      },
      false,
    );
  }

  #enterOriginConfirmation(args: {
    readonly probe: Extract<ProbeUiState, { readonly kind: 'verified' }>;
    readonly source: 'qr' | 'code';
    readonly code: string;
    readonly codeKind: 'short_code' | 'qr_secret';
    readonly expectedInstanceId: string | null;
  }): boolean {
    const { probe, expectedInstanceId } = args;
    if (probe.compatibility.status !== 'compatible') {
      this.#patchOnboarding({
        pairErrorCode: null,
        pairErrorMessage: probe.compatibility.message,
      });
      this.#emit();
      return false;
    }
    if (!probe.handshake.auth_modes.includes('device_pair')) {
      this.#patchOnboarding({
        pairErrorCode: null,
        pairErrorMessage: DEVICE_PAIR_DISABLED_HINT,
      });
      this.#emit();
      return false;
    }
    if (expectedInstanceId !== null && probe.handshake.instance_id !== expectedInstanceId) {
      this.#patchOnboarding({
        pairErrorCode: 'identity_mismatch',
        pairErrorMessage: describePairError('identity_mismatch'),
      });
      this.#emit();
      return false;
    }
    const replacingId = this.#onboarding.replacingPairingId;
    if (replacingId) {
      const existing = this.#registry.instances.find((i) => i.pairing_id === replacingId);
      if (
        existing &&
        (existing.instance_id !== probe.handshake.instance_id || existing.base_url !== probe.url.baseUrl)
      ) {
        this.#statuses.set(replacingId, 'Identity changed');
        this.#patchOnboarding({
          pairErrorCode: 'identity_mismatch',
          pairErrorMessage:
            'Identity changed: this server does not match the saved pairing. Disconnect & Revoke the old entry before pairing again.',
        });
        this.#emit();
        return false;
      }
    }

    this.#pendingConfirmation = buildOriginConfirmation({
      url: probe.url,
      handshake: probe.handshake,
      source: args.source,
      code: args.code,
      codeKind: args.codeKind,
      deviceLabel: normalizeDeviceLabel(this.#onboarding.deviceLabel),
      duplicatePairingId: probe.duplicatePairingId,
      replacingPairingId: replacingId,
    });
    this.#view = 'confirm_origin';
    this.#emit();
    return true;
  }

  cancelOriginConfirmation(): void {
    this.#clearHeldPairing();
    this.#pendingConfirmation = null;
    this.#view = 'onboarding';
    this.#emit();
  }

  /**
   * Execute `pair.exchange` strictly after explicit user confirmation of the
   * exact origin shown in `pendingConfirmation`. Always assigns a fresh UUIDv4
   * `pairing_id` for new pairings (even if another server shares `instance_id`).
   */
  async confirmPairing(confirmedBaseUrl: string): Promise<SavedInstance | null> {
    const pending = this.#pendingConfirmation;
    if (!pending || pending.baseUrl !== confirmedBaseUrl) {
      throw new Error('Explicit origin confirmation is required before calling pair.exchange.');
    }

    const existingIds = new Set(this.#registry.instances.map((i) => i.pairing_id));
    const replacing = pending.replacingPairingId
      ? this.#registry.instances.find((i) => i.pairing_id === pending.replacingPairingId) ?? null
      : null;
    const pairingId = replacing ? replacing.pairing_id : this.#mintId(existingIds);
    if (!replacing && existingIds.has(pairingId)) {
      throw new Error('Refusing to reuse an existing pairing_id for a new server pairing.');
    }

    this.#patchOnboarding({ busy: true, pairErrorCode: null, pairErrorMessage: null });
    this.#emit();

    try {
      const exchanged = await this.#bridge.exchangePair({
        pairingId,
        baseUrl: pending.baseUrl,
        expectedInstanceId: pending.instanceId,
        code: pending.code,
        deviceLabel: pending.deviceLabel,
      });
      if (exchanged.instanceId !== pending.instanceId) {
        throw new ZoneABridgeError('identity_mismatch', describePairError('identity_mismatch'));
      }
      const now = this.#now();
      this.#bumpPushModeGen(pairingId);
      this.#pushModeBase.delete(pairingId);
      this.#credentialIds.add(pairingId);
      this.#offlineBootFailed.delete(pairingId);
      const verifiedPrincipal = normalizePrincipalHandle(exchanged.principal);
      const nextPrincipalHash =
        verifiedPrincipal !== null ? computePrincipalHash(null, true, verifiedPrincipal) : null;
      const prevPrincipalHash = replacing
        ? replacing.principal_hash ??
          (replacing.principal ? computePrincipalHash(null, true, replacing.principal) : null)
        : null;
      const principalChanged =
        prevPrincipalHash !== null &&
        nextPrincipalHash !== null &&
        prevPrincipalHash !== nextPrincipalHash;
      const identityChanged =
        replacing !== null &&
        (exchanged.identityChanged === true ||
          replacing.instance_id !== exchanged.instanceId ||
          principalChanged);
      // Pair exchange mints a fresh device_id by default; retain push metadata only when
      // native explicitly confirms both identity and device_id are unchanged.
      const keepPush = replacing !== null && !identityChanged && exchanged.deviceChanged === false;
      const saved: SavedInstance = Object.freeze({
        pairing_id: pairingId,
        instance_id: exchanged.instanceId,
        base_url: pending.baseUrl,
        display_name: pending.displayName,
        alias: replacing?.alias ?? null,
        last_connected_at: now,
        last_active_at: now,
        handshake: toCachedHandshake(pending.handshake),
        push: keepPush ? replacing.push : createEmptyPushMeta(),
        offline_shell: null,
        queued_outbox_count: replacing && !identityChanged ? replacing.queued_outbox_count : 0,
        unread_count: 0,
        ...(verifiedPrincipal !== null && nextPrincipalHash !== null
          ? {
              principal: verifiedPrincipal,
              principal_hash: nextPrincipalHash,
            }
          : {}),
        ...(replacing && !identityChanged && replacing.spaces ? { spaces: replacing.spaces } : {}),
        ...(replacing && !identityChanged && replacing.linked_workbenches
          ? { linked_workbenches: replacing.linked_workbenches }
          : {}),
      });
      const next = reconcileLinkedWorkbenches(upsertInstance(this.#registry, saved, { makeActive: true }));
      await this.#persistRegistry(next);
      this.#statuses.set(pairingId, 'Online');
      this.#clearHeldPairing();
      this.#pendingConfirmation = null;
      this.#onboarding = emptyOnboarding();

      const opened = await this.#bridge.openInstance({ pairingId, mode: 'online' });
      await this.#applyOpenResult(pairingId, opened, false);
      return this.#registry.instances.find((i) => i.pairing_id === pairingId) ?? saved;
    } catch (err) {
      const code: PairErrorCode =
        err instanceof ZoneABridgeError && isPairErrorCode(err.code) ? err.code : 'network_error';
      const message =
        err instanceof ZoneABridgeError && !isPairErrorCode(err.code)
          ? scrubPairingSecrets(err.message, [pending.code])
          : describePairError(code);
      this.#pendingConfirmation = null;
      this.#patchOnboarding({ busy: false, pairErrorCode: code, pairErrorMessage: message });
      this.#view = 'onboarding';
      this.#emit();
      return null;
    }
  }

  /**
   * Prepare an RFC 8252 OIDC PKCE (`S256`) flow against `/api/auth/oidc/{start,callback,exchange}`.
   * Holds the PKCE `code_verifier` and `state` strictly in memory.
   */
  async prepareOidcPkce(args: {
    readonly baseUrl: string;
    readonly pairingId?: string;
    readonly redirectUri?: string;
    readonly state?: string;
    readonly codeVerifier?: string;
  }): Promise<OidcPkceRequest | null> {
    const norm = normalizeServerUrl(args.baseUrl);
    if (!norm.ok) {
      this.#notice = { tone: 'danger', message: scrubPairingSecrets(norm.error) };
      this.#emit();
      return null;
    }
    const existingProbe =
      this.#onboarding.probe.kind === 'verified' && this.#onboarding.probe.url.baseUrl === norm.value.baseUrl
        ? this.#onboarding.probe.handshake
        : null;
    let handshake = existingProbe;
    if (!handshake) {
      let res;
      try {
        res = await this.#bridge.probeServer({
          baseUrl: norm.value.baseUrl,
          timeoutMs: this.#probeTimeoutMs,
        });
      } catch (err) {
        this.#notice = {
          tone: 'warning',
          message: err instanceof ZoneABridgeError ? err.message : 'Unable to probe server before OIDC sign-in.',
        };
        this.#emit();
        return null;
      }
      if (res.status !== 'ok') {
        this.#notice = { tone: 'danger', message: 'Server is unreachable or requires proxy SSO before OIDC.' };
        this.#emit();
        return null;
      }
      handshake = res.handshake;
    }
    if (args.pairingId) {
      const saved = this.#registry.instances.find((i) => i.pairing_id === args.pairingId!.toLowerCase());
      if (saved && saved.instance_id !== handshake.instance_id) {
        this.#statuses.set(saved.pairing_id, 'Identity changed');
        this.#notice = { tone: 'danger', message: describePairError('identity_mismatch') };
        this.#emit();
        return null;
      }
    }
    const compat = evaluateProtocolCompatibility(handshake);
    if (compat.status !== 'compatible') {
      this.#notice = { tone: 'warning', message: compat.message };
      this.#emit();
      return null;
    }
    try {
      const req = createOidcPkceRequest({
        url: norm.value,
        handshake,
        ...(args.redirectUri !== undefined ? { redirectUri: args.redirectUri } : {}),
        ...(args.state !== undefined ? { state: args.state } : {}),
        ...(args.codeVerifier !== undefined ? { codeVerifier: args.codeVerifier } : {}),
      });
      this.#pendingOidc = Object.freeze({
        request: req,
        handshake,
        ...(args.pairingId !== undefined ? { pairingId: args.pairingId.toLowerCase() } : {}),
        deviceLabel: normalizeDeviceLabel(this.#onboarding.deviceLabel),
      });
      return req;
    } catch (err) {
      this.#notice = {
        tone: 'danger',
        message: err instanceof Error ? err.message : 'OIDC PKCE initialization failed.',
      };
      this.#emit();
      return null;
    }
  }

  /**
   * Complete an RFC 8252 `impromptu://auth/callback?code=...&state=...` redirect,
   * fail-closed on `state` or `code_verifier` mismatch, and create/update a
   * `PrincipalHash`-isolated `SavedInstance`.
   */
  async completeOidcCallback(
    callbackUri: string,
    opts: {
      readonly expectedState?: string | null;
      readonly codeVerifier?: string;
      readonly deviceLabel?: string;
      readonly registerCredential?: (pairingId: string, exchange: OidcExchangeSuccess) => Promise<void> | void;
    } = {},
  ): Promise<OidcExchangeResult> {
    const pending = this.#pendingOidc;
    if (!pending) {
      return {
        ok: false,
        code: 'invalid_callback',
        error: 'No OIDC PKCE login session is active.',
      };
    }
    this.#pendingOidc = null;

    const exchange = await exchangeOidcPkceCode({
      request: pending.request,
      callbackUri,
      deviceLabel: opts.deviceLabel ?? pending.deviceLabel,
      ...(opts.expectedState !== undefined ? { expectedState: opts.expectedState } : {}),
      ...(opts.codeVerifier !== undefined ? { codeVerifier: opts.codeVerifier } : {}),
      ...(this.#fetch !== undefined ? { fetch: this.#fetch } : {}),
    });

    if (!exchange.ok) {
      this.#notice = { tone: 'danger', message: exchange.error };
      this.#emit();
      return exchange;
    }

    const existingIds = new Set(this.#registry.instances.map((i) => i.pairing_id));
    const requestedPairing = pending.pairingId
      ? this.#registry.instances.find((i) => i.pairing_id === pending.pairingId) ?? null
      : null;
    const accountMatch = findPairingByAccount(
      this.#registry,
      pending.request.baseUrl,
      exchange.instanceId,
      exchange.principal,
    );
    // Keep distinct accounts on the same host strictly isolated under disjoint pairing_ids.
    const replacing =
      requestedPairing &&
      (resolvedPrincipalHash(requestedPairing) === null ||
        resolvedPrincipalHash(requestedPairing) === exchange.principalHash)
        ? requestedPairing
        : accountMatch;
    const pairingId = replacing ? replacing.pairing_id : this.#mintId(existingIds);

    await (opts.registerCredential ?? this.#onRegisterOidcCredential)?.(pairingId, exchange);
    const now = this.#now();
    this.#bumpPushModeGen(pairingId);
    this.#pushModeBase.delete(pairingId);
    this.#credentialIds.add(pairingId);
    this.#offlineBootFailed.delete(pairingId);

    const saved: SavedInstance = Object.freeze({
      pairing_id: pairingId,
      instance_id: exchange.instanceId,
      base_url: pending.request.baseUrl,
      display_name: pending.handshake.display_name,
      alias: replacing?.alias ?? null,
      last_connected_at: now,
      last_active_at: now,
      handshake: toCachedHandshake(pending.handshake),
      push: replacing ? replacing.push : createEmptyPushMeta(),
      offline_shell: null,
      queued_outbox_count: replacing ? replacing.queued_outbox_count : 0,
      unread_count: 0,
      principal: exchange.principal,
      principal_hash: exchange.principalHash,
      ...(replacing?.spaces ? { spaces: replacing.spaces } : {}),
      ...(replacing?.linked_workbenches ? { linked_workbenches: replacing.linked_workbenches } : {}),
    });

    const next = reconcileLinkedWorkbenches(upsertInstance(this.#registry, saved, { makeActive: true }));
    await this.#persistRegistry(next);
    this.#statuses.set(pairingId, 'Online');
    this.#clearHeldPairing();
    this.#pendingConfirmation = null;
    this.#onboarding = emptyOnboarding();
    this.#view = 'switcher';
    this.#notice = {
      tone: 'success',
      message: `Signed in as ${exchange.principal}.`,
    };
    this.#emit();
    return exchange;
  }

  /** Open the bridge-less reverse-proxy SSO or OIDC PKCE auth sheet and re-probe. */
  async openSso(args: {
    readonly baseUrl: string;
    readonly pairingId?: string;
    readonly oidc?: boolean;
  }): Promise<boolean> {
    if (args.oidc === true) {
      const pkce = await this.prepareOidcPkce({
        baseUrl: args.baseUrl,
        ...(args.pairingId !== undefined ? { pairingId: args.pairingId } : {}),
      });
      if (!pkce) return false;
      let res;
      try {
        res = await this.#bridge.openSso({
          baseUrl: pkce.baseUrl,
          ...(args.pairingId !== undefined ? { pairingId: args.pairingId } : {}),
          oidc: true,
          startUrl: pkce.startUrl,
          redirectUri: pkce.redirectUri,
          codeChallenge: pkce.codeChallenge,
          codeChallengeMethod: pkce.codeChallengeMethod,
          state: pkce.state,
        });
      } catch (err) {
        this.#pendingOidc = null;
        this.#notice = {
          tone: 'warning',
          message: err instanceof ZoneABridgeError ? err.message : 'SSO sign-in is unavailable.',
        };
        this.#emit();
        return false;
      }
      if (!res.completed) {
        this.#pendingOidc = null;
        this.#notice = { tone: 'info', message: 'SSO sign-in was cancelled.' };
        this.#emit();
        return false;
      }
      if (res.callbackUri) {
        const ex = await this.completeOidcCallback(res.callbackUri);
        return ex.ok;
      }
      this.#pendingOidc = null;
      if (args.pairingId) {
        await this.openInstance(args.pairingId);
      } else {
        await this.probeUrl(pkce.baseUrl);
      }
      return true;
    }

    let res;
    try {
      res = await this.#bridge.openSso(args);
    } catch (err) {
      this.#notice = {
        tone: 'warning',
        message: err instanceof ZoneABridgeError ? err.message : 'SSO sign-in is unavailable.',
      };
      this.#emit();
      return false;
    }
    if (!res.completed) {
      this.#notice = { tone: 'info', message: 'SSO sign-in was cancelled.' };
      this.#emit();
      return false;
    }
    if (args.pairingId) {
      await this.openInstance(args.pairingId);
    } else {
      await this.probeUrl(args.baseUrl);
    }
    return true;
  }

  async openExternal(url: string): Promise<boolean> {
    try {
      const res = await this.#bridge.openExternal(url);
      return res.opened;
    } catch (err) {
      this.#notice = {
        tone: 'danger',
        message: err instanceof Error ? err.message : 'Could not open external URL.',
      };
      this.#emit();
      return false;
    }
  }

  /**
   * Return immediately to an already-opened active workspace via `instance.open(mode: 'auto')`
   * so the native host can resume its live warm Zone B slot without re-probing or reloading.
   * Falls back to `openInstance` (full fail-closed probe) when no live session is tracked or
   * the pairing is missing credentials / flagged.
   */
  async resumeInstance(pairingIdRaw?: string): Promise<void> {
    const targetId = (pairingIdRaw ?? resolveActiveBackInstance(this.state)?.pairing_id ?? '').toLowerCase();
    if (!targetId) return;
    const inst = this.#registry.instances.find((i) => i.pairing_id === targetId);
    if (!inst) return;
    if (
      this.#openedPairingId !== targetId ||
      !this.#credentialIds.has(targetId) ||
      isBlockedForOfflineBoot(this.#computeStatus(inst))
    ) {
      await this.openInstance(targetId);
      return;
    }
    if (this.#registry.prefs.biometric_lock && !this.#biometricUnlocked) {
      const ok = await this.unlockBiometric('Unlock to open your paired Impromptu server');
      if (!ok) return;
      const fresh = this.#registry.instances.find((i) => i.pairing_id === targetId);
      if (!fresh) return;
      if (
        this.#openedPairingId !== targetId ||
        !this.#credentialIds.has(targetId) ||
        isBlockedForOfflineBoot(this.#computeStatus(fresh))
      ) {
        await this.openInstance(targetId);
        return;
      }
    }
    const gen = ++this.#openGen;
    this.#openingPairingId = targetId;
    this.#emit();
    let res: InstanceOpenResult;
    try {
      res = await this.#bridge.openInstance({ pairingId: targetId, mode: 'auto' });
    } catch (err) {
      if (gen !== this.#openGen) return;
      this.#openingPairingId = null;
      this.#notice = {
        tone: 'danger',
        message: err instanceof Error ? err.message : 'Could not return to server.',
      };
      this.#emit();
      return;
    }
    if (gen !== this.#openGen) return;
    this.#openingPairingId = null;
    await this.#applyOpenResult(targetId, res, false);
  }

  /**
   * Probe and open a saved pairing with fail-closed identity/TLS/skew/Tier-1
   * guards and single-attempt loop-free offline fallback (§2.4, §3.3, §3.4).
   */
  async openInstance(pairingIdRaw: string, route?: InstanceRoute): Promise<void> {
    const pairingId = pairingIdRaw.toLowerCase();
    const inst = this.#registry.instances.find((i) => i.pairing_id === pairingId);
    if (!inst) return;

    // Missing Tier 1 credentials: never boot InstanceView (specs/mobile-native.md).
    if (!this.#credentialIds.has(pairingId)) {
      const { changed } = this.#applyRegistry(this.#registry);
      if (changed) await this.#bridge.saveRegistry(this.#registry);
      const current = this.#registry.instances.find((i) => i.pairing_id === pairingId) ?? inst;
      this.#statuses.set(pairingId, 'Re-pair required');
      this.#setStatusCard(
        this.#buildRepairCard(
          current,
          'Device credentials are missing for this server (for example after restoring from backup). Re-pair to reconnect.',
        ),
      );
      return;
    }

    if (this.#registry.prefs.biometric_lock && !this.#biometricUnlocked) {
      const ok = await this.unlockBiometric('Unlock to open your paired Impromptu server');
      if (!ok) return;
    }

    const gen = ++this.#openGen;
    this.#openingPairingId = pairingId;
    this.#emit();

    let probe;
    try {
      probe = await this.#bridge.probeServer({
        baseUrl: inst.base_url,
        timeoutMs: this.#probeTimeoutMs,
      });
    } catch (err) {
      probe = {
        status: 'unreachable' as const,
        baseUrl: inst.base_url,
        error: err instanceof Error ? err.message : 'Network request failed.',
      };
    }
    if (gen !== this.#openGen) return;

    const latest = this.#registry.instances.find((i) => i.pairing_id === pairingId);
    if (!latest) {
      this.#openingPairingId = null;
      this.#emit();
      return;
    }

    if (probe.status === 'ok') {
      if (probe.handshake.instance_id !== latest.instance_id) {
        this.#openingPairingId = null;
        this.#statuses.set(pairingId, 'Identity changed');
        if (this.#openedPairingId === pairingId) {
          this.#openedPairingId = null;
          this.#openedMode = null;
        }
        this.#setStatusCard(this.#buildIdentityCard(latest, probe.handshake.instance_id));
        return;
      }

      const compat = evaluateProtocolCompatibility(probe.handshake);
      const now = this.#now();
      if (compat.status !== 'compatible') {
        this.#openingPairingId = null;
        const updated = updateInstance(this.#registry, pairingId, {
          display_name: probe.handshake.display_name,
          handshake: toCachedHandshake(probe.handshake),
        });
        await this.#persistRegistry(updated);
        this.#statuses.set(pairingId, 'Update needed');
        const refreshed = this.#registry.instances.find((i) => i.pairing_id === pairingId) ?? latest;
        this.#setStatusCard(this.#buildSkewCard(refreshed, compat));
        return;
      }

      const updated = updateInstance(
        this.#registry,
        pairingId,
        {
          display_name: probe.handshake.display_name,
          handshake: toCachedHandshake(probe.handshake),
          last_connected_at: now,
          last_active_at: now,
          unread_count: 0,
        },
        { makeActive: true },
      );
      let res: InstanceOpenResult;
      try {
        await this.#persistRegistry(updated);
        res = await this.#bridge.openInstance({
          pairingId,
          mode: 'online',
          ...(route !== undefined ? { route } : {}),
        });
      } catch (err) {
        if (gen !== this.#openGen) return;
        this.#openingPairingId = null;
        if (this.#view === 'loading') this.#view = 'switcher';
        this.#notice = {
          tone: 'danger',
          message: err instanceof Error ? err.message : 'Could not open server.',
        };
        this.#emit();
        return;
      }
      if (gen !== this.#openGen) return;
      this.#openingPairingId = null;
      await this.#applyOpenResult(pairingId, res, false);
      return;
    }

    if (probe.status === 'sso_required') {
      this.#openingPairingId = null;
      this.#missingCredentialIds.delete(pairingId);
      this.#statuses.set(pairingId, 'Re-pair required');
      this.#setStatusCard({
        pairingId,
        kind: 'sso_required',
        badge: 'Re-pair required',
        title: 'SSO sign-in required',
        message: 'A reverse-proxy identity gate intercepted discovery. Sign in with SSO to continue.',
        queuedOutboxCount: latest.queued_outbox_count,
        ...(probe.location !== undefined ? { location: probe.location } : {}),
        tailscaleHint: null,
        canRetry: true,
        canOpenBrowser: false,
        canOpenSso: true,
        canRepair: false,
        canDisconnect: true,
      });
      return;
    }

    if (probe.status === 'legacy') {
      this.#openingPairingId = null;
      this.#statuses.set(pairingId, 'Update needed');
      this.#setStatusCard({
        pairingId,
        kind: 'legacy',
        badge: 'Update needed',
        title: 'Update needed',
        message: 'Upgrade this Impromptu server to pair with the mobile app.',
        queuedOutboxCount: latest.queued_outbox_count,
        tailscaleHint: null,
        canRetry: true,
        canOpenBrowser: true,
        canOpenSso: false,
        canRepair: false,
        canDisconnect: true,
      });
      return;
    }

    // Unreachable: never boot cached offline shell on TLS failure or flagged status (specs/mobile-native.md).
    if (probe.tlsFailed === true) {
      this.#openingPairingId = null;
      this.#statuses.set(pairingId, 'Offline');
      this.#setStatusCard({
        pairingId,
        kind: 'tls_failed',
        badge: 'Offline',
        title: 'TLS verification failed',
        message: probe.error,
        queuedOutboxCount: latest.queued_outbox_count,
        tailscaleHint: resolveTailscaleHint(parseSavedUrl(latest.base_url), true),
        canRetry: true,
        canOpenBrowser: false,
        canOpenSso: false,
        canRepair: false,
        canDisconnect: true,
      });
      return;
    }

    const priorStatus = this.#computeStatus(latest);
    if (isBlockedForOfflineBoot(priorStatus)) {
      this.#openingPairingId = null;
      if (priorStatus === 'Identity changed') {
        this.#setStatusCard(this.#buildIdentityCard(latest));
      } else if (priorStatus === 'Update needed') {
        const compat = evaluateProtocolCompatibility(latest.handshake);
        if (compat.status !== 'compatible') {
          this.#setStatusCard(this.#buildSkewCard(latest, compat));
        } else {
          this.#setStatusCard(this.#buildOfflineCard(latest, probe.error));
        }
      } else {
        this.#setStatusCard(this.#buildRepairCard(latest, 'Re-pair required before opening this server.'));
      }
      return;
    }

    if (latest.offline_shell !== null && !this.#offlineBootFailed.has(pairingId)) {
      let res: InstanceOpenResult;
      try {
        res = await this.#bridge.openInstance({
          pairingId,
          mode: 'offline',
          ...(route !== undefined ? { route } : {}),
        });
      } catch (err) {
        if (gen !== this.#openGen) return;
        this.#openingPairingId = null;
        if (this.#view === 'loading') this.#view = 'switcher';
        this.#notice = {
          tone: 'danger',
          message: err instanceof Error ? err.message : 'Could not open server offline.',
        };
        this.#emit();
        return;
      }
      if (gen !== this.#openGen) return;
      this.#openingPairingId = null;
      await this.#applyOpenResult(pairingId, res, true);
      return;
    }

    this.#openingPairingId = null;
    this.#statuses.set(pairingId, 'Offline');
    const detail = this.#offlineBootFailed.has(pairingId)
      ? `${probe.error} Cached offline shell is unavailable until the next online connection.`
      : `${probe.error} Connect online once to warm the offline shell.`;
    this.#setStatusCard(this.#buildOfflineCard(latest, detail));
  }

  async #applyOpenResult(
    pairingId: string,
    res: InstanceOpenResult,
    wasOfflineAttempt: boolean,
  ): Promise<void> {
    if (res.registry) {
      const { changed } = this.#applyRegistry(res.registry);
      if (changed) await this.#bridge.saveRegistry(this.#registry);
    }
    if (res.state === 'opened_online') {
      this.#offlineBootFailed.delete(pairingId);
      for (const [id, st] of this.#statuses) {
        if (id !== pairingId && st === 'Connected') this.#statuses.set(id, 'Online');
      }
      this.#statuses.set(pairingId, 'Connected');
      this.#openedPairingId = pairingId;
      this.#openedMode = 'online';
      this.#statusCard = null;
      this.#view = 'switcher';
      this.#emit();
      return;
    }
    if (res.state === 'opened_offline') {
      this.#statuses.set(pairingId, 'Offline');
      this.#openedPairingId = pairingId;
      this.#openedMode = 'offline';
      const updated = updateInstance(
        this.#registry,
        pairingId,
        { last_active_at: this.#now(), unread_count: 0 },
        { makeActive: true },
      );
      await this.#persistRegistry(updated);
      this.#statusCard = null;
      this.#view = 'switcher';
      this.#emit();
      return;
    }

    if (res.state === 'fallback' && res.reason === OPEN_CANCELLED_REASON) {
      if (this.#view === 'loading') {
        this.showSwitcher();
      } else {
        this.#emit();
      }
      return;
    }

    await this.#handleFallback(
      pairingId,
      res.reason ?? (wasOfflineAttempt ? 'Cached offline shell could not be loaded.' : 'Could not open server.'),
    );
  }

  async #handleFallback(pairingId: string, reason: string, showCard = true): Promise<void> {
    this.#offlineBootFailed.add(pairingId);
    if (this.#openedPairingId === pairingId) {
      this.#openedPairingId = null;
      this.#openedMode = null;
    }
    const cleared = clearOfflineShell(this.#registry, pairingId);
    if (cleared !== this.#registry) {
      await this.#persistRegistry(cleared);
    }
    const inst = this.#registry.instances.find((i) => i.pairing_id === pairingId);
    if (!inst) {
      if (showCard) this.showSwitcher();
      else this.#emit();
      return;
    }
    if (reason === 'auth_required') {
      this.#missingCredentialIds.delete(pairingId);
      this.#statuses.set(pairingId, 'Re-pair required');
      if (!showCard) {
        this.#emit();
        return;
      }
      this.#setStatusCard(
        this.#buildRepairCard(
          inst,
          'Your session expired and could not be refreshed. Re-pair to reconnect; queued offline data stays intact on this device.',
        ),
      );
      return;
    }
    if (reason === 'identity_mismatch') {
      this.#statuses.set(pairingId, 'Identity changed');
      if (!showCard) {
        this.#emit();
        return;
      }
      this.#setStatusCard(this.#buildIdentityCard(inst));
      return;
    }
    if (reason === 'protocol_skew') {
      this.#statuses.set(pairingId, 'Update needed');
      if (!showCard) {
        this.#emit();
        return;
      }
      const compat = evaluateProtocolCompatibility(inst.handshake);
      this.#setStatusCard(
        compat.status !== 'compatible'
          ? this.#buildSkewCard(inst, compat)
          : {
              pairingId,
              kind: 'update_needed',
              badge: 'Update needed',
              title: 'Update needed',
              message: 'Server protocol version is incompatible with this app version.',
              queuedOutboxCount: inst.queued_outbox_count,
              tailscaleHint: null,
              canRetry: true,
              canOpenBrowser: false,
              canOpenSso: false,
              canRepair: false,
              canDisconnect: true,
            },
      );
      return;
    }
    this.#statuses.set(pairingId, 'Offline');
    if (!showCard) {
      this.#emit();
      return;
    }
    this.#setStatusCard(this.#buildOfflineCard(inst, reason));
  }

  /** Retry opening the server shown on the current status card (probes network; never loops offline). */
  async retryStatusCard(): Promise<void> {
    if (!this.#statusCard) return;
    await this.openInstance(this.#statusCard.pairingId);
  }

  /** Refresh health/version badges across saved servers without opening any InstanceView. */
  async refreshStatuses(): Promise<void> {
    await Promise.all(
      this.#registry.instances.map(async (inst) => {
        if (!this.#credentialIds.has(inst.pairing_id)) {
          this.#statuses.set(inst.pairing_id, 'Re-pair required');
          return;
        }
        try {
          const res = await this.#bridge.probeServer({
            baseUrl: inst.base_url,
            timeoutMs: this.#probeTimeoutMs,
          });
          if (res.status === 'ok') {
            if (res.handshake.instance_id !== inst.instance_id) {
              this.#statuses.set(inst.pairing_id, 'Identity changed');
            } else if (evaluateProtocolCompatibility(res.handshake).status !== 'compatible') {
              this.#statuses.set(inst.pairing_id, 'Update needed');
            } else {
              this.#statuses.set(
                inst.pairing_id,
                this.#openedPairingId === inst.pairing_id && this.#openedMode === 'online'
                  ? 'Connected'
                  : 'Online',
              );
            }
          } else if (res.status === 'legacy') {
            this.#statuses.set(inst.pairing_id, 'Update needed');
          } else if (res.status === 'sso_required') {
            this.#missingCredentialIds.delete(inst.pairing_id);
            this.#statuses.set(inst.pairing_id, 'Re-pair required');
          } else if (!isBlockedForOfflineBoot(this.#statuses.get(inst.pairing_id))) {
            this.#statuses.set(inst.pairing_id, 'Offline');
          }
        } catch {
          if (!isBlockedForOfflineBoot(this.#statuses.get(inst.pairing_id))) {
            this.#statuses.set(inst.pairing_id, 'Offline');
          }
        }
      }),
    );
    this.#emit();
  }

  async renameAlias(pairingId: string, alias: string | null): Promise<void> {
    const next = renameInstanceAlias(this.#registry, pairingId, alias);
    await this.#persistRegistry(next);
    this.#notice = { tone: 'success', message: 'Saved local server alias.' };
    this.#emit();
  }

  #bumpPushModeGen(pairingId: string): number {
    const key = pairingId.toLowerCase();
    const next = (this.#pushModeGen.get(key) ?? 0) + 1;
    this.#pushModeGen.set(key, next);
    return next;
  }

  async setPushMode(pairingId: string, mode: PushMode | 'off'): Promise<void> {
    const key = pairingId.toLowerCase();
    const prevInst = this.#registry.instances.find((i) => i.pairing_id === key);
    if (!prevInst) return;
    const optimistic = setInstancePushMode(this.#registry, key, mode);
    const gen = this.#bumpPushModeGen(key);
    if (!this.#pushModeBase.has(key)) {
      this.#pushModeBase.set(key, prevInst.push);
    }
    this.#applyRegistry(optimistic);
    this.#emit();
    try {
      const res = await this.#bridge.setInstancePushMode(key, mode);
      if (this.#disposed || this.#pushModeGen.get(key) !== gen) return;
      this.#pushModeBase.delete(key);
      if (!this.#registry.instances.some((i) => i.pairing_id === key)) return;
      const returnedInst = res.registry.instances.find((i) => i.pairing_id === key);
      if (!returnedInst) {
        this.#applyRegistry(removeInstance(this.#registry, key));
        this.#emit();
        return;
      }
      // Merge only this pairing's push metadata so a stale response can never resurrect a
      // disconnected pairing via saveRegistry or clobber concurrent alias/sibling edits.
      this.#applyRegistry(updateInstance(this.#registry, key, { push: returnedInst.push }));
      if (!res.ok) {
        this.#notice = {
          tone: 'warning',
          message: res.reason ?? 'Push notifications could not be updated right now.',
        };
      } else {
        this.#notice = {
          tone: 'success',
          message:
            mode === 'off'
              ? 'Push notifications turned off for this server.'
              : mode === 'e2ee'
                ? 'Encrypted (E2EE) push notifications enabled.'
                : 'Wake-only push notifications enabled.',
        };
      }
    } catch (err) {
      if (this.#disposed || this.#pushModeGen.get(key) !== gen) return;
      const rollbackPush = this.#pushModeBase.get(key) ?? prevInst.push;
      this.#pushModeBase.delete(key);
      // Restore only this pairing's prior push metadata if still present (never resurrect a disconnect).
      if (this.#registry.instances.some((i) => i.pairing_id === key)) {
        const rolledBack = updateInstance(this.#registry, key, { push: rollbackPush });
        this.#applyRegistry(rolledBack);
      }
      const detail = err instanceof Error && err.message.trim()
        ? scrubPairingSecrets(err.message.trim())
        : 'Push notifications could not be updated right now.';
      this.#notice = { tone: 'warning', message: detail };
    }
    this.#emit();
  }

  /** Atomic offline-safe Disconnect & Revoke (§3.5, offline.md §6.3). */
  async disconnectInstance(pairingIdRaw: string): Promise<{ readonly serverRevoked: boolean }> {
    const pairingId = pairingIdRaw.toLowerCase();
    this.#openGen += 1;
    this.#openingPairingId = null;
    this.#bumpPushModeGen(pairingId);
    this.#pushModeBase.delete(pairingId);
    let serverRevoked = false;
    try {
      const res = await this.#bridge.disconnectInstance(pairingId);
      serverRevoked = res.serverRevoked;
      this.#credentialIds.delete(pairingId);
      const ensured = reconcileLinkedWorkbenches(removeInstance(res.registry, pairingId));
      const { changed } = this.#applyRegistry(ensured);
      if (changed || ensured !== res.registry) {
        await this.#bridge.saveRegistry(this.#registry);
      }
    } catch {
      this.#credentialIds.delete(pairingId);
      const next = reconcileLinkedWorkbenches(removeInstance(this.#registry, pairingId));
      this.#applyRegistry(next);
      try {
        await this.#bridge.saveRegistry(this.#registry);
      } catch {
        // Local in-memory state remains wiped.
      }
    }
    this.#statuses.delete(pairingId);
    this.#offlineBootFailed.delete(pairingId);
    this.#revokedStoresByPairing.delete(pairingId);
    this.#wakeDeltaSinceByPairing.delete(pairingId);
    if (this.#statusCard?.pairingId === pairingId) this.#statusCard = null;
    this.#notice = serverRevoked
      ? { tone: 'success', message: 'Disconnected, revoked device token, and wiped local data.' }
      : {
          tone: 'warning',
          message:
            'Disconnected and wiped all local data. Server revocation could not complete offline — revoke this device in Settings → Paired Devices on the server if needed.',
        };
    this.#view = this.#registry.instances.length > 0 ? 'switcher' : 'onboarding';
    this.#emit();
    return { serverRevoked };
  }

  async reportIssue(args: {
    readonly pairingId?: string;
    readonly baseUrl?: string;
    readonly summary: string;
  }): Promise<boolean> {
    const clean = args.summary.trim();
    if (!clean) return false;
    const secrets: string[] = [];
    if (this.#heldPairing?.code) secrets.push(this.#heldPairing.code);
    if (this.#pendingConfirmation?.code) secrets.push(this.#pendingConfirmation.code);
    if (normalizeShortCode(this.#onboarding.codeInput) !== null) {
      secrets.push(this.#onboarding.codeInput);
    }
    let res: { readonly submitted: boolean };
    try {
      res = await this.#bridge.reportIssue({
        ...(args.pairingId !== undefined ? { pairingId: args.pairingId } : {}),
        ...(args.baseUrl !== undefined ? { baseUrl: scrubPairingUrl(args.baseUrl) } : {}),
        summary: scrubPairingSecrets(clean, secrets),
      });
    } catch (err) {
      this.#notice = {
        tone: 'warning',
        message: err instanceof ZoneABridgeError ? err.message : 'Report could not be submitted right now.',
      };
      this.#emit();
      return false;
    }
    this.#notice = res.submitted
      ? { tone: 'success', message: 'Report submitted.' }
      : { tone: 'warning', message: 'Report could not be submitted right now.' };
    this.#emit();
    return res.submitted;
  }

  async updatePrefs(patch: Partial<RegistryPrefs>): Promise<void> {
    const prev = this.#registry;
    const next = updatePrefs(this.#registry, patch);
    try {
      await this.#persistRegistry(next);
    } catch (err) {
      this.#registry = prev;
      this.#notice = {
        tone: 'warning',
        message: err instanceof ZoneABridgeError ? err.message : 'Could not save preferences.',
      };
    }
    this.#emit();
  }

  /** Handle a validated native -> Zone A `imp:zone-a` event. */
  async handleNativeEvent(event: ZoneANativeEvent): Promise<void> {
    if (this.#disposed) return;
    switch (event.type) {
      case 'registry_updated': {
        const { changed } = this.#applyRegistry(event.registry, event.credentialPairingIds);
        for (const id of [...this.#pushModeBase.keys()]) {
          const live = this.#registry.instances.find((i) => i.pairing_id === id);
          if (live) {
            this.#pushModeBase.set(id, live.push);
          } else {
            this.#bumpPushModeGen(id);
            this.#pushModeBase.delete(id);
          }
        }
        if (changed) {
          await this.#bridge.saveRegistry(this.#registry);
        }
        if (this.#view !== 'confirm_origin') {
          if (this.#registry.instances.length === 0) {
            this.#view = 'onboarding';
          } else if (
            this.#view === 'onboarding' &&
            this.#onboarding.probe.kind === 'idle' &&
            !this.#onboarding.urlInput &&
            !this.#onboarding.tailscaleRetry
          ) {
            this.#view = 'switcher';
          }
        }
        this.#emit();
        return;
      }
      case 'instance_fallback': {
        const fbKey = event.pairingId.toLowerCase();
        const isOpeningThis = this.#openingPairingId === fbKey;
        const otherOpening = this.#openingPairingId !== null && !isOpeningThis;
        const otherOpened = this.#openedPairingId !== null && this.#openedPairingId !== fbKey;
        if (!otherOpening) {
          this.#openGen += 1;
          this.#openingPairingId = null;
        }
        const { changed } = this.#applyRegistry(event.registry);
        if (
          event.reason === 'identity_mismatch' ||
          !this.#registry.instances.some((i) => i.pairing_id === fbKey)
        ) {
          this.#bumpPushModeGen(fbKey);
          this.#pushModeBase.delete(fbKey);
        }
        if (changed) {
          await this.#bridge.saveRegistry(this.#registry);
        }
        await this.#handleFallback(fbKey, event.reason, !this.#booting && !otherOpening && (isOpeningThis || !otherOpened));
        return;
      }
      case 'pair_uri':
        await this.handlePairingUri(event.uri);
        return;
      case 'deep_link': {
        const targetStore = event.route.store?.toLowerCase();
        if (event.pairingId) {
          const targetId = event.pairingId.toLowerCase();
          const exact = this.#registry.instances.find(
            (i) => i.pairing_id === targetId && i.instance_id === event.instanceId,
          );
          if (exact) {
            if (targetStore && this.isSpaceRevoked(exact.pairing_id, targetStore)) {
              this.#notice = {
                tone: 'warning',
                message: `Access to shared space "${targetStore}" was revoked.`,
              };
              this.showSwitcher();
            } else {
              await this.openInstance(exact.pairing_id, event.route);
            }
          } else {
            this.#notice = {
              tone: 'warning',
              message: 'No paired server matches that notification link.',
            };
            this.showSwitcher();
          }
          return;
        }
        const matches = this.#registry.instances.filter((i) => i.instance_id === event.instanceId);
        if (matches.length === 1) {
          const only = matches[0]!;
          if (targetStore && this.isSpaceRevoked(only.pairing_id, targetStore)) {
            this.#notice = {
              tone: 'warning',
              message: `Access to shared space "${targetStore}" was revoked.`,
            };
            this.showSwitcher();
          } else {
            await this.openInstance(only.pairing_id, event.route);
          }
        } else if (matches.length > 1) {
          this.#notice = {
            tone: 'warning',
            message: 'Multiple paired servers report that instance_id. Choose the intended server below.',
          };
          this.#view = 'switcher';
          this.#emit();
        } else {
          this.#notice = {
            tone: 'warning',
            message: 'No paired server matches that link. Add or pair the server first.',
          };
          this.showSwitcher();
        }
        return;
      }
      case 'ui_bundle_updated': {
        this.#uiBundle = event.status;
        this.#emit();
        return;
      }
      case 'host_constraints': {
        // Applied to :root and @imp/core/prefetch by attachZoneAHostConstraints.
        return;
      }
      case 'switcher_opened': {
        this.#openGen += 1;
        this.#openingPairingId = null;
        if (this.#booting) {
          this.#pendingSwitcherOpen = { activePairingId: event.activePairingId };
          return;
        }
        this.#applySwitcherOpened(event.activePairingId);
        return;
      }
      case 'switcher_presentation': {
        if (!event.embedded) {
          if (this.#embed === null) return;
          this.#embed = null;
          this.#syncFullscreen();
          this.#emit();
          return;
        }
        this.#embed = Object.freeze({
          theme: event.theme,
          scheme: event.scheme,
          backgroundColor: event.backgroundColor,
        });
        this.#syncFullscreen();
        if (this.#booting) {
          this.#pendingSwitcherOpen = { activePairingId: event.activePairingId };
          this.#emit();
          return;
        }
        // Keep the current sub-view: Workbench hides and reshows the embed around its own menus.
        this.#syncOpenedPairing(event.activePairingId);
        this.#emit();
        return;
      }
      case 'switcher_action': {
        if (this.#embed === null || this.#booting) return;
        if (event.action === 'add') this.showAddServer();
        else if (event.action === 'settings') this.showSettings();
        else await this.refreshStatuses();
        return;
      }
    }
  }

  #takePendingSwitcherOpen(): { readonly activePairingId: string | null } | null {
    const pending = this.#pendingSwitcherOpen;
    this.#pendingSwitcherOpen = null;
    return pending;
  }

  #applySwitcherOpened(activePairingId: string | null): void {
    this.#syncOpenedPairing(activePairingId);
    this.showSwitcher();
  }

  #syncOpenedPairing(activePairingId: string | null): void {
    if (activePairingId) {
      const id = activePairingId.toLowerCase();
      const inst = this.#registry.instances.find((i) => i.pairing_id === id);
      if (inst && this.#credentialIds.has(id) && !isBlockedForOfflineBoot(this.#computeStatus(inst))) {
        if (this.#openedPairingId !== id) this.#openedMode = null;
        this.#openedPairingId = id;
      } else {
        this.#openedPairingId = null;
        this.#openedMode = null;
      }
    } else {
      this.#openedPairingId = null;
      this.#openedMode = null;
    }
  }

  // ── Live UI asset bundle hot-reload (versioned + SHA-256 verified) ──

  async refreshUiBundleStatus(): Promise<UiBundleStatus | null> {
    if (this.#disposed) return null;
    try {
      const status = await this.#bridge.getUiBundleStatus();
      if (!this.#disposed) {
        this.#uiBundle = status;
        this.#emit();
      }
      return status;
    } catch {
      return null;
    }
  }

  async checkUiBundle(): Promise<UiBundleCheckResult | null> {
    if (this.#disposed || this.#uiBundleBusy) return null;
    this.#uiBundleBusy = true;
    this.#notice = null;
    this.#emit();
    try {
      const res = await this.#bridge.checkUiBundle();
      if (this.#disposed) return res;
      this.#uiBundle = res.status;
      this.#uiBundleBusy = false;
      if (
        (res.outcome === 'updated' || res.outcome === 'up_to_date') &&
        res.status.pendingUpdateVersion &&
        !res.status.pinnedToBundled
      ) {
        this.#notice = {
          tone: 'info',
          message: `UI update ${res.status.pendingUpdateVersion} is ready — tap Update UI to reload.`,
        };
      } else if (res.outcome === 'updated') {
        this.#notice = {
          tone: 'info',
          message: `Updated Impromptu UI to ${res.status.activeVersion}.`,
        };
      } else if (res.outcome === 'up_to_date') {
        this.#notice = {
          tone: 'info',
          message: `Impromptu UI is up to date (${res.status.activeVersion}).`,
        };
      } else if (res.outcome === 'pinned') {
        this.#notice = {
          tone: 'info',
          message: `Pinned to bundled UI (${res.status.bundledVersion}).`,
        };
      } else if (res.outcome === 'rolled_back') {
        this.#notice = {
          tone: 'warning',
          message: `Reverted to bundled UI (${res.status.bundledVersion}).`,
        };
      } else {
        this.#notice = {
          tone: 'warning',
          message: res.reason ?? `Kept current UI (${res.status.activeVersion}).`,
        };
      }
      this.#emit();
      return res;
    } catch (err) {
      if (this.#disposed) return null;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'danger',
        message: err instanceof ZoneABridgeError ? err.message : 'UI update check failed.',
      };
      this.#emit();
      return null;
    }
  }

  /** Explicitly activates and hot-reloads a verified staged OTA UI bundle (`uiBundle.apply`). */
  async applyUiBundle(): Promise<UiBundleStatus | null> {
    if (this.#disposed || this.#uiBundleBusy) return null;
    const prevActive = this.#uiBundle?.activeVersion;
    const prevPending = this.#uiBundle?.pendingUpdateVersion;
    this.#uiBundleBusy = true;
    this.#notice = null;
    this.#emit();
    try {
      const status = await this.#bridge.applyUiBundle();
      if (this.#disposed) return status;
      this.#uiBundle = status;
      this.#uiBundleBusy = false;
      if (status.pinnedToBundled) {
        this.#notice = {
          tone: 'info',
          message: `Pinned to bundled UI (${status.bundledVersion}).`,
        };
      } else if (status.pendingUpdateVersion) {
        this.#notice = {
          tone: 'info',
          message: `UI update ${status.pendingUpdateVersion} is ready — tap Update UI to reload.`,
        };
      } else if (
        (prevPending !== undefined && status.activeVersion === prevPending) ||
        (prevActive !== undefined && status.activeVersion !== prevActive)
      ) {
        this.#notice = {
          tone: 'info',
          message: `Updated Impromptu UI to ${status.activeVersion}.`,
        };
      } else {
        this.#notice = {
          tone: 'info',
          message: `Impromptu UI is up to date (${status.activeVersion}).`,
        };
      }
      this.#emit();
      return status;
    } catch (err) {
      if (this.#disposed) return null;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'danger',
        message: err instanceof ZoneABridgeError ? err.message : 'Unable to apply UI update.',
      };
      this.#emit();
      return null;
    }
  }

  async setUiBundlePinned(pinned: boolean): Promise<UiBundleStatus | null> {
    if (this.#disposed || this.#uiBundleBusy) return null;
    this.#uiBundleBusy = true;
    this.#emit();
    try {
      const status = await this.#bridge.setUiBundlePinned(pinned);
      if (this.#disposed) return status;
      this.#uiBundle = status;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'info',
        message: pinned
          ? `Pinned to bundled UI (${status.bundledVersion}).`
          : `Live UI updates enabled (active: ${status.activeVersion}).`,
      };
      this.#emit();
      return status;
    } catch (err) {
      if (this.#disposed) return null;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'danger',
        message: err instanceof ZoneABridgeError ? err.message : 'Unable to update UI pin preference.',
      };
      this.#emit();
      return null;
    }
  }

  async resetUiBundle(): Promise<UiBundleStatus | null> {
    if (this.#disposed || this.#uiBundleBusy) return null;
    this.#uiBundleBusy = true;
    this.#emit();
    try {
      const status = await this.#bridge.resetUiBundle();
      if (this.#disposed) return status;
      this.#uiBundle = status;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'info',
        message: `Reset to bundled UI (${status.bundledVersion}).`,
      };
      this.#emit();
      return status;
    } catch (err) {
      if (this.#disposed) return null;
      this.#uiBundleBusy = false;
      this.#notice = {
        tone: 'danger',
        message: err instanceof ZoneABridgeError ? err.message : 'Unable to reset cached UI bundle.',
      };
      this.#emit();
      return null;
    }
  }

  // ── Multi-User M6.1: Push Envelopes, /?store=<id> Deep Links, Zone B Sync & Single-Space Wipe ──

  /** True if `storeId` was revoked for `pairingId` in this session. */
  isSpaceRevoked(pairingIdRaw: string, storeIdRaw: string): boolean {
    const key = pairingIdRaw.toLowerCase();
    const storeId = storeIdRaw.trim().toLowerCase();
    if (!storeId || storeId === 'default' || storeId === 'personal') return false;
    return this.#revokedStoresByPairing.get(key)?.has(storeId) === true;
  }

  /**
   * Align Zone A `SavedInstance` metadata with Zone B spaces and Linked Workbenches
   * (`specs/multi-user.md`) and refresh `paired_pairing_id` cross-links.
   */
  async syncZoneBMetadata(
    pairingIdRaw: string,
    args: {
      readonly spaces?: readonly ZoneBSpaceInput[];
      readonly linkedWorkbenches?: readonly ZoneBLinkedWorkbenchInput[];
    },
  ): Promise<SavedInstance | null> {
    const key = pairingIdRaw.toLowerCase();
    if (!this.#registry.instances.some((i) => i.pairing_id === key)) return null;
    const aligned = reconcileLinkedWorkbenches(alignInstanceWithZoneB(this.#registry, key, args));
    await this.#persistRegistry(aligned);
    this.#emit();
    return this.#registry.instances.find((i) => i.pairing_id === key) ?? null;
  }

  /**
   * Single-space revocation wipe (`403` / `member_revoked`, `specs/multi-user.md`):
   * purges ONLY the revoked `storeId`'s cached state & push subscription for `(pairingId, principalHash)`
   * without disturbing `Personal` (`default`/`personal`), sibling spaces, or sibling `pairing_id`s.
   */
  async handleSpaceRevoked(
    pairingIdRaw: string,
    storeIdRaw: string,
    opts: { readonly reason?: string; readonly storage?: StorageLike | null } = {},
  ): Promise<{ readonly wiped: boolean; readonly purgedKeys: number }> {
    const key = pairingIdRaw.toLowerCase();
    const storeId = storeIdRaw.trim().toLowerCase();
    if (!isValidWorkbenchSpaceId(storeId) || storeId === 'default' || storeId === 'personal') {
      return { wiped: false, purgedKeys: 0 };
    }
    const inst = this.#registry.instances.find((i) => i.pairing_id === key);
    if (!inst) {
      return { wiped: false, purgedKeys: 0 };
    }
    const principalHash = resolvedPrincipalHash(inst) ?? computePrincipalHash(null, true);
    let set = this.#revokedStoresByPairing.get(key);
    if (!set) {
      set = new Set<string>();
      this.#revokedStoresByPairing.set(key, set);
    }
    set.add(storeId);

    const storage = opts.storage !== undefined ? opts.storage : this.#storage;
    const purgedKeys = purgeScopedSpaceKeys(storage, {
      instanceId: inst.instance_id,
      principalHash,
      storeId,
      pairingId: key,
    });
    let wiped = true;
    try {
      const wipeRes = await this.#onWipeSpacePartition({
        pairingId: key,
        instanceId: inst.instance_id,
        principalHash,
        storeId,
      });
      if (wipeRes !== undefined && wipeRes.wiped !== true) {
        wiped = false;
      }
    } catch {
      wiped = false;
    }
    const next = purgeRevokedSpaceFromInstance(this.#registry, key, storeId);
    if (next !== this.#registry) {
      await this.#persistRegistry(next);
    }
    this.#notice = {
      tone: 'warning',
      message: wiped
        ? opts.reason?.trim() ||
          `Access to shared space "${storeId}" was revoked; cached state for that space was cleared.`
        : `Access to shared space "${storeId}" was revoked; local state was cleared, but native and background cleanup could not be confirmed.`,
    };
    this.#emit();
    return { wiped, purgedKeys };
  }

  /**
   * Process an incoming push notification (`e2ee` or zero-content `wake`) strictly per
   * `specs/multi-user.md`:
   * - Outer `e2ee` and `mode = "wake"` envelopes MUST contain zero `store_id` or target metadata.
   * - `e2ee` extracts `route.store` strictly from decrypted HPKE plaintext.
   * - `wake` fetches authorized summary & `store_id` post-wake from Option B `GET /api/{inbox,feed}?stores=all`.
   */
  async handlePushNotificationEnvelope(args: {
    readonly pairingId: string;
    readonly envelope: unknown;
    readonly decryptPlaintext?: (
      env: Extract<PushRelayEnvelope, { readonly mode: 'e2ee' }>,
    ) => Promise<unknown> | unknown;
    readonly accessToken?: string;
    readonly fetch?: typeof fetch;
  }): Promise<PushNotificationDispatchResult> {
    const key = args.pairingId.toLowerCase();
    const inst = this.#registry.instances.find((i) => i.pairing_id === key);
    if (!inst) {
      return { ok: false, reason: 'Unknown pairing_id for push notification.' };
    }
    const envRes = validateOuterPushEnvelope(args.envelope);
    if (!envRes.ok) {
      return { ok: false, reason: envRes.error };
    }

    if (envRes.value.mode === 'e2ee') {
      if (!args.decryptPlaintext) {
        return { ok: false, reason: 'Missing HPKE decryption handler for e2ee push envelope.' };
      }
      let rawPlain: unknown;
      try {
        rawPlain = await args.decryptPlaintext(envRes.value);
      } catch (err) {
        return { ok: false, reason: err instanceof Error ? err.message : 'HPKE decryption failed.' };
      }
      const parsed = parseDecryptedPushPlaintext(rawPlain);
      if (!parsed.ok) {
        return { ok: false, reason: parsed.error };
      }
      const targetStore = parsed.value.route.store?.toLowerCase();
      if (targetStore && this.isSpaceRevoked(key, targetStore)) {
        return { ok: false, reason: `Space "${targetStore}" is revoked.` };
      }
      const deepLinkUrl = buildWorkbenchDeepLinkUrl(inst.base_url, parsed.value.route);
      return {
        ok: true,
        mode: 'e2ee',
        pairingId: key,
        route: parsed.value.route,
        plaintext: parsed.value,
        deepLinkUrl,
      };
    }

    const fetchFn = args.fetch ?? this.#fetch;
    const storeApiPrefix =
      inst.handshake.store_api_prefix ??
      (inst.handshake.role === 'store' || inst.handshake.role === 'ui' ? '/api/v1' : undefined);
    const priorSince = this.#wakeDeltaSinceByPairing.get(key);
    const postWake = await fetchPostWakeStoresAll({
      baseUrl: inst.base_url,
      ...(args.accessToken !== undefined ? { accessToken: args.accessToken } : {}),
      ...(storeApiPrefix !== undefined ? { storeApiPrefix } : {}),
      ...(priorSince !== undefined ? { sinceSeq: priorSince } : {}),
      ...(fetchFn !== undefined ? { fetch: fetchFn } : {}),
    });
    if (postWake.headSeq !== undefined) {
      this.#wakeDeltaSinceByPairing.set(key, postWake.headSeq);
    }
    let unconfirmedWipeNotice: ZoneANotice | null = null;
    for (const revokedStore of postWake.revokedStores) {
      const wipeRes = await this.handleSpaceRevoked(key, revokedStore);
      if (!wipeRes.wiped && this.isSpaceRevoked(key, revokedStore) && this.#notice) {
        unconfirmedWipeNotice = this.#notice;
      }
    }
    if (unconfirmedWipeNotice && this.#notice !== unconfirmedWipeNotice) {
      this.#notice = unconfirmedWipeNotice;
      this.#emit();
    }
    if (postWake.authExpired) {
      this.#missingCredentialIds.delete(key);
      this.#statuses.set(key, 'Re-pair required');
      this.#emit();
      return { ok: false, reason: 'Device session expired during wake sync.' };
    }
    const usableItems = postWake.items.filter((it) => !this.isSpaceRevoked(key, it.storeId));
    const first = usableItems[0];
    const deepLinkUrl = first ? buildWorkbenchDeepLinkUrl(inst.base_url, first.route) : null;
    return {
      ok: true,
      mode: 'wake',
      pairingId: key,
      items: Object.freeze(usableItems),
      revokedStores: postWake.revokedStores,
      deepLinkUrl,
    };
  }

  /**
   * Open a Zone B `/?store=<id>&...` or `impromptu://open?store=<id>&...` deep link
   * against the matching `SavedInstance`, failing closed on revoked shared spaces.
   */
  async openDeepLinkUrl(
    rawUrl: string,
    opts: { readonly pairingId?: string } = {},
  ): Promise<{ readonly ok: true; readonly pairingId: string; readonly route: InstanceRoute; readonly url: string } | { readonly ok: false; readonly reason: string }> {
    const parsed = parseWorkbenchDeepLinkUrl(rawUrl);
    if (!parsed.ok) {
      this.#notice = { tone: 'warning', message: parsed.error };
      this.#emit();
      return { ok: false, reason: parsed.error };
    }

    let target: SavedInstance | null = null;
    if (opts.pairingId) {
      const wantId = opts.pairingId.toLowerCase();
      target =
        this.#registry.instances.find(
          (i) =>
            i.pairing_id === wantId &&
            (parsed.baseUrl === null || i.base_url === parsed.baseUrl) &&
            (parsed.instanceId === null || i.instance_id === parsed.instanceId),
        ) ?? null;
    } else if (parsed.instanceId) {
      const matches = this.#registry.instances.filter((i) => i.instance_id === parsed.instanceId);
      target =
        matches.find((i) => i.pairing_id === this.#registry.active_pairing_id) ??
        (matches.length === 1 ? matches[0]! : null);
    } else if (parsed.baseUrl) {
      const matches = this.#registry.instances.filter((i) => i.base_url === parsed.baseUrl);
      target =
        matches.find((i) => i.pairing_id === this.#registry.active_pairing_id) ??
        (matches.length === 1 ? matches[0]! : null);
    }

    if (!target) {
      const reason = 'No unambiguous paired server matches that deep link.';
      this.#notice = { tone: 'warning', message: reason };
      this.showSwitcher();
      return { ok: false, reason };
    }

    const store = parsed.route.store?.toLowerCase();
    if (store && this.isSpaceRevoked(target.pairing_id, store)) {
      const reason = `Access to shared space "${store}" was revoked.`;
      this.#notice = { tone: 'warning', message: reason };
      this.showSwitcher();
      return { ok: false, reason };
    }

    await this.openInstance(target.pairing_id, parsed.route);
    return {
      ok: true,
      pairingId: target.pairing_id,
      route: parsed.route,
      url: buildWorkbenchDeepLinkUrl(target.base_url, parsed.route),
    };
  }
}
