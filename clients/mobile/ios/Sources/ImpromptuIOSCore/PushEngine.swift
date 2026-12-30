import Foundation

/// Supplies a bound, fresh per-`pairing_id` Bearer credential with single-flight refresh.
public protocol BearerTokenProviding: Sendable {
    func validCredentials(
        pairingId: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        forceRefresh: Bool
    ) async throws -> PairingCredentials

    func cancel(pairingId: String) async
}

/// Single-flight Bearer token provider shared by the main app (delegating rotation to
/// `PairingCoordinator.refreshTokensSingleFlight`) and the NSE (direct `POST /api/auth/token`).
public actor CredentialStoreBearerProvider: BearerTokenProviding {
    /// Returns `nil` when no foreground coordinator is attached, falling back to direct refresh.
    public typealias RefreshDelegate = @Sendable (String, NormalizedServerURL, String) async throws -> PairingCredentials?

    private struct InFlight {
        let token: UUID
        let task: Task<PairingCredentials, Error>
    }

    private let credentialStore: CredentialStore
    private let apiClient: ImpromptuAPIClient
    private let refreshTimeoutSeconds: TimeInterval
    private let refreshDelegate: RefreshDelegate?
    private let cache: AppGroupDeltaCache?
    private let nowMs: @Sendable () -> Int64
    private var generations: [String: UInt64] = [:]
    private var inFlight: [String: InFlight] = [:]

    public init(
        credentialStore: CredentialStore,
        apiClient: ImpromptuAPIClient,
        refreshTimeoutSeconds: TimeInterval = ImpromptuConstants.nseDeltaTimeoutSeconds,
        refreshDelegate: RefreshDelegate? = nil,
        cache: AppGroupDeltaCache? = nil,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.credentialStore = credentialStore
        self.apiClient = apiClient
        self.refreshTimeoutSeconds = refreshTimeoutSeconds
        self.refreshDelegate = refreshDelegate
        self.cache = cache
        self.nowMs = nowMs
    }

    public func cancel(pairingId: String) {
        let key = pairingId.lowercased()
        generations[key, default: 0] &+= 1
        inFlight.removeValue(forKey: key)?.task.cancel()
    }

    public func validCredentials(
        pairingId: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String,
        forceRefresh: Bool
    ) async throws -> PairingCredentials {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw AuthError.missingCredentials
        }
        let canonical = parsed.canonical
        let current = try loadBound(canonical: canonical, serverURL: serverURL, expectedInstanceId: expectedInstanceId)
        if !forceRefresh && current.hasFreshAccessToken(nowMs: nowMs()) {
            return current
        }
        if let existing = inFlight[canonical] {
            return try await existing.task.value
        }
        let gen = generations[canonical, default: 0]
        let token = UUID()
        let task = Task<PairingCredentials, Error> {
            try await self.performRefresh(
                canonical: canonical,
                generation: gen,
                serverURL: serverURL,
                expectedInstanceId: expectedInstanceId
            )
        }
        inFlight[canonical] = InFlight(token: token, task: task)
        defer {
            if inFlight[canonical]?.token == token {
                inFlight.removeValue(forKey: canonical)
            }
        }
        return try await task.value
    }

    private func loadBound(
        canonical: String,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String
    ) throws -> PairingCredentials {
        let loaded: PairingCredentials?
        do {
            loaded = try credentialStore.load(pairingId: canonical)
        } catch let err as CredentialStoreError where err == .lockedBeforeFirstUnlock {
            throw err
        } catch {
            throw AuthError.storageFailure("\(error)")
        }
        guard let creds = loaded else {
            throw AuthError.missingCredentials
        }
        guard creds.matchesBinding(serverURL: serverURL, instanceId: expectedInstanceId) else {
            throw AuthError.identityMismatch
        }
        guard !creds.requiresRepair, !creds.refreshToken.isEmpty else {
            throw AuthError.expired(message: "Refresh token expired; re-pair required.")
        }
        return creds
    }

    private func performRefresh(
        canonical: String,
        generation: UInt64,
        serverURL: NormalizedServerURL,
        expectedInstanceId: String
    ) async throws -> PairingCredentials {
        if let refreshDelegate,
           let rotated = try await refreshDelegate(canonical, serverURL, expectedInstanceId) {
            guard generations[canonical, default: 0] == generation, !Task.isCancelled else {
                throw AuthError.cancelled
            }
            return rotated
        }
        let current = try loadBound(canonical: canonical, serverURL: serverURL, expectedInstanceId: expectedInstanceId)
        let storeMount: String = {
            guard let profile = try? cache?.profile(forPairingId: canonical),
                  profile.baseURL == serverURL.baseURLString else {
                return ""
            }
            return StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: profile.storeApiPrefix)
        }()
        let pair = try await apiClient.refreshToken(
            serverURL: serverURL,
            expectedInstanceId: expectedInstanceId,
            refreshToken: current.refreshToken,
            proxyHeaders: current.proxyHeaders,
            timeoutSeconds: refreshTimeoutSeconds,
            storeMountPrefix: storeMount
        )
        // Persist an already-returned rotated token even on task-expiry cancellation so we do
        // not lose a rotation past the server grace window; abort only on disconnect/generation bump.
        guard generations[canonical, default: 0] == generation else {
            throw AuthError.cancelled
        }
        guard pair.instanceId == expectedInstanceId,
              PrincipalHash.compute(pair.principal) == PrincipalHash.compute(current.principal) else {
            throw AuthError.identityMismatch
        }
        // Abort if the pairing was deleted, flagged for re-pair, or rotated concurrently.
        guard let latest = try? credentialStore.load(pairingId: canonical),
              !latest.requiresRepair,
              latest.refreshToken == current.refreshToken else {
            throw AuthError.cancelled
        }
        let now = nowMs()
        let rotated = PairingCredentials(
            pairingId: canonical,
            origin: current.origin,
            basePath: current.basePath,
            instanceId: pair.instanceId,
            deviceId: pair.deviceId,
            principal: pair.principal,
            scopes: pair.scopes,
            accessToken: pair.accessToken,
            accessExpiresAtMs: Self.addSeconds(now, pair.accessExpiresIn),
            refreshToken: pair.refreshToken,
            refreshExpiresAtMs: Self.addSeconds(now, pair.refreshExpiresIn),
            requiresRepair: false,
            proxyHeaders: current.proxyHeaders
        )
        try credentialStore.save(rotated)
        if Task.isCancelled {
            throw AuthError.cancelled
        }
        return rotated
    }

    private static func addSeconds(_ nowMs: Int64, _ seconds: Int64) -> Int64 {
        guard seconds > 0 else { return nowMs }
        let (delta, mulOverflow) = seconds.multipliedReportingOverflow(by: 1_000)
        if mulOverflow { return ImpromptuConstants.maxSafeJSInteger }
        let (sum, addOverflow) = nowMs.addingReportingOverflow(delta)
        if addOverflow { return ImpromptuConstants.maxSafeJSInteger }
        return min(sum, ImpromptuConstants.maxSafeJSInteger)
    }
}

/// OS-level `UNUserNotificationCenter` authorization summary.
public enum PushAuthorizationState: String, Equatable, Sendable {
    case notDetermined
    case authorized
    case denied
}

/// `ImpHost` `push.getStatus()` value matching `clients/web/core/host/platform.ts` `PushStatus`.
public enum PushBridgeStatus: String, Equatable, Sendable {
    case unsupported
    case prompt
    case granted
    case denied
}

public enum PushRegistrationError: Error, LocalizedError, Equatable, Sendable, CustomStringConvertible {
    case invalidPairingId
    case invalidDeviceId
    case relayRejected(status: Int)
    case invalidRelayResponse
    case serverRejected(status: Int)
    case cancelled
    case notRegistered

    public var description: String {
        switch self {
        case .invalidPairingId: return "Invalid pairing identifier."
        case .invalidDeviceId: return "Invalid device subscription identifier."
        case let .relayRejected(status): return "Push relay rejected registration (HTTP \(status))."
        case .invalidRelayResponse: return "Push relay returned an invalid registration payload."
        case let .serverRejected(status): return "Server rejected push subscription (HTTP \(status))."
        case .cancelled: return "Push registration was cancelled."
        case .notRegistered: return "Push is not enabled for this pairing."
        }
    }

    public var errorDescription: String? { description }
}

public struct PushDisconnectResult: Equatable, Sendable {
    public let subscriptionDeleted: Bool
    public let relayRevoked: Bool
    public let remainingTotalBadge: Int
}

