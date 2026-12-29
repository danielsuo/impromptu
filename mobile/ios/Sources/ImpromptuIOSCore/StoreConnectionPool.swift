import Foundation
#if canImport(Security)
import Security
#endif

/// Abstract per-`storeId` Bearer token store backing `StoreConnectionPool`.
public protocol StoreTokenStore: Sendable {
    func loadToken(storeId: String) throws -> String?
    func saveToken(_ token: String, storeId: String) throws
    func deleteToken(storeId: String) throws
    func deleteAllTokens() throws
}

/// Thread-safe in-memory `StoreTokenStore` for ephemeral pools and unit tests.
public final class InMemoryStoreTokenStore: StoreTokenStore, @unchecked Sendable {
    private let lock = NSLock()
    private var tokens: [String: String] = [:]

    public init() {}

    public func loadToken(storeId: String) throws -> String? {
        try StoreConnectionPool.validateStoreId(storeId)
        return lock.withLock { tokens[storeId] }
    }

    public func saveToken(_ token: String, storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        let validated = try StoreWire.validateBearerToken(token)
        lock.withLock { tokens[storeId] = validated }
    }

    public func deleteToken(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        lock.withLock { _ = tokens.removeValue(forKey: storeId) }
    }

    public func deleteAllTokens() throws {
        lock.withLock { tokens.removeAll(keepingCapacity: false) }
    }

    public var count: Int {
        lock.withLock { tokens.count }
    }
}

#if canImport(Security)
/// Device-only Keychain `StoreTokenStore` storing one Bearer token per validated `storeId`
/// under a dedicated service (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`,
/// `kSecAttrSynchronizable = false`), isolated from legacy pairing credentials.
public final class KeychainStoreTokenStore: StoreTokenStore, @unchecked Sendable {
    public let service: String
    private let lock = NSLock()

    public init(service: String = StoreHttpProtocol.keychainService) {
        self.service = service
    }

    public func loadToken(storeId: String) throws -> String? {
        try StoreConnectionPool.validateStoreId(storeId)
        return try lock.withLock {
            var query = baseQuery(account: storeId)
            query[kSecReturnData as String] = kCFBooleanTrue
            query[kSecMatchLimit as String] = kSecMatchLimitOne
            var result: AnyObject?
            let status = SecItemCopyMatching(query as CFDictionary, &result)
            if status == errSecItemNotFound {
                return nil
            }
            guard status == errSecSuccess else {
                throw StoreClientError.keychainStatus(status)
            }
            guard let data = result as? Data,
                  let raw = String(data: data, encoding: .utf8) else {
                throw StoreClientError.invalidToken
            }
            return try StoreWire.validateBearerToken(raw)
        }
    }

    public func saveToken(_ token: String, storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        let validated = try StoreWire.validateBearerToken(token)
        let data = Data(validated.utf8)
        try lock.withLock {
            let query = baseQuery(account: storeId)
            let attributes: [String: Any] = [
                kSecValueData as String: data,
                kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            ]
            let updateStatus = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
            if updateStatus == errSecItemNotFound {
                var addQuery = query
                addQuery[kSecValueData as String] = data
                addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
                let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
                guard addStatus == errSecSuccess else {
                    throw StoreClientError.keychainStatus(addStatus)
                }
                return
            }
            guard updateStatus == errSecSuccess else {
                throw StoreClientError.keychainStatus(updateStatus)
            }
        }
    }

    public func deleteToken(storeId: String) throws {
        try StoreConnectionPool.validateStoreId(storeId)
        try lock.withLock {
            let status = SecItemDelete(baseQuery(account: storeId) as CFDictionary)
            guard status == errSecSuccess || status == errSecItemNotFound else {
                throw StoreClientError.keychainStatus(status)
            }
        }
    }

    public func deleteAllTokens() throws {
        try lock.withLock {
            #if os(macOS)
            var query = baseQuery(account: nil)
            query[kSecMatchLimit as String] = kSecMatchLimitAll
            #else
            let query = baseQuery(account: nil)
            #endif
            let status = SecItemDelete(query as CFDictionary)
            guard status == errSecSuccess || status == errSecItemNotFound else {
                throw StoreClientError.keychainStatus(status)
            }
        }
    }

    private func baseQuery(account: String?) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrSynchronizable as String: kCFBooleanFalse as Any,
        ]
        if let account {
            query[kSecAttrAccount as String] = account
        }
        return query
    }
}
#endif

