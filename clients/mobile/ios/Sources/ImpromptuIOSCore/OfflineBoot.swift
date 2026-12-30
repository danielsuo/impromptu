import Foundation

/// `WarmPolicy` surfaced to Zone B via `ImpHost.offline.getWarmPolicy()` (§4.4).
public struct WarmPolicy: Equatable, Sendable {
    public let warmedUIVersion: String?
    public let warmedSchemaVersion: Int64?
    public let warmedAtMs: Int64?
    public let needsRewarm: Bool
    public let isExpensive: Bool
    public let isConstrained: Bool
    public let lowStorage: Bool

    public init(
        warmedUIVersion: String?,
        warmedSchemaVersion: Int64?,
        warmedAtMs: Int64?,
        needsRewarm: Bool,
        isExpensive: Bool,
        isConstrained: Bool,
        lowStorage: Bool
    ) {
        self.warmedUIVersion = warmedUIVersion
        self.warmedSchemaVersion = warmedSchemaVersion
        self.warmedAtMs = warmedAtMs
        self.needsRewarm = needsRewarm
        self.isExpensive = isExpensive
        self.isConstrained = isConstrained
        self.lowStorage = lowStorage
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "warmedUiVersion": warmedUIVersion.map(JSONValue.string) ?? .null,
            "warmedSchemaVersion": warmedSchemaVersion.map(JSONValue.int) ?? .null,
            "warmedAtMs": warmedAtMs.map(JSONValue.int) ?? .null,
            "needsRewarm": .bool(needsRewarm),
            "isExpensive": .bool(isExpensive),
            "isConstrained": .bool(isConstrained),
            "lowStorage": .bool(lowStorage),
        ])
    }
}

/// Live native Low Data Mode (`NWPath.isConstrained`) and Low Power Mode
/// (`ProcessInfo.isLowPowerModeEnabled`) hint forwarded to `@imp/core/prefetch`
/// and `[data-low-power]` adaptive blur (`specs/instant-local-ui.md` M2.4).
public struct HostConstraints: Equatable, Sendable {
    public static let none = HostConstraints(lowData: false, lowPower: false)

    public let lowData: Bool
    public let lowPower: Bool

    public init(lowData: Bool = false, lowPower: Bool = false) {
        self.lowData = lowData
        self.lowPower = lowPower
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "lowData": .bool(lowData),
            "lowPower": .bool(lowPower),
        ])
    }
}

/// Snapshot of `NWPathMonitor`, Low Power Mode, and available disk capacity.
public struct NetworkEnvironment: Equatable, Sendable {
    public let isSatisfied: Bool
    public let isExpensive: Bool
    public let isConstrained: Bool
    public let isLowPowerMode: Bool
    public let availableStorageBytes: Int64?

    public init(
        isSatisfied: Bool,
        isExpensive: Bool = false,
        isConstrained: Bool = false,
        availableStorageBytes: Int64? = nil,
        isLowPowerMode: Bool = false
    ) {
        self.isSatisfied = isSatisfied
        self.isExpensive = isExpensive
        self.isConstrained = isConstrained
        self.isLowPowerMode = isLowPowerMode
        self.availableStorageBytes = availableStorageBytes
    }

    public var hostConstraints: HostConstraints {
        HostConstraints(lowData: isConstrained, lowPower: isLowPowerMode)
    }

    public var isLowStorage: Bool {
        guard let availableStorageBytes else { return false }
        return availableStorageBytes < ImpromptuConstants.lowStorageThresholdBytes
    }
}

/// Decision returned by `WarmPolicyEvaluator` for automatic shell warming (§3.3, `offline.md` §4.1).
public enum WarmGateDecision: Equatable, Sendable {
    case allow(maxConcurrency: Int, maxTransferBytes: Int64)
    case skip(WarmSkipReason)
}

public enum WarmSkipReason: String, Equatable, Sendable {
    case notForegroundActive
    case offline
    case lowStorage
    case constrainedLowDataMode
    case alreadyFresh
    case cooldownActive
    case backoffActive
}

