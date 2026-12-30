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
    case lockedBeforeFirstUnlock
    case keychainStatus(Int32)

    public var description: String {
        switch self {
        case let .invalidPairingId(id): return "Invalid pairing_id '\(id)' (expected UUIDv4)."
        case .encodingFailed: return "Failed to encode Tier 1 credentials."
        case .decodingFailed: return "Failed to decode Tier 1 credentials."
        case .lockedBeforeFirstUnlock: return "Keychain is unavailable before first unlock."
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
/// Shared `SecItem` generic-password store enforcing
/// `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, `kSecAttrSynchronizable = false`,
/// optional App Group `kSecAttrAccessGroup`, and before-first-unlock status mapping.
final class KeychainBlobStore: @unchecked Sendable {
    private let lock = NSLock()
    private let service: String
    private let accessGroup: String?
    private let migrateLegacyDefaultGroup: Bool

    init(service: String, accessGroup: String?, migrateLegacyDefaultGroup: Bool) {
        self.service = service
        let trimmed = accessGroup?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.accessGroup = (trimmed?.isEmpty == false) ? trimmed : nil
        self.migrateLegacyDefaultGroup = migrateLegacyDefaultGroup
    }

    func load(account: String) throws -> Data? {
        lock.lock()
        defer { lock.unlock() }

        let (status, result) = copyMatching(account: account, group: accessGroup)
        if status == errSecSuccess {
            guard let data = result as? Data else { throw CredentialStoreError.decodingFailed }
            return data
        }
        if status == errSecItemNotFound {
            if accessGroup != nil && migrateLegacyDefaultGroup {
                let (legacyStatus, legacyResult) = copyMatching(account: account, group: nil)
                if legacyStatus == errSecSuccess {
                    guard let data = legacyResult as? Data else { throw CredentialStoreError.decodingFailed }
                    // Best-effort copy into the shared App Group so the NSE can read existing pairings.
                    _ = upsert(account: account, data: data, group: accessGroup)
                    return data
                }
                if legacyStatus != errSecItemNotFound {
                    throw Self.mapStatus(legacyStatus)
                }
            }
            return nil
        }
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement && accessGroup != nil {
            let (simStatus, simResult) = copyMatching(account: account, group: nil)
            if simStatus == errSecItemNotFound { return nil }
            guard simStatus == errSecSuccess else { throw Self.mapStatus(simStatus) }
            guard let data = simResult as? Data else { throw CredentialStoreError.decodingFailed }
            return data
        }
        #endif
        throw Self.mapStatus(status)
    }

    func save(account: String, data: Data) throws {
        lock.lock()
        defer { lock.unlock() }

        let status = upsert(account: account, data: data, group: accessGroup)
        if status == errSecSuccess {
            return
        }
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement && accessGroup != nil {
            let simStatus = upsert(account: account, data: data, group: nil)
            guard simStatus == errSecSuccess else { throw Self.mapStatus(simStatus) }
            return
        }
        #endif
        throw Self.mapStatus(status)
    }

    func delete(account: String) throws {
        lock.lock()
        defer { lock.unlock() }

        let status = SecItemDelete(baseQuery(account: account, group: accessGroup) as CFDictionary)
        var allowed = status == errSecSuccess || status == errSecItemNotFound
        #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement && accessGroup != nil {
            let simStatus = SecItemDelete(baseQuery(account: account, group: nil) as CFDictionary)
            allowed = simStatus == errSecSuccess || simStatus == errSecItemNotFound
            if !allowed { throw Self.mapStatus(simStatus) }
            return
        }
        #endif
        guard allowed else { throw Self.mapStatus(status) }
        if accessGroup != nil && migrateLegacyDefaultGroup {
            let legacyStatus = SecItemDelete(baseQuery(account: account, group: nil) as CFDictionary)
            guard legacyStatus == errSecSuccess || legacyStatus == errSecItemNotFound else {
                throw Self.mapStatus(legacyStatus)
            }
        }
    }

    func listPairingIds() throws -> [String] {
        lock.lock()
        defer { lock.unlock() }

        var ids = Set<String>()
        let (status, result) = copyAllAccounts(group: accessGroup)
        if status == errSecSuccess {
            Self.collectPairingIds(from: result, into: &ids)
        } else if status != errSecItemNotFound {
            #if targetEnvironment(simulator)
            if status == errSecMissingEntitlement && accessGroup != nil {
                let (simStatus, simResult) = copyAllAccounts(group: nil)
                if simStatus == errSecItemNotFound { return [] }
                guard simStatus == errSecSuccess else { throw Self.mapStatus(simStatus) }
                Self.collectPairingIds(from: simResult, into: &ids)
                return ids.sorted()
            }
            #endif
            throw Self.mapStatus(status)
        }
        if accessGroup != nil && migrateLegacyDefaultGroup {
            let (legacyStatus, legacyResult) = copyAllAccounts(group: nil)
            if legacyStatus == errSecSuccess {
                Self.collectPairingIds(from: legacyResult, into: &ids)
            } else if legacyStatus != errSecItemNotFound {
                throw Self.mapStatus(legacyStatus)
            }
        }
        return ids.sorted()
    }

    private static func mapStatus(_ status: OSStatus) -> CredentialStoreError {
        if status == errSecInteractionNotAllowed {
            return .lockedBeforeFirstUnlock
        }
        return .keychainStatus(status)
    }

    private static func collectPairingIds(from result: AnyObject?, into ids: inout Set<String>) {
        guard let rows = result as? [[String: Any]] else { return }
        for row in rows {
            if let account = row[kSecAttrAccount as String] as? String,
               let parsed = Identifiers.parsePairingId(account) {
                ids.insert(parsed.canonical)
            }
        }
    }

    private func baseQuery(account: String?, group: String?) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrSynchronizable as String: kCFBooleanFalse as Any,
        ]
        if let account {
            query[kSecAttrAccount as String] = account
        }
        if let group {
            query[kSecAttrAccessGroup as String] = group
        }
        return query
    }

    private func copyMatching(account: String, group: String?) -> (OSStatus, AnyObject?) {
        var query = baseQuery(account: account, group: group)
        query[kSecReturnData as String] = kCFBooleanTrue
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        return (status, result)
    }

    private func copyAllAccounts(group: String?) -> (OSStatus, AnyObject?) {
        var query = baseQuery(account: nil, group: group)
        query[kSecReturnAttributes as String] = kCFBooleanTrue
        query[kSecMatchLimit as String] = kSecMatchLimitAll
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        return (status, result)
    }

    private func upsert(account: String, data: Data, group: String?) -> OSStatus {
        let query = baseQuery(account: account, group: group)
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

/// iOS/macOS `SecItem` Keychain adapter storing one atomic JSON record per `pairing_id`
/// with `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` and `kSecAttrSynchronizable = false`
/// (excluded from iCloud Keychain & backups), optionally scoped to the shared App Group.
public final class KeychainCredentialStore: CredentialStore, @unchecked Sendable {
    private let blobs: KeychainBlobStore

    public init(
        service: String = ImpromptuConstants.keychainService,
        accessGroup: String? = nil,
        migrateLegacyDefaultGroup: Bool = false
    ) {
        self.blobs = KeychainBlobStore(
            service: service,
            accessGroup: accessGroup,
            migrateLegacyDefaultGroup: migrateLegacyDefaultGroup
        )
    }

    public func load(pairingId: String) throws -> PairingCredentials? {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        guard let data = try blobs.load(account: parsed.canonical) else {
            return nil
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
        try blobs.save(account: parsed.canonical, data: data)
    }

    public func delete(pairingId: String) throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        try blobs.delete(account: parsed.canonical)
    }

    public func listPairingIds() throws -> [String] {
        try blobs.listPairingIds()
    }
}
#endif
