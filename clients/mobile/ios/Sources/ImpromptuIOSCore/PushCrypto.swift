import Foundation
#if canImport(CryptoKit)
import CryptoKit
#endif
#if canImport(Security)
import Security
#endif
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif

/// Errors raised by push cryptography, relay URL validation, and deep-link parsing.
public enum PushCryptoError: Error, LocalizedError, Equatable, Sendable, CustomStringConvertible {
    case unsupportedPlatform
    case invalidBase64URL
    case invalidPrivateKey
    case invalidPublicKey
    case invalidEncapsulatedKey
    case invalidCiphertext
    case invalidPlaintext
    case randomFailure
    case encryptionFailed
    case decryptionFailed
    case invalidRelayURL(String)
    case invalidPushToken
    case invalidDeepLink

    public var description: String {
        switch self {
        case .unsupportedPlatform: return "CryptoKit HPKE is unavailable on this platform."
        case .invalidBase64URL: return "Value is not valid unpadded base64url."
        case .invalidPrivateKey: return "Invalid NIST P-256 private key."
        case .invalidPublicKey: return "Invalid uncompressed NIST P-256 public key."
        case .invalidEncapsulatedKey: return "Invalid HPKE encapsulated P-256 key."
        case .invalidCiphertext: return "Invalid HPKE ciphertext length."
        case .invalidPlaintext: return "Invalid HPKE plaintext length."
        case .randomFailure: return "Failed to generate cryptographic random bytes."
        case .encryptionFailed: return "HPKE encryption failed."
        case .decryptionFailed: return "HPKE decryption failed."
        case let .invalidRelayURL(reason): return "Invalid push relay URL: \(reason)."
        case .invalidPushToken: return "Invalid APNs push token."
        case .invalidDeepLink: return "Invalid notification deep link."
        }
    }

    public var errorDescription: String? { description }
}