/// Coordinates per-`pairing_id` P-256 keys, `push-relay` `/v1/register` + 30-day rotation,
/// instance `PUT/DELETE /api/push/subscriptions/{device_id}`, separate relay-sealed
/// Live Activity tokens, and `/v1/revoke` + App Group wipe on disconnect.
public actor PushRegistrationCoordinator {
    private let bundleIdentifier: String
    private let defaultRelayURL: String
    private let allowLoopbackHTTP: Bool
    private let transport: HTTPTransport
    private let tokenProvider: BearerTokenProviding
    private let pushStore: PushCredentialStore
    private let cache: AppGroupDeltaCache
    private let nowMs: @Sendable () -> Int64
    private var generations: [String: UInt64] = [:]
    private var liveActivityGenerations: [String: UInt64] = [:]

    public init(
        bundleIdentifier: String = ImpromptuConstants.defaultBundleIdentifier,
        defaultRelayURL: String = ImpromptuConstants.defaultPushRelayURL,
        allowLoopbackHTTP: Bool = false,
        transport: HTTPTransport,
        tokenProvider: BearerTokenProviding,
        pushStore: PushCredentialStore,
        cache: AppGroupDeltaCache,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.bundleIdentifier = bundleIdentifier
        self.defaultRelayURL = defaultRelayURL
        self.allowLoopbackHTTP = allowLoopbackHTTP
        self.transport = transport
        self.tokenProvider = tokenProvider
        self.pushStore = pushStore
        self.cache = cache
        self.nowMs = nowMs
    }

    public func status(
        forPairingId pairingId: String,
        authorization: PushAuthorizationState,
        isSupported: Bool,
        isDemo: Bool
    ) -> PushBridgeStatus {
        guard isSupported, !isDemo else { return .unsupported }
        switch authorization {
        case .denied:
            return .denied
        case .notDetermined:
            return .prompt
        case .authorized:
            guard let existing = try? pushStore.load(pairingId: pairingId) else {
                return .prompt
            }
            if let profile = try? cache.profile(forPairingId: pairingId),
               (profile.instanceId != existing.instanceId || profile.deviceId != existing.deviceId) {
                return .prompt
            }
            return .granted
        }
    }

    public func enable(
        pairingId: String,
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        mode: PushMode,
        apnsTokenHex: String,
        env: PushEnvironment,
        relayURLOverride: String? = nil,
        silentEnabled: Bool = true
    ) async throws -> PushRegistrationMeta {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw PushRegistrationError.invalidPairingId
        }
        let canonical = parsed.canonical
        generations[canonical, default: 0] &+= 1
        let gen = generations[canonical, default: 0]
        let normalizedToken = try PushCrypto.normalizePushTokenHex(apnsTokenHex)
        let relayURL = try PushRelayURL.normalize(
            relayURLOverride ?? instance.push.relayURL ?? defaultRelayURL,
            allowLoopbackHTTP: allowLoopbackHTTP
        )
        let authCreds = try await tokenProvider.validCredentials(
            pairingId: canonical,
            serverURL: serverURL,
            expectedInstanceId: instance.instanceId,
            forceRefresh: false
        )
        guard Self.isValidSubscriptionId(authCreds.deviceId) else {
            throw PushRegistrationError.invalidDeviceId
        }

        let priorStored = try? pushStore.load(pairingId: canonical)
        let existing = priorStored.flatMap {
            ($0.instanceId == instance.instanceId && $0.deviceId == authCreds.deviceId) ? $0 : nil
        }
        let privB64: String
        let pubB64: String
        let tagB64: String
        // Rotate keypair and sender_tag when switching e2ee -> wake so prior keys cannot decrypt later.
        if let existing, !(existing.mode == .e2ee && mode == .wake) {
            privB64 = existing.privateKeyB64URL
            pubB64 = existing.publicKeyB64URL
            tagB64 = existing.senderTagB64URL
        } else {
            let pair = try PushCrypto.generateKeyPair()
            let tag = try PushCrypto.generateSenderTag()
            privB64 = Base64URL.encode(pair.privateKey)
            pubB64 = Base64URL.encode(pair.publicKey)
            tagB64 = Base64URL.encode(tag)
        }

        let now = nowMs()
        let reuseRoute = existing.flatMap { cur -> RelayRouteCredential? in
            guard cur.relayURL == relayURL,
                  !cur.route.needsRotation(nowMs: now, pushTokenHex: normalizedToken, env: env) else {
                return nil
            }
            return cur.route
        }
        let activeRoute: RelayRouteCredential
        let mintedNewRoute: Bool
        if let reuseRoute {
            activeRoute = reuseRoute
            mintedNewRoute = false
        } else {
            activeRoute = try await registerRelayRoute(relayURL: relayURL, pushTokenHex: normalizedToken, env: env)
            mintedNewRoute = true
        }

        let sameRelay = existing?.relayURL == relayURL
        var liveActivityRoute = sameRelay ? existing?.liveActivityRoute : nil
        var mintedNewLARoute = false
        let savedMeta: PushRegistrationMeta

        do {
            if let priorLA = liveActivityRoute,
               priorLA.needsRotation(nowMs: now, pushTokenHex: priorLA.pushTokenHex, env: env) {
                liveActivityRoute = try await registerRelayRoute(relayURL: relayURL, pushTokenHex: priorLA.pushTokenHex, env: env)
                mintedNewLARoute = true
            }

            var candidate = PairingPushCredentials(
                pairingId: canonical,
                instanceId: instance.instanceId,
                deviceId: authCreds.deviceId,
                relayURL: relayURL,
                mode: mode,
                silentEnabled: silentEnabled,
                privateKeyB64URL: privB64,
                publicKeyB64URL: pubB64,
                senderTagB64URL: tagB64,
                route: activeRoute,
                liveActivityRoute: liveActivityRoute,
                mutedChannels: existing?.mutedChannels ?? [],
                updatedAtMs: nowMs()
            )

            guard generations[canonical, default: 0] == gen else {
                throw PushRegistrationError.cancelled
            }
            let (serverMuted, finalCreds) = try await putSubscription(
                candidate,
                serverURL: serverURL,
                initialCreds: authCreds,
                storeMountPrefix: instance.handshake.storeMountPrefix
            )
            guard generations[canonical, default: 0] == gen else {
                throw PushRegistrationError.cancelled
            }
            candidate.mutedChannels = serverMuted
            candidate.deviceId = finalCreds.deviceId
            candidate.updatedAtMs = nowMs()
            try pushStore.save(candidate)
            do {
                try cache.upsertProfile(PairingBackgroundProfile(
                    pairingId: canonical,
                    instanceId: instance.instanceId,
                    baseURL: serverURL.baseURLString,
                    localLabel: instance.effectiveDisplayName,
                    principalHash: PrincipalHash.compute(finalCreds.principal),
                    deviceId: finalCreds.deviceId,
                    routeId: activeRoute.routeId,
                    pushMode: mode,
                    pushEnabled: true,
                    storeId: "default",
                    storeApiPrefix: instance.handshake.storeApiPrefix ?? (instance.handshake.role == "store" ? StoreHttpProtocol.apiPrefix : nil),
                    updatedAtMs: candidate.updatedAtMs
                ))
            } catch {
                if let priorStored {
                    try? pushStore.save(priorStored)
                } else {
                    try? pushStore.delete(pairingId: canonical)
                }
                throw error
            }
            savedMeta = candidate.registrationMeta
        } catch {
            if mintedNewRoute {
                _ = await revokeRelayRoute(relayURL: relayURL, route: activeRoute)
            }
            if mintedNewLARoute, let liveActivityRoute {
                _ = await revokeRelayRoute(relayURL: relayURL, route: liveActivityRoute)
            }
            throw error
        }

        if let old = priorStored {
            if mintedNewRoute || existing == nil {
                _ = await revokeRelayRoute(relayURL: old.relayURL, route: old.route)
            }
            if let oldLA = old.liveActivityRoute, (mintedNewLARoute || !sameRelay || existing == nil) {
                _ = await revokeRelayRoute(relayURL: old.relayURL, route: oldLA)
            }
        }
        guard generations[canonical, default: 0] == gen else {
            throw PushRegistrationError.cancelled
        }
        return savedMeta
    }

    public func rotateIfNeeded(
        pairingId: String,
        instance: SavedInstance,
        serverURL: NormalizedServerURL,
        apnsTokenHex: String,
        env: PushEnvironment,
        expectedDeviceId: String? = nil
    ) async throws -> PushRegistrationMeta? {
        guard let parsed = Identifiers.parsePairingId(pairingId),
              let existing = try pushStore.load(pairingId: parsed.canonical),
              existing.instanceId == instance.instanceId else {
            return nil
        }
        if let expectedDeviceId, existing.deviceId != expectedDeviceId {
            return nil
        }
        if let profile = try? cache.profile(forPairingId: parsed.canonical),
           (profile.instanceId != existing.instanceId || profile.deviceId != existing.deviceId) {
            return nil
        }
        let normalizedToken = try PushCrypto.normalizePushTokenHex(apnsTokenHex)
        let now = nowMs()
        let mainDue = existing.route.needsRotation(nowMs: now, pushTokenHex: normalizedToken, env: env)
        let laDue = existing.liveActivityRoute.map {
            $0.needsRotation(nowMs: now, pushTokenHex: $0.pushTokenHex, env: env)
        } ?? false
        guard mainDue || laDue else { return nil }
        let gen = generations[parsed.canonical, default: 0]
        let authCreds = try await tokenProvider.validCredentials(
            pairingId: parsed.canonical,
            serverURL: serverURL,
            expectedInstanceId: instance.instanceId,
            forceRefresh: false
        )
        guard generations[parsed.canonical, default: 0] == gen,
              authCreds.deviceId == existing.deviceId else {
            return nil
        }
        return try await enable(
            pairingId: parsed.canonical,
            instance: instance,
            serverURL: serverURL,
            mode: existing.mode,
            apnsTokenHex: normalizedToken,
            env: env,
            relayURLOverride: existing.relayURL,
            silentEnabled: existing.silentEnabled
        )
    }

    /// Registers (or clears when `rawTokenHex == nil`) a dedicated relay-sealed ActivityKit
    /// push-to-update token on the pairing's existing push subscription.
    public func updateLiveActivityToken(
        pairingId: String,
        serverURL: NormalizedServerURL,
        rawTokenHex: String?,
        env: PushEnvironment
    ) async throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw PushRegistrationError.invalidPairingId
        }
        let canonical = parsed.canonical
        let gen = generations[canonical, default: 0]
        liveActivityGenerations[canonical, default: 0] &+= 1
        let laGen = liveActivityGenerations[canonical, default: 0]
        guard var current = try pushStore.load(pairingId: canonical) else {
            throw PushRegistrationError.notRegistered
        }
        let priorLA = current.liveActivityRoute
        var nextLA: RelayRouteCredential?
        var minted = false

        if let rawTokenHex {
            let normalized = try PushCrypto.normalizePushTokenHex(rawTokenHex)
            if let priorLA, !priorLA.needsRotation(nowMs: nowMs(), pushTokenHex: normalized, env: env) {
                return
            }
            nextLA = try await registerRelayRoute(relayURL: current.relayURL, pushTokenHex: normalized, env: env)
            minted = true
        } else {
            guard priorLA != nil else { return }
            nextLA = nil
        }

        current.liveActivityRoute = nextLA
        do {
            guard generations[canonical, default: 0] == gen,
                  liveActivityGenerations[canonical, default: 0] == laGen else {
                throw PushRegistrationError.cancelled
            }
            let authCreds = try await tokenProvider.validCredentials(
                pairingId: canonical,
                serverURL: serverURL,
                expectedInstanceId: current.instanceId,
                forceRefresh: false
            )
            guard authCreds.deviceId == current.deviceId else {
                throw PushRegistrationError.notRegistered
            }
            let cachedMount = StoreHttpProtocol.proxiedStoreMountPrefix(
                fromStoreApiPrefix: (try? cache.profile(forPairingId: canonical))?.storeApiPrefix
            )
            let (serverMuted, _) = try await putSubscription(
                current,
                serverURL: serverURL,
                initialCreds: authCreds,
                storeMountPrefix: cachedMount
            )
            guard generations[canonical, default: 0] == gen,
                  liveActivityGenerations[canonical, default: 0] == laGen else {
                throw PushRegistrationError.cancelled
            }
            current.mutedChannels = serverMuted
            current.updatedAtMs = nowMs()
            try pushStore.save(current)
        } catch {
            if minted, let nextLA {
                _ = await revokeRelayRoute(relayURL: current.relayURL, route: nextLA)
            }
            throw error
        }
        if let priorLA {
            _ = await revokeRelayRoute(relayURL: current.relayURL, route: priorLA)
        }
    }

    public func disable(
        pairingId: String,
        serverURL: NormalizedServerURL?,
        credentials: PairingCredentials? = nil,
        attemptRemote: Bool = true
    ) async -> PushRegistrationMeta {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return PushRegistrationMeta()
        }
        let canonical = parsed.canonical
        generations[canonical, default: 0] &+= 1
        let existing = try? pushStore.load(pairingId: canonical)
        try? pushStore.delete(pairingId: canonical)
        let priorProfile = try? cache.profile(forPairingId: canonical)
        let storeMount = StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: priorProfile?.storeApiPrefix)
        if var profile = priorProfile {
            profile.pushEnabled = false
            profile.pushMode = nil
            profile.routeId = nil
            profile.updatedAtMs = nowMs()
            try? cache.upsertProfile(profile)
        }
        if attemptRemote, let existing {
            _ = await deleteAndRevokeRemote(
                pairingId: canonical,
                existing: existing,
                serverURL: serverURL,
                credentials: credentials,
                storeMountPrefix: storeMount
            )
        }
        return PushRegistrationMeta()
    }

    /// Unconditionally wipes local push keys and App Group state for `pairingId`,
    /// then best-effort calls `DELETE <storeMount>/api/push/subscriptions/{device_id}` and `POST /v1/revoke`.
    public func disconnectAndWipe(
        pairingId: String,
        serverURL: NormalizedServerURL?,
        credentials: PairingCredentials?,
        attemptRemote: Bool
    ) async -> PushDisconnectResult {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return PushDisconnectResult(
                subscriptionDeleted: false,
                relayRevoked: false,
                remainingTotalBadge: (try? cache.totalBadgeCount()) ?? 0
            )
        }
        let canonical = parsed.canonical
        generations[canonical, default: 0] &+= 1
        await tokenProvider.cancel(pairingId: canonical)
        let storeMount = StoreHttpProtocol.proxiedStoreMountPrefix(
            fromStoreApiPrefix: (try? cache.profile(forPairingId: canonical))?.storeApiPrefix
        )
        let existing = try? pushStore.load(pairingId: canonical)
        try? pushStore.delete(pairingId: canonical)
        let remainingBadge = (try? cache.wipePairing(canonical)) ?? 0

        guard attemptRemote, let existing else {
            return PushDisconnectResult(
                subscriptionDeleted: false,
                relayRevoked: false,
                remainingTotalBadge: remainingBadge
            )
        }
        let (deleted, revoked) = await deleteAndRevokeRemote(
            pairingId: canonical,
            existing: existing,
            serverURL: serverURL,
            credentials: credentials,
            storeMountPrefix: storeMount
        )
        return PushDisconnectResult(
            subscriptionDeleted: deleted,
            relayRevoked: revoked,
            remainingTotalBadge: remainingBadge
        )
    }

    /// Keeps shared App Group profiles aligned with Tier 2 `InstanceRegistry`, purging and
    /// best-effort revoking stale (mismatched `instanceId`/`deviceId`) or orphaned push routes.
    public func syncProfiles(from registry: InstanceRegistry, credentialStore: CredentialStore) async {
        let now = nowMs()
        var liveIds = Set<String>()
        var staleToRevoke: [PairingPushCredentials] = []
        for inst in registry.instances {
            guard let parsed = Identifiers.parsePairingId(inst.pairingId) else { continue }
            let canonical = parsed.canonical
            liveIds.insert(canonical)
            guard let creds = try? credentialStore.load(pairingId: canonical),
                  !creds.requiresRepair,
                  creds.instanceId == inst.instanceId else {
                continue
            }
            let pushCreds: PairingPushCredentials?
            do {
                let loaded = try pushStore.load(pairingId: canonical)
                if let loaded,
                   loaded.instanceId == inst.instanceId,
                   loaded.deviceId == creds.deviceId {
                    pushCreds = loaded
                } else {
                    if let stale = loaded {
                        generations[canonical, default: 0] &+= 1
                        try? pushStore.delete(pairingId: canonical)
                        staleToRevoke.append(stale)
                    }
                    pushCreds = nil
                }
            } catch {
                continue
            }
            let profile = PairingBackgroundProfile(
                pairingId: canonical,
                instanceId: inst.instanceId,
                baseURL: inst.baseURL,
                localLabel: inst.effectiveDisplayName,
                principalHash: PrincipalHash.compute(creds.principal),
                deviceId: creds.deviceId,
                routeId: pushCreds?.route.routeId,
                pushMode: pushCreds?.mode,
                pushEnabled: pushCreds != nil,
                storeId: "default",
                storeApiPrefix: inst.handshake.storeApiPrefix ?? (inst.handshake.role == "store" ? StoreHttpProtocol.apiPrefix : nil),
                updatedAtMs: now
            )
            try? cache.upsertProfile(profile)
        }
        if let stored = try? cache.allProfiles() {
            for profile in stored where !liveIds.contains(profile.pairingId) {
                generations[profile.pairingId, default: 0] &+= 1
                if let stale = try? pushStore.load(pairingId: profile.pairingId) {
                    staleToRevoke.append(stale)
                }
                try? pushStore.delete(pairingId: profile.pairingId)
                _ = try? cache.wipePairing(profile.pairingId)
            }
        }
        for stale in staleToRevoke {
            _ = await revokeRelayRoute(relayURL: stale.relayURL, route: stale.route)
            if let la = stale.liveActivityRoute {
                _ = await revokeRelayRoute(relayURL: stale.relayURL, route: la)
            }
        }
    }

    public static func isValidSubscriptionId(_ raw: String) -> Bool {
        raw != "." && raw != ".." && Identifiers.isValidVersionToken(raw)
    }

    private func registerRelayRoute(
        relayURL: String,
        pushTokenHex: String,
        env: PushEnvironment
    ) async throws -> RelayRouteCredential {
        guard let url = URL(string: "\(relayURL)/v1/register") else {
            throw PushCryptoError.invalidRelayURL("cannot build /v1/register URL")
        }
        let body = try JSONValue.object([
            "v": .int(1),
            "platform": .string(ImpromptuConstants.platformName),
            "app_id": .string(bundleIdentifier),
            "env": .string(env.rawValue),
            "push_token": .string(pushTokenHex),
        ]).encodeData()
        let resp = try await transport.send(HTTPRequest(
            url: url,
            method: .post,
            headers: ["Content-Type": "application/json", "Accept": "application/json"],
            body: body,
            timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0,
            maxResponseBytes: 16 * 1024
        ))
        guard resp.statusCode == 200 else {
            throw PushRegistrationError.relayRejected(status: resp.statusCode)
        }
        guard let obj = try? JSONValue.parse(data: resp.body, maxBytes: 16 * 1024, rejectTier1Keys: false).objectValue,
              let relayToken = obj["relay_token"]?.stringValue,
              let routeId = obj["route_id"]?.stringValue,
              let revokeSecret = obj["revoke_secret"]?.stringValue,
              let expiresAt = obj["expires_at"]?.safeInt64Value,
              PushCrypto.isValidOpaqueToken(relayToken, maxBytes: PushCrypto.maxRelayTokenLength),
              PushCrypto.isValidRouteId(routeId),
              PushCrypto.isValidOpaqueToken(revokeSecret, maxBytes: PushCrypto.maxRevokeSecretLength),
              expiresAt > nowMs() else {
            throw PushRegistrationError.invalidRelayResponse
        }
        return RelayRouteCredential(
            relayToken: relayToken,
            routeId: routeId,
            revokeSecret: revokeSecret,
            expiresAtMs: expiresAt,
            pushTokenHex: pushTokenHex,
            env: env
        )
    }

    private func revokeRelayRoute(relayURL: String, route: RelayRouteCredential) async -> Bool {
        guard let url = URL(string: "\(relayURL)/v1/revoke"),
              let body = try? JSONValue.object([
                  "relay_token": .string(route.relayToken),
                  "revoke_secret": .string(route.revokeSecret),
              ]).encodeData() else {
            return false
        }
        guard let resp = try? await transport.send(HTTPRequest(
            url: url,
            method: .post,
            headers: ["Content-Type": "application/json", "Accept": "application/json"],
            body: body,
            timeoutSeconds: Double(ImpromptuConstants.revokeTimeoutMs) / 1_000.0,
            maxResponseBytes: 4 * 1024
        )) else {
            return false
        }
        return resp.statusCode == 200 || resp.statusCode == 410
    }

    private func putSubscription(
        _ push: PairingPushCredentials,
        serverURL: NormalizedServerURL,
        initialCreds: PairingCredentials,
        storeMountPrefix: String = ""
    ) async throws -> ([String], PairingCredentials) {
        let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix) ?? ""
        var creds = initialCreds
        for attempt in 0..<2 {
            guard Self.isValidSubscriptionId(creds.deviceId),
                  let url = serverURL.endpointURL("\(mount)/api/push/subscriptions/\(creds.deviceId)") else {
                throw PushRegistrationError.invalidDeviceId
            }
            var dict: [String: JSONValue] = [
                "transport": .string("relay"),
                "relay_url": .string(push.relayURL),
                "relay_token": .string(push.route.relayToken),
                "route_id": .string(push.route.routeId),
                "mode": .string(push.mode.rawValue),
                "silent_enabled": .bool(push.silentEnabled),
                "muted_channels": .array(push.mutedChannels.map(JSONValue.string)),
            ]
            if push.mode == .e2ee {
                dict["enc_alg"] = .string(PushCrypto.algorithm)
                dict["enc_pubkey"] = .string(push.publicKeyB64URL)
                dict["sender_tag"] = .string(push.senderTagB64URL)
            }
            if let la = push.liveActivityRoute {
                dict["live_activity_token"] = .string(la.relayToken)
            }
            let body = try JSONValue.object(dict).encodeData()
            var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
            headers["Authorization"] = "Bearer \(creds.accessToken)"
            headers["Content-Type"] = "application/json"
            headers["Accept"] = "application/json"
            let resp = try await transport.send(HTTPRequest(
                url: url,
                method: .put,
                headers: headers,
                body: body,
                timeoutSeconds: Double(ImpromptuConstants.defaultAuthTimeoutMs) / 1_000.0,
                maxResponseBytes: 64 * 1024
            ))
            if resp.statusCode == 401 && attempt == 0 {
                creds = try await tokenProvider.validCredentials(
                    pairingId: push.pairingId,
                    serverURL: serverURL,
                    expectedInstanceId: push.instanceId,
                    forceRefresh: true
                )
                continue
            }
            guard resp.statusCode == 200 || resp.statusCode == 201 else {
                throw PushRegistrationError.serverRejected(status: resp.statusCode)
            }
            let muted = (try? JSONValue.parse(data: resp.body, maxBytes: 64 * 1024, rejectTier1Keys: true))?
                .objectValue?["muted_channels"]?
                .arrayValue?
                .compactMap(\.stringValue) ?? push.mutedChannels
            return (muted, creds)
        }
        throw PushRegistrationError.serverRejected(status: 401)
    }

    private func deleteAndRevokeRemote(
        pairingId: String,
        existing: PairingPushCredentials,
        serverURL: NormalizedServerURL?,
        credentials: PairingCredentials?,
        storeMountPrefix: String = ""
    ) async -> (Bool, Bool) {
        let mount = StoreHttpProtocol.normalizeProxiedStoreMountPrefix(storeMountPrefix) ?? ""
        var resolvedCreds = credentials
        if resolvedCreds == nil, let serverURL {
            resolvedCreds = try? await tokenProvider.validCredentials(
                pairingId: pairingId,
                serverURL: serverURL,
                expectedInstanceId: existing.instanceId,
                forceRefresh: false
            )
        }
        let deleteCreds = resolvedCreds
        async let deleted: Bool = {
            guard let serverURL,
                  let creds = deleteCreds,
                  !creds.requiresRepair,
                  !creds.accessToken.isEmpty,
                  creds.matchesBinding(serverURL: serverURL, instanceId: existing.instanceId),
                  Self.isValidSubscriptionId(existing.deviceId),
                  let url = serverURL.endpointURL("\(mount)/api/push/subscriptions/\(existing.deviceId)") else {
                return false
            }
            var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
            headers["Authorization"] = "Bearer \(creds.accessToken)"
            headers["Accept"] = "application/json"
            guard let resp = try? await transport.send(HTTPRequest(
                url: url,
                method: .delete,
                headers: headers,
                timeoutSeconds: Double(ImpromptuConstants.revokeTimeoutMs) / 1_000.0,
                maxResponseBytes: 4 * 1024
            )) else {
                return false
            }
            return resp.statusCode == 200 || resp.statusCode == 204 || resp.statusCode == 404
        }()
        async let mainRevoked = revokeRelayRoute(relayURL: existing.relayURL, route: existing.route)
        async let laRevoked: Bool = {
            guard let la = existing.liveActivityRoute else { return true }
            return await revokeRelayRoute(relayURL: existing.relayURL, route: la)
        }()
        let (d, r1, r2) = await (deleted, mainRevoked, laRevoked)
        return (d, r1 && r2)
    }
}

