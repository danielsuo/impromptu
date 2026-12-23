import Foundation
#if canImport(Security)
import Security
#endif

/// Tier 1 device-only credentials keyed strictly by client UUIDv4 `pairing_id`
/// and bound to `(origin, base_path, instance_id)` (`specs/mobile-native.md` §3.5).
/// Never serialized into Tier 2 `InstanceRegistry` or exposed to Zone A / Zone B JS.
public struct PairingCredentials: Codable, Equatable, Sendable, CustomDebugStringConvertible {
    public let pairingId: String
    public let origin: String
    public let basePath: String
    public let instanceId: String
    public let deviceId: String
    public let principal: String
    public let scopes: [String]
    public var accessToken: String
    public var accessExpiresAtMs: Int64
    public var refreshToken: String
    public var refreshExpiresAtMs: Int64
    /// Set after a confirmed online `401` refresh expiry so the pairing stays flagged
    /// `Re-pair required` (blocking `InstanceView` boot) while preserving IDB/outbox hints.
    public var requiresRepair: Bool
    /// Optional per-instance front-door SSO proxy headers sent strictly to exact `origin`.
    public var proxyHeaders: [String: String]

    public init(
        pairingId: String,
        origin: String,
        basePath: String,
        instanceId: String,
        deviceId: String,
        principal: String,
        scopes: [String],
        accessToken: String,
        accessExpiresAtMs: Int64,
        refreshToken: String,
        refreshExpiresAtMs: Int64,
        requiresRepair: Bool = false,
        proxyHeaders: [String: String] = [:]
    ) {
        self.pairingId = pairingId.lowercased()
        self.origin = origin
        self.basePath = basePath
        self.instanceId = instanceId
        self.deviceId = deviceId
        self.principal = principal
        self.scopes = scopes
        self.accessToken = accessToken
        self.accessExpiresAtMs = accessExpiresAtMs
        self.refreshToken = refreshToken
        self.refreshExpiresAtMs = refreshExpiresAtMs
        self.requiresRepair = requiresRepair
        self.proxyHeaders = Self.sanitizeProxyHeaders(proxyHeaders)
    }

    public var debugDescription: String {
        "PairingCredentials(pairingId: \(pairingId), instanceId: \(instanceId), deviceId: \(deviceId), requiresRepair: \(requiresRepair), tokens: <redacted>)"
    }

    /// True if this credential is bound to the exact `(origin, basePath, instanceId)` tuple.
    public func matchesBinding(serverURL: NormalizedServerURL, instanceId: String) -> Bool {
        self.origin == serverURL.origin.serialized
            && self.basePath == serverURL.basePath
            && self.instanceId == instanceId
    }

    /// True if the access token is non-empty and not within `leewayMs` of expiry.
    public func hasFreshAccessToken(
        nowMs: Int64,
        leewayMs: Int64 = ImpromptuConstants.sessionRefreshLeewayMs
    ) -> Bool {
        !requiresRepair && !accessToken.isEmpty && accessExpiresAtMs - nowMs > leewayMs
    }

    /// Strips reserved header names and any header containing CR/LF or control characters.
    public static func sanitizeProxyHeaders(_ headers: [String: String]) -> [String: String] {
        var clean: [String: String] = [:]
        for (rawName, rawValue) in headers {
            let name = rawName.trimmingCharacters(in: .whitespaces)
            guard !name.isEmpty,
                  !ImpromptuConstants.reservedProxyHeaderNames.contains(name.lowercased()),
                  isValidHeaderName(name),
                  isValidHeaderValue(rawValue) else {
                continue
            }
            clean[name] = rawValue
        }
        return clean
    }

    private static func isValidHeaderName(_ name: String) -> Bool {
        for byte in name.utf8 {
            let ok = (0x30...0x39).contains(byte)
                || (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || byte == 0x2D || byte == 0x5F
            if !ok { return false }
        }
        return true
    }

    private static func isValidHeaderValue(_ value: String) -> Bool {
        for scalar in value.unicodeScalars {
            if scalar.value == 0x09 { continue }
            if scalar.value < 0x20 || scalar.value == 0x7F {
                return false
            }
        }
        return true
    }
}

public enum CredentialStoreError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidPairingId(String)
    case encodingFailed
    case decodingFailed
    case keychainStatus(Int32)

