import Foundation
import ImpromptuIOSCore

/// App-level `@MainActor` host coordinator bridging `DirectStoreSessionManager`
/// (isolated Keychain tokens, per-store `UserDefaults` SSE cursors, file-backed
/// `client_op_id` offline outbox, and direct `StoreHttpClient` + `StoreConnectionPool`)
/// with `RootViewController`'s scene and network lifecycle while preserving legacy fallback.
@MainActor
final class DirectStoreAppCoordinator {
    let sessionManager: DirectStoreSessionManager
    private let eventContinuation: AsyncStream<DirectStoreSessionEvent>.Continuation
    private(set) var currentMode: TransportMode = .legacy
    private(set) var currentActiveStoreId: String?
    var onEvent: ((DirectStoreSessionEvent) -> Void)?

    init(appSupportURL: URL) {
        let outboxDirectory = appSupportURL.appendingPathComponent("direct-store-outbox", isDirectory: true)
        let (eventStream, continuation) = AsyncStream<DirectStoreSessionEvent>.makeStream()
        self.eventContinuation = continuation
        let manager = DirectStoreSessionManager(
            tokenStore: KeychainStoreTokenStore(),
            syncStateStore: UserDefaultsStoreSyncStateStore(),
            outboxStore: FileStoreOfflineOutboxStore(directoryURL: outboxDirectory),
            profileStore: UserDefaultsStoreProfileStore(),
            onEvent: { event in
                continuation.yield(event)
            }
        )
        self.sessionManager = manager
        Task { @MainActor [weak self] in
            for await event in eventStream {
                guard let self else { break }
                self.handleSessionEvent(event)
            }
        }
    }

    deinit {
        eventContinuation.finish()
    }

    @discardableResult
    func restoreSavedProfilesIfPresent() async -> Bool {
        let restored = (try? await sessionManager.restoreSavedProfiles()) ?? false
        currentMode = await sessionManager.mode
        currentActiveStoreId = await sessionManager.activeStoreId
        return restored
    }

    @discardableResult
    func discoverAndConfigure(
        baseURL: NormalizedServerURL,
        authByStoreId: [String: StoreAuth] = [:],
        defaultAuth: StoreAuth = .none
    ) async throws -> StoreDiscoveryOutcome {
        let outcome = try await sessionManager.discoverAndConfigure(
            from: baseURL,
            authByStoreId: authByStoreId,
            defaultAuth: defaultAuth
        )
        currentMode = await sessionManager.mode
        currentActiveStoreId = await sessionManager.activeStoreId
        return outcome
    }

    func switchStore(to storeId: String, auth: StoreAuth? = nil) async throws {
        try await sessionManager.switchStore(to: storeId, auth: auth)
        currentActiveStoreId = await sessionManager.activeStoreId
    }

    func provideToken(_ token: String, for storeId: String) async throws {
        try await sessionManager.provideToken(token, for: storeId)
    }

    func enqueueOrCommit(
        storeId: String? = nil,
        preconditions: [JSONValue] = [],
        ops: [JSONValue]
    ) async throws -> DirectCommitOutcome {
        try await sessionManager.enqueueOrCommit(
            storeId: storeId,
            preconditions: preconditions,
            ops: ops
        )
    }

