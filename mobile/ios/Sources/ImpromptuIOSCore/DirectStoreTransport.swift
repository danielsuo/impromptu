import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

// MARK: - Discovery & Profile Models

/// Operating transport mode for the iOS host/session layer.
public enum TransportMode: String, Equatable, Sendable {
    case legacy
    case direct
}

/// Non-secret endpoint descriptor for one `imp store --http` instance.
public struct StoreEndpointProfile: Equatable, Sendable, CustomDebugStringConvertible {
    public let id: String
    public let serverURL: NormalizedServerURL
    public let label: String?
    public let proxied: Bool
    public let principal: String?

    public init(
        id: String,
        serverURL: NormalizedServerURL,
        label: String? = nil,
        proxied: Bool = false,
        principal: String? = nil
    ) throws {
        try StoreConnectionPool.validateStoreId(id)
        let validatedPrincipal = try StoreWire.validatePrincipal(principal)
        let cleanLabel = label?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.id = id
        self.serverURL = serverURL
        self.label = (cleanLabel?.isEmpty == false) ? cleanLabel : nil
        self.proxied = proxied
        self.principal = validatedPrincipal
    }

    public init(
        id: String,
        baseURL: String,
        label: String? = nil,
        proxied: Bool = false,
        principal: String? = nil
    ) throws {
        let parsedURL = try NormalizedServerURL.parse(baseURL, requireExplicitScheme: true)
        try self.init(
            id: id,
            serverURL: parsedURL,
            label: label,
            proxied: proxied,
            principal: principal
        )
    }

    public var baseURL: String { serverURL.baseURLString }

    public var effectiveLabel: String {
        if let label, !label.isEmpty {
            return label
        }
        return serverURL.origin.host
    }

    public var debugDescription: String {
        "StoreEndpointProfile(id: \(id), baseURL: \(serverURL.baseURLString), proxied: \(proxied), principal: \(principal ?? "nil"))"
    }
}

/// Validated discovery payload parsed from `GET /config.json` (or explicit saved profiles).
public struct HostDiscoveryConfig: Equatable, Sendable {
    public let stores: [StoreEndpointProfile]
    public let activeStoreId: String?
    public let uiVersion: String?
    public let assetManifestHash: String?
    public let basePath: String?

    public init(
        stores: [StoreEndpointProfile],
        activeStoreId: String? = nil,
        uiVersion: String? = nil,
        assetManifestHash: String? = nil,
        basePath: String? = nil
    ) {
        self.stores = stores
        self.activeStoreId = activeStoreId
        self.uiVersion = uiVersion
        self.assetManifestHash = assetManifestHash
        self.basePath = basePath
    }
}

/// Result of probing `GET /config.json` for direct-Store mode vs legacy monolith fallback.
public enum StoreDiscoveryOutcome: Equatable, Sendable {
    case direct(HostDiscoveryConfig)
    case legacy
}

/// Validation and lifecycle errors emitted by `StoreConfigDiscovery` and `DirectStoreSessionManager`.
public enum DirectStoreError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidConfig(String)
    case unknownStore(String)
    case noActiveStore
    case invalidClientOpId(String)
    case authRequired(storeId: String, status: Int, code: StoreErrorCode, message: String)
    case storageFailed(String)

    public var description: String {
        switch self {
        case let .invalidConfig(reason):
            return "Invalid Store config: \(reason)"
        case let .unknownStore(storeId):
            return "Unknown direct Store '\(storeId)'."
        case .noActiveStore:
            return "No active direct Store is selected."
        case let .invalidClientOpId(opId):
            return "Invalid client_op_id '\(opId)' (expected UUIDv4)."
        case let .authRequired(storeId, status, code, message):
            return "Store '\(storeId)' requires authentication (HTTP \(status) \(code.rawValue)): \(message)"
        case let .storageFailed(reason):
            return "Direct Store persistence failed: \(reason)"
        }
    }
}

/// Strict parser and HTTP client for `GET /config.json` discovery.
public enum StoreConfigDiscovery {
    private struct WireConfig: Decodable {
        let stores: JSONValue?
        let activeStoreId: JSONValue?
        let defaultStore: JSONValue?
        let uiVersion: String?
        let assetManifestHash: String?
        let basePath: JSONValue?

        private enum CodingKeys: String, CodingKey {
            case stores
            case activeStoreId
            case activeStoreIdSnake = "active_store_id"
            case defaultStore = "default_store"
            case defaultStoreCamel = "defaultStore"
            case uiVersion = "ui_version"
            case assetManifestHash = "asset_manifest_hash"
            case basePath = "base_path"
            case basePathCamel = "basePath"
        }

        init(from decoder: any Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            self.stores = try container.decodeIfPresent(JSONValue.self, forKey: .stores)
            let camelActive = try container.decodeIfPresent(JSONValue.self, forKey: .activeStoreId)
            let snakeActive = try container.decodeIfPresent(JSONValue.self, forKey: .activeStoreIdSnake)
            self.activeStoreId = camelActive ?? snakeActive
            let snakeDefault = try container.decodeIfPresent(JSONValue.self, forKey: .defaultStore)
            let camelDefault = try container.decodeIfPresent(JSONValue.self, forKey: .defaultStoreCamel)
            self.defaultStore = snakeDefault ?? camelDefault
            self.uiVersion = try container.decodeIfPresent(String.self, forKey: .uiVersion)
            self.assetManifestHash = try container.decodeIfPresent(String.self, forKey: .assetManifestHash)
            let snakeBasePath = try container.decodeIfPresent(JSONValue.self, forKey: .basePath)
            let camelBasePath = try container.decodeIfPresent(JSONValue.self, forKey: .basePathCamel)
            self.basePath = snakeBasePath ?? camelBasePath
        }
    }

    /// Parses and validates `GET /config.json`, returning `.legacy` when `stores` is omitted,
    /// `null`, or empty (`[]`), and rejecting malformed, duplicate, or unsafe URLs fail-closed.
    public static func parseConfigJSON(
        _ data: Data,
        relativeTo baseURL: NormalizedServerURL? = nil
    ) throws -> StoreDiscoveryOutcome {
        let rootValue: JSONValue
        do {
            rootValue = try JSONDecoder().decode(JSONValue.self, from: data)
        } catch {
            throw DirectStoreError.invalidConfig("Malformed /config.json payload.")
        }
        guard rootValue.objectValue != nil else {
            throw DirectStoreError.invalidConfig("/config.json root must be a JSON object.")
        }

        let wire: WireConfig
        do {
            wire = try JSONDecoder().decode(WireConfig.self, from: data)
        } catch {
            throw DirectStoreError.invalidConfig("Malformed /config.json fields.")
        }

        guard let rawStoresValue = wire.stores, !rawStoresValue.isNull else {
            return .legacy
        }
        guard let rawStoresArray = rawStoresValue.arrayValue else {
            throw DirectStoreError.invalidConfig("/config.json stores must be an array.")
        }
        if rawStoresArray.isEmpty {
            return .legacy
        }

        let hostBasePath: String?
        if let rawBasePath = wire.basePath, !rawBasePath.isNull {
            guard let bpStr = rawBasePath.stringValue,
                  let normalizedBP = try? NormalizedServerURL.normalizeBasePath(bpStr) else {
                throw DirectStoreError.invalidConfig("/config.json base_path is invalid.")
            }
            if let baseURL, normalizedBP != baseURL.basePath {
                throw DirectStoreError.invalidConfig("/config.json base_path '\(normalizedBP)' mismatches host base path '\(baseURL.basePath)'.")
            }
            hostBasePath = normalizedBP
        } else {
            hostBasePath = baseURL?.basePath
        }

        var seenIds = Set<String>()
        var parsedStores: [StoreEndpointProfile] = []
        parsedStores.reserveCapacity(rawStoresArray.count)

        for rawItem in rawStoresArray {
            guard let entryObj = rawItem.objectValue else {
                throw DirectStoreError.invalidConfig("Each stores[] entry must be an object.")
            }

            guard let id = entryObj["id"]?.stringValue else {
                throw DirectStoreError.invalidConfig("stores[] entry requires string id.")
            }
            do {
                try StoreConnectionPool.validateStoreId(id)
            } catch {
                throw DirectStoreError.invalidConfig("Invalid store id '\(id)'.")
            }
            guard seenIds.insert(id).inserted else {
                throw DirectStoreError.invalidConfig("Duplicate store id '\(id)'.")
            }

            guard let rawURL = entryObj["url"]?.stringValue else {
                throw DirectStoreError.invalidConfig("Store '\(id)' requires string url.")
            }
            let trimmedURL = rawURL.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmedURL.isEmpty else {
                throw DirectStoreError.invalidConfig("Store '\(id)' url must not be empty.")
            }

            let proxied: Bool
            if let rawProxied = entryObj["proxied"], !rawProxied.isNull {
                guard let flag = rawProxied.boolValue else {
                    throw DirectStoreError.invalidConfig("Store '\(id)' proxied must be boolean.")
                }
                proxied = flag
            } else {
                proxied = false
            }

            let entryBasePath: String?
            if let rawEntryBP = (entryObj["base_path"] ?? entryObj["basePath"]), !rawEntryBP.isNull {
                guard let bpStr = rawEntryBP.stringValue,
                      let normalizedBP = try? NormalizedServerURL.normalizeBasePath(bpStr) else {
                    throw DirectStoreError.invalidConfig("Store '\(id)' base_path is invalid.")
                }
                entryBasePath = normalizedBP
            } else {
                entryBasePath = nil
            }

            let resolvedURL = try resolveStoreURL(
                rawURL: trimmedURL,
                storeId: id,
                proxied: proxied,
                entryBasePath: entryBasePath,
                hostBasePath: hostBasePath,
                relativeTo: baseURL
            )

            let label: String?
            if let rawLabel = entryObj["label"], !rawLabel.isNull {
                guard let labelStr = rawLabel.stringValue else {
                    throw DirectStoreError.invalidConfig("Store '\(id)' label must be a string.")
                }
                label = labelStr
            } else {
                label = nil
            }

            let principal: String?
            if let rawPrincipal = entryObj["principal"], !rawPrincipal.isNull {
                guard let pStr = rawPrincipal.stringValue else {
                    throw DirectStoreError.invalidConfig("Store '\(id)' principal must be a string.")
                }
                principal = pStr
            } else {
                principal = nil
            }

            do {
                let profile = try StoreEndpointProfile(
                    id: id,
                    serverURL: resolvedURL,
                    label: label,
                    proxied: proxied,
                    principal: principal
                )
                parsedStores.append(profile)
            } catch {
                throw DirectStoreError.invalidConfig("Invalid profile for store '\(id)': \(error)")
            }
        }

        var preferredStoreId: String?
        if let rawDefault = wire.defaultStore, !rawDefault.isNull {
            guard let defaultStr = rawDefault.stringValue else {
                throw DirectStoreError.invalidConfig("default_store must be a string.")
            }
            preferredStoreId = defaultStr
        }
        if let rawActive = wire.activeStoreId, !rawActive.isNull {
            guard let activeStr = rawActive.stringValue else {
                throw DirectStoreError.invalidConfig("activeStoreId must be a string.")
            }
            preferredStoreId = activeStr
        }
        let resolvedActiveStoreId: String?
        if let candidate = preferredStoreId {
            resolvedActiveStoreId = seenIds.contains(candidate) ? candidate : nil
        } else {
            resolvedActiveStoreId = nil
        }

        return .direct(HostDiscoveryConfig(
            stores: parsedStores,
            activeStoreId: resolvedActiveStoreId,
            uiVersion: wire.uiVersion,
            assetManifestHash: wire.assetManifestHash,
            basePath: hostBasePath
        ))
    }