/// Strict unpadded RFC 4648 base64url codec matching Rust `URL_SAFE_NO_PAD`.
public enum Base64URL {
    public static func encode(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    public static func decode(_ raw: String) throws -> Data {
        guard !raw.isEmpty, raw.utf8.count % 4 != 1 else {
            throw PushCryptoError.invalidBase64URL
        }
        for byte in raw.utf8 {
            let ok = (0x30...0x39).contains(byte)
                || (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || byte == 0x2D || byte == 0x5F
            if !ok {
                throw PushCryptoError.invalidBase64URL
            }
        }
        var standard = raw
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let rem = standard.utf8.count % 4
        if rem > 0 {
            standard.append(String(repeating: "=", count: 4 - rem))
        }
        guard let decoded = Data(base64Encoded: standard),
              encode(decoded) == raw else {
            throw PushCryptoError.invalidBase64URL
        }
        return decoded
    }
}

/// Raw NIST P-256 keypair scoped strictly to one `pairing_id`.
public struct PushKeyPair: Equatable, Sendable, CustomDebugStringConvertible {
    /// 32-byte big-endian P-256 scalar.
    public let privateKey: Data
    /// 65-byte uncompressed SEC1 point (`0x04 || x || y`).
    public let publicKey: Data

    public init(privateKey: Data, publicKey: Data) {
        self.privateKey = privateKey
        self.publicKey = publicKey
    }

    public var debugDescription: String {
        "PushKeyPair(publicKeyBytes: \(publicKey.count), privateKey: <redacted>)"
    }
}

/// Single-shot RFC 9180 HPKE Base mode ciphertext (`enc` + `ct` including 16-byte GCM tag).
public struct PushSealedPayload: Equatable, Sendable, CustomDebugStringConvertible {
    public let enc: Data
    public let ct: Data

    public init(enc: Data, ct: Data) {
        self.enc = enc
        self.ct = ct
    }

    public var debugDescription: String {
        "PushSealedPayload(encBytes: \(enc.count), ctBytes: \(ct.count))"
    }
}

/// RFC 9180 HPKE Base mode (`DHKEM(P-256, HKDF-SHA256)`, `HKDF-SHA256`, `AES-256-GCM`)
/// and constant-time comparison helpers matching `clients/web/src/push/crypto.rs`.
public enum PushCrypto {
    public static let algorithm = "hpke-p256-hkdf-sha256-aes256gcm"
    public static let pushInfo = Data("imp-push-v1".utf8)
    public static let privateKeyLength = 32
    public static let publicKeyLength = 65
    public static let senderTagLength = 16
    public static let minCiphertextLength = 16
    public static let maxCiphertextLength = 2_560
    public static let maxPlaintextLength = 2_048
    public static let minPushTokenHexLength = 32
    public static let maxPushTokenHexLength = 256
    public static let maxRouteIdLength = 64
    public static let maxOpaqueIdLength = 64
    public static let maxRelayTokenLength = 2_048
    public static let maxRevokeSecretLength = 256

    public static func generateKeyPair() throws -> PushKeyPair {
        #if canImport(CryptoKit)
        let key = P256.KeyAgreement.PrivateKey()
        let priv = key.rawRepresentation
        let pub = key.publicKey.x963Representation
        guard priv.count == privateKeyLength,
              pub.count == publicKeyLength,
              pub.first == 0x04 else {
            throw PushCryptoError.invalidPrivateKey
        }
        return PushKeyPair(privateKey: priv, publicKey: pub)
        #else
        throw PushCryptoError.unsupportedPlatform
        #endif
    }

    public static func publicKey(fromPrivateKey raw: Data) throws -> Data {
        guard raw.count == privateKeyLength else {
            throw PushCryptoError.invalidPrivateKey
        }
        #if canImport(CryptoKit)
        do {
            let key = try P256.KeyAgreement.PrivateKey(rawRepresentation: raw)
            let pub = key.publicKey.x963Representation
            guard pub.count == publicKeyLength, pub.first == 0x04 else {
                throw PushCryptoError.invalidPublicKey
            }
            return pub
        } catch {
            throw PushCryptoError.invalidPrivateKey
        }
        #else
        throw PushCryptoError.unsupportedPlatform
        #endif
    }

    public static func generateSenderTag() throws -> Data {
        try randomBytes(count: senderTagLength)
    }

    public static func randomBytes(count: Int) throws -> Data {
        guard count > 0 else { return Data() }
        var bytes = [UInt8](repeating: 0, count: count)
        #if canImport(Security)
        let status = SecRandomCopyBytes(kSecRandomDefault, count, &bytes)
        guard status == errSecSuccess else {
            throw PushCryptoError.randomFailure
        }
        #else
        var rng = SystemRandomNumberGenerator()
        for idx in bytes.indices {
            bytes[idx] = UInt8.random(in: 0...255, using: &rng)
        }
        #endif
        return Data(bytes)
    }

    /// Builds canonical HPKE AAD: `route_id || 0x00 || instance_id || 0x00 || msg_id`.
    public static func buildAAD(routeId: String, instanceId: String, msgId: String) -> Data {
        var aad = Data()
        aad.reserveCapacity(routeId.utf8.count + instanceId.utf8.count + msgId.utf8.count + 2)
        aad.append(contentsOf: routeId.utf8)
        aad.append(0x00)
        aad.append(contentsOf: instanceId.utf8)
        aad.append(0x00)
        aad.append(contentsOf: msgId.utf8)
        return aad
    }

    public static func sealBase(
        publicKey: Data,
        info: Data,
        aad: Data,
        plaintext: Data
    ) throws -> PushSealedPayload {
        guard publicKey.count == publicKeyLength, publicKey.first == 0x04 else {
            throw PushCryptoError.invalidPublicKey
        }
        guard plaintext.count <= maxPlaintextLength else {
            throw PushCryptoError.invalidPlaintext
        }
        #if canImport(CryptoKit)
        let recipientKey: P256.KeyAgreement.PublicKey
        do {
            recipientKey = try P256.KeyAgreement.PublicKey(x963Representation: publicKey)
        } catch {
            throw PushCryptoError.invalidPublicKey
        }
        do {
            var sender = try HPKE.Sender(
                recipientKey: recipientKey,
                ciphersuite: .P256_SHA256_AES_GCM_256,
                info: info
            )
            // Copy into zero-based Data because CryptoKit may return a non-zero-startIndex slice.
            let ct = Data(try sender.seal(plaintext, authenticating: aad))
            let enc = Data(sender.encapsulatedKey)
            guard enc.count == publicKeyLength, enc.first == 0x04 else {
                throw PushCryptoError.encryptionFailed
            }
            return PushSealedPayload(enc: enc, ct: ct)
        } catch {
            throw PushCryptoError.encryptionFailed
        }
        #else
        throw PushCryptoError.unsupportedPlatform
        #endif
    }

    public static func openBase(
        privateKey: Data,
        enc: Data,
        info: Data,
        aad: Data,
        ciphertext: Data
    ) throws -> Data {
        guard privateKey.count == privateKeyLength else {
            throw PushCryptoError.invalidPrivateKey
        }
        guard enc.count == publicKeyLength, enc.first == 0x04 else {
            throw PushCryptoError.invalidEncapsulatedKey
        }
        guard (minCiphertextLength...maxCiphertextLength).contains(ciphertext.count) else {
            throw PushCryptoError.invalidCiphertext
        }
        #if canImport(CryptoKit)
        let sk: P256.KeyAgreement.PrivateKey
        do {
            sk = try P256.KeyAgreement.PrivateKey(rawRepresentation: privateKey)
        } catch {
            throw PushCryptoError.invalidPrivateKey
        }
        do {
            var recipient = try HPKE.Recipient(
                privateKey: sk,
                ciphersuite: .P256_SHA256_AES_GCM_256,
                info: info,
                encapsulatedKey: enc
            )
            return Data(try recipient.open(ciphertext, authenticating: aad))
        } catch {
            throw PushCryptoError.decryptionFailed
        }
        #else
        throw PushCryptoError.unsupportedPlatform
        #endif
    }

    /// Compares two byte buffers without short-circuiting on the first differing byte.
    public static func constantTimeEqual(_ lhs: Data, _ rhs: Data) -> Bool {
        let maxLen = max(lhs.count, rhs.count)
        var diff: Int = lhs.count ^ rhs.count
        lhs.withUnsafeBytes { lp in
            rhs.withUnsafeBytes { rp in
                for idx in 0..<maxLen {
                    let a = idx < lp.count ? lp[idx] : 0
                    let b = idx < rp.count ? rp[idx] : 0
                    diff |= Int(a ^ b)
                }
            }
        }
        return diff == 0
    }

    public static func hexEncode(_ data: Data) -> String {
        let alphabet = Array("0123456789abcdef".utf8)
        var out: [UInt8] = []
        out.reserveCapacity(data.count * 2)
        for byte in data {
            out.append(alphabet[Int(byte >> 4)])
            out.append(alphabet[Int(byte & 0x0F)])
        }
        return String(decoding: out, as: UTF8.self)
    }

    public static func normalizePushTokenHex(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let count = trimmed.utf8.count
        guard (minPushTokenHexLength...maxPushTokenHexLength).contains(count),
              count.isMultiple(of: 2) else {
            throw PushCryptoError.invalidPushToken
        }
        for byte in trimmed.utf8 {
            let isHex = (0x30...0x39).contains(byte)
                || (0x41...0x46).contains(byte)
                || (0x61...0x66).contains(byte)
            if !isHex {
                throw PushCryptoError.invalidPushToken
            }
        }
        return trimmed.lowercased()
    }

    public static func isValidRouteId(_ raw: String) -> Bool {
        guard (1...maxRouteIdLength).contains(raw.utf8.count) else { return false }
        return raw.utf8.allSatisfy { b in
            (0x30...0x39).contains(b)
                || (0x41...0x5A).contains(b)
                || (0x61...0x7A).contains(b)
                || b == 0x5F || b == 0x2D
        }
    }

    public static func isValidOpaqueId(_ raw: String, maxBytes: Int = maxOpaqueIdLength) -> Bool {
        guard (1...maxBytes).contains(raw.utf8.count) else { return false }
        return raw.utf8.allSatisfy { b in
            (0x30...0x39).contains(b)
                || (0x41...0x5A).contains(b)
                || (0x61...0x7A).contains(b)
                || b == 0x2E || b == 0x5F || b == 0x3A || b == 0x2D
        }
    }

    public static func isValidOpaqueToken(_ raw: String, maxBytes: Int = maxRelayTokenLength) -> Bool {
        guard (1...maxBytes).contains(raw.utf8.count) else { return false }
        return raw.utf8.allSatisfy { b in
            (0x30...0x39).contains(b)
                || (0x41...0x5A).contains(b)
                || (0x61...0x7A).contains(b)
                || b == 0x2E || b == 0x5F || b == 0x2D
        }
    }
}

/// APNs push environment reported to `push-relay` `POST /v1/register`.
public enum PushEnvironment: String, Codable, Equatable, Sendable {
    case prod
    case sandbox

    public static func current(bundle: Bundle = .main) -> PushEnvironment {
        let provisionData = bundle.url(forResource: "embedded", withExtension: "mobileprovision")
            .flatMap { try? Data(contentsOf: $0) }
        #if DEBUG
        let isDebug = true
        #else
        let isDebug = false
        #endif
        return detect(mobileProvisionData: provisionData, isDebugBuild: isDebug)
    }

    public static func detect(mobileProvisionData: Data?, isDebugBuild: Bool) -> PushEnvironment {
        if let data = mobileProvisionData,
           data.count <= 256 * 1024,
           let start = data.range(of: Data("<?xml".utf8))?.lowerBound,
           let end = data.range(of: Data("</plist>".utf8), in: start..<data.endIndex)?.upperBound {
            let slice = data.subdata(in: start..<end)
            if let plist = try? PropertyListSerialization.propertyList(from: slice, format: nil) as? [String: Any],
               let entitlements = plist["Entitlements"] as? [String: Any],
               let aps = (entitlements["aps-environment"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
                if aps == "production" { return .prod }
                if aps == "development" { return .sandbox }
            }
        }
        return isDebugBuild ? .sandbox : .prod
    }
}

/// Canonicalizes and validates `push-relay` base URLs matching `clients/web/src/push/ssrf.rs`.
public enum PushRelayURL {
    public static let maxBytes = 1_024

    /// Resolves a configured `IMPPushRelayURL` `Info.plist` value, defaulting to
    /// `defaultPushRelayURL` only when absent, empty, or the unexpanded
    /// `$(IMP_PUSH_RELAY_URL)` build setting. Invalid overrides (including other
    /// `$(...)` values) pass through verbatim so `normalize` fails closed instead of
    /// routing APNs device tokens to the default public relay.
    public static func resolveConfigured(_ raw: String?) -> String {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty,
              trimmed != "$(IMP_PUSH_RELAY_URL)" else {
            return ImpromptuConstants.defaultPushRelayURL
        }
        return trimmed
    }

    public static func normalize(_ raw: String, allowLoopbackHTTP: Bool = false) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= maxBytes else {
            throw PushCryptoError.invalidRelayURL("must be 1...\(maxBytes) bytes")
        }
        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                throw PushCryptoError.invalidRelayURL("contains whitespace or control characters")
            }
        }
        guard !trimmed.contains("?"), !trimmed.contains("#"), !trimmed.contains("\\") else {
            throw PushCryptoError.invalidRelayURL("must not contain query, fragment, or backslash")
        }
        guard let schemeRange = trimmed.range(of: "://") else {
            throw PushCryptoError.invalidRelayURL("missing scheme")
        }
        let afterScheme = trimmed[schemeRange.upperBound...]
        let authority: Substring
        let rawPath: Substring
        if let slash = afterScheme.firstIndex(of: "/") {
            authority = afterScheme[..<slash]
            rawPath = afterScheme[slash...]
        } else {
            authority = afterScheme
            rawPath = ""
        }
        guard !authority.contains("@") else {
            throw PushCryptoError.invalidRelayURL("must not contain credentials")
        }
        guard !rawPath.contains("//") else {
            throw PushCryptoError.invalidRelayURL("path must not contain '//'")
        }
        for seg in rawPath.split(separator: "/") where seg == "." || seg == ".." {
            throw PushCryptoError.invalidRelayURL("path must not contain dot segments")
        }
        guard let comps = URLComponents(string: trimmed),
              let scheme = comps.scheme?.lowercased(),
              comps.user == nil,
              comps.password == nil,
              comps.query == nil,
              comps.fragment == nil,
              let rawHost = comps.host?.lowercased(),
              !rawHost.isEmpty else {
            throw PushCryptoError.invalidRelayURL("malformed URL")
        }
        if let port = comps.port, !(1...65_535).contains(port) {
            throw PushCryptoError.invalidRelayURL("invalid port")
        }
        let bareHost = rawHost.hasPrefix("[") && rawHost.hasSuffix("]")
            ? String(rawHost.dropFirst().dropLast())
            : rawHost
        let isLoopback = isLoopbackHost(bareHost)
        if scheme == "http" {
            guard allowLoopbackHTTP && isLoopback else {
                throw PushCryptoError.invalidRelayURL("must use https://")
            }
        } else if scheme == "https" {
            if isDisallowedPublicHost(bareHost) && !(allowLoopbackHTTP && isLoopback) {
                throw PushCryptoError.invalidRelayURL("private, loopback, or metadata hosts are forbidden")
            }
        } else {
            throw PushCryptoError.invalidRelayURL("must use https://")
        }

        let formattedHost = bareHost.contains(":") ? "[\(bareHost)]" : bareHost
        let defaultPort = scheme == "https" ? 443 : 80
        let portSuffix: String
        if let port = comps.port, port != defaultPort {
            portSuffix = ":\(port)"
        } else {
            portSuffix = ""
        }
        var cleanPath = comps.percentEncodedPath
        while cleanPath.hasSuffix("/") {
            cleanPath.removeLast()
        }
        return "\(scheme)://\(formattedHost)\(portSuffix)\(cleanPath)"
    }