    public var description: String {
        switch self {
        case let .invalidPairingId(id): return "Invalid pairing_id '\(id)' (expected UUIDv4)."
        case .encodingFailed: return "Failed to encode Tier 1 credentials."
        case .decodingFailed: return "Failed to decode Tier 1 credentials."
        case let .keychainStatus(status): return "Keychain operation failed (OSStatus \(status))."
        }
    }
}

/// Abstract Tier 1 credential store protocol.
public protocol CredentialStore: Sendable {
    func load(pairingId: String) throws -> PairingCredentials?
    func save(_ credentials: PairingCredentials) throws
    func delete(pairingId: String) throws
    func listPairingIds() throws -> [String]
}

/// Thread-safe in-memory `CredentialStore` for unit tests.
public final class InMemoryCredentialStore: CredentialStore, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String: Data] = [:]
    private var saveCountByPairing: [String: Int] = [:]

    public init() {}

    public func load(pairingId: String) throws -> PairingCredentials? {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        lock.lock()
        let data = items[parsed.canonical]
        lock.unlock()
        guard let data else { return nil }
        do {
            return try JSONDecoder().decode(PairingCredentials.self, from: data)
        } catch {
            throw CredentialStoreError.decodingFailed
        }
    }

    public func save(_ credentials: PairingCredentials) throws {
        guard let parsed = Identifiers.parsePairingId(credentials.pairingId) else {
            throw CredentialStoreError.invalidPairingId(credentials.pairingId)
        }
        let data: Data
        do {
            data = try JSONEncoder().encode(credentials)
        } catch {
            throw CredentialStoreError.encodingFailed
        }
        lock.lock()
        items[parsed.canonical] = data
        saveCountByPairing[parsed.canonical, default: 0] += 1
        lock.unlock()
    }

    public func delete(pairingId: String) throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        lock.lock()
        items.removeValue(forKey: parsed.canonical)
        lock.unlock()
    }

    public func listPairingIds() throws -> [String] {
        lock.lock()
        let keys = items.keys.sorted()
        lock.unlock()
        return keys
    }

    public func saveCount(for pairingId: String) -> Int {
        lock.lock()
        let count = saveCountByPairing[pairingId.lowercased(), default: 0]
        lock.unlock()
        return count
    }
}

#if canImport(Security)
/// iOS/macOS `SecItem` Keychain adapter storing one atomic JSON record per `pairing_id`
/// in the configured App Group with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`
/// and `kSecAttrSynchronizable = false` (excluded from iCloud Keychain & backups).
public final class KeychainCredentialStore: CredentialStore, @unchecked Sendable {
    private let lock = NSLock()
    private let service: String
    private let accessGroup: String?

    public init(
        service: String = ImpromptuConstants.keychainService,
        accessGroup: String? = ImpromptuConstants.defaultAppGroupIdentifier
    ) {
        self.service = service
        if let accessGroup, !accessGroup.isEmpty {
            self.accessGroup = accessGroup
        } else {
            self.accessGroup = nil
        }
    }

    public func load(pairingId: String) throws -> PairingCredentials? {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        lock.lock()
        defer { lock.unlock() }

        let (status, result) = copyMatching(account: parsed.canonical, includeAccessGroup: true)
        let finalStatus: OSStatus
        let finalResult: AnyObject?
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement, accessGroup != nil {
            (finalStatus, finalResult) = copyMatching(account: parsed.canonical, includeAccessGroup: false)
        } else {
            (finalStatus, finalResult) = (status, result)
        }
        #else
        (finalStatus, finalResult) = (status, result)
        #endif

        if finalStatus == errSecItemNotFound {
            return nil
        }
        guard finalStatus == errSecSuccess else {
            throw CredentialStoreError.keychainStatus(finalStatus)
        }
        guard let data = finalResult as? Data else {
            throw CredentialStoreError.decodingFailed
        }
        do {
            return try JSONDecoder().decode(PairingCredentials.self, from: data)
        } catch {
            throw CredentialStoreError.decodingFailed
        }
    }