public enum WarmPolicyEvaluator {
    public static func makePolicy(
        offlineShell: OfflineShellState?,
        environment: NetworkEnvironment
    ) -> WarmPolicy {
        WarmPolicy(
            warmedUIVersion: offlineShell?.warmedUIVersion,
            warmedSchemaVersion: offlineShell?.schemaVersion,
            warmedAtMs: offlineShell?.warmedAtMs,
            needsRewarm: offlineShell?.needsRewarm ?? false,
            isExpensive: environment.isExpensive,
            isConstrained: environment.isConstrained,
            lowStorage: environment.isLowStorage
        )
    }

    /// Evaluates whether an active Zone B instance may run a warm pass now.
    public static func evaluate(
        policy: WarmPolicy,
        targetUIVersion: String,
        isOnline: Bool,
        isForegroundActive: Bool,
        userInitiated: Bool = false,
        nowMs: Int64,
        lastCompletedWarmAtMs: Int64? = nil,
        lastFailedWarmAtMs: Int64? = nil,
        consecutiveFailures: Int = 0
    ) -> WarmGateDecision {
        guard isForegroundActive else { return .skip(.notForegroundActive) }
        guard isOnline else { return .skip(.offline) }
        guard !policy.lowStorage else { return .skip(.lowStorage) }
        if policy.isConstrained && !userInitiated {
            return .skip(.constrainedLowDataMode)
        }
        if !userInitiated,
           policy.warmedUIVersion == targetUIVersion,
           !policy.needsRewarm,
           let warmedAtMs = policy.warmedAtMs,
           nowMs >= warmedAtMs,
           nowMs - warmedAtMs < ImpromptuConstants.warmRecheckIntervalMs {
            return .skip(.alreadyFresh)
        }
        if !userInitiated,
           let lastCompletedWarmAtMs,
           nowMs >= lastCompletedWarmAtMs,
           nowMs - lastCompletedWarmAtMs < ImpromptuConstants.warmCooldownMs {
            return .skip(.cooldownActive)
        }
        if !userInitiated,
           consecutiveFailures > 0,
           let lastFailedWarmAtMs,
           nowMs >= lastFailedWarmAtMs,
           nowMs - lastFailedWarmAtMs < failureBackoffMs(consecutiveFailures: consecutiveFailures) {
            return .skip(.backoffActive)
        }
        let concurrency = policy.isExpensive ? 2 : 4
        let transferCap = (policy.isExpensive && !userInitiated)
            ? ImpromptuConstants.maxExpensiveWarmTransferBytes
            : ImpromptuConstants.maxWarmTransferBytes
        return .allow(maxConcurrency: concurrency, maxTransferBytes: transferCap)
    }

    /// Exponential backoff from 30 s capped at 15 min (`offline.md` §4.1).
    public static func failureBackoffMs(consecutiveFailures: Int) -> Int64 {
        guard consecutiveFailures > 0 else { return 0 }
        let shift = min(consecutiveFailures - 1, 10)
        let scaled = ImpromptuConstants.warmBackoffBaseMs << shift
        return min(scaled, ImpromptuConstants.warmBackoffMaxMs)
    }
}

/// Canonical Zone A fallback reasons (matching `task-204`'s `controller.ts` checks).
public enum FallbackReason: String, Equatable, Sendable {
    case authRequired = "auth_required"
    case identityMismatch = "identity_mismatch"
    case protocolSkew = "protocol_skew"
    case ssoRequired = "sso_required"
    case tlsFailed = "tls_failed"
    case deviceRevoked = "device_revoked"
    case offlineNotWarmed = "offline_not_warmed"
    case offlineBootLatched = "offline_boot_failed"
    case offlineCacheMiss = "offline_cache_miss"
    case offlineSubresourceError = "offline_subresource_error"
    case offlineVersionMismatch = "offline_version_mismatch"
    case offlineWatchdogTimeout = "offline_watchdog_timeout"
    case offlineProcessTerminated = "offline_process_terminated"
    case offlineShellFailed = "offline_shell_failed"
    case serverUnreachable = "server_unreachable"
    case legacyServer = "legacy_server"
    case instanceNotFound = "instance_not_found"

