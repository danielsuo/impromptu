import Foundation
#if canImport(CryptoKit)
import CryptoKit
#endif

/// Canonical 32-hex `principalHash` matching `computePrincipalHash` in
/// `plugins/workbench/ui/offline_cache.ts` and `specs/offline.md` §3.
public enum PrincipalHash {
    public static let hexLength = 32

    /// Validates `/^[0-9a-f]{32}$/`.
    public static func isValid(_ value: String) -> Bool {
        let bytes = value.utf8
        guard bytes.count == hexLength else { return false }
        for byte in bytes {
            let isDigit = (0x30...0x39).contains(byte)
            let isLowerHex = (0x61...0x66).contains(byte)
            if !isDigit && !isLowerHex { return false }
        }
        return true
    }

    /// Computes the first 32 lowercase hex chars of SHA-256 over the canonical caller string
    /// (`human:<user>`, falling back to `human:owner` when `authRequired` or `anon` otherwise).
    public static func compute(_ principal: String?, authRequired: Bool = true) -> String {
        let trimmed = (principal ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let clean = trimmed.hasPrefix("human:") ? String(trimmed.dropFirst(6)) : trimmed
        let canonical: String
        if !clean.isEmpty {
            canonical = "human:\(clean)"
        } else {
            canonical = authRequired ? "human:owner" : "anon"
        }
        let prefixBytes = sha256Prefix16(Array(canonical.utf8))
        return encodeLowerHex(prefixBytes)
    }

    private static func encodeLowerHex(_ bytes: [UInt8]) -> String {
        let alphabet: [UInt8] = Array("0123456789abcdef".utf8)
        var out: [UInt8] = []
        out.reserveCapacity(bytes.count * 2)
        for byte in bytes {
            out.append(alphabet[Int(byte >> 4)])
            out.append(alphabet[Int(byte & 0x0F)])
        }
        return String(decoding: out, as: UTF8.self)
    }

    private static func sha256Prefix16(_ data: [UInt8]) -> [UInt8] {
        #if canImport(CryptoKit)
        let digest = SHA256.hash(data: Data(data))
        return Array(digest.prefix(16))
        #else
        return sha256Prefix16Portable(data)
        #endif
    }

    #if !canImport(CryptoKit)
    private static let shaK: [UInt32] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ]

    private static func rotr(_ x: UInt32, _ n: UInt32) -> UInt32 {
        (x >> n) | (x << (32 - n))
    }

    // Pure-Swift FIPS 180-4 SHA-256 fallback for non-Darwin SwiftPM/Linux builds without CryptoKit.
    private static func sha256Prefix16Portable(_ data: [UInt8]) -> [UInt8] {
        let bitLen = UInt64(data.count) &* 8
        let padLen = ((data.count + 9 + 63) >> 6) << 6
        var buf = [UInt8](repeating: 0, count: padLen)
        buf.replaceSubrange(0..<data.count, with: data)
        buf[data.count] = 0x80
        for i in 0..<8 {
            buf[padLen - 1 - i] = UInt8(truncatingIfNeeded: bitLen >> (UInt64(i) * 8))
        }
        var h: [UInt32] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ]
        var w = [UInt32](repeating: 0, count: 64)
        var off = 0
        while off < padLen {
            for i in 0..<16 {
                let base = off + i * 4
                w[i] = (UInt32(buf[base]) << 24)
                    | (UInt32(buf[base + 1]) << 16)
                    | (UInt32(buf[base + 2]) << 8)
                    | UInt32(buf[base + 3])
            }
            for i in 16..<64 {
                let w15 = w[i - 15]
                let w2 = w[i - 2]
                let s0 = rotr(w15, 7) ^ rotr(w15, 18) ^ (w15 >> 3)
                let s1 = rotr(w2, 17) ^ rotr(w2, 19) ^ (w2 >> 10)
                w[i] = w[i - 16] &+ s0 &+ w[i - 7] &+ s1
            }
            var a = h[0], b = h[1], c = h[2], d = h[3]
            var e = h[4], f = h[5], g = h[6], hh = h[7]
            for i in 0..<64 {
                let s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)
                let ch = (e & f) ^ (~e & g)
                let t1 = hh &+ s1 &+ ch &+ shaK[i] &+ w[i]
                let s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)
                let maj = (a & b) ^ (a & c) ^ (b & c)
                let t2 = s0 &+ maj
                hh = g; g = f; f = e; e = d &+ t1
                d = c; c = b; b = a; a = t1 &+ t2
            }
            h[0] &+= a; h[1] &+= b; h[2] &+= c; h[3] &+= d
            h[4] &+= e; h[5] &+= f; h[6] &+= g; h[7] &+= hh
            off += 64
        }
        var out: [UInt8] = []
        out.reserveCapacity(16)
        for i in 0..<4 {
            let word = h[i]
            out.append(UInt8(truncatingIfNeeded: word >> 24))
            out.append(UInt8(truncatingIfNeeded: word >> 16))
            out.append(UInt8(truncatingIfNeeded: word >> 8))
            out.append(UInt8(truncatingIfNeeded: word))
        }
        return out
    }
    #endif
}