    private static func isLoopbackHost(_ host: String) -> Bool {
        if host == "localhost" || host == "127.0.0.1" || host == "::1" {
            return true
        }
        return false
    }

    private static func isDisallowedPublicHost(_ host: String) -> Bool {
        let trimmed = host.hasSuffix(".") ? String(host.dropLast()) : host
        if trimmed == "localhost"
            || trimmed.hasSuffix(".localhost")
            || trimmed.hasSuffix(".local")
            || trimmed.hasSuffix(".internal")
            || trimmed == "metadata" {
            return true
        }
        #if canImport(Darwin) || canImport(Glibc)
        var v4 = in_addr()
        if trimmed.withCString({ inet_pton(AF_INET, $0, &v4) }) == 1 {
            let b = withUnsafeBytes(of: v4.s_addr) { Array($0) }
            return isNonPublicIPv4(b[0], b[1], b[2], b[3])
        }
        var v6 = in6_addr()
        if trimmed.withCString({ inet_pton(AF_INET6, $0, &v6) }) == 1 {
            let b = withUnsafeBytes(of: v6) { Array($0) }
            let allZero = b.allSatisfy { $0 == 0 }
            let loopback = b[0..<15].allSatisfy { $0 == 0 } && b[15] == 1
            let ula = (b[0] & 0xFE) == 0xFC
            let linkLocal = b[0] == 0xFE && (b[1] & 0xC0) == 0x80
            let multicast = b[0] == 0xFF
            let v4Mapped = b[0..<10].allSatisfy { $0 == 0 } && b[10] == 0xFF && b[11] == 0xFF
            if allZero || loopback || ula || linkLocal || multicast {
                return true
            }
            if v4Mapped {
                return isNonPublicIPv4(b[12], b[13], b[14], b[15])
            }
            return false
        }
        #endif
        return !trimmed.contains(".")
    }