    /// Wire string delivered to Zone A (`instance.open` / `instance_fallback`).
    /// Preserves exact sentinel tokens recognized by Zone A (`auth_required`,
    /// `identity_mismatch`, `protocol_skew`) and concise user-facing text for offline cards.
    public var wireValue: String {
        switch self {
        case .authRequired, .identityMismatch, .protocolSkew:
            return rawValue
        case .ssoRequired:
            return "Single sign-on is required before opening this server."
        case .tlsFailed:
            return "TLS certificate verification failed. Connection blocked."
        case .deviceRevoked:
            return "This device was revoked by the server and local data was cleared."
        case .offlineNotWarmed:
            return "Server is unreachable and no offline shell has been cached yet."
        case .offlineBootLatched:
            return "Server is still unreachable. Connect online to refresh the cached offline shell."
        case .offlineCacheMiss:
            return "Cached offline shell was evicted or unavailable."
        case .offlineSubresourceError:
            return "A required cached offline asset failed to load."
        case .offlineVersionMismatch:
            return "Cached offline shell version did not match the expected build."
        case .offlineWatchdogTimeout:
            return "Cached offline shell timed out before becoming ready."
        case .offlineProcessTerminated:
            return "The offline view terminated unexpectedly."
        case .offlineShellFailed:
            return "Cached offline shell could not finish booting."
        case .serverUnreachable:
            return "Could not reach the server."
        case .legacyServer:
            return "Upgrade this Impromptu server to pair with the mobile app."
        case .instanceNotFound:
            return "Saved server was not found."
        }
    }
}

/// Persistent/session blocking status preventing cold offline boot (§2.4, §3.3).
public enum PairingBlockFlag: String, Equatable, Sendable {
    case repairRequired
    case identityChanged
    case updateNeeded
}

public enum InstanceOpenMode: String, Equatable, Sendable {
    case auto
    case online
    case offline
}

public enum ShellStateStatus: String, Equatable, Sendable {
    case ready
    case failed
    case needsRewarm = "needs_rewarm"
    case invalidate
}

public enum ShellStateReason: String, Equatable, Sendable {
    case noSession = "no_session"
    case versionMismatch = "version_mismatch"
    case missingAsset = "missing_asset"
    case bootError = "boot_error"
    case schemaChanged = "schema_changed"
}

/// Outcome of routing an unreachable/offline pairing.
public enum OfflineBootRouteDecision: Equatable, Sendable {
    case loadCachedShell(url: URL, expectedUIVersion: String, timeoutSeconds: TimeInterval)
    case fallback(FallbackReason)
}

/// Transition emitted by `OfflineBootStateMachine` for a single `pairing_id`.
public enum OfflineBootTransition: Equatable, Sendable {
    case none
    case startReadyWatchdog(timeoutSeconds: TimeInterval)
    case revealReady(bufferedRoutes: [InstanceRoute])
    case reloadCachedOnce(url: URL, expectedUIVersion: String, timeoutSeconds: TimeInterval)
    case markNeedsRewarm
    case clearOfflineShellOnly
    /// Stop loading, set `offline_shell = nil` (keeping IDB/outbox/Keychain), latch
    /// `offlineBootFailed = true`, and fall back to Zone A once with zero loops.
    case fallbackAndClearShell(FallbackReason)
}

/// Outcome of promoting an optimistic parallel warmed boot once `probeServer` + `ensureSession` pass.
public enum OptimisticPromotionTransition: Equatable, Sendable {
    /// Boot generation was superseded or cancelled; ignore without mutating UI.
    case stale
    /// Warmed shell is already ready (or reused from a warm online slot): promote in-place with
    /// zero reload, disarm `offlineBootGuard`, deliver any remaining buffered routes once, and
    /// resume live sync after cookie injection.
    case promoted(bufferedRoutes: [InstanceRoute])
    /// Warmed shell is still loading/awaiting `ready`: finish promotion in-place once `ready`
    /// arrives for this generation, or fall back to loading `entryURL` online if it fails.
    case awaitingShellReady
    /// Warmed shell already failed pre-ready (e.g. cache miss or `version_mismatch`) while the
    /// parallel probe was in flight: load `entryURL` online cleanly.
    case loadOnlineFallback
}