/// Errors produced when decoding or validating Tier 2 `InstanceRegistry` v1.
public enum RegistryError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidJSON(JSONValidationError)
    case invalidField(path: String, reason: String)
    case unsupportedVersion
    case duplicatePairingId(String)
    case persistenceFailed(String)

    public var description: String {
        switch self {
        case let .invalidJSON(err): return "Invalid InstanceRegistry JSON: \(err)."
        case let .invalidField(path, reason): return "Invalid InstanceRegistry: \(path) \(reason)."
        case .unsupportedVersion: return "Unsupported InstanceRegistry version (expected v=1)."
        case let .duplicatePairingId(id): return "Duplicate pairing_id '\(id)' in InstanceRegistry."
        case let .persistenceFailed(reason): return "Failed to persist InstanceRegistry: \(reason)."
        }
    }
}

public enum PushMode: String, Codable, Equatable, Sendable {
    case e2ee
    case wake
}

public enum ThemePreference: String, Equatable, Sendable {
    case system
    case light
    case dark
}

/// Non-secret Tier 2 warm marker for iOS `WKWebsiteDataStore` cold offline boot (§3.5).
public struct OfflineShellState: Equatable, Sendable {
    public var warmedUIVersion: String
    public var assetManifestHash: String
    public var schemaVersion: Int64
    public var warmedAtMs: Int64
    public var assetCount: Int
    public var decodedBytes: Int64
    public var needsRewarm: Bool
    /// Native-stamped `instance_id` bound when this shell was warmed or verified online.
    public var instanceId: String?
    /// Native-stamped 32-hex `principalHash` bound when this shell was warmed or verified online.
    public var principalHash: String?

    public init(
        warmedUIVersion: String,
        assetManifestHash: String,
        schemaVersion: Int64,
        warmedAtMs: Int64,
        assetCount: Int,
        decodedBytes: Int64,
        needsRewarm: Bool = false,
        instanceId: String? = nil,
        principalHash: String? = nil
    ) throws {
        guard Identifiers.isValidVersionToken(warmedUIVersion) else {
            throw RegistryError.invalidField(path: "offline_shell.warmed_ui_version", reason: "must match [A-Za-z0-9._-]{1,64}")
        }
        guard Identifiers.isValidVersionToken(assetManifestHash) else {
            throw RegistryError.invalidField(path: "offline_shell.asset_manifest_hash", reason: "must match [A-Za-z0-9._-]{1,64}")
        }
        guard schemaVersion >= 1, schemaVersion <= ImpromptuConstants.maxSafeJSInteger else {
            throw RegistryError.invalidField(path: "offline_shell.schema_version", reason: "must be an integer >= 1")
        }
        guard warmedAtMs >= 0, warmedAtMs <= ImpromptuConstants.maxSafeJSInteger else {
            throw RegistryError.invalidField(path: "offline_shell.warmed_at", reason: "must be a non-negative epoch ms")
        }
        guard (0...ImpromptuConstants.maxOfflineShellAssets).contains(assetCount) else {
            throw RegistryError.invalidField(path: "offline_shell.asset_count", reason: "must be in 0...\(ImpromptuConstants.maxOfflineShellAssets)")
        }
        guard decodedBytes >= 0, decodedBytes <= ImpromptuConstants.maxOfflineShellDecodedBytes else {
            throw RegistryError.invalidField(path: "offline_shell.decoded_bytes", reason: "must be in 0...\(ImpromptuConstants.maxOfflineShellDecodedBytes)")
        }
        if let instanceId, !Identifiers.isValidInstanceId(instanceId) {
            throw RegistryError.invalidField(path: "offline_shell.instance_id", reason: "must match [A-Za-z0-9._:-]{1,128}")
        }
        if let principalHash, !PrincipalHash.isValid(principalHash) {
            throw RegistryError.invalidField(path: "offline_shell.principal_hash", reason: "must match [0-9a-f]{32}")
        }
        self.warmedUIVersion = warmedUIVersion
        self.assetManifestHash = assetManifestHash
        self.schemaVersion = schemaVersion
        self.warmedAtMs = warmedAtMs
        self.assetCount = assetCount
        self.decodedBytes = decodedBytes
        self.needsRewarm = needsRewarm
        self.instanceId = instanceId
        self.principalHash = principalHash
    }

