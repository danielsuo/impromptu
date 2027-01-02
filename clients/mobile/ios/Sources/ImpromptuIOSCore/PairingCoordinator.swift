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

/// Zero-network initial plan returned by `PairingCoordinator.beginOpen(...)` so native iOS can
/// mount a valid, identity-matched warmed Zone B shell immediately in parallel with
/// `probeServer` + `ensureSession` (§3.3).
public enum InitialOpenPlan: Equatable, Sendable {
    /// Mount the warmed cached shell immediately (or reuse a warm in-memory slot) for `generation`,
    /// then run `completeOptimisticOpen(...)` concurrently.
    case openOptimistic(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        expectedUIVersion: String,
        principalHash: String,
        timeoutSeconds: TimeInterval,
        generation: UInt64,
        registry: InstanceRegistry
    )
    /// Offline-only cached-shell boot (no parallel network probe).
    case openOffline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        shellURL: URL,
        expectedUIVersion: String,
        timeoutSeconds: TimeInterval,
        generation: UInt64,
        registry: InstanceRegistry
    )
    /// Cold, un-stamped, latched, or update-blocked open: run sequential `prepareOpen(...)`
    /// before mounting Zone B.
    case awaitOnlineProbe(generation: UInt64)
    /// Immediate fail-closed fallback to Zone A.
    case fallback(reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
}