/// Per-`pairing_id` cold-offline & optimistic-parallel boot state machine with generation fencing
/// and single-attempt fallback latch (§3.3).
public struct OfflineBootStateMachine: Equatable, Sendable {
    public enum Phase: Equatable, Sendable {
        case idle
        case loadingProvisional(url: URL, expectedUIVersion: String)
        case awaitingReady(url: URL, expectedUIVersion: String)
        case readyOffline(url: URL, uiVersion: String)
        case online
    }

    public private(set) var phase: Phase = .idle
    public private(set) var bootGeneration: UInt64 = 0
    public private(set) var isOptimisticBoot: Bool = false
    public private(set) var pendingOnlinePromotion: Bool = false
    public private(set) var offlineBootFailed: Bool = false
    public private(set) var postReadyReloadUsed: Bool = false
    public private(set) var bufferedRoutes: [InstanceRoute] = []
    public private(set) var blockFlag: PairingBlockFlag?

    private static let maxBufferedRoutes = 8

    public init() {}

    public mutating func setBlockFlag(_ flag: PairingBlockFlag?) {
        blockFlag = flag
    }

    /// Evaluates whether an offline/transport-unreachable open may attempt a cold offline boot.
    public mutating func beginOfflineBoot(
        serverURL: NormalizedServerURL,
        offlineShell: OfflineShellState?,
        hasValidCredentialSlot: Bool,
        credentialRequiresRepair: Bool,
        route: InstanceRoute? = nil,
        expectedInstanceId: String? = nil,
        expectedPrincipalHash: String? = nil,
        generation: UInt64? = nil
    ) -> OfflineBootRouteDecision {
        beginCachedBoot(
            serverURL: serverURL,
            offlineShell: offlineShell,
            hasValidCredentialSlot: hasValidCredentialSlot,
            credentialRequiresRepair: credentialRequiresRepair,
            route: route,
            expectedInstanceId: expectedInstanceId,
            expectedPrincipalHash: expectedPrincipalHash,
            requireStampedIdentity: false,
            optimistic: false,
            generation: generation
        )
    }

    /// Evaluates whether a saved pairing may mount its warmed Zone B shell immediately in parallel
    /// with `probeServer` + `ensureSession`. Requires an unblocked, unlatched `offlineShell` whose
    /// native-stamped `(instanceId, principalHash)` strictly matches the active pairing.
    public mutating func beginOptimisticBoot(
        serverURL: NormalizedServerURL,
        offlineShell: OfflineShellState?,
        hasValidCredentialSlot: Bool,
        credentialRequiresRepair: Bool,
        expectedInstanceId: String,
        expectedPrincipalHash: String,
        route: InstanceRoute? = nil,
        generation: UInt64? = nil
    ) -> OfflineBootRouteDecision {
        beginCachedBoot(
            serverURL: serverURL,
            offlineShell: offlineShell,
            hasValidCredentialSlot: hasValidCredentialSlot,
            credentialRequiresRepair: credentialRequiresRepair,
            route: route,
            expectedInstanceId: expectedInstanceId,
            expectedPrincipalHash: expectedPrincipalHash,
            requireStampedIdentity: true,
            optimistic: true,
            generation: generation
        )
    }