    /// True only when both native-stamped `instanceId` and `principalHash` are present and match.
    public func matchesIdentity(instanceId expectedInstanceId: String, principalHash expectedPrincipalHash: String) -> Bool {
        instanceId == expectedInstanceId && principalHash == expectedPrincipalHash
    }

    /// True when either stamped identity field is present and disagrees with the expected tuple.
    public func conflictsWithIdentity(instanceId expectedInstanceId: String, principalHash expectedPrincipalHash: String) -> Bool {
        if let instanceId, instanceId != expectedInstanceId { return true }
        if let principalHash, principalHash != expectedPrincipalHash { return true }
        return false
    }

    public func toJSONValue() -> JSONValue {
        var dict: [String: JSONValue] = [
            "warmed_ui_version": .string(warmedUIVersion),
            "asset_manifest_hash": .string(assetManifestHash),
            "schema_version": .int(schemaVersion),
            "warmed_at": .int(warmedAtMs),
            "asset_count": .int(Int64(assetCount)),
            "decoded_bytes": .int(decodedBytes),
            "needs_rewarm": .bool(needsRewarm),
        ]
        if let instanceId {
            dict["instance_id"] = .string(instanceId)
        }
        if let principalHash {
            dict["principal_hash"] = .string(principalHash)
        }
        return .object(dict)
    }

    public static func fromJSONValue(_ value: JSONValue, path: String) throws -> OfflineShellState {
        guard let obj = value.objectValue else {
            throw RegistryError.invalidField(path: path, reason: "must be an object or null")
        }
        guard let uiVersion = obj["warmed_ui_version"]?.stringValue else {
            throw RegistryError.invalidField(path: "\(path).warmed_ui_version", reason: "must be a string")
        }
        guard let manifestHash = obj["asset_manifest_hash"]?.stringValue else {
            throw RegistryError.invalidField(path: "\(path).asset_manifest_hash", reason: "must be a string")
        }
        guard let schemaVersion = obj["schema_version"]?.safeInt64Value else {
            throw RegistryError.invalidField(path: "\(path).schema_version", reason: "must be an integer")
        }
        guard let warmedAt = obj["warmed_at"]?.safeInt64Value else {
            throw RegistryError.invalidField(path: "\(path).warmed_at", reason: "must be a non-negative integer")
        }
        guard let assetCountRaw = obj["asset_count"]?.safeInt64Value,
              assetCountRaw >= 0,
              assetCountRaw <= Int64(ImpromptuConstants.maxOfflineShellAssets) else {
            throw RegistryError.invalidField(path: "\(path).asset_count", reason: "must be in 0...\(ImpromptuConstants.maxOfflineShellAssets)")
        }
        guard let decodedBytes = obj["decoded_bytes"]?.safeInt64Value else {
            throw RegistryError.invalidField(path: "\(path).decoded_bytes", reason: "must be an integer")
        }
        guard let needsRewarm = obj["needs_rewarm"]?.boolValue else {
            throw RegistryError.invalidField(path: "\(path).needs_rewarm", reason: "must be a boolean")
        }
        var instanceId: String?
        if let rawInstanceId = obj["instance_id"], !rawInstanceId.isNull {
            guard let str = rawInstanceId.stringValue else {
                throw RegistryError.invalidField(path: "\(path).instance_id", reason: "must be a string or null")
            }
            instanceId = str
        }
        var principalHash: String?
        if let rawPrincipalHash = obj["principal_hash"], !rawPrincipalHash.isNull {
            guard let str = rawPrincipalHash.stringValue else {
                throw RegistryError.invalidField(path: "\(path).principal_hash", reason: "must be a string or null")
            }
            principalHash = str
        }
        return try OfflineShellState(
            warmedUIVersion: uiVersion,
            assetManifestHash: manifestHash,
            schemaVersion: schemaVersion,
            warmedAtMs: warmedAt,
            assetCount: Int(assetCountRaw),
            decodedBytes: decodedBytes,
            needsRewarm: needsRewarm,
            instanceId: instanceId,
            principalHash: principalHash
        )
    }
}

public struct CachedHandshake: Equatable, Sendable {
    public var protocolVersion: Int
    public var minProtocolVersion: Int
    public var uiVersion: String
    public var authModes: [String]
    public var capabilities: [String]
    public var role: String?
    public var storeApiPrefix: String?
    public var serverVersion: String?