/// Parsed opaque `imp` APNs envelope emitted by `clients/mobile/push-relay/src/apns.rs`.
public struct ApnsImpEnvelope: Equatable, Sendable {
    public enum Mode: String, Equatable, Sendable {
        case e2ee
        case wake
        case silent
    }

    private static let allowedE2EEKeys: Set<String> = ["v", "mode", "rid", "mid", "enc", "ct"]
    private static let allowedZeroContentKeys: Set<String> = ["v", "mode", "rid", "mid"]

    public let mode: Mode
    public let routeId: String
    public let msgId: String
    public let enc: String?
    public let ct: String?

    public static func parse(userInfo: [AnyHashable: Any]) -> ApnsImpEnvelope? {
        guard let imp = userInfo["imp"] as? [AnyHashable: Any],
              imp.count == allowedZeroContentKeys.count || imp.count == allowedE2EEKeys.count else {
            return nil
        }
        var keys = Set<String>()
        keys.reserveCapacity(imp.count)
        for rawKey in imp.keys {
            guard let key = rawKey as? String, keys.insert(key).inserted else {
                return nil
            }
        }
        guard let rawV = imp["v"],
              let vJSON = try? JSONValue.fromFoundation(rawV, maxBytes: 32, maxDepth: 1),
              vJSON.safeInt64Value == 1 else {
            return nil
        }
        guard let rawMode = imp["mode"] as? String,
              let mode = Mode(rawValue: rawMode),
              let rid = imp["rid"] as? String,
              PushCrypto.isValidRouteId(rid),
              let mid = imp["mid"] as? String,
              PushCrypto.isValidOpaqueId(mid) else {
            return nil
        }
        let enc = imp["enc"] as? String
        let ct = imp["ct"] as? String
        switch mode {
        case .e2ee:
            guard keys == allowedE2EEKeys,
                  let enc, let ct, !enc.isEmpty, !ct.isEmpty else { return nil }
            return ApnsImpEnvelope(mode: mode, routeId: rid, msgId: mid, enc: enc, ct: ct)
        case .wake, .silent:
            guard keys == allowedZeroContentKeys else { return nil }
            return ApnsImpEnvelope(mode: mode, routeId: rid, msgId: mid, enc: nil, ct: nil)
        }
    }
}

