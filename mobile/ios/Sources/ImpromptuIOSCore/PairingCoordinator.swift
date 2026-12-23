import Foundation

/// Abstract Tier 3 per-`pairing_id` WebView partition operations backed by
/// `WKWebsiteDataStore(forIdentifier:)` on iOS (and fakeable in `XCTest`).
public protocol WebDataPartitionManaging: Sendable {
    /// Cancels any in-flight warm, detaches, and deallocates any live `WKWebView`
    /// (including hidden HTML warmer) referencing `pairingId`.
    func detachAndDeallocateWebView(pairingId: String) async
    /// Clears strictly `[WKWebsiteDataTypeDiskCache, WKWebsiteDataTypeMemoryCache]`,
    /// preserving IndexedDB, `localStorage`, and cookies.
    func clearHTTPCache(uuid: UUID) async
    /// Calls `WKWebsiteDataStore.remove(forIdentifier:)`.
    func removeDataStore(uuid: UUID) async throws
    /// Fallback when `remove(forIdentifier:)` reports the store is still in use:
    /// calls `removeData(ofTypes: allWebsiteDataTypes(), modifiedSince: .distantPast)`.
    func removeAllWebsiteData(uuid: UUID) async
}

public struct RegistryLoadSnapshot: Equatable, Sendable {
    public let registry: InstanceRegistry
    public let credentialPairingIds: [String]
    public let repairRequiredPairingIds: [String]

    public func toJSONValue() -> JSONValue {
        .object([
            "registry": registry.toJSONValue(),
            "credentialPairingIds": .array(credentialPairingIds.map(JSONValue.string)),
        ])
    }
}

public struct SessionStateSnapshot: Equatable, Sendable {
    public let authenticated: Bool
    public let expiresAtMs: Int64?
    public let deviceId: String?

    public func toJSONValue() -> JSONValue {
        .object([
            "authenticated": .bool(authenticated),
            "expiresAtMs": expiresAtMs.map(JSONValue.int) ?? .null,
            "deviceId": deviceId.map(JSONValue.string) ?? .null,
        ])
    }
}

public struct DisconnectResult: Equatable, Sendable {
    public let serverRevoked: Bool
    public let registry: InstanceRegistry
    public let usedFallbackWipe: Bool
    public let storeRemoved: Bool

    public func toJSONValue() -> JSONValue {
        .object([
            "ok": .bool(true),
            "serverRevoked": .bool(serverRevoked),
            "registry": registry.toJSONValue(),
        ])
    }
}

/// Outcome of `ensureSession` / `refreshSession` after applying auth-expiry/revocation policy.
public enum SessionRefreshOutcome: Equatable, Sendable {
    case refreshed(SessionMintResult)
    case stillValid(expiresAtMs: Int64, deviceId: String)
    case authExpired(registry: InstanceRegistry)
    case revoked(DisconnectResult)
    case identityMismatch(registry: InstanceRegistry)
}

/// Plan returned by `PairingCoordinator.prepareOpen(...)` for `InstanceViewManager`.
public enum InstanceOpenPlan: Equatable, Sendable {
    case openOnline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        entryURL: URL,
        session: SessionMintResult?,
        registry: InstanceRegistry
    )
    case openOffline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        expectedUIVersion: String,
        timeoutSeconds: TimeInterval,
        registry: InstanceRegistry
    )
    case fallback(reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
}