    /// Same-origin `StaticUiHost` proxied store mount (`/stores/<storeId>`), or `""` for direct/legacy hosts.
    public var storeMountPrefix: String {
        StoreHttpProtocol.proxiedStoreMountPrefix(fromStoreApiPrefix: storeApiPrefix)
    }

    /// True when the instance speaks Direct-Store `/api/v1/*` (standalone `store_http` or `StaticUiHost` proxy).
    public var isDirectStore: Bool {
        storeApiPrefix != nil || role == "store" || role == "ui"
    }

    public init(
        protocolVersion: Int,
        minProtocolVersion: Int,
        uiVersion: String,
        authModes: [String],
        capabilities: [String],
        role: String? = nil,
        storeApiPrefix: String? = nil,
        serverVersion: String? = nil
    ) {
        self.protocolVersion = protocolVersion
        self.minProtocolVersion = minProtocolVersion
        self.uiVersion = uiVersion
        self.authModes = authModes
        self.capabilities = capabilities
        self.role = role
        self.storeApiPrefix = storeApiPrefix
        self.serverVersion = serverVersion
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "protocol_version": .int(Int64(protocolVersion)),
            "min_protocol_version": .int(Int64(minProtocolVersion)),
            "ui_version": .string(uiVersion),
            "auth_modes": .array(authModes.map(JSONValue.string)),
            "capabilities": .array(capabilities.map(JSONValue.string)),
        ]
        if let role, !role.isEmpty {
            obj["role"] = .string(role)
        }
        if let storeApiPrefix, !storeApiPrefix.isEmpty {
            obj["store_api_prefix"] = .string(storeApiPrefix)
        }
        if let serverVersion, !serverVersion.isEmpty {
            obj["server_version"] = .string(serverVersion)
        }
        return .object(obj)
    }
}

public struct PushRegistrationMeta: Equatable, Sendable {
    public var enabled: Bool
    public var mode: PushMode?
    public var relayURL: String?
    public var routeId: String?
    public var expiresAtMs: Int64?

    public init(
        enabled: Bool = false,
        mode: PushMode? = nil,
        relayURL: String? = nil,
        routeId: String? = nil,
        expiresAtMs: Int64? = nil
    ) {
        self.enabled = enabled
        self.mode = mode
        self.relayURL = relayURL
        self.routeId = routeId
        self.expiresAtMs = expiresAtMs
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "enabled": .bool(enabled),
            "mode": mode.map { .string($0.rawValue) } ?? .null,
            "relay_url": relayURL.map(JSONValue.string) ?? .null,
            "route_id": routeId.map(JSONValue.string) ?? .null,
            "expires_at": expiresAtMs.map(JSONValue.int) ?? .null,
        ])
    }
}

public struct SavedInstance: Equatable, Sendable {
    /// Canonical lowercase client UUIDv4 primary key (anti-spoofing).
    public var pairingId: String
    public var instanceId: String
    /// Normalized `origin + base_path` with no trailing slash.
    public var baseURL: String
    public var displayName: String?
    public var alias: String?
    public var lastConnectedAtMs: Int64?
    public var lastActiveAtMs: Int64?
    public var handshake: CachedHandshake
    public var push: PushRegistrationMeta
    public var offlineShell: OfflineShellState?
    public var queuedOutboxCount: Int
    public var unreadCount: Int

    public init(
        pairingId: String,
        instanceId: String,
        baseURL: String,
        displayName: String? = nil,
        alias: String? = nil,
        lastConnectedAtMs: Int64? = nil,
        lastActiveAtMs: Int64? = nil,
        handshake: CachedHandshake,
        push: PushRegistrationMeta = PushRegistrationMeta(),
        offlineShell: OfflineShellState? = nil,
        queuedOutboxCount: Int = 0,
        unreadCount: Int = 0
    ) {
        self.pairingId = pairingId.lowercased()
        self.instanceId = instanceId
        self.baseURL = baseURL
        self.displayName = displayName
        self.alias = alias
        self.lastConnectedAtMs = lastConnectedAtMs
        self.lastActiveAtMs = lastActiveAtMs
        self.handshake = handshake
        self.push = push
        self.offlineShell = offlineShell
        self.queuedOutboxCount = max(0, queuedOutboxCount)
        self.unreadCount = max(0, unreadCount)
    }

    public var pairingUUID: UUID? {
        Identifiers.parsePairingId(pairingId)?.uuid
    }