/// Outcome of the parallel `probeServer` + `ensureSession` check for an optimistic Zone B boot.
public enum OptimisticOpenOutcome: Equatable, Sendable {
    /// Identity and session verified: inject `session` cookie (if minted) into `WKHTTPCookieStore`
    /// before notifying Zone B to resume live sync.
    case promoteOnline(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        entryURL: URL,
        session: SessionMintResult?,
        promotion: OptimisticPromotionTransition,
        needsRewarm: Bool,
        registry: InstanceRegistry
    )
    /// Transient offline/DNS/timeout/5xx/rate-limit failure: keep the already-mounted warmed Zone B
    /// visible with zero reload/blanking and zero cache or credential wipe.
    case stayOffline(registry: InstanceRegistry)
    /// Fail-closed exit to Zone A (scoped `WKWebsiteDataStore` already wiped on `deviceRevoked`
    /// and `identityMismatch`; HTTP cache + `offlineShell` only cleared on `authRequired`).
    case abort(reason: FallbackReason, registry: InstanceRegistry, revoked: Bool)
    /// Superseded or cancelled (for example by a rapid instance switch or escape-hatch exit).
    case cancelled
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
        let principalHash: String
        let expiresAtMs: Int64
    }

    public let apiClient: ImpromptuAPIClient
    public let credentialStore: CredentialStore
    public let registryStore: RegistryStore
    public let partitionManager: WebDataPartitionManaging
    private let nowMs: @Sendable () -> Int64

    private static let maxCachedProbedStoreMounts = 16

    private var generations: [String: UInt64] = [:]
    private var nextBootGeneration: UInt64 = 0
    private var activeOpenGenerations: [String: UInt64] = [:]
    /// Tracks the most recent foreground open request so a self-triggered abort inside
    /// `ensureSession` (revocation/mismatch/401) is distinguished from an external switch/cancel.
    private var currentOpenGeneration: UInt64?
    private var inFlightRefreshes: [String: InFlightRefresh] = [:]
    private var inFlightSessions: [String: InFlightSession] = [:]
    private var activeSessions: [String: ActiveSession] = [:]
    private var bootMachines: [String: OfflineBootStateMachine] = [:]
    /// Bounded cache of same-origin `StaticUiHost` `/stores/<id>` mounts from recent `probeServer`
    /// calls so the subsequent `exchangePairing` (before `SavedInstance` is upserted) routes directly.
    private var probedStoreMounts: [String: String] = [:]
    private var probedStoreMountOrder: [String] = []
    private var backgroundDisconnectHook: (@Sendable (String, NormalizedServerURL?, PairingCredentials?, Bool) async -> Void)?
    private var backgroundAuthExpiryHook: (@Sendable (String) async -> Void)?
    private var backgroundDeviceChangedHook: (@Sendable (String) async -> Void)?

    public func setBackgroundLifecycleHooks(
        onDisconnect: (@Sendable (String, NormalizedServerURL?, PairingCredentials?, Bool) async -> Void)?,
        onAuthExpiry: (@Sendable (String) async -> Void)? = nil,
        onDeviceChanged: (@Sendable (String) async -> Void)? = nil
    ) {
        self.backgroundDisconnectHook = onDisconnect
        self.backgroundAuthExpiryHook = onAuthExpiry
        self.backgroundDeviceChangedHook = onDeviceChanged
    }

    public func principalHash(forPairingId pairingId: String) -> String? {
        guard let creds = try? credentialStore.load(pairingId: pairingId),
              !creds.requiresRepair else {
            return nil
        }
        return PrincipalHash.compute(creds.principal)
    }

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
        let existing = try? registryStore.load()
        var merged = registry
        for idx in merged.instances.indices {
            let priorInstance = existing?.instance(forPairingId: merged.instances[idx].pairingId)
            // Zone A's v1 parser omits native-parsed `handshake.server_version` on round-trip;
            // keep it when the persisted handshake still matches the same `ui_version`.
            if merged.instances[idx].handshake.serverVersion == nil,
               let priorHandshake = priorInstance?.handshake,
               priorHandshake.uiVersion == merged.instances[idx].handshake.uiVersion {
                merged.instances[idx].handshake.serverVersion = priorHandshake.serverVersion
            }
            guard var shell = merged.instances[idx].offlineShell else { continue }
            // Zone A's v1 parser omits native-stamped `(instance_id, principal_hash)` tags on
            // round-trip; preserve them only for the matching persisted warm record so JS can
            // neither drop nor forge optimistic-boot identity bindings.
            if let prior = priorInstance?.offlineShell,
               shell.warmedUIVersion == prior.warmedUIVersion,
               shell.assetManifestHash == prior.assetManifestHash,
               shell.warmedAtMs == prior.warmedAtMs {
                shell.instanceId = prior.instanceId
                shell.principalHash = prior.principalHash
            } else {
                shell.instanceId = nil
                shell.principalHash = nil
            }
            merged.instances[idx].offlineShell = shell
        }
        let credIds = try credentialStore.listPairingIds()
        let reconciled = merged.reconcilingCredentials(presentPairingIds: Set(credIds))
        try registryStore.save(reconciled.registry)
        return reconciled.registry
    }

    public func currentRegistry() throws -> InstanceRegistry {
        try registryStore.load()
    }

    public func listCredentialPairingIds() throws -> [String] {
        try credentialStore.listPairingIds()
    }

    /// Verifies locally (without network I/O) that a paused warm Zone B slot is still
    /// paired, backed by valid bound Tier-1 credentials, and free of fail-closed block flags.
    public func canResumeWarm(pairingId: String) -> InstanceRegistry? {
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let registry = try? registryStore.load(),
              let instance = registry.instance(forPairingId: parsed.canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true),
              let creds = try? credentialStore.load(pairingId: parsed.canonical),
              !creds.requiresRepair,
              creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId) else {
            return nil
        }
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        if instance.offlineShell?.conflictsWithIdentity(
            instanceId: instance.instanceId,
            principalHash: expectedPrincipalHash
        ) == true {
            return nil
        }
        guard bootMachines[parsed.canonical]?.blockFlag == nil else {
            return nil
        }
        return registry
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
        let result = await apiClient.probeServer(rawBaseURL: rawBaseURL, timeoutMs: timeoutMs)
        if case let .ok(baseURL, handshake) = result {
            recordProbedStoreMount(handshake.storeMountPrefix, forBaseURL: baseURL)
        }
        return result
    }

    private func recordProbedStoreMount(_ mount: String, forBaseURL baseURL: String) {
        probedStoreMountOrder.removeAll { $0 == baseURL }
        if mount.isEmpty {
            probedStoreMounts.removeValue(forKey: baseURL)
            return
        }
        probedStoreMounts[baseURL] = mount
        probedStoreMountOrder.append(baseURL)
        while probedStoreMountOrder.count > Self.maxCachedProbedStoreMounts {
            let evicted = probedStoreMountOrder.removeFirst()
            probedStoreMounts.removeValue(forKey: evicted)
        }
    }

    private func resolveStoreMountPrefix(pairingId: String, serverURL: NormalizedServerURL) -> String {
        if let saved = (try? registryStore.load())?.instance(forPairingId: pairingId),
           saved.baseURL == serverURL.baseURLString {
            let mount = saved.handshake.storeMountPrefix
            if !mount.isEmpty {
                return mount
            }
        }
        return probedStoreMounts[serverURL.baseURLString] ?? ""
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
        let storeMount = resolveStoreMountPrefix(pairingId: canonical, serverURL: serverURL)

        let pair = try await apiClient.exchangePairing(
            serverURL: serverURL,
            expectedInstanceId: expectedInstanceId,
            code: code,
            deviceLabel: deviceLabel,
            proxyHeaders: proxy,
            storeMountPrefix: storeMount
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
        // If re-pairing an existing slot as a different instance or principal, wipe the prior
        // partition and background state (revoking relay routes without contacting the new host).
        let (identityChanged, deviceChanged) = await reconcileRepairTransition(
            pairingId: canonical,
            uuid: parsed.uuid,
            existing: existing,
            pair: pair
        )
        do {
            try credentialStore.save(creds)
        } catch {
            throw PairExchangeError(.networkError, message: "Failed to save credentials to Keychain.")
        }
        generations[canonical, default: 0] &+= 1
        activeSessions.removeValue(forKey: canonical)
        activeOpenGenerations.removeValue(forKey: canonical)
        bootMachines[canonical] = OfflineBootStateMachine()
        return PairExchangeResult(
            pairingId: canonical,
            deviceId: pair.deviceId,
            instanceId: pair.instanceId,
            principal: pair.principal,
            scopes: pair.scopes,
            identityChanged: identityChanged,
            deviceChanged: deviceChanged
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
        _ = await reconcileRepairTransition(
            pairingId: canonical,
            uuid: parsed.uuid,
            existing: existing,
            pair: pair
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
        activeOpenGenerations.removeValue(forKey: canonical)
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

        let storeMount = resolveStoreMountPrefix(pairingId: pairingId, serverURL: serverURL)
        let pair = try await apiClient.refreshToken(
            serverURL: serverURL,
            expectedInstanceId: expectedInstanceId,
            refreshToken: current.refreshToken,
            proxyHeaders: current.proxyHeaders,
            storeMountPrefix: storeMount
        )
        // The server has already retired the old refresh token, so keep the rotated pair even if
        // this task was cancelled; abort only on disconnect/re-pair (generation bump).
        guard generations[pairingId, default: 0] == generation else {
            throw AuthError.cancelled
        }
        guard pair.instanceId == expectedInstanceId,
              PrincipalHash.compute(pair.principal) == PrincipalHash.compute(current.principal) else {
            throw AuthError.identityMismatch
        }
        // The notification extension shares this Keychain slot. If it rotated while this reply was
        // delayed, its pair is the newer one and must not be overwritten.
        guard let latest = try credentialStore.load(pairingId: pairingId), !latest.requiresRepair else {
            throw AuthError.cancelled
        }
        guard latest.refreshToken == current.refreshToken else {
            return latest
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
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId),
              !(instance.offlineShell?.conflictsWithIdentity(
                  instanceId: instance.instanceId,
                  principalHash: expectedPrincipalHash
              ) ?? false) else {
            let updated = try await handleIdentityMismatch(pairingId: pairingId, uuid: uuid)
            return .identityMismatch(registry: updated)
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

        let storeMount = resolveStoreMountPrefix(pairingId: pairingId, serverURL: serverURL)
        do {
            let minted = try await apiClient.mintSession(
                serverURL: serverURL,
                accessToken: creds.accessToken,
                nowMs: nowMs(),
                proxyHeaders: creds.proxyHeaders,
                storeMountPrefix: storeMount
            )
            guard generations[pairingId, default: 0] == generation, !Task.isCancelled else {
                throw AuthError.cancelled
            }
            guard PrincipalHash.compute(minted.principal) == expectedPrincipalHash else {
                throw AuthError.identityMismatch
            }
            activeSessions[pairingId] = ActiveSession(
                deviceId: minted.deviceId,
                principalHash: expectedPrincipalHash,
                expiresAtMs: minted.expiresAtMs
            )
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
                        proxyHeaders: creds.proxyHeaders,
                        storeMountPrefix: storeMount
                    )
                    guard generations[pairingId, default: 0] == generation, !Task.isCancelled else {
                        throw AuthError.cancelled
                    }
                    guard PrincipalHash.compute(minted.principal) == expectedPrincipalHash else {
                        throw AuthError.identityMismatch
                    }
                    activeSessions[pairingId] = ActiveSession(
                        deviceId: minted.deviceId,
                        principalHash: expectedPrincipalHash,
                        expiresAtMs: minted.expiresAtMs
                    )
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
            let updated = try await handleIdentityMismatch(pairingId: pairingId, uuid: uuid)
            return .identityMismatch(registry: updated)
        case .offlineOrTransport, .rateLimited, .serverError, .cancelled,
             .missingCredentials, .invalidResponse, .storageFailure:
            // Never wipe cached UI, HTTP cache, offline_shell, or Keychain on offline/transient errors.
            throw error
        }
    }

    /// Fail-closed identity mismatch (`instance_id` or `principalHash` changed): fences & cancels
    /// in-flight auth and optimistic boot generations, immediately detaches Zone B and wipes the
    /// scoped `WKWebsiteDataStore`, clears `offline_shell` + `queued_outbox_count`, and blocks the
    /// pairing behind `Identity changed` (retaining the Tier 2 row for Zone A's interstitial).
    public func handleIdentityMismatch(
        pairingId: String,
        uuid: UUID
    ) async throws -> InstanceRegistry {
        let canonical = pairingId.lowercased()
        generations[canonical, default: 0] &+= 1
        inFlightRefreshes.removeValue(forKey: canonical)?.task.cancel()
        inFlightSessions.removeValue(forKey: canonical)?.task.cancel()
        activeSessions.removeValue(forKey: canonical)
        cancelBootMachine(for: canonical, blockFlag: .identityChanged)

        _ = await wipePartition(pairingId: canonical, uuid: uuid)
        // Wipe local background state and best-effort revoke relay routes without contacting
        // the mismatched server (serverURL and credentials stay nil).
        await backgroundDisconnectHook?(canonical, nil, nil, true)

        var registry = try registryStore.load()
        _ = registry.updateInstance(pairingId: canonical) { inst in
            inst.offlineShell = nil
            inst.queuedOutboxCount = 0
            inst.push = PushRegistrationMeta()
            inst.unreadCount = 0
        }
        try registryStore.save(registry)
        return registry
    }

    /// Confirmed online `401` refresh expiry: clears ONLY disk/memory HTTP cache + `offline_shell`,
    /// preserving IndexedDB/outbox/drafts and flagging `Re-pair required` (§3.3, `offline.md` §6.3).
    public func handleOnlineAuthExpiry(
        pairingId: String,
        uuid: UUID,
        credentials: PairingCredentials?
    ) async throws -> InstanceRegistry {
        let canonical = pairingId.lowercased()
        activeSessions.removeValue(forKey: canonical)
        cancelBootMachine(for: canonical, blockFlag: .repairRequired)
        await partitionManager.clearHTTPCache(uuid: uuid)
        await backgroundAuthExpiryHook?(canonical)
        if var creds = credentials {
            creds.accessToken = ""
            creds.refreshToken = ""
            creds.requiresRepair = true
            try credentialStore.save(creds)
        }
        var registry = try registryStore.load()
        _ = registry.updateInstance(pairingId: canonical) { inst in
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

    /// Evaluates a saved pairing with zero network I/O so an unblocked, identity-matched warmed
    /// `offlineShell` mounts immediately in parallel with `completeOptimisticOpen(...)`.
    /// Cancels any prior in-flight optimistic open generation (including rapid A -> B switches).
    public func beginOpen(
        pairingId: String,
        mode: InstanceOpenMode,
        route: InstanceRoute?,
        environment: NetworkEnvironment
    ) async throws -> InitialOpenPlan {
        cancelAllOptimisticOpens()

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
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId),
              !(instance.offlineShell?.conflictsWithIdentity(
                  instanceId: instance.instanceId,
                  principalHash: expectedPrincipalHash
              ) ?? false) else {
            let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
            return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
        }
        if creds.requiresRepair {
            setBlockFlag(.repairRequired, for: canonical)
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }

        if mode == .offline || (mode == .auto && !environment.isSatisfied) {
            return try planOfflineBootInitial(
                instance: instance,
                serverURL: serverURL,
                creds: creds,
                principalHash: expectedPrincipalHash,
                route: route,
                registry: &registry
            )
        }

        let gen = allocateBootGeneration()
        guard environment.isSatisfied else {
            currentOpenGeneration = gen
            return .awaitOnlineProbe(generation: gen)
        }

        if let flag = bootMachines[canonical]?.blockFlag {
            switch flag {
            case .identityChanged:
                return .fallback(reason: .identityMismatch, registry: registry, revoked: false)
            case .repairRequired:
                return .fallback(reason: .authRequired, registry: registry, revoked: false)
            case .updateNeeded:
                currentOpenGeneration = gen
                return .awaitOnlineProbe(generation: gen)
            }
        }

        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let decision = machine.beginOptimisticBoot(
            serverURL: serverURL,
            offlineShell: instance.offlineShell,
            hasValidCredentialSlot: true,
            credentialRequiresRepair: creds.requiresRepair,
            expectedInstanceId: instance.instanceId,
            expectedPrincipalHash: expectedPrincipalHash,
            route: route,
            generation: gen
        )
        switch decision {
        case let .loadCachedShell(url, expectedUIVersion, timeoutSeconds):
            bootMachines[canonical] = machine
            activeOpenGenerations[canonical] = gen
            currentOpenGeneration = gen
            let now = nowMs()
            registry.activePairingId = canonical
            _ = registry.updateInstance(pairingId: canonical) { inst in
                inst.lastActiveAtMs = now
            }
            try registryStore.save(registry)
            let updated = registry.instance(forPairingId: canonical) ?? instance
            return .openOptimistic(
                instance: updated,
                serverURL: serverURL,
                shellURL: url,
                expectedUIVersion: expectedUIVersion,
                principalHash: expectedPrincipalHash,
                timeoutSeconds: timeoutSeconds,
                generation: gen,
                registry: registry
            )
        case .fallback(.identityMismatch):
            let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
            return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
        case .fallback(.authRequired):
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        case .fallback:
            currentOpenGeneration = gen
            return .awaitOnlineProbe(generation: gen)
        }
    }

    /// Runs `probeServer` + `ensureSession` in parallel with an optimistically mounted Zone B
    /// shell and reconciles `generation` fail-closed.
    public func completeOptimisticOpen(
        pairingId: String,
        generation: UInt64,
        route: InstanceRoute?
    ) async throws -> OptimisticOpenOutcome {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return .cancelled
        }
        let canonical = parsed.canonical
        guard isOptimisticOpenActive(canonical, generation: generation), !Task.isCancelled else {
            return .cancelled
        }
        var registry = try registryStore.load()
        guard let instance = registry.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true) else {
            cancelBootMachine(for: canonical)
            return finishOptimisticAbort(canonical, generation: generation, reason: .instanceNotFound, registry: registry, revoked: false)
        }
        guard let creds = try credentialStore.load(pairingId: canonical) else {
            cancelBootMachine(for: canonical, blockFlag: .repairRequired)
            return finishOptimisticAbort(canonical, generation: generation, reason: .authRequired, registry: registry, revoked: false)
        }
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId),
              !(instance.offlineShell?.conflictsWithIdentity(
                  instanceId: instance.instanceId,
                  principalHash: expectedPrincipalHash
              ) ?? false) else {
            let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
            return finishOptimisticAbort(canonical, generation: generation, reason: .identityMismatch, registry: updated, revoked: false)
        }
        if creds.requiresRepair {
            cancelBootMachine(for: canonical, blockFlag: .repairRequired)
            return finishOptimisticAbort(canonical, generation: generation, reason: .authRequired, registry: registry, revoked: false)
        }

        let probe = await apiClient.probeServer(
            rawBaseURL: serverURL.baseURLString,
            timeoutMs: ImpromptuConstants.defaultProbeTimeoutMs,
            proxyHeaders: creds.proxyHeaders
        )
        guard isOptimisticOpenActive(canonical, generation: generation), !Task.isCancelled else {
            return .cancelled
        }

        switch probe {
        case let .ok(_, handshake):
            guard handshake.instanceId == instance.instanceId else {
                let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
                return finishOptimisticAbort(canonical, generation: generation, reason: .identityMismatch, registry: updated, revoked: false)
            }
            guard handshake.compatibility.isCompatible else {
                cancelBootMachine(for: canonical, blockFlag: .updateNeeded)
                registry = try registryStore.load()
                _ = registry.updateInstance(pairingId: canonical) { $0.handshake = handshake.cached }
                try registryStore.save(registry)
                return finishOptimisticAbort(canonical, generation: generation, reason: .protocolSkew, registry: registry, revoked: false)
            }

            let sessionOutcome: SessionRefreshOutcome
            do {
                sessionOutcome = try await ensureSession(pairingId: canonical, forceRefresh: false)
            } catch let authErr as AuthError {
                if case .cancelled = authErr {
                    return .cancelled
                }
                guard isOptimisticOpenActive(canonical, generation: generation), !Task.isCancelled else {
                    return .cancelled
                }
                let latest = (try? registryStore.load()) ?? registry
                if case let .offlineOrTransport(_, tlsFailed) = authErr, tlsFailed {
                    cancelBootMachine(for: canonical)
                    return finishOptimisticAbort(canonical, generation: generation, reason: .tlsFailed, registry: latest, revoked: false)
                }
                if case .missingCredentials = authErr {
                    cancelBootMachine(for: canonical, blockFlag: .repairRequired)
                    return finishOptimisticAbort(canonical, generation: generation, reason: .authRequired, registry: latest, revoked: false)
                }
                return finishOptimisticOffline(canonical, generation: generation, registry: latest)
            }

            let minted: SessionMintResult?
            switch sessionOutcome {
            case let .refreshed(result):
                minted = result
            case .stillValid:
                minted = nil
            case let .authExpired(updated):
                return finishOptimisticAbort(canonical, generation: generation, reason: .authRequired, registry: updated, revoked: false)
            case let .revoked(disconnectResult):
                return finishOptimisticAbort(canonical, generation: generation, reason: .deviceRevoked, registry: disconnectResult.registry, revoked: true)
            case let .identityMismatch(updated):
                return finishOptimisticAbort(canonical, generation: generation, reason: .identityMismatch, registry: updated, revoked: false)
            }

            guard isOptimisticOpenActive(canonical, generation: generation), !Task.isCancelled else {
                return .cancelled
            }
            if let active = activeSessions[canonical], active.principalHash != expectedPrincipalHash {
                let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
                return finishOptimisticAbort(canonical, generation: generation, reason: .identityMismatch, registry: updated, revoked: false)
            }

            let now = nowMs()
            registry = try registryStore.load()
            registry.activePairingId = canonical
            var needsRewarm = false
            _ = registry.updateInstance(pairingId: canonical) { inst in
                inst.displayName = handshake.displayName
                inst.handshake = handshake.cached
                inst.lastConnectedAtMs = now
                inst.lastActiveAtMs = now
                inst.unreadCount = 0
                needsRewarm = Self.syncOfflineShellAfterVerifiedHandshake(
                    &inst,
                    handshake: handshake,
                    principalHash: expectedPrincipalHash
                )
            }
            try registryStore.save(registry)
            guard let updatedInstance = registry.instance(forPairingId: canonical),
                  let entryURL = serverURL.onlineEntryURL(route: route) else {
                cancelBootMachine(for: canonical)
                return finishOptimisticAbort(canonical, generation: generation, reason: .instanceNotFound, registry: registry, revoked: false)
            }

            var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
            let promotion = machine.promoteOptimisticToOnline(generation: generation)
            bootMachines[canonical] = machine
            if promotion == .stale {
                return .cancelled
            }
            if promotion != .awaitingShellReady {
                activeOpenGenerations.removeValue(forKey: canonical)
                if currentOpenGeneration == generation {
                    currentOpenGeneration = nil
                }
            }
            return .promoteOnline(
                instance: updatedInstance,
                serverURL: serverURL,
                entryURL: entryURL,
                session: minted,
                promotion: promotion,
                needsRewarm: needsRewarm,
                registry: registry
            )

        case .ssoRequired:
            cancelBootMachine(for: canonical)
            let latest = (try? registryStore.load()) ?? registry
            return finishOptimisticAbort(canonical, generation: generation, reason: .ssoRequired, registry: latest, revoked: false)

        case .legacy:
            cancelBootMachine(for: canonical, blockFlag: .updateNeeded)
            let latest = (try? registryStore.load()) ?? registry
            return finishOptimisticAbort(canonical, generation: generation, reason: .legacyServer, registry: latest, revoked: false)

        case let .unreachable(_, _, tlsFailed, _):
            let latest = (try? registryStore.load()) ?? registry
            if tlsFailed {
                cancelBootMachine(for: canonical)
                return finishOptimisticAbort(canonical, generation: generation, reason: .tlsFailed, registry: latest, revoked: false)
            }
            return finishOptimisticOffline(canonical, generation: generation, registry: latest)
        }
    }

    /// Cancels an active optimistic (or offline) open generation for `pairingId` without wiping
    /// caches or credentials, advancing its boot generation so late `reportShellState` events are ignored.
    public func cancelOptimisticOpen(pairingId: String, generation: UInt64? = nil) {
        let canonical = pairingId.lowercased()
        if let generation {
            let matchesOpen = activeOpenGenerations[canonical] == generation
            let matchesBoot = bootMachines[canonical]?.bootGeneration == generation
            if currentOpenGeneration == generation {
                currentOpenGeneration = nil
            }
            guard matchesOpen || matchesBoot else { return }
            if matchesOpen {
                activeOpenGenerations.removeValue(forKey: canonical)
            }
        } else if let removed = activeOpenGenerations.removeValue(forKey: canonical),
                  currentOpenGeneration == removed {
            currentOpenGeneration = nil
        }
        if var machine = bootMachines[canonical] {
            machine.cancelBoot(nextGeneration: allocateBootGeneration())
            bootMachines[canonical] = machine
        }
    }

    /// Marks an already-warm in-memory LRU slot ready for `generation` and drains buffered routes once.
    public func markOptimisticWarmSlotReady(pairingId: String, generation: UInt64) -> [InstanceRoute]? {
        let canonical = pairingId.lowercased()
        guard var machine = bootMachines[canonical] else { return nil }
        let routes = machine.markOptimisticWarmSlotReady(generation: generation)
        bootMachines[canonical] = machine
        if !machine.isOptimisticBoot, activeOpenGenerations[canonical] == generation {
            activeOpenGenerations.removeValue(forKey: canonical)
            if currentOpenGeneration == generation {
                currentOpenGeneration = nil
            }
        }
        return routes
    }

    public func prepareOpen(
        pairingId: String,
        mode: InstanceOpenMode,
        route: InstanceRoute?,
        environment: NetworkEnvironment,
        expectedOpenGeneration: UInt64? = nil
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
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        guard creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId),
              !(instance.offlineShell?.conflictsWithIdentity(
                  instanceId: instance.instanceId,
                  principalHash: expectedPrincipalHash
              ) ?? false) else {
            let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
            return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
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
                principalHash: expectedPrincipalHash,
                route: route,
                registry: &registry
            )
        }

        let probe = await apiClient.probeServer(
            rawBaseURL: serverURL.baseURLString,
            timeoutMs: ImpromptuConstants.defaultProbeTimeoutMs,
            proxyHeaders: creds.proxyHeaders
        )
        if let expectedOpenGeneration, currentOpenGeneration != expectedOpenGeneration {
            return .fallback(reason: .serverUnreachable, registry: (try? registryStore.load()) ?? registry, revoked: false)
        }
        switch probe {
        case let .ok(_, handshake):
            guard handshake.instanceId == instance.instanceId else {
                let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
                return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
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
                if let expectedOpenGeneration, currentOpenGeneration != expectedOpenGeneration {
                    return .fallback(reason: .serverUnreachable, registry: (try? registryStore.load()) ?? registry, revoked: false)
                }
                if case let .offlineOrTransport(_, tlsFailed) = authErr {
                    if tlsFailed {
                        return .fallback(reason: .tlsFailed, registry: registry, revoked: false)
                    }
                    if mode == .auto {
                        return try planOfflineBoot(
                            instance: instance,
                            serverURL: serverURL,
                            creds: creds,
                            principalHash: expectedPrincipalHash,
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
            if expectedOpenGeneration == nil || currentOpenGeneration == expectedOpenGeneration {
                registry.activePairingId = canonical
            }
            _ = registry.updateInstance(pairingId: canonical) { inst in
                inst.displayName = handshake.displayName
                inst.handshake = handshake.cached
                inst.lastConnectedAtMs = now
                inst.lastActiveAtMs = now
                inst.unreadCount = 0
                _ = Self.syncOfflineShellAfterVerifiedHandshake(
                    &inst,
                    handshake: handshake,
                    principalHash: expectedPrincipalHash
                )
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
                    principalHash: expectedPrincipalHash,
                    route: route,
                    registry: &registry
                )
            }
            return .fallback(reason: .serverUnreachable, registry: registry, revoked: false)
        }
    }

    private func planOfflineBootInitial(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        creds: PairingCredentials,
        principalHash: String,
        route: InstanceRoute?,
        registry: inout InstanceRegistry
    ) throws -> InitialOpenPlan {
        let canonical = instance.pairingId.lowercased()
        let gen = allocateBootGeneration()
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let decision = machine.beginOfflineBoot(
            serverURL: serverURL,
            offlineShell: instance.offlineShell,
            hasValidCredentialSlot: true,
            credentialRequiresRepair: creds.requiresRepair,
            route: route,
            expectedInstanceId: instance.instanceId,
            expectedPrincipalHash: principalHash,
            generation: gen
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
                generation: gen,
                registry: registry
            )
        case let .fallback(reason):
            return .fallback(reason: reason, registry: registry, revoked: false)
        }
    }

    private func planOfflineBoot(
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        creds: PairingCredentials,
        principalHash: String,
        route: InstanceRoute?,
        registry: inout InstanceRegistry
    ) throws -> InstanceOpenPlan {
        switch try planOfflineBootInitial(
            instance: instance,
            serverURL: serverURL,
            creds: creds,
            principalHash: principalHash,
            route: route,
            registry: &registry
        ) {
        case let .openOffline(updated, srv, url, expectedUIVersion, timeoutSeconds, _, reg):
            return .openOffline(
                instance: updated,
                serverURL: srv,
                shellURL: url,
                expectedUIVersion: expectedUIVersion,
                timeoutSeconds: timeoutSeconds,
                registry: reg
            )
        case let .fallback(reason, reg, revoked):
            return .fallback(reason: reason, registry: reg, revoked: revoked)
        case .openOptimistic, .awaitOnlineProbe:
            return .fallback(reason: .offlineNotWarmed, registry: registry, revoked: false)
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
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }
        let canonical = parsed.canonical
        guard let instance = registry.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true),
              let creds = try credentialStore.load(pairingId: canonical) else {
            return .fallback(reason: .authRequired, registry: registry, revoked: false)
        }
        let expectedPrincipalHash = PrincipalHash.compute(creds.principal)
        let probe = await apiClient.probeServer(
            rawBaseURL: serverURL.baseURLString,
            timeoutMs: ImpromptuConstants.defaultProbeTimeoutMs,
            proxyHeaders: creds.proxyHeaders
        )
        switch probe {
        case let .ok(_, handshake):
            guard handshake.instanceId == instance.instanceId else {
                let updated = try await handleIdentityMismatch(pairingId: canonical, uuid: parsed.uuid)
                return .fallback(reason: .identityMismatch, registry: updated, revoked: false)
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
                    registry = try updateHandshakeAfterReconnect(canonical, handshake: handshake, principalHash: expectedPrincipalHash)
                    return .stayOnline(session: minted, registry: registry)
                case .stillValid:
                    registry = try updateHandshakeAfterReconnect(canonical, handshake: handshake, principalHash: expectedPrincipalHash)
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
        handshake: DiscoveryHandshake,
        principalHash: String
    ) throws -> InstanceRegistry {
        var registry = try registryStore.load()
        let now = nowMs()
        _ = registry.updateInstance(pairingId: pairingId) { inst in
            inst.displayName = handshake.displayName
            inst.handshake = handshake.cached
            inst.lastConnectedAtMs = now
            _ = Self.syncOfflineShellAfterVerifiedHandshake(
                &inst,
                handshake: handshake,
                principalHash: principalHash
            )
        }
        try registryStore.save(registry)
        return registry
    }

    private static func syncOfflineShellAfterVerifiedHandshake(
        _ inst: inout SavedInstance,
        handshake: DiscoveryHandshake,
        principalHash: String
    ) -> Bool {
        guard var shell = inst.offlineShell else { return false }
        if !shell.conflictsWithIdentity(instanceId: inst.instanceId, principalHash: principalHash) {
            if shell.instanceId == nil { shell.instanceId = inst.instanceId }
            if shell.principalHash == nil { shell.principalHash = principalHash }
        }
        if shell.warmedUIVersion != handshake.uiVersion
            || shell.assetManifestHash != handshake.assetManifestHash {
            shell.needsRewarm = true
        }
        inst.offlineShell = shell
        return shell.needsRewarm
    }

    // MARK: - Offline Boot & Shell Warm State

    public func warmPolicy(forPairingId pairingId: String, environment: NetworkEnvironment) throws -> WarmPolicy {
        let registry = try registryStore.load()
        let shell = registry.instance(forPairingId: pairingId)?.offlineShell
        return WarmPolicyEvaluator.makePolicy(offlineShell: shell, environment: environment)
    }

    public func recordWarm(pairingId: String, report: WarmReport) throws -> InstanceRegistry {
        let canonical = pairingId.lowercased()
        var registry = try registryStore.load()
        guard bootMachines[canonical]?.blockFlag == nil,
              let instance = registry.instance(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(instance.baseURL, requireExplicitScheme: true),
              let creds = try credentialStore.load(pairingId: canonical),
              !creds.requiresRepair,
              creds.matchesBinding(serverURL: serverURL, instanceId: instance.instanceId) else {
            return registry
        }
        let state = try report.toOfflineShellState(
            warmedAtMs: nowMs(),
            instanceId: instance.instanceId,
            principalHash: PrincipalHash.compute(creds.principal)
        )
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

    public func recordPushRegistration(pairingId: String, meta: PushRegistrationMeta) throws -> InstanceRegistry {
        var registry = try registryStore.load()
        let changed = registry.updateInstance(pairingId: pairingId) { $0.push = meta }
        if changed {
            try registryStore.save(registry)
        }
        return registry
    }

    public func recordUnreadCount(pairingId: String, count: Int) throws -> (registry: InstanceRegistry, changed: Bool) {
        let clamped = min(max(count, 0), ImpromptuConstants.maxBadgeCount)
        var registry = try registryStore.load()
        var didChange = false
        _ = registry.updateInstance(pairingId: pairingId) { inst in
            if inst.unreadCount != clamped {
                inst.unreadCount = clamped
                didChange = true
            }
        }
        if didChange {
            try registryStore.save(registry)
        }
        return (registry, didChange)
    }

    public func syncUnreadCounts(_ badges: [String: PairingBadgeEntry]) throws -> (registry: InstanceRegistry, changed: Bool) {
        var registry = try registryStore.load()
        var didChange = false
        for idx in registry.instances.indices {
            let key = registry.instances[idx].pairingId.lowercased()
            guard let entry = badges[key] else { continue }
            if registry.instances[idx].unreadCount != entry.unreadCount {
                registry.instances[idx].unreadCount = entry.unreadCount
                didChange = true
            }
        }
        if didChange {
            try registryStore.save(registry)
        }
        return (registry, didChange)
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
        generation: UInt64? = nil,
        _ mutate: @Sendable (inout OfflineBootStateMachine) -> OfflineBootTransition
    ) throws -> (transition: OfflineBootTransition, registry: InstanceRegistry?) {
        let canonical = pairingId.lowercased()
        if let generation {
            guard let existing = bootMachines[canonical], existing.bootGeneration == generation else {
                return (.none, nil)
            }
        }
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let transition = mutate(&machine)
        bootMachines[canonical] = machine
        if !machine.isOptimisticBoot, activeOpenGenerations[canonical] == machine.bootGeneration {
            activeOpenGenerations.removeValue(forKey: canonical)
            if currentOpenGeneration == machine.bootGeneration {
                currentOpenGeneration = nil
            }
        }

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

    public func currentBootGeneration(pairingId: String) -> UInt64? {
        bootMachines[pairingId.lowercased()]?.bootGeneration
    }

    public func markOnlineLoadSucceeded(pairingId: String) -> [InstanceRoute] {
        let canonical = pairingId.lowercased()
        if let removed = activeOpenGenerations.removeValue(forKey: canonical),
           currentOpenGeneration == removed {
            currentOpenGeneration = nil
        }
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        let routes = machine.markOnlineLoadSucceeded(nextGeneration: allocateBootGeneration())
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
        if let removed = activeOpenGenerations.removeValue(forKey: canonical),
           currentOpenGeneration == removed {
            currentOpenGeneration = nil
        }
        guard var machine = bootMachines[canonical] else { return }
        machine.resetForEviction(nextGeneration: allocateBootGeneration())
        bootMachines[canonical] = machine
    }

    public func isOfflineBootLatched(pairingId: String) -> Bool {
        bootMachines[pairingId.lowercased()]?.offlineBootFailed ?? false
    }

    private func allocateBootGeneration() -> UInt64 {
        if nextBootGeneration >= UInt64(ImpromptuConstants.maxSafeJSInteger) {
            nextBootGeneration = 0
        }
        nextBootGeneration += 1
        return nextBootGeneration
    }

    private func isOptimisticOpenActive(_ canonical: String, generation: UInt64) -> Bool {
        currentOpenGeneration == generation && activeOpenGenerations[canonical] == generation
    }

    private func cancelAllOptimisticOpens() {
        let keys = Array(activeOpenGenerations.keys)
        for key in keys {
            activeOpenGenerations.removeValue(forKey: key)
            if var machine = bootMachines[key] {
                machine.cancelBoot(nextGeneration: allocateBootGeneration())
                bootMachines[key] = machine
            }
        }
        currentOpenGeneration = nil
    }

    private func cancelBootMachine(for canonical: String, blockFlag: PairingBlockFlag? = nil) {
        activeOpenGenerations.removeValue(forKey: canonical)
        var machine = bootMachines[canonical] ?? OfflineBootStateMachine()
        machine.cancelBoot(nextGeneration: allocateBootGeneration())
        if let blockFlag {
            machine.setBlockFlag(blockFlag)
        }
        bootMachines[canonical] = machine
    }

    private func finishOptimisticAbort(
        _ canonical: String,
        generation: UInt64,
        reason: FallbackReason,
        registry: InstanceRegistry,
        revoked: Bool
    ) -> OptimisticOpenOutcome {
        guard currentOpenGeneration == generation, !Task.isCancelled else {
            return .cancelled
        }
        activeOpenGenerations.removeValue(forKey: canonical)
        currentOpenGeneration = nil
        return .abort(reason: reason, registry: registry, revoked: revoked)
    }

    private func finishOptimisticOffline(
        _ canonical: String,
        generation: UInt64,
        registry: InstanceRegistry
    ) -> OptimisticOpenOutcome {
        guard isOptimisticOpenActive(canonical, generation: generation), !Task.isCancelled else {
            return .cancelled
        }
        activeOpenGenerations.removeValue(forKey: canonical)
        currentOpenGeneration = nil
        if var machine = bootMachines[canonical] {
            guard machine.settleOptimisticOffline(generation: generation) else {
                return .cancelled
            }
            bootMachines[canonical] = machine
        }
        return .stayOffline(registry: registry)
    }

    private func reconcileRepairTransition(
        pairingId canonical: String,
        uuid: UUID,
        existing: PairingCredentials?,
        pair: TokenPairResponse
    ) async -> (identityChanged: Bool, deviceChanged: Bool) {
        let existingInstance = (try? registryStore.load())?.instance(forPairingId: canonical)
        let identityChanged: Bool
        let deviceChanged: Bool
        if let existing {
            identityChanged = existing.instanceId != pair.instanceId
                || PrincipalHash.compute(existing.principal) != PrincipalHash.compute(pair.principal)
            deviceChanged = existing.deviceId != pair.deviceId
        } else if let existingInstance {
            identityChanged = existingInstance.instanceId != pair.instanceId
            deviceChanged = true
        } else {
            return (false, false)
        }

        if identityChanged {
            generations[canonical, default: 0] &+= 1
            inFlightRefreshes.removeValue(forKey: canonical)?.task.cancel()
            inFlightSessions.removeValue(forKey: canonical)?.task.cancel()
            _ = await wipePartition(pairingId: canonical, uuid: uuid)
            await backgroundDisconnectHook?(canonical, nil, nil, true)
            clearRegistryShellAfterWipe(pairingId: canonical)
        } else if deviceChanged {
            await backgroundDeviceChangedHook?(canonical)
            if var registry = try? registryStore.load(),
               registry.updateInstance(pairingId: canonical, { $0.push = PushRegistrationMeta() }) {
                try? registryStore.save(registry)
            }
        }
        return (identityChanged, deviceChanged)
    }

    private func clearRegistryShellAfterWipe(pairingId: String) {
        guard var registry = try? registryStore.load() else { return }
        if registry.updateInstance(pairingId: pairingId, { inst in
            inst.offlineShell = nil
            inst.queuedOutboxCount = 0
            inst.push = PushRegistrationMeta()
            inst.unreadCount = 0
        }) {
            try? registryStore.save(registry)
        }
    }

    private func setBlockFlag(_ flag: PairingBlockFlag?, for pairingId: String) {
        var machine = bootMachines[pairingId] ?? OfflineBootStateMachine()
        machine.setBlockFlag(flag)
        bootMachines[pairingId] = machine
    }

    // MARK: - Atomic 3-Tier Disconnect / Revoke Wipe (specs/mobile-native.md, specs/offline.md)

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
        activeOpenGenerations.removeValue(forKey: canonical)
        bootMachines.removeValue(forKey: canonical)

        let existingCreds = try? credentialStore.load(pairingId: canonical)
        let existingRegistry = try registryStore.load()
        let existingInstance = existingRegistry.instance(forPairingId: canonical)

        // 2. Wipe background state (push subscription DELETE + relay revoke + App Group/outbox)
        //    before revoking the device Bearer token; best-effort and never blocks local wipe.
        let resolvedServerURL: NormalizedServerURL? = {
            guard let baseCandidate = existingInstance?.baseURL
                ?? existingCreds.map({ $0.origin + $0.basePath }) else {
                return nil
            }
            return try? NormalizedServerURL.parse(baseCandidate, requireExplicitScheme: true)
        }()
        if let hook = backgroundDisconnectHook {
            // Always allow best-effort relay POST /v1/revoke; omit serverURL and credentials
            // when attemptServerRevoke is false so a revoked server is never contacted.
            await hook(
                canonical,
                attemptServerRevoke ? resolvedServerURL : nil,
                attemptServerRevoke ? existingCreds : nil,
                true
            )
        }

        var serverRevoked = false
        if attemptServerRevoke,
           let creds = existingCreds,
           !creds.requiresRepair,
           !creds.accessToken.isEmpty,
           let serverURL = resolvedServerURL,
           creds.matchesBinding(serverURL: serverURL, instanceId: creds.instanceId) {
            serverRevoked = await apiClient.revokeDevice(
                serverURL: serverURL,
                deviceId: creds.deviceId,
                accessToken: creds.accessToken,
                proxyHeaders: creds.proxyHeaders,
                storeMountPrefix: existingInstance?.handshake.storeMountPrefix
            )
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

    /// Best-effort report submission to a paired Direct-Store (`/api/v1/commit`) or legacy monolith (`/api/feedback`).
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
        let isDirectStore = instance.handshake.isDirectStore
        let useDirectStore: Bool? = isDirectStore ? true : (instance.handshake.protocolVersion >= 2 ? nil : false)
        return await apiClient.submitFeedback(
            serverURL: serverURL,
            accessToken: creds.accessToken,
            summary: summary,
            idempotencyKey: UUID().uuidString.lowercased(),
            proxyHeaders: creds.proxyHeaders,
            principal: creds.principal,
            createdAtMs: nowMs(),
            useDirectStore: useDirectStore,
            storeApiPrefix: instance.handshake.storeApiPrefix ?? StoreHttpProtocol.apiPrefix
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