/// Outcome of re-verifying handshake + refreshing session on foreground resume or reconnect (§5.4).
public enum ReconnectOutcome: Equatable, Sendable {
    case stayOnline(session: SessionMintResult?, registry: InstanceRegistry)
    case stayOffline(registry: InstanceRegistry)
    case fallback(reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
}

/// Actor coordinating Tier 1 Keychain, Tier 2 `InstanceRegistry`, single-flight token rotation,
/// session-cookie minting, cold-offline boot routing, and atomic 3-tier disconnect wipes.
public actor PairingCoordinator {
    private struct InFlightRefresh {
        let token: UUID
        let task: Task<PairingCredentials, Error>
    }

    private struct InFlightSession {
        let token: UUID
        let task: Task<SessionRefreshOutcome, Error>
    }

    private struct ActiveSession {
        let deviceId: String
        let expiresAtMs: Int64
    }

    public let apiClient: ImpromptuAPIClient
    public let credentialStore: CredentialStore
    public let registryStore: RegistryStore
    public let partitionManager: WebDataPartitionManaging
    private let nowMs: @Sendable () -> Int64

    private var generations: [String: UInt64] = [:]
    private var inFlightRefreshes: [String: InFlightRefresh] = [:]
    private var inFlightSessions: [String: InFlightSession] = [:]
    private var activeSessions: [String: ActiveSession] = [:]
    private var bootMachines: [String: OfflineBootStateMachine] = [:]

    public init(
        apiClient: ImpromptuAPIClient,
        credentialStore: CredentialStore,
        registryStore: RegistryStore,
        partitionManager: WebDataPartitionManaging,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.apiClient = apiClient
        self.credentialStore = credentialStore
        self.registryStore = registryStore
        self.partitionManager = partitionManager
        self.nowMs = nowMs
    }

    // MARK: - Tier 2 Registry

    public func loadReconciledRegistry() throws -> RegistryLoadSnapshot {
        let raw = try registryStore.load()
        let credIds = try credentialStore.listPairingIds()
        let reconciled = raw.reconcilingCredentials(presentPairingIds: Set(credIds))
        if reconciled.changed {
            try registryStore.save(reconciled.registry)
        }
        var repairIds: [String] = []
        for id in credIds {
            if let creds = try? credentialStore.load(pairingId: id), creds.requiresRepair {
                repairIds.append(id)
                var machine = bootMachines[id] ?? OfflineBootStateMachine()
                machine.setBlockFlag(.repairRequired)
                bootMachines[id] = machine
            }
        }
        return RegistryLoadSnapshot(
            registry: reconciled.registry,
            credentialPairingIds: credIds,
            repairRequiredPairingIds: repairIds
        )
    }

    public func saveRegistry(_ registry: InstanceRegistry) throws -> InstanceRegistry {
        let credIds = try credentialStore.listPairingIds()
        let reconciled = registry.reconcilingCredentials(presentPairingIds: Set(credIds))
        try registryStore.save(reconciled.registry)
        return reconciled.registry
    }

    public func currentRegistry() throws -> InstanceRegistry {
        try registryStore.load()
    }

    public func listCredentialPairingIds() throws -> [String] {
        try credentialStore.listPairingIds()
    }

    public func proxyHeaders(forPairingId pairingId: String, serverURL: NormalizedServerURL) -> [String: String] {
        guard let creds = try? credentialStore.load(pairingId: pairingId),
              creds.origin == serverURL.origin.serialized else {
            return [:]
        }
        return PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
    }

    // MARK: - Discovery & Pairing

    public func probeServer(rawBaseURL: String, timeoutMs: Int? = nil) async -> ServerProbeResult {
        await apiClient.probeServer(rawBaseURL: rawBaseURL, timeoutMs: timeoutMs)
    }

    /// Exchanges a pairing code, verifies `instance_id`, persists Tier 1 tokens directly in
    /// Keychain, and returns strictly scrubbed metadata (zero tokens).
    public func exchangePairing(
        pairingId: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        code: String,
        deviceLabel: String
    ) async throws -> PairExchangeResult {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw PairExchangeError(.codeInvalid, message: "Invalid pairingId.")
        }
        let canonical = parsed.canonical
        let existing = try? credentialStore.load(pairingId: canonical)
        let proxy = (existing?.origin == serverURL.origin.serialized) ? (existing?.proxyHeaders ?? [:]) : [:]

        let pair = try await apiClient.exchangePairing(
            serverURL: serverURL,
            expectedInstanceId: expectedInstanceId,
            code: code,
            deviceLabel: deviceLabel,
            proxyHeaders: proxy
        )
        let now = nowMs()
        let creds = PairingCredentials(
            pairingId: canonical,
            origin: serverURL.origin.serialized,
            basePath: serverURL.basePath,
            instanceId: pair.instanceId,
            deviceId: pair.deviceId,
            principal: pair.principal,
            scopes: pair.scopes,
            accessToken: pair.accessToken,
            accessExpiresAtMs: saturatingAddMs(now, seconds: pair.accessExpiresIn),
            refreshToken: pair.refreshToken,
            refreshExpiresAtMs: saturatingAddMs(now, seconds: pair.refreshExpiresIn),
            requiresRepair: false,
            proxyHeaders: proxy
        )
        // If re-pairing an existing slot as a different principal, wipe the prior partition first (§6.3).
        if let existing, existing.principal != pair.principal {
            _ = await wipePartition(pairingId: canonical, uuid: parsed.uuid)
        }
        do {
            try credentialStore.save(creds)
        } catch {
            throw PairExchangeError(.networkError, message: "Failed to save credentials to Keychain.")
        }
        generations[canonical, default: 0] &+= 1
        activeSessions.removeValue(forKey: canonical)
        bootMachines[canonical] = OfflineBootStateMachine()
        return PairExchangeResult(
            pairingId: canonical,
            deviceId: pair.deviceId,
            instanceId: pair.instanceId,
            principal: pair.principal,
            scopes: pair.scopes
        )
    }