    public var effectiveDisplayName: String {
        if let alias, !alias.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return alias
        }
        if let displayName, !displayName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return displayName
        }
        if let parsed = try? NormalizedServerURL.parse(baseURL, requireExplicitScheme: true) {
            return parsed.origin.host
        }
        return baseURL
    }

    /// Encodes with explicit JSON `null` for every nullable field to match Zone A's strict parser.
    public func toJSONValue() -> JSONValue {
        .object([
            "pairing_id": .string(pairingId.lowercased()),
            "instance_id": .string(instanceId),
            "base_url": .string(baseURL),
            "display_name": displayName.map(JSONValue.string) ?? .null,
            "alias": alias.map(JSONValue.string) ?? .null,
            "last_connected_at": lastConnectedAtMs.map(JSONValue.int) ?? .null,
            "last_active_at": lastActiveAtMs.map(JSONValue.int) ?? .null,
            "handshake": handshake.toJSONValue(),
            "push": push.toJSONValue(),
            "offline_shell": offlineShell?.toJSONValue() ?? .null,
            "queued_outbox_count": .int(Int64(max(0, queuedOutboxCount))),
            "unread_count": .int(Int64(max(0, unreadCount))),
        ])
    }
}

public struct RegistryPrefs: Equatable, Sendable {
    public var theme: ThemePreference
    public var biometricLock: Bool
    public var autoOpenLastInstance: Bool

    public init(
        theme: ThemePreference = .dark,
        biometricLock: Bool = false,
        autoOpenLastInstance: Bool = true
    ) {
        self.theme = theme
        self.biometricLock = biometricLock
        self.autoOpenLastInstance = autoOpenLastInstance
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "theme": .string(theme.rawValue),
            "biometric_lock": .bool(biometricLock),
            "auto_open_last_instance": .bool(autoOpenLastInstance),
        ])
    }
}

public struct ReconcileCredentialsResult: Equatable, Sendable {
    public let registry: InstanceRegistry
    public let missingCredentialIds: [String]
    public let changed: Bool
}

/// Tier 2 device-only `InstanceRegistry` v1 (`specs/mobile-native.md` §3.5).
public struct InstanceRegistry: Equatable, Sendable {
    public let version: Int = ImpromptuConstants.registryVersion
    public var activePairingId: String?
    public var instances: [SavedInstance]
    public var prefs: RegistryPrefs

    public init(
        activePairingId: String? = nil,
        instances: [SavedInstance] = [],
        prefs: RegistryPrefs = RegistryPrefs()
    ) {
        self.activePairingId = activePairingId?.lowercased()
        self.instances = instances
        self.prefs = prefs
    }

    public static var empty: InstanceRegistry {
        InstanceRegistry()
    }

    public func instance(forPairingId pairingId: String) -> SavedInstance? {
        let key = pairingId.lowercased()
        return instances.first { $0.pairingId.lowercased() == key }
    }

    public func instances(matchingInstanceId instanceId: String) -> [SavedInstance] {
        instances.filter { $0.instanceId == instanceId }
    }

    public mutating func updateInstance(
        pairingId: String,
        _ transform: (inout SavedInstance) -> Void
    ) -> Bool {
        let key = pairingId.lowercased()
        guard let idx = instances.firstIndex(where: { $0.pairingId.lowercased() == key }) else {
            return false
        }
        transform(&instances[idx])
        return true
    }

    @discardableResult
    public mutating func removeInstance(pairingId: String) -> SavedInstance? {
        let key = pairingId.lowercased()
        guard let idx = instances.firstIndex(where: { $0.pairingId.lowercased() == key }) else {
            if activePairingId?.lowercased() == key {
                activePairingId = instances.first?.pairingId
            }
            return nil
        }
        let removed = instances.remove(at: idx)
        if activePairingId?.lowercased() == key {
            activePairingId = instances.first?.pairingId
        }
        return removed
    }

    /// Reconciles Tier 2 against present Tier 1 Keychain `pairing_id`s (§3.5).
    /// Any entry missing its Tier 1 slot clears `offline_shell = nil` and
    /// `queued_outbox_count = 0` so Zone A marks it `Re-pair required` and never boots it.
    public func reconcilingCredentials(presentPairingIds: Set<String>) -> ReconcileCredentialsResult {
        let normalized = Set(presentPairingIds.map { $0.lowercased() })
        var copy = self
        var missing: [String] = []
        var changed = false
        for idx in copy.instances.indices {
            let id = copy.instances[idx].pairingId.lowercased()
            if !normalized.contains(id) {
                missing.append(id)
                if copy.instances[idx].offlineShell != nil || copy.instances[idx].queuedOutboxCount != 0 {
                    copy.instances[idx].offlineShell = nil
                    copy.instances[idx].queuedOutboxCount = 0
                    changed = true
                }
            }
        }
        return ReconcileCredentialsResult(
            registry: copy,
            missingCredentialIds: missing,
            changed: changed
        )
    }