    private mutating func beginCachedBoot(
        serverURL: NormalizedServerURL,
        offlineShell: OfflineShellState?,
        hasValidCredentialSlot: Bool,
        credentialRequiresRepair: Bool,
        route: InstanceRoute?,
        expectedInstanceId: String?,
        expectedPrincipalHash: String?,
        requireStampedIdentity: Bool,
        optimistic: Bool,
        generation: UInt64?
    ) -> OfflineBootRouteDecision {
        guard hasValidCredentialSlot, !credentialRequiresRepair else {
            return .fallback(.authRequired)
        }
        if let blockFlag {
            switch blockFlag {
            case .repairRequired: return .fallback(.authRequired)
            case .identityChanged: return .fallback(.identityMismatch)
            case .updateNeeded: return .fallback(.protocolSkew)
            }
        }
        if let offlineShell,
           let expectedInstanceId,
           let expectedPrincipalHash,
           offlineShell.conflictsWithIdentity(
               instanceId: expectedInstanceId,
               principalHash: expectedPrincipalHash
           ) {
            return .fallback(.identityMismatch)
        }
        if offlineBootFailed {
            return .fallback(.offlineBootLatched)
        }
        guard let offlineShell,
              let url = serverURL.offlineShellURL(warmedUIVersion: offlineShell.warmedUIVersion) else {
            return .fallback(.offlineNotWarmed)
        }
        if requireStampedIdentity {
            guard let expectedInstanceId,
                  let expectedPrincipalHash,
                  offlineShell.matchesIdentity(
                      instanceId: expectedInstanceId,
                      principalHash: expectedPrincipalHash
                  ) else {
                return .fallback(.offlineNotWarmed)
            }
        }
        bootGeneration = generation ?? (bootGeneration &+ 1)
        isOptimisticBoot = optimistic
        pendingOnlinePromotion = false
        bufferedRoutes.removeAll()
        if let route {
            enqueueRoute(route)
        }
        postReadyReloadUsed = false
        phase = .loadingProvisional(url: url, expectedUIVersion: offlineShell.warmedUIVersion)
        return .loadCachedShell(
            url: url,
            expectedUIVersion: offlineShell.warmedUIVersion,
            timeoutSeconds: ImpromptuConstants.offlineProvisionalTimeoutSeconds
        )
    }

    /// Marks an already-warm in-memory LRU slot as ready for an optimistic open without reloading,
    /// draining any buffered deep links once so subsequent promotion never duplicates them.
    public mutating func markOptimisticWarmSlotReady(generation: UInt64) -> [InstanceRoute]? {
        guard generation == bootGeneration, isOptimisticBoot else { return nil }
        switch phase {
        case let .loadingProvisional(url, expected), let .awaitingReady(url, expected):
            if pendingOnlinePromotion {
                phase = .online
                isOptimisticBoot = false
                pendingOnlinePromotion = false
                offlineBootFailed = false
                postReadyReloadUsed = false
                blockFlag = nil
            } else {
                phase = .readyOffline(url: url, uiVersion: expected)
            }
            return drainRoutes()
        case .readyOffline, .online:
            return drainRoutes()
        case .idle:
            return nil
        }
    }

    /// Promotes an optimistic parallel boot after `probeServer` + `ensureSession` verify identity
    /// and session for `generation`.
    public mutating func promoteOptimisticToOnline(generation: UInt64) -> OptimisticPromotionTransition {
        guard generation == bootGeneration, isOptimisticBoot else {
            return .stale
        }
        switch phase {
        case .readyOffline, .online:
            phase = .online
            isOptimisticBoot = false
            pendingOnlinePromotion = false
            offlineBootFailed = false
            postReadyReloadUsed = false
            blockFlag = nil
            return .promoted(bufferedRoutes: drainRoutes())
        case .loadingProvisional, .awaitingReady:
            pendingOnlinePromotion = true
            return .awaitingShellReady
        case .idle:
            isOptimisticBoot = false
            pendingOnlinePromotion = false
            return .loadOnlineFallback
        }
    }

    /// Settles an optimistic parallel boot into steady-state offline mode on transient
    /// offline/DNS/timeout/5xx errors without reloading, blanking, or bumping `bootGeneration`.
    public mutating func settleOptimisticOffline(generation: UInt64) -> Bool {
        guard generation == bootGeneration, isOptimisticBoot else { return false }
        isOptimisticBoot = false
        pendingOnlinePromotion = false
        return true
    }