    public func storeOIDCTokens(
        pairingId: String,
        serverURL: NormalizedServerURL,
        pair: TokenPairResponse,
        handshake: DiscoveryHandshake? = nil
    ) async throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw AuthError.missingCredentials
        }
        let canonical = parsed.canonical
        let existing = try? credentialStore.load(pairingId: canonical)
        let proxy = (existing?.origin == serverURL.origin.serialized) ? (existing?.proxyHeaders ?? [:]) : [:]
        if let existing, existing.principal != pair.principal {
            _ = await wipePartition(pairingId: canonical, uuid: parsed.uuid)
        }
        let now = nowMs()
        let creds = PairingCredentials(
            pairingId: canonical,
            origin: serverURL.origin.serialized,
            basePath: serverURL.basePath,
            instanceId: pair.instanceId,
            deviceId: pair.deviceId,
            principal: pair.principal,
            scopes: pair.scopes,
            accessToken: pair.accessToken,
            accessExpiresAtMs: saturatingAddMs(now, seconds: pair.accessExpiresIn),
            refreshToken: pair.refreshToken,
            refreshExpiresAtMs: saturatingAddMs(now, seconds: pair.refreshExpiresIn),
            requiresRepair: false,
            proxyHeaders: proxy
        )
        try credentialStore.save(creds)
        if let handshake {
            var registry = try registryStore.load()
            if registry.instance(forPairingId: canonical) == nil {
                registry.instances.append(SavedInstance(
                    pairingId: canonical,
                    instanceId: pair.instanceId,
                    baseURL: serverURL.baseURLString,
                    displayName: handshake.displayName,
                    lastConnectedAtMs: now,
                    lastActiveAtMs: now,
                    handshake: handshake.cached
                ))
                registry.activePairingId = canonical
                try registryStore.save(registry)
            }
        }
        generations[canonical, default: 0] &+= 1
        activeSessions.removeValue(forKey: canonical)
        bootMachines[canonical] = OfflineBootStateMachine()
    }

    // MARK: - Single-Flight Token Rotation & Session Cookie

    /// Coalesces concurrent `POST /api/auth/token` calls per `pairing_id` into one request
    /// and atomically persists the rotated pair in Keychain (fenced against disconnect).
    public func refreshTokensSingleFlight(
        pairingId: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String
    ) async throws -> PairingCredentials {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw AuthError.missingCredentials
        }
        let canonical = parsed.canonical
        if let existing = inFlightRefreshes[canonical] {
            return try await existing.task.value
        }

        let gen = generations[canonical, default: 0]
        let token = UUID()
        let task = Task<PairingCredentials, Error> {
            try await self.performTokenRefresh(
                pairingId: canonical,
                generation: gen,
                serverURL: serverURL,
                expectedInstanceId: expectedInstanceId
            )
        }
        inFlightRefreshes[canonical] = InFlightRefresh(token: token, task: task)
        defer {
            if inFlightRefreshes[canonical]?.token == token {
                inFlightRefreshes.removeValue(forKey: canonical)
            }
        }
        return try await task.value
    }

    private func performTokenRefresh(
        pairingId: String,
        generation: UInt64,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String
    ) async throws -> PairingCredentials {
        guard let current = try credentialStore.load(pairingId: pairingId) else {
            throw AuthError.missingCredentials
        }
        guard current.matchesBinding(serverURL: serverURL, instanceId: expectedInstanceId) else {
            throw AuthError.identityMismatch
        }
        guard !current.requiresRepair, !current.refreshToken.isEmpty else {
            throw AuthError.expired(message: "Refresh token expired; re-pair required.")
        }

        let pair = try await apiClient.refreshToken(
            serverURL: serverURL,
            expectedInstanceId: expectedInstanceId,
            refreshToken: current.refreshToken,
            proxyHeaders: current.proxyHeaders
        )
        guard generations[pairingId, default: 0] == generation, !Task.isCancelled else {
            throw AuthError.cancelled
        }
        let now = nowMs()
        let rotated = PairingCredentials(
            pairingId: pairingId,
            origin: current.origin,
            basePath: current.basePath,
            instanceId: pair.instanceId,
            deviceId: pair.deviceId,
            principal: pair.principal,
            scopes: pair.scopes,
            accessToken: pair.accessToken,
            accessExpiresAtMs: saturatingAddMs(now, seconds: pair.accessExpiresIn),
            refreshToken: pair.refreshToken,
            refreshExpiresAtMs: saturatingAddMs(now, seconds: pair.refreshExpiresIn),
            requiresRepair: false,
            proxyHeaders: current.proxyHeaders
        )
        do {
            try credentialStore.save(rotated)
        } catch {
            throw AuthError.storageFailure("\(error)")
        }
        return rotated
    }

    /// Ensures a fresh 15-minute `imp_ui_session` cookie (single-flight per `pairing_id`).
    /// Throws `AuthError` on offline/transport/transient errors with ZERO wipe.
    /// Applies HTTP-cache-only wipe on confirmed online `401` expiry and full 3-tier wipe on revocation.
    public func ensureSession(
        pairingId: String,
        forceRefresh: Bool = false
    ) async throws -> SessionRefreshOutcome {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw AuthError.missingCredentials
        }
        let canonical = parsed.canonical
        if !forceRefresh,
           let active = activeSessions[canonical],
           active.expiresAtMs - nowMs() > ImpromptuConstants.sessionRefreshLeewayMs {
            return .stillValid(expiresAtMs: active.expiresAtMs, deviceId: active.deviceId)
        }
        if let existing = inFlightSessions[canonical] {
            return try await existing.task.value
        }

        let gen = generations[canonical, default: 0]
        let token = UUID()
        let task = Task<SessionRefreshOutcome, Error> {
            try await self.performEnsureSession(pairingId: canonical, uuid: parsed.uuid, generation: gen)
        }
        inFlightSessions[canonical] = InFlightSession(token: token, task: task)
        defer {
            if inFlightSessions[canonical]?.token == token {
                inFlightSessions.removeValue(forKey: canonical)
            }
        }
        return try await task.value
    }

    private func performEnsureSession(
        pairingId: String,
        uuid: UUID,
        generation: UInt64
    ) async throws -> SessionRefreshOutcome {
        let registry = try registryStore.load()
        guard let instance = registry.instance(forPairingId: pairingId),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true) else {
            throw AuthError.missingCredentials
        }
        guard var creds = try credentialStore.load(pairingId: pairingId) else {
            let updated = try await handleOnlineAuthExpiry(pairingId: pairingId, uuid: uuid, credentials: nil)
            return .authExpired(registry: updated)
        }
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId) else {
            setBlockFlag(.identityChanged, for: pairingId)
            return .identityMismatch(registry: registry)
        }
        if creds.requiresRepair {
            return .authExpired(registry: registry)
        }

        var didRotate = false
        if !creds.hasFreshAccessToken(nowMs: nowMs()) {
            do {
                creds = try await refreshTokensSingleFlight(
                    pairingId: pairingId,
                    serverURL: serverURL,
                    expectedInstanceId: instance.instanceId
                )
                didRotate = true
            } catch let authErr as AuthError {
                return try await handleAuthFailure(
                    authErr,
                    pairingId: pairingId,
                    uuid: uuid,
                    generation: generation,
                    credentials: creds
                )
            }
        }

        do {
            let minted = try await apiClient.mintSession(
                serverURL: serverURL,
                accessToken: creds.accessToken,
                nowMs: nowMs(),
                proxyHeaders: creds.proxyHeaders
            )
            guard generations[pairingId, default: 0] == generation, !Task.isCancelled else {
                throw AuthError.cancelled
            }
            activeSessions[pairingId] = ActiveSession(deviceId: minted.deviceId, expiresAtMs: minted.expiresAtMs)
            return .refreshed(minted)
        } catch let authErr as AuthError {
            if case .expired = authErr, !didRotate {
                do {
                    creds = try await refreshTokensSingleFlight(
                        pairingId: pairingId,
                        serverURL: serverURL,
                        expectedInstanceId: instance.instanceId
                    )
                    let minted = try await apiClient.mintSession(
                        serverURL: serverURL,
                        accessToken: creds.accessToken,
                        nowMs: nowMs(),
                        proxyHeaders: creds.proxyHeaders
                    )
                    guard generations[pairingId, default: 0] == generation, !Task.isCancelled else {
                        throw AuthError.cancelled
                    }
                    activeSessions[pairingId] = ActiveSession(deviceId: minted.deviceId, expiresAtMs: minted.expiresAtMs)
                    return .refreshed(minted)
                } catch let retryErr as AuthError {
                    return try await handleAuthFailure(
                        retryErr,
                        pairingId: pairingId,
                        uuid: uuid,
                        generation: generation,
                        credentials: creds
                    )
                }
            }
            return try await handleAuthFailure(
                authErr,
                pairingId: pairingId,
                uuid: uuid,
                generation: generation,
                credentials: creds
            )
        }
    }

    private func handleAuthFailure(
        _ error: AuthError,
        pairingId: String,
        uuid: UUID,
        generation: UInt64,
        credentials: PairingCredentials
    ) async throws -> SessionRefreshOutcome {
        guard generations[pairingId, default: 0] == generation else {
            throw AuthError.cancelled
        }
        switch error {
        case .expired:
            let updated = try await handleOnlineAuthExpiry(
                pairingId: pairingId,
                uuid: uuid,
                credentials: credentials
            )
            return .authExpired(registry: updated)
        case .revoked:
            let result = try await disconnect(pairingId: pairingId, attemptServerRevoke: false)
            return .revoked(result)
        case .identityMismatch:
            setBlockFlag(.identityChanged, for: pairingId)
            return .identityMismatch(registry: try registryStore.load())
        case .offlineOrTransport, .rateLimited, .serverError, .cancelled,
             .missingCredentials, .invalidResponse, .storageFailure:
            // Never wipe cached UI, HTTP cache, offline_shell, or Keychain on offline/transient errors.
            throw error
        }
    }

    /// Confirmed online `401` refresh expiry: clears ONLY disk/memory HTTP cache + `offline_shell`,
    /// preserving IndexedDB/outbox/drafts and flagging `Re-pair required` (§3.3, `offline.md` §6.3).
    public func handleOnlineAuthExpiry(
        pairingId: String,
        uuid: UUID,
        credentials: PairingCredentials?
    ) async throws -> InstanceRegistry {
        activeSessions.removeValue(forKey: pairingId)
        setBlockFlag(.repairRequired, for: pairingId)
        await partitionManager.clearHTTPCache(uuid: uuid)
        if var creds = credentials {
            creds.accessToken = ""
            creds.refreshToken = ""
            creds.requiresRepair = true
            try credentialStore.save(creds)
        }
        var registry = try registryStore.load()
        _ = registry.updateInstance(pairingId: pairingId) { inst in
            inst.offlineShell = nil
        }
        try registryStore.save(registry)
        return registry
    }

    public func sessionState(forPairingId pairingId: String) -> SessionStateSnapshot {
        let canonical = pairingId.lowercased()
        guard let creds = try? credentialStore.load(pairingId: canonical),
              !creds.requiresRepair else {
            return SessionStateSnapshot(authenticated: false, expiresAtMs: nil, deviceId: nil)
        }
        if let active = activeSessions[canonical] {
            return SessionStateSnapshot(
                authenticated: active.expiresAtMs > nowMs(),
                expiresAtMs: active.expiresAtMs,
                deviceId: active.deviceId
            )
        }
        return SessionStateSnapshot(
            authenticated: false,
            expiresAtMs: nil,
            deviceId: creds.deviceId
        )
    }

    // MARK: - Open & Reconnect Routing

    public func prepareOpen(
        pairingId: String,
        mode: InstanceOpenMode,
        route: InstanceRoute?,
        environment: NetworkEnvironment
    ) async throws -> InstanceOpenPlan {
        let snapshot = try loadReconciledRegistry()
        var registry = snapshot.registry
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let instance = registry.instance(forPairingId: parsed.canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true) else {
            return .fallback(reason: .instanceNotFound, registry: registry, revoked: false)
        }
        let canonical = parsed.canonical
        guard let creds = try credentialStore.load(pairingId: canonical) else {
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId) else {
            setBlockFlag(.identityChanged, for: canonical)
            return .fallback(reason: .identityMismatch, registry: registry, revoked: false)
        }
        if creds.requiresRepair {
            setBlockFlag(.repairRequired, for: canonical)
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }

        if mode == .offline || (mode == .auto && !environment.isSatisfied) {
            return try planOfflineBoot(
                instance: instance,
                serverURL: serverURL,
                creds: creds,
                route: route,
                registry: &registry
            )
        }

        let probe = await apiClient.probeServer(
            rawBaseURL: serverURL.baseURLString,
            timeoutMs: ImpromptuConstants.defaultProbeTimeoutMs,
            proxyHeaders: creds.proxyHeaders
        )
        switch probe {
        case let .ok(_, handshake):
            guard handshake.instanceId == instance.instanceId else {
                setBlockFlag(.identityChanged, for: canonical)
                return .fallback(reason: .identityMismatch, registry: registry, revoked: false)
            }
            guard handshake.compatibility.isCompatible else {
                setBlockFlag(.updateNeeded, for: canonical)
                _ = registry.updateInstance(pairingId: canonical) { $0.handshake = handshake.cached }
                try registryStore.save(registry)
                return .fallback(reason: .protocolSkew, registry: registry, revoked: false)
            }

            let sessionOutcome: SessionRefreshOutcome
            do {
                sessionOutcome = try await ensureSession(pairingId: canonical, forceRefresh: false)
            } catch let authErr as AuthError {
                if case let .offlineOrTransport(_, tlsFailed) = authErr {
                    if tlsFailed {
                        return .fallback(reason: .tlsFailed, registry: registry, revoked: false)
                    }
                    if mode == .auto {
                        return try planOfflineBoot(
                            instance: instance,
                            serverURL: serverURL,
                            creds: creds,
                            route: route,
                            registry: &registry
                        )
                    }
                }
                return .fallback(reason: .serverUnreachable, registry: registry, revoked: false)
            }

            let minted: SessionMintResult?
            switch sessionOutcome {
            case let .refreshed(result):
                minted = result
            case .stillValid:
                minted = nil
            case let .authExpired(updated):
                return .fallback(reason: .authRequired, registry: updated, revoked: false)
            case let .revoked(disconnectResult):
                return .fallback(reason: .deviceRevoked, registry: disconnectResult.registry, revoked: true)
            case let .identityMismatch(updated):
                return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
            }

            let now = nowMs()
            registry = try registryStore.load()
            registry.activePairingId = canonical
            _ = registry.updateInstance(pairingId: canonical) { inst in
                inst.displayName = handshake.displayName
                inst.handshake = handshake.cached
                inst.lastConnectedAtMs = now
                inst.lastActiveAtMs = now
                inst.unreadCount = 0
            }
            try registryStore.save(registry)
            guard let updatedInstance = registry.instance(forPairingId: canonical),
                  let entryURL = serverURL.onlineEntryURL(route: route) else {
                return .fallback(reason: .instanceNotFound, registry: registry, revoked: false)
            }
            return .openOnline(
                instance: updatedInstance,
                serverURL: serverURL,
                entryURL: entryURL,
                session: minted,
                registry: registry
            )

        case .ssoRequired:
            return .fallback(reason: .ssoRequired, registry: registry, revoked: false)

        case .legacy:
            setBlockFlag(.updateNeeded, for: canonical)
            return .fallback(reason: .legacyServer, registry: registry, revoked: false)

        case let .unreachable(_, _, tlsFailed, isTransportFailure):
            if tlsFailed {
                return .fallback(reason: .tlsFailed, registry: registry, revoked: false)
            }
            if mode == .auto && isTransportFailure {
                return try planOfflineBoot(
                    instance: instance,
                    serverURL: serverURL,
                    creds: creds,
                    route: route,
                    registry: &registry
                )
            }
            return .fallback(reason: .serverUnreachable, registry: registry, revoked: false)
        }
    }

    private func planOfflineBoot(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        creds: PairingCredentials,
        route: InstanceRoute?,
        registry: inout InstanceRegistry
    ) throws -> InstanceOpenPlan {
        let canonical = instance.pairingId.lowercased()
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let decision = machine.beginOfflineBoot(
            serverURL: serverURL,
            offlineShell: instance.offlineShell,
            hasValidCredentialSlot: true,
            credentialRequiresRepair: creds.requiresRepair,
            route: route
        )
        bootMachines[canonical] = machine
        switch decision {
        case let .loadCachedShell(url, expectedUIVersion, timeoutSeconds):
            let now = nowMs()
            registry.activePairingId = canonical
            _ = registry.updateInstance(pairingId: canonical) { inst in
                inst.lastActiveAtMs = now
            }
            try registryStore.save(registry)
            let updated = registry.instance(forPairingId: canonical) ?? instance
            return .openOffline(
                instance: updated,
                serverURL: serverURL,
                shellURL: url,
                expectedUIVersion: expectedUIVersion,
                timeoutSeconds: timeoutSeconds,
                registry: registry
            )
        case let .fallback(reason):
            return .fallback(reason: reason, registry: registry, revoked: false)
        }
    }

    /// Re-verifies handshake and silently refreshes `imp_ui_session` (if within 60 s of expiry)
    /// before delivering `lifecycle.onNetworkChange(true)` / `onResume` (§3.3, §5.4).
    public func handleReconnectOrResume(
        pairingId: String,
        environment: NetworkEnvironment
    ) async throws -> ReconnectOutcome {
        var registry = try registryStore.load()
        guard environment.isSatisfied else {
            return .stayOffline(registry: registry)
        }
        let canonical = pairingId.lowercased()
        guard let instance = registry.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true),
              let creds = try credentialStore.load(pairingId: canonical) else {
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }
        let probe = await apiClient.probeServer(
            rawBaseURL: serverURL.baseURLString,
            timeoutMs: ImpromptuConstants.defaultProbeTimeoutMs,
            proxyHeaders: creds.proxyHeaders
        )
        switch probe {
        case let .ok(_, handshake):
            guard handshake.instanceId == instance.instanceId else {
                setBlockFlag(.identityChanged, for: canonical)
                return .fallback(reason: .identityMismatch, registry: registry, revoked: false)
            }
            guard handshake.compatibility.isCompatible else {
                setBlockFlag(.updateNeeded, for: canonical)
                _ = registry.updateInstance(pairingId: canonical) { $0.handshake = handshake.cached }
                try registryStore.save(registry)
                return .fallback(reason: .protocolSkew, registry: registry, revoked: false)
            }
            do {
                let outcome = try await ensureSession(pairingId: canonical, forceRefresh: false)
                switch outcome {
                case let .refreshed(minted):
                    registry = try updateHandshakeAfterReconnect(canonical, handshake: handshake)
                    return .stayOnline(session: minted, registry: registry)
                case .stillValid:
                    registry = try updateHandshakeAfterReconnect(canonical, handshake: handshake)
                    return .stayOnline(session: nil, registry: registry)
                case let .authExpired(updated):
                    return .fallback(reason: .authRequired, registry: updated, revoked: false)
                case let .revoked(res):
                    return .fallback(reason: .deviceRevoked, registry: res.registry, revoked: true)
                case let .identityMismatch(updated):
                    return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
                }
            } catch let authErr as AuthError {
                if case let .offlineOrTransport(_, tlsFailed) = authErr, tlsFailed {
                    return .fallback(reason: .tlsFailed, registry: registry, revoked: false)
                }
                return .stayOffline(registry: registry)
            }
        case .ssoRequired:
            return .fallback(reason: .ssoRequired, registry: registry, revoked: false)
        case .legacy:
            setBlockFlag(.updateNeeded, for: canonical)
            return .fallback(reason: .legacyServer, registry: registry, revoked: false)
        case let .unreachable(_, _, tlsFailed, _):
            if tlsFailed {
                return .fallback(reason: .tlsFailed, registry: registry, revoked: false)
            }
            return .stayOffline(registry: registry)
        }
    }

    private func updateHandshakeAfterReconnect(
        _ pairingId: String,
        handshake: DiscoveryHandshake
    ) throws -> InstanceRegistry {
        var registry = try registryStore.load()
        let now = nowMs()
        _ = registry.updateInstance(pairingId: pairingId) { inst in
            inst.displayName = handshake.displayName
            inst.handshake = handshake.cached
            inst.lastConnectedAtMs = now
        }
        try registryStore.save(registry)
        return registry
    }

    // MARK: - Offline Boot & Shell Warm State

    public func warmPolicy(forPairingId pairingId: String, environment: NetworkEnvironment) throws -> WarmPolicy {
        let registry = try registryStore.load()
        let shell = registry.instance(forPairingId: pairingId)?.offlineShell
        return WarmPolicyEvaluator.makePolicy(offlineShell: shell, environment: environment)
    }

    public func recordWarm(pairingId: String, report: WarmReport) throws -> InstanceRegistry {
        let canonical = pairingId.lowercased()
        let state = try report.toOfflineShellState(warmedAtMs: nowMs())
        var registry = try registryStore.load()
        _ = registry.updateInstance(pairingId: canonical) { $0.offlineShell = state }
        try registryStore.save(registry)
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        machine.markWarmSucceeded()
        bootMachines[canonical] = machine
        return registry
    }

    public func recordQueuedCount(pairingId: String, count: Int) throws -> InstanceRegistry {
        let clamped = min(max(count, 0), ImpromptuConstants.maxQueuedOutboxCount)
        var registry = try registryStore.load()
        let changed = registry.updateInstance(pairingId: pairingId) { $0.queuedOutboxCount = clamped }
        if changed {
            try registryStore.save(registry)
        }
        return registry
    }

    public func clearShellCache(pairingId: String) async throws -> InstanceRegistry {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return try registryStore.load()
        }
        await partitionManager.clearHTTPCache(uuid: parsed.uuid)
        var registry = try registryStore.load()
        _ = registry.updateInstance(pairingId: parsed.canonical) { $0.offlineShell = nil }
        try registryStore.save(registry)
        return registry
    }

    public func applyBootEvent(
        pairingId: String,
        _ mutate: @Sendable (inout OfflineBootStateMachine) -> OfflineBootTransition
    ) throws -> (transition: OfflineBootTransition, registry: InstanceRegistry?) {
        let canonical = pairingId.lowercased()
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let transition = mutate(&machine)
        bootMachines[canonical] = machine

        switch transition {
        case .fallbackAndClearShell, .clearOfflineShellOnly:
            var registry = try registryStore.load()
            _ = registry.updateInstance(pairingId: canonical) { $0.offlineShell = nil }
            try registryStore.save(registry)
            return (transition, registry)
        case .markNeedsRewarm:
            var registry = try registryStore.load()
            _ = registry.updateInstance(pairingId: canonical) { $0.offlineShell?.needsRewarm = true }
            try registryStore.save(registry)
            return (transition, registry)
        case .none, .startReadyWatchdog, .revealReady, .reloadCachedOnce:
            return (transition, nil)
        }
    }

    public func markOnlineLoadSucceeded(pairingId: String) -> [InstanceRoute] {
        let canonical = pairingId.lowercased()
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let routes = machine.markOnlineLoadSucceeded()
        bootMachines[canonical] = machine
        return routes
    }

    public func bufferDeepLinkIfBooting(pairingId: String, route: InstanceRoute) -> Bool {
        let canonical = pairingId.lowercased()
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let buffered = machine.bufferRouteIfBooting(route)
        bootMachines[canonical] = machine
        return buffered
    }

    public func markWebViewEvicted(pairingId: String) {
        let canonical = pairingId.lowercased()
        guard var machine = bootMachines[canonical] else { return }
        machine.resetForEviction()
        bootMachines[canonical] = machine
    }

    public func isOfflineBootLatched(pairingId: String) -> Bool {
        bootMachines[pairingId.lowercased()]?.offlineBootFailed ?? false
    }

    private func setBlockFlag(_ flag: PairingBlockFlag?, for pairingId: String) {
        var machine = bootMachines[pairingId] ?? OfflineBootStateMachine()
        machine.setBlockFlag(flag)
        bootMachines[pairingId] = machine
    }

    // MARK: - Atomic 3-Tier Disconnect / Revoke Wipe (§3.5, offline.md §6.3)

    public func disconnect(
        pairingId: String,
        attemptServerRevoke: Bool = true
    ) async throws -> DisconnectResult {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        let canonical = parsed.canonical

        // 1. Fence & cancel in-flight refreshes/sessions so stale responses cannot rewrite Keychain.
        generations[canonical, default: 0] &+= 1
        inFlightRefreshes.removeValue(forKey: canonical)?.task.cancel()
        inFlightSessions.removeValue(forKey: canonical)?.task.cancel()
        activeSessions.removeValue(forKey: canonical)
        bootMachines.removeValue(forKey: canonical)

        let existingCreds = try? credentialStore.load(pairingId: canonical)
        let existingRegistry = try registryStore.load()
        let existingInstance = existingRegistry.instance(forPairingId: canonical)

        // 2. Best-effort server-side device revocation (never blocks local wipe).
        var serverRevoked = false
        if attemptServerRevoke,
           let creds = existingCreds,
           !creds.requiresRepair,
           !creds.accessToken.isEmpty {
            let baseCandidate = existingInstance?.baseURL ?? (creds.origin + creds.basePath)
            if let serverURL = try? NormalizedServerURL.parse(baseCandidate, requireExplicitScheme: true),
               creds.matchesBinding(serverURL: serverURL, instanceId: creds.instanceId) {
                serverRevoked = await apiClient.revokeDevice(
                    serverURL: serverURL,
                    deviceId: creds.deviceId,
                    accessToken: creds.accessToken,
                    proxyHeaders: creds.proxyHeaders
                )
            }
        }

        // 3. Unconditionally wipe Tier 3 (detach/deallocate WKWebView first, remove(forIdentifier:),
        //    fallback to removeData(allWebsiteDataTypes) + retry).
        let (usedFallback, storeRemoved) = await wipePartition(pairingId: canonical, uuid: parsed.uuid)

        // 4. Delete Tier 1 Keychain slot.
        try credentialStore.delete(pairingId: canonical)

        // 5. Remove Tier 2 SavedInstance (including offline_shell & queued_outbox_count).
        var updatedRegistry = try registryStore.load()
        updatedRegistry.removeInstance(pairingId: canonical)
        try registryStore.save(updatedRegistry)

        return DisconnectResult(
            serverRevoked: serverRevoked,
            registry: updatedRegistry,
            usedFallbackWipe: usedFallback,
            storeRemoved: storeRemoved
        )
    }

    /// Best-effort report submission to a paired server's `POST /api/feedback` endpoint.
    public func submitIssueReportToServer(pairingId: String, summary: String) async -> Bool {
        let canonical = pairingId.lowercased()
        guard let registry = try? registryStore.load(),
              let instance = registry.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true),
              let creds = try? credentialStore.load(pairingId: canonical),
              !creds.requiresRepair,
              !creds.accessToken.isEmpty,
              creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId) else {
            return false
        }
        return await apiClient.submitFeedback(
            serverURL: serverURL,
            accessToken: creds.accessToken,
            summary: summary,
            idempotencyKey: UUID().uuidString.lowercased(),
            proxyHeaders: creds.proxyHeaders
        )
    }

    private func wipePartition(pairingId: String, uuid: UUID) async -> (usedFallback: Bool, storeRemoved: Bool) {
        await partitionManager.detachAndDeallocateWebView(pairingId: pairingId)
        do {
            try await partitionManager.removeDataStore(uuid: uuid)
            return (false, true)
        } catch {
            await partitionManager.removeAllWebsiteData(uuid: uuid)
            do {
                try await partitionManager.removeDataStore(uuid: uuid)
                return (true, true)
            } catch {
                return (true, false)
            }
        }
    }
}