    public func toJSONValue() -> JSONValue {
        .object([
            "v": .int(Int64(version)),
            "active_pairing_id": activePairingId.map { .string($0.lowercased()) } ?? .null,
            "instances": .array(instances.map { $0.toJSONValue() }),
            "prefs": prefs.toJSONValue(),
        ])
    }

    public func encodeData() throws -> Data {
        let json = toJSONValue()
        do {
            try json.validate(
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: true
            )
            return try json.encodeData()
        } catch let err as JSONValidationError {
            throw RegistryError.invalidJSON(err)
        }
    }

    public static func decode(data: Data) throws -> InstanceRegistry {
        let json: JSONValue
        do {
            json = try JSONValue.parse(
                data: data,
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: true
            )
        } catch let err as JSONValidationError {
            throw RegistryError.invalidJSON(err)
        }
        return try fromJSONValue(json)
    }

    public static func fromJSONValue(_ value: JSONValue) throws -> InstanceRegistry {
        do {
            try value.validate(
                maxBytes: ImpromptuConstants.maxEnvelopeBytes,
                maxDepth: ImpromptuConstants.maxEnvelopeDepth,
                rejectTier1Keys: true
            )
        } catch let err as JSONValidationError {
            throw RegistryError.invalidJSON(err)
        }
        guard let obj = value.objectValue else {
            throw RegistryError.invalidField(path: "root", reason: "must be an object")
        }
        guard obj["v"]?.safeInt64Value == Int64(ImpromptuConstants.registryVersion) else {
            throw RegistryError.unsupportedVersion
        }
        guard let rawInstances = obj["instances"]?.arrayValue else {
            throw RegistryError.invalidField(path: "instances", reason: "must be an array")
        }
        var seen = Set<String>()
        var instances: [SavedInstance] = []
        instances.reserveCapacity(rawInstances.count)
        for (index, item) in rawInstances.enumerated() {
            let parsed = try parseSavedInstance(item, path: "instances[\(index)]")
            guard seen.insert(parsed.pairingId).inserted else {
                throw RegistryError.duplicatePairingId(parsed.pairingId)
            }
            instances.append(parsed)
        }

        let activeRaw = try readNullableString(obj, key: "active_pairing_id", path: "active_pairing_id")
        var activePairingId: String?
        if let activeRaw {
            guard let parsed = Identifiers.parsePairingId(activeRaw) else {
                throw RegistryError.invalidField(path: "active_pairing_id", reason: "must be a UUIDv4 or null")
            }
            activePairingId = seen.contains(parsed.canonical) ? parsed.canonical : nil
        }

        guard let prefsObj = obj["prefs"]?.objectValue else {
            throw RegistryError.invalidField(path: "prefs", reason: "must be an object")
        }
        guard let themeRaw = prefsObj["theme"]?.stringValue,
              let theme = ThemePreference(rawValue: themeRaw) else {
            throw RegistryError.invalidField(path: "prefs.theme", reason: "must be 'system', 'light', or 'dark'")
        }
        guard let biometricLock = prefsObj["biometric_lock"]?.boolValue else {
            throw RegistryError.invalidField(path: "prefs.biometric_lock", reason: "must be a boolean")
        }
        guard let autoOpen = prefsObj["auto_open_last_instance"]?.boolValue else {
            throw RegistryError.invalidField(path: "prefs.auto_open_last_instance", reason: "must be a boolean")
        }

        return InstanceRegistry(
            activePairingId: activePairingId,
            instances: instances,
            prefs: RegistryPrefs(
                theme: theme,
                biometricLock: biometricLock,
                autoOpenLastInstance: autoOpen
            )
        )
    }