/// Outcome of a bounded `GET /api/push/delta` background fetch.
public enum BackgroundDeltaFetchOutcome: Equatable, Sendable {
    case staged(StagedDeltaRecord, totalBadge: Int)
    case notModified(totalBadge: Int)
    case skipped(BackgroundRefreshSkipReason)
    case authFailed(revoked: Bool)
    case failed(String)
}

/// Bounded `GET /api/push/delta` and Option B `POST <storeApiPrefix>/query` fetcher
/// with `ETag`/`304`, Bearer refresh, scheduler guards, and per-pairing wipe safety.
public actor BackgroundDeltaFetcher {
    private let transport: HTTPTransport
    private let tokenProvider: BearerTokenProviding
    private let cache: AppGroupDeltaCache
    private let nowMs: @Sendable () -> Int64

    public init(
        transport: HTTPTransport,
        tokenProvider: BearerTokenProviding,
        cache: AppGroupDeltaCache,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.transport = transport
        self.tokenProvider = tokenProvider
        self.cache = cache
        self.nowMs = nowMs
    }

    public func fetchForSilentPush(
        envelope: ApnsImpEnvelope,
        environment: NetworkEnvironment,
        targetRootId: String? = nil,
        skipFullPayloadSync: Bool = false
    ) async -> (pairingId: String, outcome: BackgroundDeltaFetchOutcome)? {
        guard envelope.mode == .silent,
              let profile = try? cache.profile(forRouteId: envelope.routeId) else {
            return nil
        }
        let outcome = await fetch(
            pairingId: profile.pairingId,
            trigger: .silentPush,
            environment: environment,
            targetRootId: targetRootId,
            skipFullPayloadSync: skipFullPayloadSync
        )
        return (profile.pairingId, outcome)
    }

    public func fetch(
        pairingId: String,
        trigger: BackgroundRefreshTrigger,
        environment: NetworkEnvironment,
        limit: Int = ImpromptuConstants.defaultPushDeltaLimit,
        targetRootId: String? = nil,
        skipFullPayloadSync: Bool = false
    ) async -> BackgroundDeltaFetchOutcome {
        if Task.isCancelled { return .failed("cancelled") }
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            return .skipped(.missingProfile)
        }
        let canonical = parsed.canonical
        let now = nowMs()
        guard let profile = try? cache.profile(forPairingId: canonical),
              let serverURL = try? NormalizedServerURL.parse(profile.baseURL, requireExplicitScheme: true) else {
            return .skipped(.missingProfile)
        }
        let clearGen = cache.clearGeneration(forPairingId: canonical)
        let scheduler = cache.loadScheduler()
        if let reason = scheduler.evaluate(trigger: trigger, environment: environment, pairingId: canonical, nowMs: now) {
            return .skipped(reason)
        }

        let clampedLimit = min(max(limit, 1), 100)
        let cursor = (try? cache.cursor(forPairingId: canonical)) ?? DeltaCursorState()
        let sinceSeq = cursor.sinceSeq
        // Omit subscription_id: the server already scopes muted_channels to (principal, device_id)
        // and returns 200 instead of 404 when a subscription is pruned or push is disabled.
        let storeMount = StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: profile.storeApiPrefix)
        let isDirectStore = normalizedStoreAPIPrefix(profile.storeApiPrefix) != nil
        guard let baseEndpoint = serverURL.endpointURL("\(storeMount)/api/push/delta"),
              var comps = URLComponents(url: baseEndpoint, resolvingAgainstBaseURL: false) else {
            return .failed("invalid delta URL")
        }
        var items = [
            URLQueryItem(name: "since", value: String(sinceSeq)),
            URLQueryItem(name: "limit", value: String(clampedLimit)),
        ]
        if !isDirectStore && profile.storeId != "default" {
            items.append(URLQueryItem(name: "store_id", value: profile.storeId))
        }
        comps.queryItems = items
        guard let url = comps.url else {
            return .failed("invalid delta query")
        }
        let etagKey = storeMount.isEmpty
            ? "\(profile.storeId)|\(sinceSeq)|\(clampedLimit)|\(profile.principalHash)|\(profile.deviceId)"
            : "\(storeMount)|\(profile.storeId)|\(sinceSeq)|\(clampedLimit)|\(profile.principalHash)|\(profile.deviceId)"

        var creds: PairingCredentials
        do {
            creds = try await tokenProvider.validCredentials(
                pairingId: canonical,
                serverURL: serverURL,
                expectedInstanceId: profile.instanceId,
                forceRefresh: false
            )
        } catch let err as AuthError {
            return handleAuthError(err, pairingId: canonical, profile: profile)
        } catch {
            return .failed("credentials unavailable")
        }

        for attempt in 0..<2 {
            if Task.isCancelled { return .failed("cancelled") }
            guard isLiveProfileUnchanged(pairingId: canonical, profile: profile, clearGen: clearGen) else {
                return .skipped(.missingProfile)
            }
            let credPH = PrincipalHash.compute(creds.principal)
            guard creds.instanceId == profile.instanceId,
                  credPH == profile.principalHash,
                  creds.deviceId == profile.deviceId else {
                return .skipped(.missingProfile)
            }
            var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
            headers["Authorization"] = "Bearer \(creds.accessToken)"
            headers["Accept"] = "application/json"
            if cursor.etagKey == etagKey, let etag = cursor.etag, !etag.isEmpty {
                headers["If-None-Match"] = etag
            }
            let resp: HTTPResponse
            do {
                resp = try await transport.send(HTTPRequest(
                    url: url,
                    method: .get,
                    headers: headers,
                    timeoutSeconds: trigger.timeoutSeconds,
                    maxResponseBytes: ImpromptuConstants.maxPushDeltaBytes,
                    allowsConstrainedNetworkAccess: trigger == .nseWake
                ))
            } catch {
                if Task.isCancelled { return .failed("cancelled") }
                recordFailure(pairingId: canonical, profile: profile, retryAfter: nil)
                return .failed("transport error")
            }

            if Task.isCancelled { return .failed("cancelled") }
            // Ensure the pairing was not disconnected, cleared, or re-paired while in flight.
            guard isLiveProfileUnchanged(pairingId: canonical, profile: profile, clearGen: clearGen) else {
                return .skipped(.missingProfile)
            }

            if resp.statusCode == 401 && attempt == 0 {
                do {
                    creds = try await tokenProvider.validCredentials(
                        pairingId: canonical,
                        serverURL: serverURL,
                        expectedInstanceId: profile.instanceId,
                        forceRefresh: true
                    )
                    continue
                } catch let err as AuthError {
                    return handleAuthError(err, pairingId: canonical, profile: profile)
                } catch {
                    clearStagedIfProfileMatches(pairingId: canonical, profile: profile)
                    return .authFailed(revoked: false)
                }
            }

            let finishedAt = nowMs()
            let respETag = resp.header("etag")?.trimmingCharacters(in: .whitespacesAndNewlines)
            if resp.statusCode == 304 {
                try? cache.recordNotModified(
                    forPairingId: canonical,
                    etag: respETag ?? cursor.etag,
                    etagKey: etagKey,
                    nowMs: finishedAt,
                    requireProfileInstanceId: profile.instanceId,
                    requireProfilePrincipalHash: profile.principalHash,
                    requireProfileDeviceId: profile.deviceId
                )
                try? cache.mutateSchedulerIfProfileExists(
                    forPairingId: canonical,
                    instanceId: profile.instanceId,
                    principalHash: profile.principalHash,
                    deviceId: profile.deviceId
                ) {
                    $0.recordSuccess(pairingId: canonical, nowMs: finishedAt)
                }
                return .notModified(totalBadge: (try? cache.totalBadgeCount()) ?? 0)
            }
            if resp.statusCode == 401 {
                clearStagedIfProfileMatches(pairingId: canonical, profile: profile)
                return .authFailed(revoked: false)
            }
            if resp.statusCode == 429 || resp.statusCode >= 500 {
                let retry = resp.header("retry-after").flatMap { Int($0.trimmingCharacters(in: .whitespaces)) }
                recordFailure(pairingId: canonical, profile: profile, retryAfter: retry)
                return .failed("HTTP \(resp.statusCode)")
            }
            guard resp.statusCode == 200 else {
                recordFailure(pairingId: canonical, profile: profile, retryAfter: nil)
                return .failed("HTTP \(resp.statusCode)")
            }
            do {
                // Note: Direct-Store profiles keep `profile.storeId == "default"`, matching
                // single-store `store_http` `push.rs` (`store_id: "default"`), while legacy hosts
                // bind to the requested multi-store `profile.storeId`.
                let baseDelta = try StagedDeltaRecord.parseServerResponse(
                    data: resp.body,
                    expectedInstanceId: profile.instanceId,
                    principalHash: credPH,
                    credentialPrincipal: creds.principal,
                    expectedStoreId: profile.storeId,
                    nowMs: finishedAt
                )
                var finalDelta = baseDelta
                var allowStagedSync = false
                if shouldAttemptOptionBSync(
                    trigger: trigger,
                    profile: profile,
                    environment: environment,
                    baseDelta: baseDelta,
                    cursor: cursor,
                    skipFullPayloadSync: skipFullPayloadSync
                ), let normalizedPrefix = normalizedStoreAPIPrefix(profile.storeApiPrefix) {
                    let syncOutcome = await pullOptionBSync(
                        pairingId: canonical,
                        profile: profile,
                        serverURL: serverURL,
                        storeApiPrefix: normalizedPrefix,
                        initialCreds: creds,
                        baseDelta: baseDelta,
                        cursor: cursor,
                        trigger: trigger,
                        wakeStartMs: now,
                        clearGen: clearGen,
                        targetRootId: targetRootId
                    )
                    switch syncOutcome {
                    case .cancelled:
                        return .failed("cancelled")
                    case .profileChanged:
                        return .skipped(.missingProfile)
                    case let .authFailed(revoked):
                        return .authFailed(revoked: revoked)
                    case let .deferResync(headSeq):
                        finalDelta = baseDelta.withOptionBSync(
                            headSeq: max(baseDelta.headSeq, headSeq),
                            resyncRequired: true
                        )
                    case let .synced(updatedDelta):
                        finalDelta = updatedDelta
                        allowStagedSync = updatedDelta.hasStagedSync
                    case .fallback:
                        finalDelta = baseDelta
                    }
                }

                if Task.isCancelled { return .failed("cancelled") }
                guard isLiveProfileUnchanged(pairingId: canonical, profile: profile, clearGen: clearGen) else {
                    return .skipped(.missingProfile)
                }

                let stageNow = nowMs()
                let staged: Bool
                do {
                    staged = try cache.stageDelta(
                        finalDelta,
                        forPairingId: canonical,
                        etag: respETag,
                        etagKey: etagKey,
                        nowMs: stageNow,
                        ownerPrincipalHash: credPH,
                        ownerDeviceId: creds.deviceId,
                        requireProfileInstanceId: profile.instanceId,
                        requireProfilePrincipalHash: profile.principalHash,
                        requireProfileDeviceId: profile.deviceId,
                        allowStagedSync: allowStagedSync,
                        expectedClearGeneration: clearGen
                    )
                } catch where finalDelta.hasStagedSync {
                    // Drop only the offending staged-sync attachment while preserving base delta & badges.
                    finalDelta = finalDelta.withoutStagedSync()
                    staged = try cache.stageDelta(
                        finalDelta,
                        forPairingId: canonical,
                        etag: respETag,
                        etagKey: etagKey,
                        nowMs: stageNow,
                        ownerPrincipalHash: credPH,
                        ownerDeviceId: creds.deviceId,
                        requireProfileInstanceId: profile.instanceId,
                        requireProfilePrincipalHash: profile.principalHash,
                        requireProfileDeviceId: profile.deviceId,
                        allowStagedSync: false,
                        expectedClearGeneration: clearGen
                    )
                }
                guard staged else {
                    return .skipped(.missingProfile)
                }
                let totalBadge = try cache.setBadge(
                    forPairingId: canonical,
                    badgeCount: finalDelta.badges.appBadge,
                    unreadCount: finalDelta.badges.unread,
                    nowMs: stageNow,
                    requireProfileInstanceId: profile.instanceId,
                    requireProfilePrincipalHash: profile.principalHash,
                    requireProfileDeviceId: profile.deviceId
                )
                try? cache.mutateSchedulerIfProfileExists(
                    forPairingId: canonical,
                    instanceId: profile.instanceId,
                    principalHash: profile.principalHash,
                    deviceId: profile.deviceId
                ) {
                    $0.recordSuccess(pairingId: canonical, nowMs: stageNow)
                }
                return .staged(finalDelta, totalBadge: totalBadge)
            } catch {
                recordFailure(pairingId: canonical, profile: profile, retryAfter: nil)
                return .failed("invalid delta")
            }
        }
        clearStagedIfProfileMatches(pairingId: canonical, profile: profile)
        return .authFailed(revoked: false)
    }

    private enum OptionBSyncOutcome {
        case synced(StagedDeltaRecord)
        case deferResync(headSeq: Int64)
        case fallback
        case authFailed(revoked: Bool)
        case profileChanged
        case cancelled
    }

    private enum QueryPostOutcome {
        case ok(Data, PairingCredentials)
        case nonOK
        case authFailed(revoked: Bool)
        case profileChanged
        case cancelled
    }

    private static let canonicalTreeQuery: JSONValue = .object([
        "edge_kinds": .array(ImpromptuConstants.defaultStagedTreeEdgeKinds.map { .string($0) }),
        "exclusion": .object([
            "exclude_tags": .array(ImpromptuConstants.defaultStagedTreeExcludeTags.map { .string($0) }),
        ]),
        "limit": .int(Int64(ImpromptuConstants.defaultStagedTreeLimit)),
    ])

    private func normalizedStoreAPIPrefix(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let norm = try? NormalizedServerURL.normalizeBasePath(trimmed),
              !norm.isEmpty else {
            return nil
        }
        return norm
    }

    private func shouldAttemptOptionBSync(
        trigger: BackgroundRefreshTrigger,
        profile: PairingBackgroundProfile,
        environment: NetworkEnvironment,
        baseDelta: StagedDeltaRecord,
        cursor: DeltaCursorState,
        skipFullPayloadSync: Bool
    ) -> Bool {
        guard trigger == .silentPush || trigger == .appRefresh else { return false }
        guard !skipFullPayloadSync else { return false }
        guard !baseDelta.resyncRequired else { return false }
        guard baseDelta.headSeq >= cursor.sinceSeq else { return false }
        guard environment.isSatisfied,
              !environment.isLowPowerMode,
              !environment.isConstrained,
              !environment.isExpensive,
              !environment.isLowStorage else {
            return false
        }
        return normalizedStoreAPIPrefix(profile.storeApiPrefix) != nil
    }

    private func pullOptionBSync(
        pairingId: String,
        profile: PairingBackgroundProfile,
        serverURL: NormalizedServerURL,
        storeApiPrefix: String,
        initialCreds: PairingCredentials,
        baseDelta: StagedDeltaRecord,
        cursor: DeltaCursorState,
        trigger: BackgroundRefreshTrigger,
        wakeStartMs: Int64,
        clearGen: UInt64,
        targetRootId: String?
    ) async -> OptionBSyncOutcome {
        if Task.isCancelled { return .cancelled }
        guard isLiveProfileUnchanged(pairingId: pairingId, profile: profile, clearGen: clearGen) else {
            return .profileChanged
        }
        // Check prior cursor fences against base /api/push/delta before issuing sync POSTs.
        if let curUid = cursor.storeUid, let baseUid = baseDelta.storeUid,
           !AppGroupDeltaCache.uidMatches(curUid, baseUid) {
            return .deferResync(headSeq: baseDelta.headSeq)
        }
        if let curSv = cursor.schemaVersion, let baseSv = baseDelta.schemaVersion, curSv != baseSv {
            return .deferResync(headSeq: baseDelta.headSeq)
        }
        guard let queryURL = serverURL.endpointURL("\(storeApiPrefix)/query") else {
            return .fallback
        }

        var epQuery: [String: JSONValue] = [
            "since_seq": .int(cursor.sinceSeq),
            "limit": .int(Int64(ImpromptuConstants.defaultStagedEventsPageLimit)),
            "max_bytes": .int(Int64(ImpromptuConstants.defaultStagedEventsBudgetBytes)),
        ]
        if let curRe = cursor.revEpoch, !curRe.isEmpty {
            epQuery["rev_epoch"] = .string(curRe)
        }
        if let curAcl = cursor.aclEpoch, curAcl > 0 {
            epQuery["acl_epoch"] = .int(curAcl)
        }
        guard let epReqBody = try? JSONValue.object([
            "op": .string("events_page"),
            "query": .object(epQuery),
        ]).encodeData() else {
            return .fallback
        }

        let epPost = await postStoreQuery(
            url: queryURL,
            body: epReqBody,
            pairingId: pairingId,
            profile: profile,
            serverURL: serverURL,
            initialCreds: initialCreds,
            trigger: trigger,
            wakeStartMs: wakeStartMs,
            clearGen: clearGen
        )
        let epData: Data
        let credsAfterEP: PairingCredentials
        switch epPost {
        case let .ok(data, updatedCreds):
            epData = data
            credsAfterEP = updatedCreds
        case .nonOK:
            return .fallback
        case let .authFailed(revoked):
            return .authFailed(revoked: revoked)
        case .profileChanged:
            return .profileChanged
        case .cancelled:
            return .cancelled
        }

        guard let epParsed = try? JSONValue.parse(
            data: epData,
            maxBytes: ImpromptuConstants.maxStagedSyncBytes,
            maxDepth: ImpromptuConstants.maxEnvelopeDepth,
            rejectTier1Keys: true
        ),
              let epVal = epParsed.objectValue?["result"],
              let epObj = epVal.objectValue,
              let eUid = epObj["store_uid"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
              !eUid.isEmpty,
              let eSv = epObj["schema_version"]?.safeInt64Value, eSv >= 1,
              let eRe = epObj["rev_epoch"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
              !eRe.isEmpty,
              let eAcl = epObj["acl_epoch"]?.safeInt64Value, eAcl >= 0,
              let eHs = epObj["head_seq"]?.safeInt64Value, eHs >= 0,
              let eEvents = epObj["events"]?.arrayValue,
              eEvents.allSatisfy({ $0.objectValue != nil }) else {
            return .fallback
        }

        if let baseUid = baseDelta.storeUid, !AppGroupDeltaCache.uidMatches(eUid, baseUid) {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if let curUid = cursor.storeUid, !AppGroupDeltaCache.uidMatches(eUid, curUid) {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if let baseSv = baseDelta.schemaVersion, eSv != baseSv {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if let curSv = cursor.schemaVersion, eSv != curSv {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if epObj["resync_required"]?.boolValue == true {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if let curRe = cursor.revEpoch, !curRe.isEmpty, eRe != curRe {
            return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
        }
        if let curAcl = cursor.aclEpoch, curAcl > 0 {
            if eAcl > curAcl {
                return .deferResync(headSeq: max(baseDelta.headSeq, eHs))
            }
            if eAcl < curAcl {
                return .fallback
            }
        }
        // Strict head_seq monotonicity: never downgrade a newer cursor or base delta head_seq.
        guard eHs >= cursor.sinceSeq, eHs >= baseDelta.headSeq else {
            return .fallback
        }

        let roots = collectSyncRoots(
            targetRootId: targetRootId ?? baseDelta.summaryPreview()?.route.thread,
            events: eEvents.isEmpty ? baseDelta.events : eEvents
        )

        var incomingTreesVal: JSONValue?
        var resolvedViewerScope = cursor.viewerScope
        var resolvedHeadSeq = eHs
        var resolvedAclEpoch = eAcl

        let baseBundleBytes = (try? JSONValue.object([
            "v": .int(1),
            "eventsPage": epVal,
            "treeQuery": Self.canonicalTreeQuery,
        ]).encodeData().count) ?? ImpromptuConstants.maxStagedSyncBytes
        let remainingSyncBytes = ImpromptuConstants.maxStagedSyncBytes - baseBundleBytes - 2_048

        if !roots.isEmpty, remainingSyncBytes >= 4_096, !Task.isCancelled {
            let itQuery: [String: JSONValue] = [
                "root_ids": .array(roots.map { .string($0) }),
                "edge_kinds": .array(ImpromptuConstants.defaultStagedTreeEdgeKinds.map { .string($0) }),
                "exclusion": .object([
                    "exclude_tags": .array(ImpromptuConstants.defaultStagedTreeExcludeTags.map { .string($0) }),
                ]),
                "limit": .int(Int64(ImpromptuConstants.defaultStagedTreeLimit)),
                "max_bytes": .int(Int64(min(remainingSyncBytes, 245_760))),
            ]
            if let itReqBody = try? JSONValue.object([
                "op": .string("incoming_trees"),
                "query": .object(itQuery),
            ]).encodeData() {
                let itPost = await postStoreQuery(
                    url: queryURL,
                    body: itReqBody,
                    pairingId: pairingId,
                    profile: profile,
                    serverURL: serverURL,
                    initialCreds: credsAfterEP,
                    trigger: trigger,
                    wakeStartMs: wakeStartMs,
                    clearGen: clearGen
                )
                switch itPost {
                case let .ok(itData, _):
                    let itParsed: JSONValue
                    do {
                        itParsed = try JSONValue.parse(
                            data: itData,
                            maxBytes: ImpromptuConstants.maxStagedSyncBytes,
                            maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                            rejectTier1Keys: true
                        )
                    } catch JSONValidationError.forbiddenTier1Key,
                            JSONValidationError.forbiddenProtoKey,
                            JSONValidationError.maxDepthExceeded,
                            JSONValidationError.maxBytesExceeded {
                        // Fail-closed: drop the staged-sync attachment while preserving base delta & badges.
                        return .fallback
                    } catch {
                        return .fallback
                    }
                    if let itVal = itParsed.objectValue?["result"],
                       let itObj = itVal.objectValue,
                       let iUid = itObj["store_uid"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                       AppGroupDeltaCache.uidMatches(iUid, eUid),
                       let iSv = itObj["schema_version"]?.safeInt64Value, iSv == eSv,
                       let iRe = itObj["rev_epoch"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                       iRe == eRe,
                       let iAcl = itObj["acl_epoch"]?.safeInt64Value, iAcl >= eAcl,
                       let iHs = itObj["head_seq"]?.safeInt64Value, iHs >= eHs,
                       let trees = itObj["trees"]?.arrayValue {
                        if let curAcl = cursor.aclEpoch, curAcl > 0, iAcl > curAcl {
                            return .deferResync(headSeq: max(baseDelta.headSeq, iHs))
                        }
                        var batchScope: String?
                        var treesValid = true
                        for tree in trees {
                            guard let tObj = tree.objectValue,
                                  let rootId = tObj["root_id"]?.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                                  !rootId.isEmpty,
                                  let pe = AppGroupDeltaCache.parseDomainRevEtag(tObj["etag"]?.stringValue),
                                  pe.domain == "query",
                                  AppGroupDeltaCache.uidMatches(pe.storeUid, iUid) else {
                                treesValid = false
                                break
                            }
                            if let existing = batchScope, existing != pe.viewerScope {
                                treesValid = false
                                break
                            }
                            batchScope = pe.viewerScope
                        }
                        if treesValid {
                            if let curVs = cursor.viewerScope, !curVs.isEmpty,
                               let batchScope, batchScope != curVs {
                                return .deferResync(headSeq: max(baseDelta.headSeq, iHs))
                            }
                            incomingTreesVal = itVal
                            resolvedHeadSeq = max(eHs, iHs)
                            resolvedAclEpoch = max(eAcl, iAcl)
                            if let batchScope {
                                resolvedViewerScope = batchScope
                            }
                        }
                    }
                case .nonOK:
                    break
                case let .authFailed(revoked):
                    return .authFailed(revoked: revoked)
                case .profileChanged:
                    return .profileChanged
                case .cancelled:
                    return .cancelled
                }
            }
        }

        if Task.isCancelled { return .cancelled }
        guard isLiveProfileUnchanged(pairingId: pairingId, profile: profile, clearGen: clearGen) else {
            return .profileChanged
        }
        if eEvents.isEmpty && incomingTreesVal == nil && eHs <= cursor.sinceSeq {
            return .fallback
        }

        let epHasMore = epObj["has_more"]?.boolValue == true
        let epTruncated = epObj["truncated"]?.boolValue == true
        let epNextSince = epObj["next_since"]?.safeInt64Value

        func buildValidatedDelta(includeTrees: Bool) -> StagedDeltaRecord? {
            var bundle: [String: JSONValue] = [
                "v": .int(1),
                "eventsPage": epVal,
            ]
            if includeTrees, let incomingTreesVal {
                bundle["incomingTrees"] = incomingTreesVal
                bundle["treeQuery"] = Self.canonicalTreeQuery
            }
            guard let syncJson = try? JSONValue.object(bundle).encodeString(),
                  syncJson.utf16.count <= ImpromptuConstants.maxStagedSyncBytes,
                  syncJson.utf8.count <= ImpromptuConstants.maxStagedSyncBytes else {
                return nil
            }
            let candidate = baseDelta.withOptionBSync(
                headSeq: resolvedHeadSeq,
                nextSince: epNextSince.map { max(baseDelta.nextSince ?? 0, $0) },
                hasMore: baseDelta.hasMore || epHasMore,
                truncated: baseDelta.truncated || epTruncated,
                revEpoch: eRe,
                aclEpoch: resolvedAclEpoch,
                viewerScope: resolvedViewerScope,
                stagedSyncJson: syncJson
            )
            // Validate full encoded record (including JSON-escaping overhead) against both cache & bridge caps.
            guard (try? candidate.toJSONValue().validate(
                maxBytes: cache.maxStagedSyncRecordBytes,
                maxDepth: max(1, ImpromptuConstants.maxEnvelopeDepth - 2),
                rejectTier1Keys: true
            )) != nil else {
                return nil
            }
            return candidate
        }

        if incomingTreesVal != nil, let full = buildValidatedDelta(includeTrees: true) {
            return .synced(full)
        }
        if let eventsOnly = buildValidatedDelta(includeTrees: false) {
            return .synced(eventsOnly)
        }
        return .fallback
    }

    private func postStoreQuery(
        url: URL,
        body: Data,
        pairingId: String,
        profile: PairingBackgroundProfile,
        serverURL: NormalizedServerURL,
        initialCreds: PairingCredentials,
        trigger: BackgroundRefreshTrigger,
        wakeStartMs: Int64,
        clearGen: UInt64
    ) async -> QueryPostOutcome {
        var creds = initialCreds
        for attempt in 0..<2 {
            if Task.isCancelled { return .cancelled }
            guard isLiveProfileUnchanged(pairingId: pairingId, profile: profile, clearGen: clearGen) else {
                return .profileChanged
            }
            let elapsed = Double(max(0, nowMs() - wakeStartMs)) / 1_000.0
            let remaining = trigger.timeoutSeconds - elapsed
            guard remaining > 0.1 else { return .nonOK }
            let credPH = PrincipalHash.compute(creds.principal)
            guard creds.instanceId == profile.instanceId,
                  credPH == profile.principalHash,
                  creds.deviceId == profile.deviceId else {
                return .profileChanged
            }
            var headers = PairingCredentials.sanitizeProxyHeaders(creds.proxyHeaders)
            headers["Authorization"] = "Bearer \(creds.accessToken)"
            headers["Accept"] = "application/json"
            headers["Content-Type"] = "application/json"
            headers[StoreHttpProtocol.protocolVersionHeader] = String(StoreHttpProtocol.protocolVersion)
            if !creds.principal.isEmpty {
                headers[StoreHttpProtocol.principalHeader] = creds.principal
            }
            let resp: HTTPResponse
            do {
                resp = try await transport.send(HTTPRequest(
                    url: url,
                    method: .post,
                    headers: headers,
                    body: body,
                    timeoutSeconds: min(trigger.timeoutSeconds, remaining),
                    maxResponseBytes: ImpromptuConstants.maxStagedSyncBytes,
                    allowsConstrainedNetworkAccess: false
                ))
            } catch {
                if Task.isCancelled { return .cancelled }
                return .nonOK
            }
            if Task.isCancelled { return .cancelled }
            guard isLiveProfileUnchanged(pairingId: pairingId, profile: profile, clearGen: clearGen) else {
                return .profileChanged
            }
            if resp.statusCode == 401 && attempt == 0 {
                do {
                    creds = try await tokenProvider.validCredentials(
                        pairingId: pairingId,
                        serverURL: serverURL,
                        expectedInstanceId: profile.instanceId,
                        forceRefresh: true
                    )
                    continue
                } catch let err as AuthError {
                    let outcome = handleAuthError(err, pairingId: pairingId, profile: profile)
                    if case let .authFailed(revoked) = outcome {
                        return .authFailed(revoked: revoked)
                    }
                    clearStagedIfProfileMatches(pairingId: pairingId, profile: profile)
                    return .authFailed(revoked: false)
                } catch {
                    clearStagedIfProfileMatches(pairingId: pairingId, profile: profile)
                    return .authFailed(revoked: false)
                }
            }
            if resp.statusCode == 401 {
                clearStagedIfProfileMatches(pairingId: pairingId, profile: profile)
                return .authFailed(revoked: false)
            }
            guard resp.statusCode == 200 else {
                return .nonOK
            }
            return .ok(resp.body, creds)
        }
        clearStagedIfProfileMatches(pairingId: pairingId, profile: profile)
        return .authFailed(revoked: false)
    }

    private func collectSyncRoots(targetRootId: String?, events: [JSONValue]) -> [String] {
        var roots: [String] = []
        let maxRoots = ImpromptuConstants.maxStagedSyncRoots
        let allowedEdgeKinds = Set(ImpromptuConstants.defaultStagedTreeEdgeKinds)

        func addRoot(_ raw: String?) {
            guard roots.count < maxRoots, let raw else { return }
            var trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.hasPrefix("node:") {
                trimmed = String(trimmed.dropFirst(5)).trimmingCharacters(in: .whitespacesAndNewlines)
            }
            guard !trimmed.isEmpty, trimmed.utf8.count <= 128, !roots.contains(trimmed) else { return }
            roots.append(trimmed)
        }

        addRoot(targetRootId)
        for ev in events {
            guard roots.count < maxRoots, let obj = ev.objectValue else { break }
            let kind = (obj["kind"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard kind == "edge.put" || kind == "edge.deleted" else { continue }
            let payload = obj["payload"]?.objectValue
            let edgeKind = (payload?["kind"]?.stringValue ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard allowedEdgeKinds.isEmpty || (!edgeKind.isEmpty && allowedEdgeKinds.contains(edgeKind)) else {
                continue
            }
            let dst = payload?["dst"]?.stringValue
            if let dst, !dst.isEmpty {
                addRoot(dst)
            } else {
                addRoot(obj["target"]?.stringValue)
            }
        }
        return roots
    }

    private func isLiveProfileUnchanged(
        pairingId: String,
        profile: PairingBackgroundProfile,
        clearGen: UInt64
    ) -> Bool {
        guard cache.clearGeneration(forPairingId: pairingId) == clearGen,
              let liveProfile = try? cache.profile(forPairingId: pairingId),
              liveProfile.instanceId == profile.instanceId,
              liveProfile.principalHash == profile.principalHash,
              liveProfile.deviceId == profile.deviceId else {
            return false
        }
        return true
    }

    private func clearStagedIfProfileMatches(
        pairingId: String,
        profile: PairingBackgroundProfile
    ) {
        guard let live = try? cache.profile(forPairingId: pairingId),
              live.instanceId == profile.instanceId,
              live.principalHash == profile.principalHash,
              live.deviceId == profile.deviceId else {
            return
        }
        try? cache.clearStagedDeltas(forPairingId: pairingId, resetCursor: false)
    }

    private func handleAuthError(
        _ err: AuthError,
        pairingId: String,
        profile: PairingBackgroundProfile
    ) -> BackgroundDeltaFetchOutcome {
        switch err {
        case .revoked, .identityMismatch:
            if let live = try? cache.profile(forPairingId: pairingId),
               live.instanceId == profile.instanceId,
               live.principalHash == profile.principalHash,
               live.deviceId == profile.deviceId {
                _ = try? cache.wipePairing(pairingId)
            }
            return .authFailed(revoked: true)
        case .expired, .missingCredentials:
            clearStagedIfProfileMatches(pairingId: pairingId, profile: profile)
            return .authFailed(revoked: false)
        case let .rateLimited(retry):
            recordFailure(pairingId: pairingId, profile: profile, retryAfter: retry)
            return .failed("rate limited")
        default:
            recordFailure(pairingId: pairingId, profile: profile, retryAfter: nil)
            return .failed("auth transport error")
        }
    }

    private func recordFailure(
        pairingId: String,
        profile: PairingBackgroundProfile,
        retryAfter: Int?
    ) {
        let t = nowMs()
        try? cache.mutateSchedulerIfProfileExists(
            forPairingId: pairingId,
            instanceId: profile.instanceId,
            principalHash: profile.principalHash,
            deviceId: profile.deviceId
        ) {
            $0.recordFailure(pairingId: pairingId, retryAfterSeconds: retryAfter, nowMs: t)
        }
    }
}

/// Classification of a Notification Service Extension render result.
public enum NotificationRenderOutcome: String, Equatable, Sendable {
    case decryptedE2EE
    case wakeFetched
    case wakeOfflineFallback
    case fallbackBeforeFirstUnlock
    case fallbackUnknownRoute
    case fallbackInvalidEnvelope
    case fallbackDecryptFailed
    case fallbackSenderTagMismatch
    case fallbackInvalidPayload
}

/// Sanitized alert content produced by `NotificationServiceProcessor` for `UNMutableNotificationContent`.
public struct RenderedNotification: Equatable, Sendable {
    public let outcome: NotificationRenderOutcome
    public let title: String
    public let subtitle: String
    public let body: String
    public let threadIdentifier: String
    public let badge: Int?
    public let deepLink: NotificationDeepLink?
    public let stagedDelta: StagedDeltaRecord?

    public static func genericFallback(_ outcome: NotificationRenderOutcome) -> RenderedNotification {
        RenderedNotification(
            outcome: outcome,
            title: "Impromptu",
            subtitle: "",
            body: "New activity",
            threadIdentifier: "",
            badge: nil,
            deepLink: nil,
            stagedDelta: nil
        )
    }
}

/// Pure-core Notification Service Extension pipeline (HPKE decrypt, constant-time
/// `sender_tag` check, BFU fallback, `wake` + bounded `/api/push/delta`, badge sync).
public struct NotificationServiceProcessor: Sendable {
    private let pushStore: PushCredentialStore
    private let cache: AppGroupDeltaCache
    private let deltaFetcher: BackgroundDeltaFetcher
    private let nowMs: @Sendable () -> Int64

    public init(
        pushStore: PushCredentialStore,
        cache: AppGroupDeltaCache,
        deltaFetcher: BackgroundDeltaFetcher,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.pushStore = pushStore
        self.cache = cache
        self.deltaFetcher = deltaFetcher
        self.nowMs = nowMs
    }

    public func process(
        userInfo: [AnyHashable: Any],
        environment: NetworkEnvironment,
        onBestAttempt: (@Sendable (RenderedNotification) -> Void)? = nil
    ) async -> RenderedNotification {
        guard let envelope = ApnsImpEnvelope.parse(userInfo: userInfo),
              envelope.mode == .e2ee || envelope.mode == .wake else {
            return .genericFallback(.fallbackInvalidEnvelope)
        }
        return await process(envelope: envelope, environment: environment, onBestAttempt: onBestAttempt)
    }

    public func process(
        envelope: ApnsImpEnvelope,
        environment: NetworkEnvironment,
        onBestAttempt: (@Sendable (RenderedNotification) -> Void)? = nil
    ) async -> RenderedNotification {
        let profile: PairingBackgroundProfile
        do {
            guard let found = try cache.profile(forRouteId: envelope.routeId) else {
                return .genericFallback(.fallbackUnknownRoute)
            }
            profile = found
        } catch let err as BackgroundCacheError where err == .lockedBeforeFirstUnlock {
            return .genericFallback(.fallbackBeforeFirstUnlock)
        } catch {
            return .genericFallback(.fallbackUnknownRoute)
        }

        let pushCreds: PairingPushCredentials
        do {
            guard let loaded = try pushStore.load(pairingId: profile.pairingId),
                  loaded.route.routeId == envelope.routeId,
                  loaded.instanceId == profile.instanceId,
                  loaded.deviceId == profile.deviceId else {
                return .genericFallback(.fallbackUnknownRoute)
            }
            pushCreds = loaded
        } catch let err as CredentialStoreError where err == .lockedBeforeFirstUnlock {
            return .genericFallback(.fallbackBeforeFirstUnlock)
        } catch {
            return .genericFallback(.fallbackUnknownRoute)
        }

        switch envelope.mode {
        case .e2ee:
            guard pushCreds.mode == .e2ee else {
                return .genericFallback(.fallbackInvalidEnvelope)
            }
            return await processE2EE(
                envelope: envelope,
                profile: profile,
                pushCreds: pushCreds,
                environment: environment,
                onBestAttempt: onBestAttempt
            )
        case .wake:
            return await processWake(
                profile: profile,
                environment: environment,
                onBestAttempt: onBestAttempt
            )
        case .silent:
            return .genericFallback(.fallbackInvalidEnvelope)
        }
    }

    private func processE2EE(
        envelope: ApnsImpEnvelope,
        profile: PairingBackgroundProfile,
        pushCreds: PairingPushCredentials,
        environment: NetworkEnvironment,
        onBestAttempt: (@Sendable (RenderedNotification) -> Void)?
    ) async -> RenderedNotification {
        guard let encB64 = envelope.enc,
              let ctB64 = envelope.ct,
              let enc = try? Base64URL.decode(encB64),
              let ct = try? Base64URL.decode(ctB64),
              let privKey = try? Base64URL.decode(pushCreds.privateKeyB64URL),
              let expectedTag = try? Base64URL.decode(pushCreds.senderTagB64URL),
              expectedTag.count == PushCrypto.senderTagLength else {
            return .genericFallback(.fallbackDecryptFailed)
        }
        let aad = PushCrypto.buildAAD(
            routeId: envelope.routeId,
            instanceId: profile.instanceId,
            msgId: envelope.msgId
        )
        guard let plaintext = try? PushCrypto.openBase(
            privateKey: privKey,
            enc: enc,
            info: PushCrypto.pushInfo,
            aad: aad,
            ciphertext: ct
        ), plaintext.count <= PushCrypto.maxPlaintextLength else {
            return .genericFallback(.fallbackDecryptFailed)
        }
        guard let obj = try? JSONValue.parse(
            data: plaintext,
            maxBytes: PushCrypto.maxPlaintextLength,
            rejectTier1Keys: false
        ).objectValue,
              obj["v"]?.safeInt64Value == 1 else {
            return .genericFallback(.fallbackInvalidPayload)
        }
        guard let rawTag = obj["sender_tag"]?.stringValue,
              let actualTag = try? Base64URL.decode(rawTag),
              actualTag.count == PushCrypto.senderTagLength,
              PushCrypto.constantTimeEqual(actualTag, expectedTag) else {
            return .genericFallback(.fallbackSenderTagMismatch)
        }
        guard let rawTitle = obj["title"]?.stringValue,
              let rawBody = obj["body"]?.stringValue,
              let routeVal = obj["route"],
              let route = try? InstanceRoute.fromJSONValue(routeVal),
              let deepLink = try? NotificationDeepLink(pairingId: profile.pairingId, route: route) else {
            return .genericFallback(.fallbackInvalidPayload)
        }

        let title = StagedDeltaRecord.clip(rawTitle, max: 80)
        let body = StagedDeltaRecord.clip(rawBody, max: 240)
        var totalBadge: Int?
        if let rawBadge = obj["badge"]?.safeInt64Value, rawBadge >= 0 {
            let clamped = Int(min(rawBadge, Int64(ImpromptuConstants.maxBadgeCount)))
            totalBadge = (try? cache.setBadge(
                forPairingId: profile.pairingId,
                badgeCount: clamped,
                unreadCount: clamped,
                nowMs: nowMs(),
                requireProfileInstanceId: profile.instanceId
            )) ?? clamped
        }
        let threadId = Self.makeThreadIdentifier(pairingId: profile.pairingId, route: route)
        let initial = RenderedNotification(
            outcome: .decryptedE2EE,
            title: title.isEmpty ? "Impromptu" : title,
            subtitle: profile.localLabel,
            body: body.isEmpty ? "New activity" : body,
            threadIdentifier: threadId,
            badge: totalBadge,
            deepLink: deepLink,
            stagedDelta: nil
        )
        // Publish decrypted preview before the optional network pre-warm so expiry never loses it.
        onBestAttempt?(initial)

        let deltaOutcome = await deltaFetcher.fetch(
            pairingId: profile.pairingId,
            trigger: .nseE2EE,
            environment: environment
        )
        switch deltaOutcome {
        case let .staged(delta, updatedBadge):
            return RenderedNotification(
                outcome: .decryptedE2EE,
                title: initial.title,
                subtitle: initial.subtitle,
                body: initial.body,
                threadIdentifier: initial.threadIdentifier,
                badge: updatedBadge,
                deepLink: initial.deepLink,
                stagedDelta: delta
            )
        case .authFailed(revoked: true):
            try? pushStore.delete(pairingId: profile.pairingId)
            return .genericFallback(.fallbackUnknownRoute)
        default:
            return initial
        }
    }

    private func processWake(
        profile: PairingBackgroundProfile,
        environment: NetworkEnvironment,
        onBestAttempt: (@Sendable (RenderedNotification) -> Void)?
    ) async -> RenderedNotification {
        let defaultLink = (try? InstanceRoute(view: "chat"))
            .flatMap { try? NotificationDeepLink(pairingId: profile.pairingId, route: $0) }
        let offlineFallback = RenderedNotification(
            outcome: .wakeOfflineFallback,
            title: "Impromptu",
            subtitle: profile.localLabel,
            body: "New activity on \(profile.localLabel)",
            threadIdentifier: profile.pairingId,
            badge: nil,
            deepLink: defaultLink,
            stagedDelta: nil
        )
        onBestAttempt?(offlineFallback)

        let deltaOutcome = await deltaFetcher.fetch(
            pairingId: profile.pairingId,
            trigger: .nseWake,
            environment: environment
        )
        switch deltaOutcome {
        case let .staged(delta, totalBadge):
            if let preview = delta.summaryPreview(),
               let link = try? NotificationDeepLink(pairingId: profile.pairingId, route: preview.route) {
                let threadId = Self.makeThreadIdentifier(pairingId: profile.pairingId, route: preview.route)
                return RenderedNotification(
                    outcome: .wakeFetched,
                    title: preview.title,
                    subtitle: profile.localLabel,
                    body: preview.body,
                    threadIdentifier: threadId,
                    badge: totalBadge,
                    deepLink: link,
                    stagedDelta: delta
                )
            }
            return RenderedNotification(
                outcome: .wakeFetched,
                title: "Impromptu",
                subtitle: profile.localLabel,
                body: "New activity on \(profile.localLabel)",
                threadIdentifier: profile.pairingId,
                badge: totalBadge,
                deepLink: defaultLink,
                stagedDelta: delta
            )
        case .authFailed(revoked: true):
            try? pushStore.delete(pairingId: profile.pairingId)
            return .genericFallback(.fallbackUnknownRoute)
        default:
            return offlineFallback
        }
    }

    private static func makeThreadIdentifier(pairingId: String, route: InstanceRoute) -> String {
        let prefix: String
        if let store = route.store, store != "default" {
            prefix = "\(pairingId):\(store)"
        } else {
            prefix = pairingId
        }
        return route.thread.map { "\(prefix):\($0)" } ?? prefix
    }
}