    /// Atomically updates (or inserts) the single Keychain item holding both rotated tokens.
    public func save(_ credentials: PairingCredentials) throws {
        guard let parsed = Identifiers.parsePairingId(credentials.pairingId) else {
            throw CredentialStoreError.invalidPairingId(credentials.pairingId)
        }
        let data: Data
        do {
            data = try JSONEncoder().encode(credentials)
        } catch {
            throw CredentialStoreError.encodingFailed
        }
        lock.lock()
        defer { lock.unlock() }

        let initialStatus = upsert(account: parsed.canonical, data: data, includeAccessGroup: true)
        let status: OSStatus
        #if targetEnvironment(simulator)
        if initialStatus == errSecMissingEntitlement, accessGroup != nil {
            status = upsert(account: parsed.canonical, data: data, includeAccessGroup: false)
        } else {
            status = initialStatus
        }
        #else
        status = initialStatus
        #endif
        guard status == errSecSuccess else {
            throw CredentialStoreError.keychainStatus(status)
        }
    }

    public func delete(pairingId: String) throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        lock.lock()
        defer { lock.unlock() }

        let initialStatus = SecItemDelete(baseQuery(account: parsed.canonical, includeAccessGroup: true) as CFDictionary)
        let status: OSStatus
        #if targetEnvironment(simulator)
        if initialStatus == errSecMissingEntitlement, accessGroup != nil {
            status = SecItemDelete(baseQuery(account: parsed.canonical, includeAccessGroup: false) as CFDictionary)
        } else {
            status = initialStatus
        }
        #else
        status = initialStatus
        #endif
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw CredentialStoreError.keychainStatus(status)
        }
    }

    public func listPairingIds() throws -> [String] {
        lock.lock()
        defer { lock.unlock() }

        let (status, result) = copyAllAccounts(includeAccessGroup: true)
        let finalStatus: OSStatus
        let finalResult: AnyObject?
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement, accessGroup != nil {
            (finalStatus, finalResult) = copyAllAccounts(includeAccessGroup: false)
        } else {
            (finalStatus, finalResult) = (status, result)
        }
        #else
        (finalStatus, finalResult) = (status, result)
        #endif

        if finalStatus == errSecItemNotFound {
            return []
        }
        guard finalStatus == errSecSuccess else {
            throw CredentialStoreError.keychainStatus(finalStatus)
        }
        guard let rows = finalResult as? [[String: Any]] else {
            return []
        }
        var ids = Set<String>()
        for row in rows {
            if let account = row[kSecAttrAccount as String] as? String,
               let parsed = Identifiers.parsePairingId(account) {
                ids.insert(parsed.canonical)
            }
        }
        return ids.sorted()
    }

    private func baseQuery(account: String?, includeAccessGroup: Bool) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrSynchronizable as String: kCFBooleanFalse as Any,
        ]
        if let account {
            query[kSecAttrAccount as String] = account
        }
        if includeAccessGroup, let accessGroup {
            query[kSecAttrAccessGroup as String] = accessGroup
        }
        return query
    }

    private func copyMatching(account: String, includeAccessGroup: Bool) -> (OSStatus, AnyObject?) {
        var query = baseQuery(account: account, includeAccessGroup: includeAccessGroup)
        query[kSecReturnData as String] = kCFBooleanTrue
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        return (status, result)
    }

    private func copyAllAccounts(includeAccessGroup: Bool) -> (OSStatus, AnyObject?) {
        var query = baseQuery(account: nil, includeAccessGroup: includeAccessGroup)
        query[kSecReturnAttributes as String] = kCFBooleanTrue
        query[kSecMatchLimit as String] = kSecMatchLimitAll
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        return (status, result)
    }

    private func upsert(account: String, data: Data, includeAccessGroup: Bool) -> OSStatus {
        let query = baseQuery(account: account, includeAccessGroup: includeAccessGroup)
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let updateStatus = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if updateStatus == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            return SecItemAdd(addQuery as CFDictionary, nil)
        }
        return updateStatus
    }
}
#endif