    /// Fetches `GET <baseURL>/config.json` with an unauthenticated, cookieless, non-redirecting
    /// request. Returns `.legacy` on `404`, `204`, HTML SPA fallback, or empty `stores[]`.
    /// Fails closed on `3xx` redirects, `401`/`403`, `5xx`, or malformed store entries.
    public static func fetch(
        from baseURL: NormalizedServerURL,
        transport: (any StoreHttpTransport)? = nil,
        timeoutSeconds: TimeInterval = StoreHttpProtocol.defaultRequestTimeoutSeconds
    ) async throws -> StoreDiscoveryOutcome {
        guard let configURL = baseURL.endpointURL("/config.json") else {
            throw DirectStoreError.invalidConfig("Malformed /config.json URL.")
        }
        let activeTransport = transport ?? URLSessionStoreTransport()
        let ownsTransport = (transport == nil)
        defer {
            if ownsTransport {
                activeTransport.invalidate()
            }
        }

        var request = URLRequest(
            url: configURL,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: timeoutSeconds
        )
        request.httpMethod = "GET"
        request.httpShouldHandleCookies = false
        request.setValue("application/json", forHTTPHeaderField: "accept")

        let data: Data
        let http: HTTPURLResponse
        do {
            (data, http) = try await activeTransport.data(for: request)
        } catch {
            throw HTTPTransportError.classify(error)
        }

        let status = http.statusCode
        let headers = StoreWire.lowercaseHeaders(http)
        if status == 404 || status == 204 {
            return .legacy
        }
        if (300..<400).contains(status) && status != 304 {
            throw StoreHttpError(
                status: status,
                code: .permissionDenied,
                message: "HTTP redirect refused (\(status)).",
                serverVersion: StoreWire.parseProtocolVersionHeader(headers),
                isRedirect: true
            )
        }
        guard (200..<300).contains(status) else {
            throw StoreHttpError(
                status: status,
                message: "Discovery /config.json returned HTTP \(status).",
                serverVersion: StoreWire.parseProtocolVersionHeader(headers),
                isRedirect: false
            )
        }
        if let contentType = headers["content-type"]?.lowercased(),
           contentType.contains("text/html") {
            return .legacy
        }
        return try parseConfigJSON(data, relativeTo: baseURL)
    }

    private static func resolveStoreURL(
        rawURL: String,
        storeId: String,
        proxied: Bool,
        entryBasePath: String?,
        hostBasePath: String?,
        relativeTo baseURL: NormalizedServerURL?
    ) throws -> NormalizedServerURL {
        if rawURL.hasPrefix("/") {
            guard proxied, let baseURL else {
                throw DirectStoreError.invalidConfig(
                    "Store '\(storeId)' relative URL is allowed only for proxied '/stores/\(storeId)'."
                )
            }
            if let entryBasePath, let hostBasePath, entryBasePath != hostBasePath {
                throw DirectStoreError.invalidConfig(
                    "Store '\(storeId)' base_path '\(entryBasePath)' conflicts with host base_path '\(hostBasePath)'."
                )
            }
            let effectiveBasePath = entryBasePath ?? hostBasePath ?? baseURL.basePath
            guard let resolvedMount = canonicalProxyMount(rawURL, storeId: storeId, basePath: effectiveBasePath),
                  let combined = URL(string: "\(baseURL.origin.serialized)\(resolvedMount)") else {
                throw DirectStoreError.invalidConfig(
                    "Store '\(storeId)' relative URL is allowed only for proxied '/stores/\(storeId)'."
                )
            }
            do {
                return try NormalizedServerURL.parse(combined.absoluteString, requireExplicitScheme: true)
            } catch {
                throw DirectStoreError.invalidConfig("Store '\(storeId)' URL invalid: \(error)")
            }
        }
        do {
            let parsed = try NormalizedServerURL.parse(rawURL, requireExplicitScheme: true)
            if let entryBasePath, !entryBasePath.isEmpty {
                if parsed.basePath.isEmpty {
                    return try NormalizedServerURL.parse(
                        "\(parsed.origin.serialized)\(entryBasePath)",
                        requireExplicitScheme: true
                    )
                }
                if parsed.basePath != entryBasePath {
                    throw DirectStoreError.invalidConfig(
                        "Store '\(storeId)' base_path '\(entryBasePath)' conflicts with URL path '\(parsed.basePath)'."
                    )
                }
            }
            return parsed
        } catch let err as DirectStoreError {
            throw err
        } catch {
            throw DirectStoreError.invalidConfig("Store '\(storeId)' URL rejected: \(error)")
        }
    }

    private static func canonicalProxyMount(
        _ rawURL: String,
        storeId: String,
        basePath: String
    ) -> String? {
        var trimmed = rawURL
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        let unprefixed = "/stores/\(storeId)"
        if trimmed == unprefixed {
            return basePath.isEmpty ? unprefixed : "\(basePath)\(unprefixed)"
        }
        if !basePath.isEmpty && trimmed == "\(basePath)\(unprefixed)" {
            return trimmed
        }
        return nil
    }
}

// MARK: - Per-Store Durable Sync Cursor, Outbox & Profiles

/// Persisted SSE cursor & epoch metadata strictly scoped to a single `storeId`.
public struct StoreSyncCursor: Codable, Equatable, Sendable {
    public var lastEventId: String?
    public var storeUid: String?
    public var schemaVersion: UInt64?
    public var revEpoch: String?
    public var headSeq: UInt64?

    public init(
        lastEventId: String? = nil,
        storeUid: String? = nil,
        schemaVersion: UInt64? = nil,
        revEpoch: String? = nil,
        headSeq: UInt64? = nil
    ) {
        self.lastEventId = lastEventId
        self.storeUid = storeUid
        self.schemaVersion = schemaVersion
        self.revEpoch = revEpoch
        self.headSeq = headSeq
    }
}

/// Abstract per-`storeId` SSE cursor persistence store.
public protocol StoreSyncStateStore: Sendable {
    func loadCursor(storeId: String) throws -> StoreSyncCursor?
    func saveCursor(_ cursor: StoreSyncCursor, storeId: String) throws
    func deleteCursor(storeId: String) throws
    func deleteAllCursors() throws
}

/// In-memory `StoreSyncStateStore` for unit tests and ephemeral sessions.
public final class InMemoryStoreSyncStateStore: StoreSyncStateStore, @unchecked Sendable {
    private let lock = NSLock()
    private var cursors: [String: StoreSyncCursor] = [:]

    public init() {}

    public func loadCursor(storeId: String) throws -> StoreSyncCursor? {
        try StoreConnectionPool.validateStoreId(storeId)
        return lock.withLock { cursors[storeId] }
    }

    public func saveCursor(_ cursor: StoreSyncCursor, storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        if let lastId = cursor.lastEventId, !lastId.isEmpty {
            _ = try StoreWire.validateVisibleASCIIHeader(lastId, name: StoreHttpProtocol.lastEventIdHeader)
        }
        lock.withLock { cursors[storeId] = cursor }
    }

    public func deleteCursor(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        lock.withLock { _ = cursors.removeValue(forKey: storeId) }
    }

    public func deleteAllCursors() throws {
        lock.withLock { cursors.removeAll(keepingCapacity: false) }
    }
}

/// `UserDefaults`-backed per-`storeId` SSE sync cursor store (zero secret material).
public final class UserDefaultsStoreSyncStateStore: StoreSyncStateStore, @unchecked Sendable {
    private let lock = NSLock()
    private let defaults: UserDefaults
    private let keyPrefix: String

    public init(
        defaults: UserDefaults = .standard,
        keyPrefix: String = "imp.direct_store.sync.v1"
    ) {
        self.defaults = defaults
        self.keyPrefix = keyPrefix
    }

    private var indexKey: String { "\(keyPrefix).__ids" }
    private func entryKey(for storeId: String) -> String { "\(keyPrefix).\(storeId)" }

    public func loadCursor(storeId: String) throws -> StoreSyncCursor? {
        try StoreConnectionPool.validateStoreId(storeId)
        let data = lock.withLock { defaults.data(forKey: entryKey(for: storeId)) }
        guard let data else { return nil }
        do {
            return try JSONDecoder().decode(StoreSyncCursor.self, from: data)
        } catch {
            throw DirectStoreError.storageFailed("Failed to decode sync cursor for '\(storeId)': \(error)")
        }
    }

    public func saveCursor(_ cursor: StoreSyncCursor, storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        if let lastId = cursor.lastEventId, !lastId.isEmpty {
            _ = try StoreWire.validateVisibleASCIIHeader(lastId, name: StoreHttpProtocol.lastEventIdHeader)
        }
        let data = try StoreWire.encode(cursor)
        lock.withLock {
            defaults.set(data, forKey: entryKey(for: storeId))
            var ids = Set(defaults.stringArray(forKey: indexKey) ?? [])
            if ids.insert(storeId).inserted {
                defaults.set(Array(ids).sorted(), forKey: indexKey)
            }
        }
    }

    public func deleteCursor(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        lock.withLock {
            defaults.removeObject(forKey: entryKey(for: storeId))
            var ids = Set(defaults.stringArray(forKey: indexKey) ?? [])
            if ids.remove(storeId) != nil {
                defaults.set(Array(ids).sorted(), forKey: indexKey)
            }
        }
    }

    public func deleteAllCursors() throws {
        lock.withLock {
            let ids = defaults.stringArray(forKey: indexKey) ?? []
            for id in ids {
                defaults.removeObject(forKey: entryKey(for: id))
            }
            defaults.removeObject(forKey: indexKey)
        }
    }
}