    private static func parseSavedInstance(_ value: JSONValue, path: String) throws -> SavedInstance {
        guard let obj = value.objectValue else {
            throw RegistryError.invalidField(path: path, reason: "must be an object")
        }
        guard let pairingRaw = obj["pairing_id"]?.stringValue,
              let pairing = Identifiers.parsePairingId(pairingRaw) else {
            throw RegistryError.invalidField(path: "\(path).pairing_id", reason: "must be a UUIDv4")
        }
        guard let instanceId = obj["instance_id"]?.stringValue,
              Identifiers.isValidInstanceId(instanceId) else {
            throw RegistryError.invalidField(path: "\(path).instance_id", reason: "is invalid")
        }
        guard let baseURLRaw = obj["base_url"]?.stringValue else {
            throw RegistryError.invalidField(path: "\(path).base_url", reason: "must be a string")
        }
        let normalizedURL: NormalizedServerURL
        do {
            normalizedURL = try NormalizedServerURL.parse(baseURLRaw, requireExplicitScheme: true)
        } catch {
            throw RegistryError.invalidField(path: "\(path).base_url", reason: "is invalid (\(error))")
        }
        let displayName = try readNullableString(obj, key: "display_name", path: "\(path).display_name")
        let alias = try readNullableString(obj, key: "alias", path: "\(path).alias")
        if let alias, alias.count > ImpromptuConstants.maxAliasLength {
            throw RegistryError.invalidField(path: "\(path).alias", reason: "exceeds \(ImpromptuConstants.maxAliasLength) characters")
        }
        let lastConnected = try readNullableEpoch(obj, key: "last_connected_at", path: "\(path).last_connected_at")
        let lastActive = try readNullableEpoch(obj, key: "last_active_at", path: "\(path).last_active_at")

        guard let hsObj = obj["handshake"]?.objectValue else {
            throw RegistryError.invalidField(path: "\(path).handshake", reason: "must be an object")
        }
        let protoVer = try readNonNegInt(hsObj, key: "protocol_version", path: "\(path).handshake.protocol_version")
        let minProtoVer = try readNonNegInt(hsObj, key: "min_protocol_version", path: "\(path).handshake.min_protocol_version")
        guard let uiVersion = hsObj["ui_version"]?.stringValue,
              !uiVersion.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw RegistryError.invalidField(path: "\(path).handshake.ui_version", reason: "must be non-empty")
        }
        let authModes = try readStringArray(hsObj, key: "auth_modes", path: "\(path).handshake.auth_modes")
        let capabilities = try readStringArray(hsObj, key: "capabilities", path: "\(path).handshake.capabilities")
        let role: String?
        if let rawRole = hsObj["role"], !rawRole.isNull {
            guard let str = rawRole.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines), !str.isEmpty else {
                throw RegistryError.invalidField(path: "\(path).handshake.role", reason: "must be a non-empty string")
            }
            role = str
        } else {
            role = nil
        }
        let storeApiPrefix: String?
        if let rawPrefix = hsObj["store_api_prefix"], !rawPrefix.isNull {
            guard let str = rawPrefix.stringValue,
                  str.hasPrefix("/"),
                  let norm = try? NormalizedServerURL.normalizeBasePath(str),
                  !norm.isEmpty else {
                throw RegistryError.invalidField(path: "\(path).handshake.store_api_prefix", reason: "must be a valid path")
            }
            storeApiPrefix = norm
        } else {
            storeApiPrefix = nil
        }

        let serverVersion: String?
        if let rawServerVersion = hsObj["server_version"], !rawServerVersion.isNull {
            guard let str = rawServerVersion.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines), !str.isEmpty else {
                throw RegistryError.invalidField(path: "\(path).handshake.server_version", reason: "must be a non-empty string")
            }
            serverVersion = str
        } else {
            serverVersion = nil
        }

        guard let pushObj = obj["push"]?.objectValue else {
            throw RegistryError.invalidField(path: "\(path).push", reason: "must be an object")
        }
        guard let pushEnabled = pushObj["enabled"]?.boolValue else {
            throw RegistryError.invalidField(path: "\(path).push.enabled", reason: "must be a boolean")
        }
        let pushModeRaw = try readNullableString(pushObj, key: "mode", path: "\(path).push.mode")
        let pushMode: PushMode?
        if let pushModeRaw {
            guard let parsedMode = PushMode(rawValue: pushModeRaw) else {
                throw RegistryError.invalidField(path: "\(path).push.mode", reason: "must be 'e2ee', 'wake', or null")
            }
            pushMode = parsedMode
        } else {
            pushMode = nil
        }
        let relayURL = try readNullableString(pushObj, key: "relay_url", path: "\(path).push.relay_url")
        let routeId = try readNullableString(pushObj, key: "route_id", path: "\(path).push.route_id")
        let expiresAt = try readNullableEpoch(pushObj, key: "expires_at", path: "\(path).push.expires_at")

        guard let offlineRaw = obj["offline_shell"] else {
            throw RegistryError.invalidField(path: "\(path).offline_shell", reason: "must be an object or null")
        }
        let offlineShell: OfflineShellState? = offlineRaw.isNull
            ? nil
            : try OfflineShellState.fromJSONValue(offlineRaw, path: "\(path).offline_shell")

        let queued = try readNonNegInt(obj, key: "queued_outbox_count", path: "\(path).queued_outbox_count")
        let unread = try readNonNegInt(obj, key: "unread_count", path: "\(path).unread_count")

        return SavedInstance(
            pairingId: pairing.canonical,
            instanceId: instanceId,
            baseURL: normalizedURL.baseURLString,
            displayName: displayName,
            alias: alias,
            lastConnectedAtMs: lastConnected,
            lastActiveAtMs: lastActive,
            handshake: CachedHandshake(
                protocolVersion: protoVer,
                minProtocolVersion: minProtoVer,
                uiVersion: uiVersion,
                authModes: authModes,
                capabilities: capabilities,
                role: role,
                storeApiPrefix: storeApiPrefix,
                serverVersion: serverVersion
            ),
            push: PushRegistrationMeta(
                enabled: pushEnabled,
                mode: pushMode,
                relayURL: relayURL,
                routeId: routeId,
                expiresAtMs: expiresAt
            ),
            offlineShell: offlineShell,
            queuedOutboxCount: min(queued, ImpromptuConstants.maxQueuedOutboxCount),
            unreadCount: unread
        )
    }

    private static func readNullableString(_ obj: [String: JSONValue], key: String, path: String) throws -> String? {
        guard let raw = obj[key] else {
            throw RegistryError.invalidField(path: path, reason: "must be a string or null")
        }
        if raw.isNull { return nil }
        guard let str = raw.stringValue else {
            throw RegistryError.invalidField(path: path, reason: "must be a string or null")
        }
        return str
    }

    private static func readNullableEpoch(_ obj: [String: JSONValue], key: String, path: String) throws -> Int64? {
        guard let raw = obj[key] else {
            throw RegistryError.invalidField(path: path, reason: "must be a non-negative epoch ms or null")
        }
        if raw.isNull { return nil }
        guard let num = raw.finiteDoubleValue,
              num >= 0,
              num <= Double(ImpromptuConstants.maxSafeJSInteger) else {
            throw RegistryError.invalidField(path: path, reason: "must be a non-negative epoch ms or null")
        }
        return Int64(num.rounded(.towardZero))
    }

    private static func readNonNegInt(_ obj: [String: JSONValue], key: String, path: String) throws -> Int {
        guard let raw = obj[key]?.safeInt64Value, raw >= 0, raw <= Int64(Int32.max) else {
            throw RegistryError.invalidField(path: path, reason: "must be a non-negative integer")
        }
        return Int(raw)
    }

    private static func readStringArray(_ obj: [String: JSONValue], key: String, path: String) throws -> [String] {
        guard let items = obj[key]?.arrayValue else {
            throw RegistryError.invalidField(path: path, reason: "must be a string array")
        }
        var out: [String] = []
        out.reserveCapacity(items.count)
        for item in items {
            guard let str = item.stringValue else {
                throw RegistryError.invalidField(path: path, reason: "must be a string array")
            }
            out.append(str)
        }
        return out
    }
}