    /// Cancels an active boot and advances `bootGeneration` so late `reportShellState` or watchdog
    /// callbacks from the cancelled generation are ignored. Preserves `offlineBootFailed` and `blockFlag`.
    public mutating func cancelBoot(nextGeneration: UInt64? = nil) {
        bootGeneration = nextGeneration ?? (bootGeneration &+ 1)
        phase = .idle
        isOptimisticBoot = false
        pendingOnlinePromotion = false
        postReadyReloadUsed = false
        bufferedRoutes.removeAll()
    }

    /// Buffers a deep link while an offline boot is in progress; returns `true` if buffered.
    public mutating func bufferRouteIfBooting(_ route: InstanceRoute) -> Bool {
        switch phase {
        case .loadingProvisional, .awaitingReady:
            enqueueRoute(route)
            return true
        case .idle, .readyOffline, .online:
            return false
        }
    }

    public var isPreReadyOfflineBoot: Bool {
        switch phase {
        case .loadingProvisional, .awaitingReady:
            return true
        case .idle, .readyOffline, .online:
            return false
        }
    }

    public mutating func didFinishNavigation(generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        guard case let .loadingProvisional(url, expected) = phase else {
            return .none
        }
        phase = .awaitingReady(url: url, expectedUIVersion: expected)
        return .startReadyWatchdog(timeoutSeconds: ImpromptuConstants.offlineReadyWatchdogSeconds)
    }

    public mutating func didFailProvisionalNavigation(generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        return failIfPreReady(.offlineCacheMiss)
    }

    public mutating func didFailNavigation(generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        return failIfPreReady(.offlineCacheMiss)
    }

    public mutating func provisionalWatchdogFired(generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        guard case .loadingProvisional = phase else { return .none }
        return latchFailure(.offlineWatchdogTimeout)
    }

    public mutating func readyWatchdogFired(generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        guard case .awaitingReady = phase else { return .none }
        return latchFailure(.offlineWatchdogTimeout)
    }

    public mutating func webContentProcessDidTerminate(isOnline: Bool, generation: UInt64? = nil) -> OfflineBootTransition {
        if let generation, generation != bootGeneration { return .none }
        switch phase {
        case .loadingProvisional, .awaitingReady:
            return latchFailure(.offlineProcessTerminated)
        case let .readyOffline(url, uiVersion):
            guard !isOnline else {
                phase = .idle
                return .none
            }
            if !postReadyReloadUsed {
                postReadyReloadUsed = true
                phase = .loadingProvisional(url: url, expectedUIVersion: uiVersion)
                return .reloadCachedOnce(
                    url: url,
                    expectedUIVersion: uiVersion,
                    timeoutSeconds: ImpromptuConstants.offlineProvisionalTimeoutSeconds
                )
            }
            return latchFailure(.offlineProcessTerminated)
        case .idle, .online:
            return .none
        }
    }

    public mutating func handleShellState(
        status: ShellStateStatus,
        uiVersion: String?,
        reason: ShellStateReason?,
        generation: UInt64? = nil
    ) -> OfflineBootTransition {
        if let generation, generation != bootGeneration {
            return .none
        }
        switch status {
        case .ready:
            switch phase {
            case let .loadingProvisional(url, expected), let .awaitingReady(url, expected):
                guard uiVersion == expected else {
                    return latchFailure(.offlineVersionMismatch)
                }
                if pendingOnlinePromotion {
                    phase = .online
                    isOptimisticBoot = false
                    pendingOnlinePromotion = false
                    offlineBootFailed = false
                    postReadyReloadUsed = false
                    blockFlag = nil
                } else {
                    phase = .readyOffline(url: url, uiVersion: expected)
                }
                return .revealReady(bufferedRoutes: drainRoutes())
            case .idle, .readyOffline, .online:
                return .none
            }

        case .failed:
            guard isPreReadyOfflineBoot else { return .none }
            let mapped: FallbackReason
            switch reason {
            case .missingAsset: mapped = .offlineSubresourceError
            case .versionMismatch: mapped = .offlineVersionMismatch
            case .noSession, .bootError, .schemaChanged, .none: mapped = .offlineShellFailed
            }
            return latchFailure(mapped)

        case .needsRewarm:
            // Post-ready lazy/icon miss keeps Zone B alive and marks needs_rewarm = true.
            return .markNeedsRewarm

        case .invalidate:
            if isPreReadyOfflineBoot {
                return latchFailure(.offlineVersionMismatch)
            }
            return .clearOfflineShellOnly
        }
    }