/// Queued offline commit entry with stable lowercase UUIDv4 `clientOpId` for idempotent replay.
public struct PendingStoreMutation: Codable, Equatable, Sendable {
    public let clientOpId: String
    public let storeId: String
    public let preconditions: [JSONValue]
    public let ops: [JSONValue]
    public let provenance: CommitProvenance?
    public let callerPrivilege: CommitPrivilege?
    public let createdAtMs: Int64
    public var attemptCount: Int

    public init(
        clientOpId: String = UUID().uuidString.lowercased(),
        storeId: String,
        preconditions: [JSONValue] = [],
        ops: [JSONValue],
        provenance: CommitProvenance? = nil,
        callerPrivilege: CommitPrivilege? = nil,
        createdAtMs: Int64,
        attemptCount: Int = 0
    ) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        guard let parsedOp = Identifiers.parsePairingId(clientOpId) else {
            throw DirectStoreError.invalidClientOpId(clientOpId)
        }
        guard !ops.isEmpty else {
            throw DirectStoreError.invalidConfig("Mutation ops must not be empty.")
        }
        self.clientOpId = parsedOp.canonical
        self.storeId = storeId
        self.preconditions = preconditions
        self.ops = ops
        self.provenance = provenance
        self.callerPrivilege = callerPrivilege
        self.createdAtMs = createdAtMs
        self.attemptCount = max(0, attemptCount)
    }

    public func toCommitRequest() -> CommitRequest {
        CommitRequest(
            ops: ops,
            preconditions: preconditions,
            clientOpId: clientOpId,
            provenance: provenance,
            callerPrivilege: callerPrivilege
        )
    }
}

/// Abstract per-`storeId` offline mutation outbox store.
public protocol StoreOfflineOutboxStore: Sendable {
    func loadOutbox(storeId: String) throws -> [PendingStoreMutation]
    func saveOutbox(_ items: [PendingStoreMutation], storeId: String) throws
    func deleteOutbox(storeId: String) throws
    func deleteAllOutboxes() throws
}

/// In-memory `StoreOfflineOutboxStore` for unit tests and ephemeral sessions.
public final class InMemoryStoreOfflineOutboxStore: StoreOfflineOutboxStore, @unchecked Sendable {
    private let lock = NSLock()
    private var queues: [String: [PendingStoreMutation]] = [:]

    public init() {}

    public func loadOutbox(storeId: String) throws -> [PendingStoreMutation] {
        try StoreConnectionPool.validateStoreId(storeId)
        return lock.withLock { queues[storeId] ?? [] }
    }

    public func saveOutbox(_ items: [PendingStoreMutation], storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        for item in items where item.storeId != storeId {
            throw DirectStoreError.invalidConfig("Outbox item storeId mismatch.")
        }
        lock.withLock {
            if items.isEmpty {
                queues.removeValue(forKey: storeId)
            } else {
                queues[storeId] = items
            }
        }
    }

    public func deleteOutbox(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        lock.withLock { _ = queues.removeValue(forKey: storeId) }
    }

    public func deleteAllOutboxes() throws {
        lock.withLock { queues.removeAll(keepingCapacity: false) }
    }
}

/// File-backed atomic per-`storeId` offline mutation outbox store.
public final class FileStoreOfflineOutboxStore: StoreOfflineOutboxStore, @unchecked Sendable {
    private let lock = NSLock()
    private let directoryURL: URL

    public init(directoryURL: URL) {
        self.directoryURL = directoryURL
    }

    private func fileURL(for storeId: String) -> URL {
        directoryURL.appendingPathComponent("\(storeId).json", isDirectory: false)
    }

    public func loadOutbox(storeId: String) throws -> [PendingStoreMutation] {
        try StoreConnectionPool.validateStoreId(storeId)
        let target = fileURL(for: storeId)
        return try lock.withLock {
            guard FileManager.default.fileExists(atPath: target.path) else {
                return []
            }
            let data: Data
            do {
                data = try Data(contentsOf: target)
            } catch {
                throw DirectStoreError.storageFailed("Failed to read outbox for '\(storeId)': \(error)")
            }
            do {
                let items = try JSONDecoder().decode([PendingStoreMutation].self, from: data)
                for item in items {
                    guard item.storeId == storeId, Identifiers.isUUIDv4(item.clientOpId) else {
                        throw DirectStoreError.storageFailed("Corrupt outbox entry for '\(storeId)'.")
                    }
                }
                return items
            } catch let err as DirectStoreError {
                throw err
            } catch {
                throw DirectStoreError.storageFailed("Failed to decode outbox for '\(storeId)': \(error)")
            }
        }
    }

    public func saveOutbox(_ items: [PendingStoreMutation], storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        for item in items where item.storeId != storeId {
            throw DirectStoreError.invalidConfig("Outbox item storeId mismatch.")
        }
        if items.isEmpty {
            try deleteOutbox(storeId: storeId)
            return
        }
        let data = try StoreWire.encode(items)
        let target = fileURL(for: storeId)
        try lock.withLock {
            do {
                try FileManager.default.createDirectory(at: directoryURL, withIntermediateDirectories: true)
                #if os(iOS) || os(tvOS) || os(watchOS)
                try data.write(to: target, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
                #else
                try data.write(to: target, options: [.atomic])
                #endif
                try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: target.path)
            } catch {
                throw DirectStoreError.storageFailed("Failed to write outbox for '\(storeId)': \(error)")
            }
        }
    }

    public func deleteOutbox(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        let target = fileURL(for: storeId)
        try lock.withLock {
            if FileManager.default.fileExists(atPath: target.path) {
                do {
                    try FileManager.default.removeItem(at: target)
                } catch {
                    throw DirectStoreError.storageFailed("Failed to remove outbox for '\(storeId)': \(error)")
                }
            }
        }
    }

    public func deleteAllOutboxes() throws {
        try lock.withLock {
            guard FileManager.default.fileExists(atPath: directoryURL.path) else {
                return
            }
            do {
                let contents = try FileManager.default.contentsOfDirectory(at: directoryURL, includingPropertiesForKeys: nil)
                for url in contents where url.pathExtension == "json" {
                    try FileManager.default.removeItem(at: url)
                }
            } catch {
                throw DirectStoreError.storageFailed("Failed to clear outboxes: \(error)")
            }
        }
    }
}

/// Non-secret saved multi-store configuration profile list (Tier 2 metadata only; zero tokens).
public struct SavedDirectStoreProfiles: Equatable, Sendable {
    public var activeStoreId: String?
    public var stores: [StoreEndpointProfile]

    public init(activeStoreId: String? = nil, stores: [StoreEndpointProfile] = []) {
        self.activeStoreId = activeStoreId
        self.stores = stores
    }
}

/// Abstract persistence interface for non-secret multi-store profiles.
public protocol StoreProfileStore: Sendable {
    func loadProfiles() throws -> SavedDirectStoreProfiles?
    func saveProfiles(_ profiles: SavedDirectStoreProfiles) throws
    func clearProfiles() throws
}

/// In-memory `StoreProfileStore` for tests and ephemeral sessions.
public final class InMemoryStoreProfileStore: StoreProfileStore, @unchecked Sendable {
    private let lock = NSLock()
    private var stored: SavedDirectStoreProfiles?

    public init() {}

    public func loadProfiles() throws -> SavedDirectStoreProfiles? {
        lock.withLock { stored }
    }

    public func saveProfiles(_ profiles: SavedDirectStoreProfiles) throws {
        lock.withLock { stored = profiles }
    }

    public func clearProfiles() throws {
        lock.withLock { stored = nil }
    }
}

/// `UserDefaults`-backed Tier 2 multi-store profile store (strictly non-secret; zero tokens).
public final class UserDefaultsStoreProfileStore: StoreProfileStore, @unchecked Sendable {
    private struct WireProfile: Codable {
        let id: String
        let baseURL: String
        let label: String?
        let proxied: Bool
        let principal: String?
    }

    private struct WireProfiles: Codable {
        let activeStoreId: String?
        let stores: [WireProfile]
    }

    private let lock = NSLock()
    private let defaults: UserDefaults
    private let key: String

    public init(
        defaults: UserDefaults = .standard,
        key: String = "imp.direct_store.profiles.v1"
    ) {
        self.defaults = defaults
        self.key = key
    }

    public func loadProfiles() throws -> SavedDirectStoreProfiles? {
        let data = lock.withLock { defaults.data(forKey: key) }
        guard let data else { return nil }
        do {
            let wire = try JSONDecoder().decode(WireProfiles.self, from: data)
            var seen = Set<String>()
            var profiles: [StoreEndpointProfile] = []
            profiles.reserveCapacity(wire.stores.count)
            for item in wire.stores {
                let profile = try StoreEndpointProfile(
                    id: item.id,
                    baseURL: item.baseURL,
                    label: item.label,
                    proxied: item.proxied,
                    principal: item.principal
                )
                guard seen.insert(profile.id).inserted else {
                    throw DirectStoreError.invalidConfig("Duplicate saved store id '\(profile.id)'.")
                }
                profiles.append(profile)
            }
            let active = wire.activeStoreId.flatMap { seen.contains($0) ? $0 : nil }
            return SavedDirectStoreProfiles(activeStoreId: active, stores: profiles)
        } catch let err as DirectStoreError {
            throw err
        } catch {
            throw DirectStoreError.storageFailed("Failed to decode saved Store profiles: \(error)")
        }
    }

    public func saveProfiles(_ profiles: SavedDirectStoreProfiles) throws {
        let wire = WireProfiles(
            activeStoreId: profiles.activeStoreId,
            stores: profiles.stores.map {
                WireProfile(
                    id: $0.id,
                    baseURL: $0.baseURL,
                    label: $0.label,
                    proxied: $0.proxied,
                    principal: $0.principal
                )
            }
        )
        let data = try StoreWire.encode(wire)
        lock.withLock {
            defaults.set(data, forKey: key)
        }
    }

    public func clearProfiles() throws {
        lock.withLock {
            defaults.removeObject(forKey: key)
        }
    }
}

// MARK: - Session State & Outcomes

/// Auth gate status for one Store in `DirectStoreSessionManager`.
public enum StoreAuthStatus: Equatable, Sendable {
    case unauthenticated
    case authenticated
    case authRequired(status: Int, code: StoreErrorCode, message: String)
    case upgradeRequired(serverVersion: UInt32?)

    public var isBlocked: Bool {
        switch self {
        case .authRequired, .upgradeRequired:
            return true
        case .unauthenticated, .authenticated:
            return false
        }
    }
}

