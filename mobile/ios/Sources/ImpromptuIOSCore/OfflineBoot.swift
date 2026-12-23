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

/// Snapshot of `NWPathMonitor` and available disk capacity.
public struct NetworkEnvironment: Equatable, Sendable {
    public let isSatisfied: Bool
    public let isExpensive: Bool
    public let isConstrained: Bool
    public let availableStorageBytes: Int64?

    public init(
        isSatisfied: Bool,
        isExpensive: Bool = false,
        isConstrained: Bool = false,
        availableStorageBytes: Int64? = nil
    ) {
        self.isSatisfied = isSatisfied
        self.isExpensive = isExpensive
        self.isConstrained = isConstrained
        self.availableStorageBytes = availableStorageBytes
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

/// Per-`pairing_id` cold-offline boot & single-attempt fallback-latch state machine (§3.3).
public struct OfflineBootStateMachine: Equatable, Sendable {
    public enum Phase: Equatable, Sendable {
        case idle
        case loadingProvisional(url: URL, expectedUIVersion: String)
        case awaitingReady(url: URL, expectedUIVersion: String)
        case readyOffline(url: URL, uiVersion: String)
        case online
    }

    public private(set) var phase: Phase = .idle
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
        route: InstanceRoute? = nil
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
        if offlineBootFailed {
            return .fallback(.offlineBootLatched)
        }
        guard let offlineShell,
              let url = serverURL.offlineShellURL(warmedUIVersion: offlineShell.warmedUIVersion) else {
            return .fallback(.offlineNotWarmed)
        }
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

    public mutating func didFinishNavigation() -> OfflineBootTransition {
        guard case let .loadingProvisional(url, expected) = phase else {
            return .none
        }
        phase = .awaitingReady(url: url, expectedUIVersion: expected)
        return .startReadyWatchdog(timeoutSeconds: ImpromptuConstants.offlineReadyWatchdogSeconds)
    }

    public mutating func didFailProvisionalNavigation() -> OfflineBootTransition {
        failIfPreReady(.offlineCacheMiss)
    }

    public mutating func didFailNavigation() -> OfflineBootTransition {
        failIfPreReady(.offlineCacheMiss)
    }

    public mutating func provisionalWatchdogFired() -> OfflineBootTransition {
        guard case .loadingProvisional = phase else { return .none }
        return latchFailure(.offlineWatchdogTimeout)
    }

    public mutating func readyWatchdogFired() -> OfflineBootTransition {
        guard case .awaitingReady = phase else { return .none }
        return latchFailure(.offlineWatchdogTimeout)
    }

    public mutating func webContentProcessDidTerminate(isOnline: Bool) -> OfflineBootTransition {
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
        reason: ShellStateReason?
    ) -> OfflineBootTransition {
        switch status {
        case .ready:
            switch phase {
            case let .loadingProvisional(url, expected), let .awaitingReady(url, expected):
                guard uiVersion == expected else {
                    return latchFailure(.offlineVersionMismatch)
                }
                phase = .readyOffline(url: url, uiVersion: expected)
                let routes = bufferedRoutes
                bufferedRoutes.removeAll()
                return .revealReady(bufferedRoutes: routes)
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
    public mutating func markOnlineLoadSucceeded() -> [InstanceRoute] {
        phase = .online
        offlineBootFailed = false
        postReadyReloadUsed = false
        blockFlag = nil
        let routes = bufferedRoutes
        bufferedRoutes.removeAll()
        return routes
    }

    public mutating func markWarmSucceeded() {
        offlineBootFailed = false
    }

    public mutating func resetForEviction() {
        // Preserve `offlineBootFailed` latch and `blockFlag` across idle WebView eviction.
        phase = .idle
        postReadyReloadUsed = false
        bufferedRoutes.removeAll()
    }

    private mutating func failIfPreReady(_ reason: FallbackReason) -> OfflineBootTransition {
        guard isPreReadyOfflineBoot else { return .none }
        return latchFailure(reason)
    }

    private mutating func latchFailure(_ reason: FallbackReason) -> OfflineBootTransition {
        phase = .idle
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