    private static func isNonPublicIPv4(_ a: UInt8, _ b: UInt8, _ c: UInt8, _ d: UInt8) -> Bool {
        _ = (c, d)
        return a == 0
            || a == 10
            || (a == 100 && (b & 0xC0) == 64)
            || a == 127
            || (a == 169 && b == 254)
            || (a == 172 && (16...31).contains(b))
            || (a == 192 && b == 168)
            || a >= 224
    }
}

/// Validated native notification-tap deep link targeting an exact `(pairing_id, store?, view, channel, thread)`.
public struct NotificationDeepLink: Equatable, Sendable {
    public static let userInfoKey = "imp_route"
    private static let allowedKeys: Set<String> = ["pairing_id", "store", "view", "channel", "thread"]

    public let pairingId: String
    public let route: InstanceRoute

    public init(pairingId: String, route: InstanceRoute) throws {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw PushCryptoError.invalidDeepLink
        }
        guard Self.isSafeSegment(route.view),
              route.store.map(Identifiers.isValidSpaceId) ?? true,
              route.channel.map(Self.isSafeSegment) ?? true,
              route.thread.map(Self.isSafeSegment) ?? true else {
            throw PushCryptoError.invalidDeepLink
        }
        self.pairingId = parsed.canonical
        self.route = route
    }

    public func toUserInfo() -> [String: String] {
        var out: [String: String] = [
            "pairing_id": pairingId,
            "view": route.view,
        ]
        if let store = route.store { out["store"] = store }
        if let channel = route.channel { out["channel"] = channel }
        if let thread = route.thread { out["thread"] = thread }
        return out
    }

    public static func parse(userInfo: [AnyHashable: Any]) -> NotificationDeepLink? {
        guard let rawDict = userInfo[userInfoKey] as? [AnyHashable: Any] else {
            return nil
        }
        var dict: [String: String] = [:]
        for (rawKey, rawVal) in rawDict {
            guard let key = rawKey as? String, allowedKeys.contains(key) else {
                return nil
            }
            if rawVal is NSNull { continue }
            guard let str = rawVal as? String else { return nil }
            dict[key] = str
        }
        if let store = dict["store"], !Identifiers.isValidSpaceId(store) {
            return nil
        }
        guard let pairingId = dict["pairing_id"],
              let view = dict["view"],
              let route = try? InstanceRoute(
                  view: view,
                  channel: dict["channel"],
                  thread: dict["thread"],
                  store: dict["store"]
              ) else {
            return nil
        }
        return try? NotificationDeepLink(pairingId: pairingId, route: route)
    }

    /// Resolves strictly against an already-paired `SavedInstance` by exact `pairing_id`.
    public func resolve(in registry: InstanceRegistry) -> SavedInstance? {
        registry.instance(forPairingId: pairingId)
    }

    private static func isSafeSegment(_ value: String) -> Bool {
        value != "." && value != ".." && Identifiers.isValidRouteToken(value)
    }
}