/// Live SSE connection lifecycle phase for one Store.
public enum StoreConnectionPhase: String, Equatable, Sendable {
    case idle
    case connecting
    case live
    case reconnecting
    case paused
    case offline
    case authRequired
    case upgradeRequired
}

/// Result of `DirectStoreSessionManager.enqueueOrCommit`.
public enum DirectCommitOutcome: Equatable, Sendable {
    case committed(storeId: String, response: CommitResponse)
    case queued(storeId: String, clientOpId: String, queueDepth: Int)
    case authRequired(storeId: String, clientOpId: String, status: Int, code: StoreErrorCode, message: String)
    case rejected(storeId: String, clientOpId: String, error: StoreHttpError)
}

/// Lifecycle and sync events emitted by `DirectStoreSessionManager`.
public enum DirectStoreSessionEvent: Equatable, Sendable {
    case modeChanged(TransportMode)
    case activeStoreChanged(storeId: String?, previousStoreId: String?)
    case connectionPhaseChanged(storeId: String, phase: StoreConnectionPhase)
    case storeHello(storeId: String, payload: SseHelloPayload)
    case storeEvent(storeId: String, event: StoreEvent, lastEventId: String)
    case resyncRequired(storeId: String, reason: ResyncReason, payload: SseResyncPayload?)
    case outboxFlushed(storeId: String, clientOpId: String, response: CommitResponse)
    case mutationRejected(storeId: String, clientOpId: String, error: StoreHttpError)
    case authRequired(storeId: String, status: Int, code: StoreErrorCode, message: String)
    case upgradeRequired(storeId: String, serverVersion: UInt32?)
    case streamError(storeId: String, message: String, fatal: Bool)
}

/// Immutable diagnostic snapshot for one registered Store (zero secret tokens).
public struct StoreSessionSnapshot: Equatable, Sendable {
    public let profile: StoreEndpointProfile
    public let authStatus: StoreAuthStatus
    public let connectionPhase: StoreConnectionPhase
    public let cursor: StoreSyncCursor?
    public let queuedOutboxCount: Int
    public let cachedSnapshotCount: Int
    public let hasToken: Bool
}

// MARK: - DirectStoreSessionManager