    /// Resolves a package UI block directly against `imp state --http` (zero `/api/frame`
    /// host) by querying `view_class` and `ac.move` nodes and applying the deterministic
    /// Three-Tier mobile fallback ladder (`specs/packages.md` §§4.2, 4.4, `FB-8`).
    func resolvePackageBlockFallback(
        storeId: String? = nil,
        block: MobilePackageBlockSpec,
        protocolRefs: [String] = [],
        requiresTier1Fallback: Bool? = nil,
        scopeId: String? = nil,
        scopeProtocolRef: String? = nil,
        ring: MobileTrustRing,
        tainted: Bool = false,
        supportedModuleKinds: Set<String> = []
    ) async throws -> MobileRenderPlan {
        let targetStoreId: String?
        if let storeId {
            targetStoreId = storeId
        } else {
            targetStoreId = await sessionManager.activeStoreId
        }
        guard let targetStoreId,
              let client = await sessionManager.pool.client(for: targetStoreId) else {
            throw DirectStoreError.noActiveStore
        }

        let viewResponse = try await client.query(
            .taggedPage(query: TaggedPageQuery(tag: "view_class", limit: 100))
        )
        let viewNodes = extractQueryNodes(from: viewResponse.data.result)
        var seededViewClasses: [String: JSONValue] = [:]
        for node in viewNodes {
            guard (try? node.validate(maxDepth: 24, rejectTier1Keys: false)) != nil,
                  !MobileViewFallbackResolver.hasForbiddenProtoKey(node),
                  let obj = node.objectValue,
                  let body = obj["body"]?.objectValue else {
                continue
            }
            if let blockKind = body["block_kind"]?.stringValue ?? body["kind"]?.stringValue {
                seededViewClasses[blockKind] = body["view_spec"] ?? .object(body)
            }
            if let specRef = body["spec_ref"]?.stringValue {
                seededViewClasses[specRef] = body["view_spec"] ?? .object(body)
            }
        }

        var acMoveNodes: [JSONValue] = []
        if scopeId != nil || scopeProtocolRef != nil || seededViewClasses[block.kind] == nil {
            let moveResponse = try await client.query(
                .taggedPage(query: TaggedPageQuery(tag: "ac.move", limit: 200))
            )
            acMoveNodes = extractQueryNodes(from: moveResponse.data.result)
        }

        return MobileViewFallbackResolver.resolve(
            surface: .directStore,
            block: block,
            protocolRefs: protocolRefs,
            requiresTier1Fallback: requiresTier1Fallback,
            scopeId: scopeId,
            scopeProtocolRef: scopeProtocolRef,
            ring: ring,
            tainted: tainted,
            supportedModuleKinds: supportedModuleKinds,
            seededViewClasses: seededViewClasses,
            acMoveNodes: acMoveNodes
        )
    }

    private func extractQueryNodes(from result: JSONValue) -> [JSONValue] {
        if let nodes = result.objectValue?["nodes"]?.arrayValue {
            return nodes
        }
        if let items = result.objectValue?["items"]?.arrayValue {
            return items
        }
        return result.arrayValue ?? []
    }

    func handleConnectivityChanged(online: Bool) async {
        await sessionManager.handleConnectivityChanged(online: online)
    }

    func handleSceneDidEnterBackground() async {
        await sessionManager.handleDidEnterBackground()
    }

    func handleSceneDidDisconnect() async {
        await sessionManager.handleDidEnterBackground()
    }

    func handleSceneDidBecomeActive(hiddenMs: Int64) async {
        await sessionManager.handleDidBecomeActive(hiddenMs: hiddenMs)
    }

    func clearStore(_ storeId: String) async throws {
        try await sessionManager.clearStore(storeId)
        currentMode = await sessionManager.mode
        currentActiveStoreId = await sessionManager.activeStoreId
    }

    func clearAll() async throws {
        try await sessionManager.clearAll()
        currentMode = await sessionManager.mode
        currentActiveStoreId = await sessionManager.activeStoreId
    }

    /// Clears direct-store sessions whose origin is no longer present in the paired instance
    /// registry (or wipes all direct-store sessions if `remainingOrigins` is empty).
    func clearStaleStores(remainingOrigins: Set<WebOrigin>) async {
        if remainingOrigins.isEmpty {
            try? await clearAll()
            return
        }
        let currentProfiles = await sessionManager.profiles()
        for profile in currentProfiles where !remainingOrigins.contains(profile.serverURL.origin) {
            try? await clearStore(profile.id)
        }
    }

    private func handleSessionEvent(_ event: DirectStoreSessionEvent) {
        switch event {
        case let .modeChanged(mode):
            currentMode = mode
        case let .activeStoreChanged(storeId, _):
            currentActiveStoreId = storeId
        default:
            break
        }
        onEvent?(event)
    }
}