/// Relay-issued sealed route credential stored strictly in Tier 1 Keychain.
public struct RelayRouteCredential: Codable, Equatable, Sendable, CustomDebugStringConvertible {
    public let relayToken: String
    public let routeId: String
    public let revokeSecret: String
    public let expiresAtMs: Int64
    public let pushTokenHex: String
    public let env: PushEnvironment

    public init(
        relayToken: String,
        routeId: String,
        revokeSecret: String,
        expiresAtMs: Int64,
        pushTokenHex: String,
        env: PushEnvironment
    ) {
        self.relayToken = relayToken
        self.routeId = routeId
        self.revokeSecret = revokeSecret
        self.expiresAtMs = expiresAtMs
        self.pushTokenHex = pushTokenHex.lowercased()
        self.env = env
    }

    public func needsRotation(
        nowMs: Int64,
        pushTokenHex: String,
        env: PushEnvironment,
        leewayMs: Int64 = ImpromptuConstants.pushRelayRotationLeewayMs
    ) -> Bool {
        self.pushTokenHex != pushTokenHex.lowercased()
            || self.env != env
            || expiresAtMs - nowMs <= leewayMs
    }

    public var debugDescription: String {
        "RelayRouteCredential(routeId: <redacted>, env: \(env.rawValue), expiresAtMs: \(expiresAtMs))"
    }
}