/// Actor coordinating multi-store `/config.json` discovery, active-store switching with zero
/// cross-store bleed, iOS background/foreground SSE `Last-Event-ID` suspend/resume, FIFO
/// `client_op_id` offline mutation replay, fail-closed `401`/`403` handling, and legacy fallback.
public actor DirectStoreSessionManager {
    private struct OrderedSnapshotCache: Sendable {
        static let defaultCapacity = StoreHttpProtocol.defaultMaxCacheEntries // 128

        private var storage: [String: JSONValue] = [:]
        private var order: [String] = []
        let capacity: Int

        init(capacity: Int = OrderedSnapshotCache.defaultCapacity) {
            self.capacity = max(1, capacity)
        }

        var count: Int { storage.count }

        mutating func get(_ key: String) -> JSONValue? {
            guard let value = storage[key] else { return nil }
            touch(key)
            return value
        }

        mutating func set(_ value: JSONValue, forKey key: String) {
            let isNew = storage[key] == nil
            storage[key] = value
            touch(key)
            if isNew && order.count > capacity {
                let evicted = order.removeFirst()
                storage.removeValue(forKey: evicted)
            }
        }

        mutating func removeAll() {
            storage.removeAll(keepingCapacity: false)
            order.removeAll(keepingCapacity: false)
        }

        private mutating func touch(_ key: String) {
            if let idx = order.firstIndex(of: key) {
                order.remove(at: idx)
            }
            order.append(key)
        }
    }

    private enum StreamCallbackPayload: Sendable {
        case opened
        case hello(SseHelloPayload)
        case event(StoreEvent, String)
        case resync(ResyncReason, SseResyncPayload)
        case heartbeat(SseHeartbeatPayload)
        case error(any Error, Bool)
    }

    private struct StoreSlot {
        var profile: StoreEndpointProfile
        var authStatus: StoreAuthStatus
        var connectionPhase: StoreConnectionPhase
        var snapshots = OrderedSnapshotCache()
        var activeStream: StoreEventStream?
        var activeStreamToken: UUID?
        var activeStreamContinuation: AsyncStream<StreamCallbackPayload>.Continuation?
        var activeStreamDrainTask: Task<Void, Never>?
        var streamGeneration: UInt64 = 0
        var authGeneration: UInt64 = 0
        var activeFlushTask: Task<[String: DirectCommitOutcome], Never>?
        var activeFlushToken: UUID?
        var flushNeedsRerun = false
        var didResync410OnCurrentRun = false
    }

    public let pool: StoreConnectionPool
    private let syncStateStore: any StoreSyncStateStore
    private let outboxStore: any StoreOfflineOutboxStore
    private let profileStore: (any StoreProfileStore)?
    private let clientOptionsTemplate: (NormalizedServerURL, StoreAuth, String?) -> StoreHttpClientOptions
    private let discoveryTransport: (any StoreHttpTransport)?
    private let nowMs: @Sendable () -> Int64
    private let onEventCallback: (@Sendable (DirectStoreSessionEvent) -> Void)?

    private var currentMode: TransportMode = .legacy
    private var slots: [String: StoreSlot] = [:]
    private var orderedStoreIds: [String] = []
    private var currentActiveStoreId: String?
    private var isForeground = true
    private var isOnline = true

    public init(
        tokenStore: any StoreTokenStore = InMemoryStoreTokenStore(),
        syncStateStore: any StoreSyncStateStore = InMemoryStoreSyncStateStore(),
        outboxStore: any StoreOfflineOutboxStore = InMemoryStoreOfflineOutboxStore(),
        profileStore: (any StoreProfileStore)? = nil,
        transportFactory: @escaping @Sendable (String) -> any StoreHttpTransport = { _ in
            URLSessionStoreTransport()
        },
        discoveryTransport: (any StoreHttpTransport)? = nil,
        clientOptionsCustomizer: (@Sendable (inout StoreHttpClientOptions) -> Void)? = nil,
        nowMs: (@Sendable () -> Int64)? = nil,
        onEvent: (@Sendable (DirectStoreSessionEvent) -> Void)? = nil
    ) {
        self.pool = StoreConnectionPool(tokenStore: tokenStore, transportFactory: transportFactory)
        self.syncStateStore = syncStateStore
        self.outboxStore = outboxStore
        self.profileStore = profileStore
        self.discoveryTransport = discoveryTransport
        self.nowMs = nowMs ?? { Int64(Date().timeIntervalSince1970 * 1_000.0) }
        self.onEventCallback = onEvent
        self.clientOptionsTemplate = { serverURL, auth, principal in
            var opts = StoreHttpClientOptions(
                serverURL: serverURL,
                auth: auth,
                principal: principal
            )
            clientOptionsCustomizer?(&opts)
            return opts
        }
    }

    // MARK: - Introspection

    public var mode: TransportMode { currentMode }
    public var activeStoreId: String? { currentActiveStoreId }
    public var storeIds: [String] { orderedStoreIds }

    public func profiles() -> [StoreEndpointProfile] {
        orderedStoreIds.compactMap { slots[$0]?.profile }
    }

    public func snapshot(for storeId: String) async throws -> StoreSessionSnapshot? {
        try StoreConnectionPool.validateStoreId(storeId)
        guard let slot = slots[storeId] else { return nil }
        let cursor = try syncStateStore.loadCursor(storeId: storeId)
        let outbox = try outboxStore.loadOutbox(storeId: storeId)
        let hasToken = await pool.client(for: storeId)?.hasToken ?? false
        return StoreSessionSnapshot(
            profile: slot.profile,
            authStatus: slot.authStatus,
            connectionPhase: slot.connectionPhase,
            cursor: cursor,
            queuedOutboxCount: outbox.count,
            cachedSnapshotCount: slot.snapshots.count,
            hasToken: hasToken
        )
    }

    public func cachedSnapshot(key: String, storeId: String? = nil) throws -> JSONValue? {
        let targetId = try resolveStoreId(storeId)
        return slots[targetId]?.snapshots.get(key)
    }

    public func setCachedSnapshot(_ value: JSONValue, key: String, storeId: String? = nil) throws {
        let targetId = try resolveStoreId(storeId)
        slots[targetId]?.snapshots.set(value, forKey: key)
    }

    // MARK: - Discovery & Configuration

    /// Discovers `stores[]` from `GET <baseURL>/config.json`.
    /// Falls back cleanly to `.legacy` when `/config.json` is absent (`404`/`204`), HTML, or empty.
    /// Restricts `defaultAuth` strictly to stores sharing `baseURL.origin` and never reuses a stored
    /// token when a `storeId` was repointed to a different `serverURL`.
    @discardableResult
    public func discoverAndConfigure(
        from baseURL: NormalizedServerURL,
        authByStoreId: [String: StoreAuth] = [:],
        defaultAuth: StoreAuth = .none,
        persistTokens: Bool = true,
        openStreamIfActive: Bool = true
    ) async throws -> StoreDiscoveryOutcome {
        let outcome = try await StoreConfigDiscovery.fetch(
            from: baseURL,
            transport: discoveryTransport
        )
        switch outcome {
        case .legacy:
            await switchToLegacyMode()
            return .legacy
        case let .direct(config):
            // Never forward `defaultAuth` across origins: only same-origin discovered stores
            // inherit `defaultAuth` unless explicit per-store auth is provided.
            var scopedAuthByStoreId = authByStoreId
            if case .bearer = defaultAuth {
                for profile in config.stores where scopedAuthByStoreId[profile.id] == nil {
                    if profile.serverURL.origin == baseURL.origin {
                        scopedAuthByStoreId[profile.id] = defaultAuth
                    }
                }
            }
            try await configureProfilesInternal(
                config.stores,
                activeStoreId: config.activeStoreId,
                authByStoreId: scopedAuthByStoreId,
                defaultAuth: .none,
                allowStoredTokenWithoutSavedProfile: false,
                persistTokens: persistTokens,
                openStreamIfActive: openStreamIfActive
            )
            return .direct(config)
        }
    }

    /// Configures `1..N` explicit Store profiles directly without requiring `/config.json`.
    public func configureExplicitProfiles(
        _ profiles: [StoreEndpointProfile],
        activeStoreId requestedActiveId: String? = nil,
        authByStoreId: [String: StoreAuth] = [:],
        defaultAuth: StoreAuth = .none,
        persistTokens: Bool = true,
        openStreamIfActive: Bool = true
    ) async throws {
        try await configureProfilesInternal(
            profiles,
            activeStoreId: requestedActiveId,
            authByStoreId: authByStoreId,
            defaultAuth: defaultAuth,
            allowStoredTokenWithoutSavedProfile: profileStore == nil,
            persistTokens: persistTokens,
            openStreamIfActive: openStreamIfActive
        )
    }

    private func configureProfilesInternal(
        _ profiles: [StoreEndpointProfile],
        activeStoreId requestedActiveId: String?,
        authByStoreId: [String: StoreAuth],
        defaultAuth: StoreAuth,
        allowStoredTokenWithoutSavedProfile: Bool,
        persistTokens: Bool,
        openStreamIfActive: Bool
    ) async throws {
        guard !profiles.isEmpty else {
            await switchToLegacyMode()
            return
        }

        var seen = Set<String>()
        for profile in profiles {
            guard seen.insert(profile.id).inserted else {
                throw DirectStoreError.invalidConfig("Duplicate store id '\(profile.id)'.")
            }
        }

        // Capture prior known profiles from both saved disk profiles and in-memory slots before
        // tearing anything down so URL/principal repointing is detected reliably across restarts.
        var priorProfilesById: [String: StoreEndpointProfile] = [:]
        if let saved = try profileStore?.loadProfiles() {
            for savedProfile in saved.stores {
                priorProfilesById[savedProfile.id] = savedProfile
            }
        }
        for (id, slot) in slots {
            priorProfilesById[id] = slot.profile
        }

        // Tear down any previous active streams and flush tasks before reconfiguring.
        let prevActive = currentActiveStoreId
        for id in orderedStoreIds {
            await teardownActiveStream(for: id, persistCursor: true)
            cancelFlushTask(for: id)
        }

        // Unregister stores no longer in the new configuration and wipe their durable state.
        let removedIds = Set(priorProfilesById.keys).union(orderedStoreIds).subtracting(seen)
        var cleanupErr: (any Error)?
        for id in removedIds {
            if let wipeErr = await wipeDurableStoreState(for: id), cleanupErr == nil {
                cleanupErr = wipeErr
            }
            slots.removeValue(forKey: id)
        }

        var nextSlots: [String: StoreSlot] = [:]
        var nextOrder: [String] = []
        nextOrder.reserveCapacity(profiles.count)

        for profile in profiles {
            let priorProfile = priorProfilesById[profile.id]
            let urlChanged = priorProfile != nil && priorProfile?.serverURL != profile.serverURL
            let principalChanged = priorProfile != nil && priorProfile?.principal != profile.principal
            let canReuseStoredToken: Bool
            if let priorProfile {
                canReuseStoredToken = priorProfile.serverURL == profile.serverURL
            } else {
                canReuseStoredToken = allowStoredTokenWithoutSavedProfile
            }

            if urlChanged {
                // Prevent a repointed storeId from inheriting the previous endpoint's
                // Keychain token, SSE cursor, or offline outbox.
                if let wipeErr = await wipeDurableStoreState(for: profile.id), cleanupErr == nil {
                    cleanupErr = wipeErr
                }
            } else if !canReuseStoredToken && priorProfile == nil && authByStoreId[profile.id] == nil {
                // In discovery without a prior matching profile, wipe any orphan token/cursor/outbox
                // (e.g. from an earlier .direct -> .legacy -> .direct cycle).
                if let wipeErr = await wipeDurableStoreState(for: profile.id), cleanupErr == nil {
                    cleanupErr = wipeErr
                }
            }

            let options = clientOptionsTemplate(profile.serverURL, defaultAuth, profile.principal)
            let authStatus: StoreAuthStatus
            if let explicitAuth = authByStoreId[profile.id] {
                var explicitOpts = options
                explicitOpts.auth = explicitAuth
                try await pool.register(
                    storeId: profile.id,
                    options: explicitOpts,
                    persistToken: persistTokens
                )
                if case .bearer = explicitAuth {
                    authStatus = .authenticated
                } else {
                    authStatus = .unauthenticated
                }
            } else if canReuseStoredToken {
                // Reuse stored Keychain token only when endpoint URL matches prior registration.
                do {
                    _ = try await pool.registerFromStoredToken(storeId: profile.id, options: options)
                    authStatus = .authenticated
                } catch StoreClientError.missingStoredToken {
                    try await pool.register(
                        storeId: profile.id,
                        options: options,
                        persistToken: persistTokens
                    )
                    if case .bearer = defaultAuth {
                        authStatus = .authenticated
                    } else {
                        authStatus = .unauthenticated
                    }
                }
            } else {
                try await pool.register(
                    storeId: profile.id,
                    options: options,
                    persistToken: persistTokens
                )
                if case .bearer = defaultAuth {
                    authStatus = .authenticated
                } else {
                    authStatus = .unauthenticated
                }
            }

            let priorSnapshots = (!urlChanged && !principalChanged && canReuseStoredToken)
                ? (slots[profile.id]?.snapshots ?? OrderedSnapshotCache())
                : OrderedSnapshotCache()
            var slot = StoreSlot(
                profile: profile,
                authStatus: authStatus,
                connectionPhase: isOnline ? .idle : .offline
            )
            slot.snapshots = priorSnapshots
            slot.authGeneration = (slots[profile.id]?.authGeneration ?? 0) &+ 1
            nextSlots[profile.id] = slot
            nextOrder.append(profile.id)
        }

        slots = nextSlots
        orderedStoreIds = nextOrder

        let chosenActive: String?
        if let requestedActiveId, nextSlots[requestedActiveId] != nil {
            chosenActive = requestedActiveId
        } else if let prevActive, nextSlots[prevActive] != nil {
            chosenActive = prevActive
        } else {
            chosenActive = nextOrder.first
        }

        currentActiveStoreId = chosenActive
        currentMode = .direct

        do {
            try persistCurrentProfiles()
        } catch {
            cleanupErr = cleanupErr ?? error
        }
        emit(.modeChanged(.direct))
        if chosenActive != prevActive {
            emit(.activeStoreChanged(storeId: chosenActive, previousStoreId: prevActive))
        }

        if let cleanupErr {
            throw cleanupErr
        }

        if openStreamIfActive, let active = chosenActive, isForeground, isOnline, !isAuthBlocked(active) {
            await openStreamForActiveStore(active)
            scheduleFlush(for: active)
        }
    }

    /// Restores previously saved multi-store profiles and stored tokens from `profileStore` + `tokenStore`.
    @discardableResult
    public func restoreSavedProfiles(openStreamIfActive: Bool = true) async throws -> Bool {
        guard let saved = try profileStore?.loadProfiles(), !saved.stores.isEmpty else {
            await switchToLegacyMode()
            return false
        }
        try await configureExplicitProfiles(
            saved.stores,
            activeStoreId: saved.activeStoreId,
            authByStoreId: [:],
            defaultAuth: .none,
            persistTokens: true,
            openStreamIfActive: openStreamIfActive
        )
        return true
    }

    /// Switches cleanly back to legacy monolith mode, closing any direct SSE streams and clearing
    /// active direct-store slots and saved direct-store profiles so relaunch stays in legacy mode.
    public func switchToLegacyMode() async {
        let prevActive = currentActiveStoreId
        for id in orderedStoreIds {
            await teardownActiveStream(for: id, persistCursor: true)
            cancelFlushTask(for: id)
        }
        slots.removeAll(keepingCapacity: false)
        orderedStoreIds.removeAll(keepingCapacity: false)
        currentActiveStoreId = nil
        let changed = currentMode != .legacy
        currentMode = .legacy
        _ = try? await pool.clearAll()
        try? profileStore?.clearProfiles()
        if prevActive != nil {
            emit(.activeStoreChanged(storeId: nil, previousStoreId: prevActive))
        }
        if changed {
            emit(.modeChanged(.legacy))
        }
    }

    // MARK: - Multi-Store Switching & Credential Rotation

    /// Switches the active Store cleanly with zero cross-store `Last-Event-ID`, ETag,
    /// cached snapshot, outbox, or credential bleed.
    public func switchStore(
        to targetStoreId: String,
        auth: StoreAuth? = nil,
        persistToken: Bool = true,
        openStreamIfForeground: Bool = true
    ) async throws {
        try StoreConnectionPool.validateStoreId(targetStoreId)
        guard slots[targetStoreId] != nil else {
            throw DirectStoreError.unknownStore(targetStoreId)
        }

        let previousStoreId = currentActiveStoreId
        if let previousStoreId, previousStoreId != targetStoreId {
            await teardownActiveStream(for: previousStoreId, persistCursor: true)
            cancelFlushTask(for: previousStoreId)
            if slots[previousStoreId]?.authStatus.isBlocked != true {
                setPhase(.paused, for: previousStoreId)
            }
        }

        if let auth {
            try await applyAuth(auth, for: targetStoreId, persistToken: persistToken)
        }

        currentActiveStoreId = targetStoreId
        currentMode = .direct
        try persistCurrentProfiles()
        emit(.activeStoreChanged(storeId: targetStoreId, previousStoreId: previousStoreId))

        if openStreamIfForeground, isForeground, isOnline, !isAuthBlocked(targetStoreId) {
            await openStreamForActiveStore(targetStoreId)
            scheduleFlush(for: targetStoreId)
        }
    }

    /// Updates a Store's Bearer token after re-auth, clears `.authRequired`, invalidates stale
    /// snapshots, reopens SSE if active, and replays queued offline mutations with their preserved
    /// `client_op_id`s.
    public func provideToken(
        _ token: String,
        for storeId: String,
        persistToken: Bool = true
    ) async throws {
        try StoreConnectionPool.validateStoreId(storeId)
        guard slots[storeId] != nil else {
            throw DirectStoreError.unknownStore(storeId)
        }
        cancelFlushTask(for: storeId)
        slots[storeId]?.snapshots.removeAll()
        slots[storeId]?.authGeneration &+= 1
        try await pool.setToken(token, for: storeId, persistToken: persistToken)
        slots[storeId]?.authStatus = .authenticated
        slots[storeId]?.didResync410OnCurrentRun = false
        setPhase(isOnline ? .idle : .offline, for: storeId)

        if currentMode == .direct, currentActiveStoreId == storeId, isForeground, isOnline {
            await openStreamForActiveStore(storeId)
            await flushOutbox(for: storeId)
        }
    }

    /// Wipes one Store's Keychain/stored token, ETag cache, SSE stream, cursor, outbox,
    /// and snapshot cache without touching any other Store.
    public func clearStore(_ storeId: String) async throws {
        try StoreConnectionPool.validateStoreId(storeId)
        await teardownActiveStream(for: storeId, persistCursor: false)
        cancelFlushTask(for: storeId)
        slots[storeId]?.authGeneration &+= 1
        slots.removeValue(forKey: storeId)
        orderedStoreIds.removeAll { $0 == storeId }

        var nextActiveToResume: String?
        if currentActiveStoreId == storeId {
            let nextActive = orderedStoreIds.first
            currentActiveStoreId = nextActive
            emit(.activeStoreChanged(storeId: nextActive, previousStoreId: storeId))
            nextActiveToResume = nextActive
        }
        if orderedStoreIds.isEmpty {
            currentMode = .legacy
            emit(.modeChanged(.legacy))
        }

        // Always wipe all durable state for this storeId before propagating any first error.
        var firstErr = await wipeDurableStoreState(for: storeId)
        do {
            try persistCurrentProfiles()
        } catch {
            firstErr = firstErr ?? error
        }
        if let firstErr {
            throw firstErr
        }

        if let nextActive = nextActiveToResume,
           currentMode == .direct,
           isForeground,
           isOnline,
           !isAuthBlocked(nextActive) {
            await openStreamForActiveStore(nextActive)
            scheduleFlush(for: nextActive)
        }
    }

    /// Wipes every Store's credentials, caches, cursors, outboxes, and saved profiles.
    public func clearAll() async throws {
        for id in orderedStoreIds {
            await teardownActiveStream(for: id, persistCursor: false)
            cancelFlushTask(for: id)
            slots[id]?.authGeneration &+= 1
        }
        let prev = currentActiveStoreId
        slots.removeAll(keepingCapacity: false)
        orderedStoreIds.removeAll(keepingCapacity: false)
        currentActiveStoreId = nil
        currentMode = .legacy
        if prev != nil {
            emit(.activeStoreChanged(storeId: nil, previousStoreId: prev))
        }
        emit(.modeChanged(.legacy))

        var firstErr: (any Error)?
        do {
            try await pool.clearAll()
        } catch {
            firstErr = firstErr ?? error
        }
        do {
            try syncStateStore.deleteAllCursors()
        } catch {
            firstErr = firstErr ?? error
        }
        do {
            try outboxStore.deleteAllOutboxes()
        } catch {
            firstErr = firstErr ?? error
        }
        do {
            try profileStore?.clearProfiles()
        } catch {
            firstErr = firstErr ?? error
        }
        if let firstErr {
            throw firstErr
        }
    }

    // MARK: - Mobile Background / Foreground / Connectivity Lifecycle

    /// Suspends active SSE streaming cleanly when iOS enters background, persisting `Last-Event-ID`
    /// and cancelling tasks/timers without discarding local state or outbox items.
    public func handleDidEnterBackground() async {
        isForeground = false
        for id in orderedStoreIds {
            await teardownActiveStream(for: id, persistCursor: true)
            cancelFlushTask(for: id)
            if let slot = slots[id], !slot.authStatus.isBlocked {
                setPhase(.paused, for: id)
            }
        }
    }

    /// Resumes SSE from persisted `Last-Event-ID` and replays queued offline mutations
    /// when iOS returns to the foreground.
    public func handleDidBecomeActive(hiddenMs: Int64 = 0) async {
        _ = hiddenMs
        isForeground = true
        guard currentMode == .direct, let active = currentActiveStoreId else {
            return
        }
        guard !isAuthBlocked(active) else {
            return
        }
        guard isOnline else {
            setPhase(.offline, for: active)
            return
        }
        slots[active]?.didResync410OnCurrentRun = false
        await openStreamForActiveStore(active)
        await flushOutbox(for: active)
    }

    /// Updates online/offline connectivity state, pausing gracefully offline and resuming
    /// SSE + FIFO `client_op_id` outbox replay when connectivity returns in the foreground.
    public func handleConnectivityChanged(online: Bool) async {
        isOnline = online
        guard currentMode == .direct else { return }
        if !online {
            for id in orderedStoreIds {
                await teardownActiveStream(for: id, persistCursor: true)
                cancelFlushTask(for: id)
                if let slot = slots[id], !slot.authStatus.isBlocked {
                    setPhase(.offline, for: id)
                }
            }
            return
        }

        guard let active = currentActiveStoreId, !isAuthBlocked(active) else {
            return
        }
        if isForeground {
            if slots[active]?.activeStream == nil {
                await openStreamForActiveStore(active)
            }
            await flushOutbox(for: active)
        }
    }

    // MARK: - Direct Store Reads, Queries & Mutations

    /// Executes `POST /api/v1/read` directly against the Store's `StoreHttpClient`.
    public func read<T: Decodable & Sendable>(
        _ request: ReadRequest,
        storeId: String? = nil,
        as type: T.Type = JSONValue.self
    ) async throws -> CachedResponse<ReadEnvelope<T>> {
        let targetId = try resolveStoreId(storeId)
        let client = try await requireClient(for: targetId)
        let expectedAuthGen = slots[targetId]?.authGeneration
        do {
            return try await client.read(request, as: type)
        } catch let httpError as StoreHttpError {
            await handleUnaryHttpError(httpError, storeId: targetId, expectedAuthGeneration: expectedAuthGen)
            throw httpError
        }
    }

    /// Executes `POST /api/v1/query` directly against the Store's `StoreHttpClient`.
    public func query<T: Decodable & Sendable>(
        _ request: QueryRequest,
        storeId: String? = nil,
        as type: T.Type = JSONValue.self
    ) async throws -> CachedResponse<ReadEnvelope<T>> {
        let targetId = try resolveStoreId(storeId)
        let client = try await requireClient(for: targetId)
        let expectedAuthGen = slots[targetId]?.authGeneration
        do {
            return try await client.query(request, as: type)
        } catch let httpError as StoreHttpError {
            await handleUnaryHttpError(httpError, storeId: targetId, expectedAuthGeneration: expectedAuthGen)
            throw httpError
        }
    }

    /// Executes `POST /api/v1/table_revs` directly against the Store's `StoreHttpClient`.
    public func tableRevs(
        _ tables: [String],
        storeId: String? = nil
    ) async throws -> CachedResponse<TableRevsResponse> {
        let targetId = try resolveStoreId(storeId)
        let client = try await requireClient(for: targetId)
        let expectedAuthGen = slots[targetId]?.authGeneration
        do {
            return try await client.tableRevs(tables)
        } catch let httpError as StoreHttpError {
            await handleUnaryHttpError(httpError, storeId: targetId, expectedAuthGeneration: expectedAuthGen)
            throw httpError
        }
    }

    /// Enqueues a mutation with a stable UUIDv4 `client_op_id` and attempts immediate FIFO
    /// delivery when online & unblocked, preserving the exact `client_op_id` across offline
    /// periods and transient failures for idempotent replay on reconnect.
    public func enqueueOrCommit(
        storeId: String? = nil,
        preconditions: [JSONValue] = [],
        ops: [JSONValue],
        provenance: CommitProvenance? = nil,
        callerPrivilege: CommitPrivilege? = nil,
        clientOpId: String = UUID().uuidString.lowercased()
    ) async throws -> DirectCommitOutcome {
        let targetId = try resolveStoreId(storeId)
        guard slots[targetId] != nil else {
            throw DirectStoreError.unknownStore(targetId)
        }

        let mutation = try PendingStoreMutation(
            clientOpId: clientOpId,
            storeId: targetId,
            preconditions: preconditions,
            ops: ops,
            provenance: provenance,
            callerPrivilege: callerPrivilege,
            createdAtMs: nowMs(),
            attemptCount: 0
        )

        var queue = try outboxStore.loadOutbox(storeId: targetId)
        if !queue.contains(where: { $0.clientOpId == mutation.clientOpId }) {
            queue.append(mutation)
            try outboxStore.saveOutbox(queue, storeId: targetId)
        }

        if case let .authRequired(status, code, message) = slots[targetId]?.authStatus {
            return .authRequired(
                storeId: targetId,
                clientOpId: mutation.clientOpId,
                status: status,
                code: code,
                message: message
            )
        }
        if case .upgradeRequired = slots[targetId]?.authStatus {
            return .queued(storeId: targetId, clientOpId: mutation.clientOpId, queueDepth: queue.count)
        }

        guard isOnline else {
            return .queued(storeId: targetId, clientOpId: mutation.clientOpId, queueDepth: queue.count)
        }

        let results = await flushOutboxDetailed(for: targetId)
        if let matched = results[mutation.clientOpId] {
            return matched
        }
        let remaining = (try? outboxStore.loadOutbox(storeId: targetId).count) ?? queue.count
        return .queued(storeId: targetId, clientOpId: mutation.clientOpId, queueDepth: remaining)
    }

    /// Replays all queued offline mutations for `storeId` (or `activeStoreId`) in strict FIFO
    /// order using their persisted `client_op_id`s.
    @discardableResult
    public func flushOutbox(for storeId: String? = nil) async -> Int {
        let targetId: String
        do {
            targetId = try resolveStoreId(storeId)
        } catch {
            return 0
        }
        let outcomes = await flushOutboxDetailed(for: targetId)
        var committedCount = 0
        for outcome in outcomes.values {
            if case .committed = outcome {
                committedCount += 1
            }
        }
        return committedCount
    }

    // MARK: - Internal Helpers

    private func resolveStoreId(_ explicit: String?) throws -> String {
        if let explicit {
            try StoreConnectionPool.validateStoreId(explicit)
            guard slots[explicit] != nil else {
                throw DirectStoreError.unknownStore(explicit)
            }
            return explicit
        }
        guard let active = currentActiveStoreId, slots[active] != nil else {
            throw DirectStoreError.noActiveStore
        }
        return active
    }

    private func requireClient(for storeId: String) async throws -> StoreHttpClient {
        guard let slot = slots[storeId], let client = await pool.client(for: storeId) else {
            throw DirectStoreError.unknownStore(storeId)
        }
        switch slot.authStatus {
        case let .authRequired(status, code, message):
            throw StoreHttpError(status: status, code: code, message: message)
        case let .upgradeRequired(serverVersion):
            throw StoreHttpError(
                status: 426,
                code: .upgradeRequired,
                message: "Store upgrade required.",
                serverVersion: serverVersion
            )
        case .unauthenticated, .authenticated:
            return client
        }
    }

    private func isAuthBlocked(_ storeId: String) -> Bool {
        slots[storeId]?.authStatus.isBlocked ?? true
    }

    private func cancelFlushTask(for storeId: String) {
        slots[storeId]?.activeFlushTask?.cancel()
        slots[storeId]?.activeFlushTask = nil
        slots[storeId]?.activeFlushToken = nil
        slots[storeId]?.flushNeedsRerun = false
    }

    private func wipeDurableStoreState(for storeId: String) async -> (any Error)? {
        var firstErr: (any Error)?
        do {
            _ = try await pool.clearStore(storeId)
        } catch {
            firstErr = firstErr ?? error
        }
        do {
            try syncStateStore.deleteCursor(storeId: storeId)
        } catch {
            firstErr = firstErr ?? error
        }
        do {
            try outboxStore.deleteOutbox(storeId: storeId)
        } catch {
            firstErr = firstErr ?? error
        }
        return firstErr
    }

    private func applyAuth(
        _ auth: StoreAuth,
        for storeId: String,
        persistToken: Bool
    ) async throws {
        guard let slot = slots[storeId] else {
            throw DirectStoreError.unknownStore(storeId)
        }
        cancelFlushTask(for: storeId)
        slots[storeId]?.snapshots.removeAll()
        slots[storeId]?.authGeneration &+= 1
        switch auth {
        case let .bearer(token):
            try await pool.setToken(token, for: storeId, persistToken: persistToken)
            slots[storeId]?.authStatus = .authenticated
            slots[storeId]?.didResync410OnCurrentRun = false
        case .none:
            var opts = clientOptionsTemplate(slot.profile.serverURL, .none, slot.profile.principal)
            opts.auth = .none
            try await pool.register(storeId: storeId, options: opts, persistToken: false)
            slots[storeId]?.authStatus = .unauthenticated
            slots[storeId]?.didResync410OnCurrentRun = false
        }
    }

    private func persistCurrentProfiles() throws {
        guard let profileStore else { return }
        let profiles = orderedStoreIds.compactMap { slots[$0]?.profile }
        try profileStore.saveProfiles(
            SavedDirectStoreProfiles(activeStoreId: currentActiveStoreId, stores: profiles)
        )
    }

    private func openStreamForActiveStore(_ storeId: String) async {
        guard currentMode == .direct,
              currentActiveStoreId == storeId,
              isForeground,
              isOnline,
              !isAuthBlocked(storeId),
              let client = await pool.client(for: storeId) else {
            return
        }

        await teardownActiveStream(for: storeId, persistCursor: true)

        // Re-check invariants after suspending on `await pool.client(for:)` / `teardownActiveStream`.
        guard currentMode == .direct,
              currentActiveStoreId == storeId,
              isForeground,
              isOnline,
              !isAuthBlocked(storeId),
              slots[storeId] != nil else {
            return
        }

        let cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? nil
        let streamToken = UUID()
        slots[storeId]?.streamGeneration &+= 1
        let generation = slots[storeId]?.streamGeneration ?? 1
        slots[storeId]?.activeStreamToken = streamToken
        setPhase(.connecting, for: storeId)

        let lastId = (cursor?.lastEventId?.isEmpty == false) ? cursor?.lastEventId : nil
        let query = EventStreamQuery(
            sinceSeq: lastId == nil ? cursor?.headSeq : nil,
            storeUid: cursor?.storeUid,
            schemaVersion: cursor?.schemaVersion
        )

        let (callbackStream, callbackContinuation) = AsyncStream<StreamCallbackPayload>.makeStream()
        let drainTask = Task { [weak self] in
            for await payload in callbackStream {
                guard !Task.isCancelled, let self else { break }
                await self.processStreamCallback(
                    payload,
                    storeId: storeId,
                    token: streamToken,
                    generation: generation,
                    client: client
                )
            }
        }

        let options = EventStreamOptions(
            lastEventId: lastId,
            query: query,
            onOpen: {
                callbackContinuation.yield(.opened)
            },
            onHello: { payload in
                callbackContinuation.yield(.hello(payload))
            },
            onEvent: { event, eventLastId in
                callbackContinuation.yield(.event(event, eventLastId))
            },
            onResync: { reason, payload in
                callbackContinuation.yield(.resync(reason, payload))
            },
            onHeartbeat: { payload in
                callbackContinuation.yield(.heartbeat(payload))
            },
            onError: { error, fatal in
                callbackContinuation.yield(.error(error, fatal))
            }
        )

        let stream = client.openEventStream(options)
        if currentMode == .direct,
           slots[storeId]?.activeStreamToken == streamToken,
           slots[storeId]?.streamGeneration == generation,
           currentActiveStoreId == storeId,
           isForeground,
           isOnline,
           !isAuthBlocked(storeId) {
            slots[storeId]?.activeStream = stream
            slots[storeId]?.activeStreamContinuation = callbackContinuation
            slots[storeId]?.activeStreamDrainTask = drainTask
        } else {
            callbackContinuation.finish()
            drainTask.cancel()
            stream.close()
        }
    }

    private func teardownActiveStream(for storeId: String, persistCursor: Bool) async {
        guard var slot = slots[storeId] else { return }
        let stream = slot.activeStream
        let continuation = slot.activeStreamContinuation
        let drainTask = slot.activeStreamDrainTask
        slot.activeStream = nil
        slot.activeStreamToken = nil
        slot.activeStreamContinuation = nil
        slot.activeStreamDrainTask = nil
        slot.streamGeneration &+= 1
        slots[storeId] = slot

        continuation?.finish()
        drainTask?.cancel()

        if let stream {
            let latestId = stream.lastEventId
            stream.close()
            if persistCursor, !latestId.isEmpty {
                var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
                if cursor.lastEventId != latestId {
                    cursor.lastEventId = latestId
                    try? syncStateStore.saveCursor(cursor, storeId: storeId)
                }
            }
        }
    }

    private func isCurrentStream(storeId: String, token: UUID, generation: UInt64) -> Bool {
        guard currentMode == .direct,
              currentActiveStoreId == storeId,
              let slot = slots[storeId],
              slot.activeStreamToken == token,
              slot.streamGeneration == generation else {
            return false
        }
        return true
    }

    private func processStreamCallback(
        _ payload: StreamCallbackPayload,
        storeId: String,
        token: UUID,
        generation: UInt64,
        client: StoreHttpClient
    ) async {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        switch payload {
        case .opened:
            handleStreamOpen(storeId: storeId, token: token, generation: generation)
        case let .hello(helloPayload):
            handleStreamHello(storeId: storeId, token: token, generation: generation, payload: helloPayload, client: client)
        case let .event(event, lastEventId):
            handleStreamEvent(storeId: storeId, token: token, generation: generation, event: event, lastEventId: lastEventId)
        case let .resync(reason, resyncPayload):
            handleStreamResync(storeId: storeId, token: token, generation: generation, reason: reason, payload: resyncPayload, client: client)
        case let .heartbeat(heartbeatPayload):
            handleStreamHeartbeat(storeId: storeId, token: token, generation: generation, payload: heartbeatPayload)
        case let .error(error, fatal):
            await handleStreamError(storeId: storeId, token: token, generation: generation, error: error, fatal: fatal, client: client)
        }
    }

    private func handleStreamOpen(storeId: String, token: UUID, generation: UInt64) {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        setPhase(.connecting, for: storeId)
    }

    private func handleStreamHello(
        storeId: String,
        token: UUID,
        generation: UInt64,
        payload: SseHelloPayload,
        client: StoreHttpClient
    ) {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        slots[storeId]?.didResync410OnCurrentRun = false
        slots[storeId]?.authStatus = client.hasToken ? .authenticated : .unauthenticated
        setPhase(.live, for: storeId)

        var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
        let previousLastEventId = cursor.lastEventId
        let storeUidChanged = cursor.storeUid != nil && cursor.storeUid != payload.storeUid
        if storeUidChanged {
            cursor.lastEventId = nil
            slots[storeId]?.snapshots.removeAll()
            client.clearCache()
            if let stream = slots[storeId]?.activeStream,
               let previousLastEventId,
               stream.lastEventId == previousLastEventId {
                stream.setLastEventId("")
            }
        }
        cursor.storeUid = payload.storeUid
        cursor.schemaVersion = payload.schemaVersion
        cursor.revEpoch = payload.revEpoch
        if storeUidChanged {
            cursor.headSeq = payload.headSeq
        } else {
            cursor.headSeq = max(cursor.headSeq ?? 0, payload.headSeq)
        }
        try? syncStateStore.saveCursor(cursor, storeId: storeId)

        emit(.storeHello(storeId: storeId, payload: payload))
        if storeUidChanged {
            emit(.resyncRequired(storeId: storeId, reason: .storeChanged, payload: nil))
        }
    }

    private func handleStreamEvent(
        storeId: String,
        token: UUID,
        generation: UInt64,
        event: StoreEvent,
        lastEventId: String
    ) {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        slots[storeId]?.didResync410OnCurrentRun = false
        setPhase(.live, for: storeId)

        var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
        if !lastEventId.isEmpty {
            cursor.lastEventId = lastEventId
        }
        cursor.headSeq = max(cursor.headSeq ?? 0, event.seq)
        try? syncStateStore.saveCursor(cursor, storeId: storeId)

        emit(.storeEvent(storeId: storeId, event: event, lastEventId: lastEventId))
    }

    private func handleStreamResync(
        storeId: String,
        token: UUID,
        generation: UInt64,
        reason: ResyncReason,
        payload: SseResyncPayload,
        client: StoreHttpClient
    ) {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        slots[storeId]?.snapshots.removeAll()
        if reason.invalidatesETagCache || reason == .storeChanged {
            client.clearCache()
        }

        var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
        let previousLastEventId = cursor.lastEventId
        cursor.storeUid = payload.storeUid
        cursor.schemaVersion = payload.schemaVersion
        cursor.revEpoch = payload.revEpoch
        cursor.headSeq = payload.headSeq
        if reason == .storeChanged || reason == .cursorAhead || reason == .gapExceeded {
            let streamLastId = slots[storeId]?.activeStream?.lastEventId ?? ""
            // Clear stale Last-Event-ID on both cursor and active stream unless the resync frame
            // itself carried a newer id, so backgrounding never resurrects the evicted cursor.
            if streamLastId.isEmpty || streamLastId == previousLastEventId {
                cursor.lastEventId = nil
                slots[storeId]?.activeStream?.setLastEventId("")
            } else {
                cursor.lastEventId = streamLastId
            }
        }
        try? syncStateStore.saveCursor(cursor, storeId: storeId)

        emit(.resyncRequired(storeId: storeId, reason: reason, payload: payload))
    }

    private func handleStreamHeartbeat(
        storeId: String,
        token: UUID,
        generation: UInt64,
        payload: SseHeartbeatPayload
    ) {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        slots[storeId]?.didResync410OnCurrentRun = false
        setPhase(.live, for: storeId)
        var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
        cursor.headSeq = max(cursor.headSeq ?? 0, payload.headSeq)
        try? syncStateStore.saveCursor(cursor, storeId: storeId)
    }

    private func handleStreamError(
        storeId: String,
        token: UUID,
        generation: UInt64,
        error: any Error,
        fatal: Bool,
        client: StoreHttpClient
    ) async {
        guard isCurrentStream(storeId: storeId, token: token, generation: generation) else { return }
        let expectedAuthGen = slots[storeId]?.authGeneration

        if let httpError = error as? StoreHttpError {
            if httpError.status == 401 || httpError.status == 403 {
                await enterAuthRequired(
                    storeId: storeId,
                    status: httpError.status,
                    code: httpError.code,
                    message: httpError.message,
                    expectedAuthGeneration: expectedAuthGen
                )
                return
            }
            if httpError.isUpgradeRequired {
                await enterUpgradeRequired(
                    storeId: storeId,
                    serverVersion: httpError.serverVersion,
                    expectedAuthGeneration: expectedAuthGen
                )
                return
            }
            if httpError.status == 410 && fatal {
                slots[storeId]?.activeStream?.setLastEventId("")
                await teardownActiveStream(for: storeId, persistCursor: false)
                slots[storeId]?.snapshots.removeAll()
                client.clearCache()
                var cursor = (try? syncStateStore.loadCursor(storeId: storeId)) ?? StoreSyncCursor()
                cursor.lastEventId = nil
                cursor.headSeq = nil
                try? syncStateStore.saveCursor(cursor, storeId: storeId)
                emit(.resyncRequired(storeId: storeId, reason: .gapExceeded, payload: nil))

                if slots[storeId]?.didResync410OnCurrentRun == false,
                   isForeground,
                   isOnline,
                   !isAuthBlocked(storeId) {
                    slots[storeId]?.didResync410OnCurrentRun = true
                    await openStreamForActiveStore(storeId)
                } else {
                    setPhase(.idle, for: storeId)
                }
                return
            }
        }

        if fatal {
            await teardownActiveStream(for: storeId, persistCursor: true)
            setPhase(.idle, for: storeId)
            emit(.streamError(storeId: storeId, message: String(describing: error), fatal: true))
        } else {
            setPhase(.reconnecting, for: storeId)
            emit(.streamError(storeId: storeId, message: String(describing: error), fatal: false))
        }
    }

    private func handleUnaryHttpError(
        _ error: StoreHttpError,
        storeId: String,
        expectedAuthGeneration: UInt64?
    ) async {
        guard let expectedAuthGeneration,
              slots[storeId]?.authGeneration == expectedAuthGeneration else {
            return
        }
        if error.status == 401 || error.status == 403 {
            await enterAuthRequired(
                storeId: storeId,
                status: error.status,
                code: error.code,
                message: error.message,
                expectedAuthGeneration: expectedAuthGeneration
            )
        } else if error.isUpgradeRequired {
            await enterUpgradeRequired(
                storeId: storeId,
                serverVersion: error.serverVersion,
                expectedAuthGeneration: expectedAuthGeneration
            )
        }
    }

    private func enterAuthRequired(
        storeId: String,
        status: Int,
        code: StoreErrorCode,
        message: String,
        expectedAuthGeneration: UInt64?
    ) async {
        guard let expectedAuthGeneration,
              slots[storeId]?.authGeneration == expectedAuthGeneration else {
            return
        }
        await teardownActiveStream(for: storeId, persistCursor: true)
        cancelFlushTask(for: storeId)
        slots[storeId]?.snapshots.removeAll()
        if let client = await pool.client(for: storeId) {
            client.clearCache()
        }
        guard slots[storeId]?.authGeneration == expectedAuthGeneration else { return }
        slots[storeId]?.authStatus = .authRequired(status: status, code: code, message: message)
        setPhase(.authRequired, for: storeId)
        emit(.authRequired(storeId: storeId, status: status, code: code, message: message))
    }

    private func enterUpgradeRequired(
        storeId: String,
        serverVersion: UInt32?,
        expectedAuthGeneration: UInt64?
    ) async {
        guard let expectedAuthGeneration,
              slots[storeId]?.authGeneration == expectedAuthGeneration else {
            return
        }
        await teardownActiveStream(for: storeId, persistCursor: true)
        cancelFlushTask(for: storeId)
        guard slots[storeId]?.authGeneration == expectedAuthGeneration else { return }
        slots[storeId]?.authStatus = .upgradeRequired(serverVersion: serverVersion)
        setPhase(.upgradeRequired, for: storeId)
        emit(.upgradeRequired(storeId: storeId, serverVersion: serverVersion))
    }

    private func scheduleFlush(for storeId: String) {
        if slots[storeId]?.activeFlushTask != nil {
            slots[storeId]?.flushNeedsRerun = true
            return
        }
        _ = startFlushTask(for: storeId)
    }

    private func startFlushTask(for storeId: String) -> Task<[String: DirectCommitOutcome], Never> {
        let token = UUID()
        let task = Task<[String: DirectCommitOutcome], Never> { [weak self] in
            guard let self else { return [:] }
            return await self.runSingleFlightFlushLoop(for: storeId, token: token)
        }
        slots[storeId]?.activeFlushToken = token
        slots[storeId]?.activeFlushTask = task
        return task
    }

    private func flushOutboxDetailed(for storeId: String) async -> [String: DirectCommitOutcome] {
        if let existing = slots[storeId]?.activeFlushTask {
            slots[storeId]?.flushNeedsRerun = true
            return await existing.value
        }
        let task = startFlushTask(for: storeId)
        return await task.value
    }

    private func runSingleFlightFlushLoop(
        for storeId: String,
        token: UUID
    ) async -> [String: DirectCommitOutcome] {
        defer {
            if slots[storeId]?.activeFlushToken == token {
                slots[storeId]?.activeFlushTask = nil
                slots[storeId]?.activeFlushToken = nil
                slots[storeId]?.flushNeedsRerun = false
            }
        }
        var combined: [String: DirectCommitOutcome] = [:]
        while true {
            guard slots[storeId]?.activeFlushToken == token else { break }
            slots[storeId]?.flushNeedsRerun = false
            let pass = await performFlushPass(for: storeId, flushToken: token)
            for (k, v) in pass {
                combined[k] = v
            }
            if Task.isCancelled ||
                slots[storeId]?.activeFlushToken != token ||
                slots[storeId]?.flushNeedsRerun != true {
                break
            }
        }
        return combined
    }

    private func performFlushPass(
        for storeId: String,
        flushToken: UUID
    ) async -> [String: DirectCommitOutcome] {
        var outcomes: [String: DirectCommitOutcome] = [:]
        guard isOnline, !isAuthBlocked(storeId) else {
            return outcomes
        }
        guard let client = await pool.client(for: storeId) else {
            return outcomes
        }

        while !Task.isCancelled &&
            slots[storeId]?.activeFlushToken == flushToken &&
            isOnline &&
            !isAuthBlocked(storeId) {
            guard var queue = try? outboxStore.loadOutbox(storeId: storeId), !queue.isEmpty else {
                break
            }
            let expectedAuthGen = slots[storeId]?.authGeneration
            var head = queue[0]
            head.attemptCount += 1
            queue[0] = head
            try? outboxStore.saveOutbox(queue, storeId: storeId)

            do {
                let response = try await client.commit(head.toCommitRequest())
                // Re-load queue in case new mutations were appended while `commit` was in flight.
                var latest = (try? outboxStore.loadOutbox(storeId: storeId)) ?? []
                if latest.first?.clientOpId == head.clientOpId {
                    latest.removeFirst()
                    try? outboxStore.saveOutbox(latest, storeId: storeId)
                }
                let outcome = DirectCommitOutcome.committed(storeId: storeId, response: response)
                outcomes[head.clientOpId] = outcome
                emit(.outboxFlushed(storeId: storeId, clientOpId: head.clientOpId, response: response))
            } catch let httpError as StoreHttpError {
                guard slots[storeId]?.authGeneration == expectedAuthGen else {
                    break
                }
                if httpError.status == 401 || httpError.status == 403 {
                    await enterAuthRequired(
                        storeId: storeId,
                        status: httpError.status,
                        code: httpError.code,
                        message: httpError.message,
                        expectedAuthGeneration: expectedAuthGen
                    )
                    outcomes[head.clientOpId] = .authRequired(
                        storeId: storeId,
                        clientOpId: head.clientOpId,
                        status: httpError.status,
                        code: httpError.code,
                        message: httpError.message
                    )
                    break
                }
                if httpError.isUpgradeRequired {
                    await enterUpgradeRequired(
                        storeId: storeId,
                        serverVersion: httpError.serverVersion,
                        expectedAuthGeneration: expectedAuthGen
                    )
                    outcomes[head.clientOpId] = .queued(
                        storeId: storeId,
                        clientOpId: head.clientOpId,
                        queueDepth: queue.count
                    )
                    break
                }
                if httpError.isRedirect ||
                    httpError.status == 408 ||
                    httpError.status == 429 ||
                    httpError.status == 503 ||
                    httpError.status >= 500 {
                    // Retryable/proxy/redirect error: preserve head & clientOpId in FIFO order.
                    outcomes[head.clientOpId] = .queued(
                        storeId: storeId,
                        clientOpId: head.clientOpId,
                        queueDepth: queue.count
                    )
                    break
                }
                // Terminal 4xx rejection (e.g. 400 E_VALIDATION, 409 E_PRECONDITION_FAILED / E_IDEMPOTENCY_MISMATCH).
                var latest = (try? outboxStore.loadOutbox(storeId: storeId)) ?? []
                if latest.first?.clientOpId == head.clientOpId {
                    latest.removeFirst()
                    try? outboxStore.saveOutbox(latest, storeId: storeId)
                }
                outcomes[head.clientOpId] = .rejected(
                    storeId: storeId,
                    clientOpId: head.clientOpId,
                    error: httpError
                )
                emit(.mutationRejected(storeId: storeId, clientOpId: head.clientOpId, error: httpError))
            } catch {
                // Transient transport/offline drop: preserve head & stable clientOpId for reconnect.
                outcomes[head.clientOpId] = .queued(
                    storeId: storeId,
                    clientOpId: head.clientOpId,
                    queueDepth: queue.count
                )
                break
            }
        }
        return outcomes
    }

    private func setPhase(_ phase: StoreConnectionPhase, for storeId: String) {
        guard var slot = slots[storeId], slot.connectionPhase != phase else { return }
        slot.connectionPhase = phase
        slots[storeId] = slot
        emit(.connectionPhaseChanged(storeId: storeId, phase: phase))
    }

    private func emit(_ event: DirectStoreSessionEvent) {
        onEventCallback?(event)
    }
}