/// Actor-isolated registry of `1..N` named `StoreHttpClient` connections for the bipartite
/// `Stores <-> Actors` graph. Each store receives its own Bearer token slot, bounded LRU
/// weak-ETag cache, and non-redirecting ephemeral `URLSession` transport.
public actor StoreConnectionPool {
    private let tokenStore: any StoreTokenStore
    private let transportFactory: @Sendable (String) -> any StoreHttpTransport
    private var clients: [String: StoreHttpClient] = [:]

    public init(
        tokenStore: any StoreTokenStore = InMemoryStoreTokenStore(),
        transportFactory: @escaping @Sendable (String) -> any StoreHttpTransport = { _ in
            URLSessionStoreTransport()
        }
    ) {
        self.tokenStore = tokenStore
        self.transportFactory = transportFactory
    }

    /// Validates `storeId` against `^[a-z0-9][a-z0-9_-]{0,31}$`.
    public static func isValidStoreId(_ storeId: String) -> Bool {
        StoreWire.isValidStoreId(storeId)
    }

    /// Throws `StoreClientError.invalidStoreId` when `storeId` does not match
    /// `^[a-z0-9][a-z0-9_-]{0,31}$`.
    public static func validateStoreId(_ storeId: String) throws {
        guard isValidStoreId(storeId) else {
            throw StoreClientError.invalidStoreId(storeId)
        }
    }

    /// Registers (or replaces, clearing any prior client) a named Store endpoint.
    ///
    /// When `options.auth` is `.bearer`, the validated token is stored in `tokenStore`
    /// (unless `persistToken` is `false`, in which case any prior stored token for `storeId`
    /// is removed). When `options.auth` is `.none`, any prior stored token for `storeId` is
    /// removed so stale credentials cannot linger across re-registration.
    @discardableResult
    public func register(
        storeId: String,
        options: StoreHttpClientOptions,
        persistToken: Bool = true
    ) throws -> StoreHttpClient {
        try Self.validateStoreId(storeId)
        var resolved = options
        if resolved.transport == nil {
            resolved.transport = transportFactory(storeId)
        }
        // Validate and construct before mutating stored credentials or clearing a prior client.
        let client = try StoreHttpClient(options: resolved)
        switch resolved.auth {
        case let .bearer(raw) where persistToken:
            let validated = try StoreWire.validateBearerToken(raw)
            try tokenStore.saveToken(validated, storeId: storeId)
        case .bearer, .none:
            try tokenStore.deleteToken(storeId: storeId)
        }
        let previous = clients.updateValue(client, forKey: storeId)
        previous?.clear()
        return client
    }

    /// Registers (or replaces) a named Store endpoint using the Bearer token already persisted
    /// in `tokenStore` for `storeId`, failing closed if no token is stored.
    @discardableResult
    public func registerFromStoredToken(
        storeId: String,
        options: StoreHttpClientOptions
    ) throws -> StoreHttpClient {
        try Self.validateStoreId(storeId)
        guard let token = try tokenStore.loadToken(storeId: storeId) else {
            throw StoreClientError.missingStoredToken(storeId)
        }
        var resolved = options
        resolved.auth = .bearer(token)
        if resolved.transport == nil {
            resolved.transport = transportFactory(storeId)
        }
        let client = try StoreHttpClient(options: resolved)
        let previous = clients.updateValue(client, forKey: storeId)
        previous?.clear()
        return client
    }

    /// Rotates the Bearer token for a registered Store, updating `tokenStore`, wiping its
    /// weak-ETag cache, and cancelling prior in-flight requests and SSE streams.
    public func setToken(
        _ token: String,
        for storeId: String,
        persistToken: Bool = true
    ) throws {
        try Self.validateStoreId(storeId)
        guard let client = clients[storeId] else {
            throw StoreClientError.unknownStore(storeId)
        }
        let validated = try StoreWire.validateBearerToken(token)
        if persistToken {
            try tokenStore.saveToken(validated, storeId: storeId)
        } else {
            try tokenStore.deleteToken(storeId: storeId)
        }
        try client.setAuth(.bearer(validated))
    }

    /// Returns the registered client for `storeId`, if present.
    public func client(for storeId: String) -> StoreHttpClient? {
        clients[storeId]
    }

    /// Returns all registered `storeId`s in sorted order.
    public func storeIds() -> [String] {
        clients.keys.sorted()
    }

    /// Number of currently registered Store connections.
    public var count: Int {
        clients.count
    }

    /// Wipes the named Store's in-memory credentials and ETag cache, cancels all open SSE
    /// tasks and in-flight requests (failing retained client references closed), removes it
    /// from the pool, and deletes any persisted token for `storeId` from `tokenStore`.
    ///
    /// In-memory teardown always completes even if `tokenStore.deleteToken` throws.
    @discardableResult
    public func clearStore(_ storeId: String) throws -> Bool {
        let removed = clients.removeValue(forKey: storeId)
        removed?.clear()
        if Self.isValidStoreId(storeId) {
            try tokenStore.deleteToken(storeId: storeId)
        }
        return removed != nil
    }

    /// Wipes and removes every registered Store connection (cancelling all open SSE tasks and
    /// failing retained clients closed), then deletes all persisted tokens in `tokenStore`.
    ///
    /// In-memory teardown always completes even if `tokenStore.deleteAllTokens` throws.
    public func clearAll() throws {
        let existing = Array(clients.values)
        clients.removeAll(keepingCapacity: false)
        for client in existing {
            client.clear()
        }
        try tokenStore.deleteAllTokens()
    }
}