/// Per-`pairing_id` Tier 1 push keys and relay routes stored in the shared App Group Keychain.
public struct PairingPushCredentials: Codable, Equatable, Sendable, CustomDebugStringConvertible {
    public let pairingId: String
    public let instanceId: String
    public var deviceId: String
    public var relayURL: String
    public var mode: PushMode
    public var silentEnabled: Bool
    public let privateKeyB64URL: String
    public let publicKeyB64URL: String
    public let senderTagB64URL: String
    public var route: RelayRouteCredential
    public var liveActivityRoute: RelayRouteCredential?
    public var mutedChannels: [String]
    public var updatedAtMs: Int64

    public init(
        pairingId: String,
        instanceId: String,
        deviceId: String,
        relayURL: String,
        mode: PushMode,
        silentEnabled: Bool = true,
        privateKeyB64URL: String,
        publicKeyB64URL: String,
        senderTagB64URL: String,
        route: RelayRouteCredential,
        liveActivityRoute: RelayRouteCredential? = nil,
        mutedChannels: [String] = [],
        updatedAtMs: Int64
    ) {
        self.pairingId = pairingId.lowercased()
        self.instanceId = instanceId
        self.deviceId = deviceId
        self.relayURL = relayURL
        self.mode = mode
        self.silentEnabled = silentEnabled
        self.privateKeyB64URL = privateKeyB64URL
        self.publicKeyB64URL = publicKeyB64URL
        self.senderTagB64URL = senderTagB64URL
        self.route = route
        self.liveActivityRoute = liveActivityRoute
        self.mutedChannels = mutedChannels
        self.updatedAtMs = updatedAtMs
    }