    /// Clears `offlineBootFailed` and blocking flags only after a verified online load or warm.
    public mutating func markOnlineLoadSucceeded(nextGeneration: UInt64? = nil) -> [InstanceRoute] {
        if let nextGeneration {
            bootGeneration = nextGeneration
        }
        phase = .online
        isOptimisticBoot = false
        pendingOnlinePromotion = false
        offlineBootFailed = false
        postReadyReloadUsed = false
        blockFlag = nil
        return drainRoutes()
    }

    public mutating func markWarmSucceeded() {
        offlineBootFailed = false
    }

    public mutating func resetForEviction(nextGeneration: UInt64? = nil) {
        // Preserve `offlineBootFailed` latch and `blockFlag` across idle WebView eviction.
        cancelBoot(nextGeneration: nextGeneration)
    }

    private mutating func drainRoutes() -> [InstanceRoute] {
        let routes = bufferedRoutes
        bufferedRoutes.removeAll()
        return routes
    }

    private mutating func failIfPreReady(_ reason: FallbackReason) -> OfflineBootTransition {
        guard isPreReadyOfflineBoot else { return .none }
        return latchFailure(reason)
    }

    private mutating func latchFailure(_ reason: FallbackReason) -> OfflineBootTransition {
        phase = .idle
        // Keep `isOptimisticBoot` & `bootGeneration` intact when a parallel probe is still in
        // flight so `promoteOptimisticToOnline` returns `.loadOnlineFallback` (while `phase == .idle`
        // already ignores any late `ready`). Clear `pendingOnlinePromotion` once resolved.
        if pendingOnlinePromotion {
            isOptimisticBoot = false
            pendingOnlinePromotion = false
        }
        offlineBootFailed = true
        postReadyReloadUsed = false
        bufferedRoutes.removeAll()
        return .fallbackAndClearShell(reason)
    }

    private mutating func enqueueRoute(_ route: InstanceRoute) {
        if bufferedRoutes.count >= Self.maxBufferedRoutes {
            bufferedRoutes.removeFirst()
        }
        bufferedRoutes.append(route)
    }
}

/// Bounded LRU key tracker (clamped to `1...2` for warm Zone B `InstanceView`s, §2.4).
public struct LRUTracker<Key: Hashable & Sendable>: Equatable, Sendable {
    public let capacity: Int
    /// Ordered least-recently-used (index 0) to most-recently-used (last).
    public private(set) var order: [Key] = []

    public init(capacity: Int = ImpromptuConstants.maxInstanceViewLRUCapacity) {
        self.capacity = min(
            max(capacity, ImpromptuConstants.minInstanceViewLRUCapacity),
            ImpromptuConstants.maxInstanceViewLRUCapacity
        )
    }

    /// Marks `key` as most-recently-used and returns any evicted least-recently-used keys.
    public mutating func touch(_ key: Key) -> [Key] {
        order.removeAll { $0 == key }
        order.append(key)
        var evicted: [Key] = []
        while order.count > capacity {
            evicted.append(order.removeFirst())
        }
        return evicted
    }

    public mutating func remove(_ key: Key) {
        order.removeAll { $0 == key }
    }

    public mutating func evictAllExcept(_ keep: Key?) -> [Key] {
        var evicted: [Key] = []
        order.removeAll { key in
            if key == keep { return false }
            evicted.append(key)
            return true
        }
        return evicted
    }
}