/// Persistence interface for Tier 2 `InstanceRegistry` v1.
public protocol RegistryStore: Sendable {
    func load() throws -> InstanceRegistry
    func save(_ registry: InstanceRegistry) throws
}

/// In-memory `RegistryStore` for unit tests.
public final class InMemoryRegistryStore: RegistryStore, @unchecked Sendable {
    private let lock = NSLock()
    private var storedData: Data?

    public init(initial: InstanceRegistry? = nil) throws {
        if let initial {
            self.storedData = try initial.encodeData()
        }
    }

    public func load() throws -> InstanceRegistry {
        lock.lock()
        let snapshot = storedData
        lock.unlock()
        guard let snapshot else { return .empty }
        return try InstanceRegistry.decode(data: snapshot)
    }

    public func save(_ registry: InstanceRegistry) throws {
        let data = try registry.encodeData()
        lock.lock()
        storedData = data
        lock.unlock()
    }
}

/// `UserDefaults`-backed Tier 2 `InstanceRegistry` store (`imp.instances.v1`)
/// using the app's standard sandbox container by default.
public final class UserDefaultsRegistryStore: RegistryStore, @unchecked Sendable {
    private let lock = NSLock()
    private let defaults: UserDefaults
    private let key: String

    public init(
        defaults: UserDefaults = .standard,
        key: String = ImpromptuConstants.registryStorageKey
    ) {
        self.defaults = defaults
        self.key = key
    }

    public func load() throws -> InstanceRegistry {
        lock.lock()
        let rawData = defaults.data(forKey: key)
        let rawString = rawData == nil ? defaults.string(forKey: key) : nil
        lock.unlock()
        if let rawData {
            return try InstanceRegistry.decode(data: rawData)
        }
        if let rawString, let data = rawString.data(using: .utf8) {
            return try InstanceRegistry.decode(data: data)
        }
        return .empty
    }

    public func save(_ registry: InstanceRegistry) throws {
        let data = try registry.encodeData()
        lock.lock()
        defaults.set(data, forKey: key)
        lock.unlock()
    }
}