    public var registrationMeta: PushRegistrationMeta {
        PushRegistrationMeta(
            enabled: true,
            mode: mode,
            relayURL: relayURL,
            routeId: route.routeId,
            expiresAtMs: route.expiresAtMs
        )
    }

    public var debugDescription: String {
        "PairingPushCredentials(pairingId: \(pairingId), instanceId: \(instanceId), mode: \(mode.rawValue), hasLiveActivity: \(liveActivityRoute != nil), secrets: <redacted>)"
    }
}

/// Abstract Tier 1 store for per-`pairing_id` push keys and relay secrets.
public protocol PushCredentialStore: Sendable {
    func load(pairingId: String) throws -> PairingPushCredentials?
    func save(_ credentials: PairingPushCredentials) throws
    func delete(pairingId: String) throws
    func listPairingIds() throws -> [String]
}

/// Thread-safe in-memory `PushCredentialStore` supporting before-first-unlock simulation in tests.
public final class InMemoryPushCredentialStore: PushCredentialStore, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String: Data] = [:]
    private var lockedBFU = false

    public init() {}

    public func setLockedBeforeFirstUnlock(_ locked: Bool) {
        lock.lock()
        lockedBFU = locked
        lock.unlock()
    }

    public func load(pairingId: String) throws -> PairingPushCredentials? {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        lock.lock()
        let isLocked = lockedBFU
        let data = items[parsed.canonical]
        lock.unlock()
        if isLocked {
            throw CredentialStoreError.lockedBeforeFirstUnlock
        }
        guard let data else { return nil }
        do {
            return try JSONDecoder().decode(PairingPushCredentials.self, from: data)
        } catch {
            throw CredentialStoreError.decodingFailed
        }
    }

    public func save(_ credentials: PairingPushCredentials) throws {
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
        if lockedBFU {
            throw CredentialStoreError.lockedBeforeFirstUnlock
        }
        items[parsed.canonical] = data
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
        defer { lock.unlock() }
        if lockedBFU {
            throw CredentialStoreError.lockedBeforeFirstUnlock
        }
        return items.keys.sorted()
    }
}

#if canImport(Security)
/// Shared App Group Keychain store for per-`pairing_id` P-256 keys, `sender_tag`,
/// and relay credentials (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, non-syncing).
public final class KeychainPushCredentialStore: PushCredentialStore, @unchecked Sendable {
    private let blobs: KeychainBlobStore

    public init(
        service: String = ImpromptuConstants.pushKeychainService,
        accessGroup: String? = ImpromptuConstants.defaultAppGroupIdentifier
    ) {
        self.blobs = KeychainBlobStore(
            service: service,
            accessGroup: accessGroup,
            migrateLegacyDefaultGroup: false
        )
    }

    public func load(pairingId: String) throws -> PairingPushCredentials? {
        guard let parsed = Identifiers.parsePairingId(pairingId) else {
            throw CredentialStoreError.invalidPairingId(pairingId)
        }
        guard let data = try blobs.load(account: parsed.canonical) else {
            return nil
        }
        do {
            return try JSONDecoder().decode(PairingPushCredentials.self, from: data)
        } catch {
            throw CredentialStoreError.decodingFailed
        }
    }

    public func save(_ credentials: PairingPushCredentials) throws {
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
