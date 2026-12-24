import CryptoKit
import Foundation
#if canImport(Darwin)
import Darwin
#elseif canImport(Glibc)
import Glibc
#endif
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// Active source of the verified Impromptu Web UI asset bundle (`specs/mobile-native.md` §2.6).
public enum UIBundleSource: String, Codable, Equatable, Sendable {
    case bundled
    case hotReload = "hot_reload"
}

/// Outcome of a live UI hot-reload manifest check.
public enum UIBundleCheckOutcome: String, Codable, Equatable, Sendable {
    case upToDate = "up_to_date"
    case updated
    case pinned
    case rolledBack = "rolled_back"
    case rejected
}

/// Per-file digest entry inside `ui-bundle-manifest.json`.
public struct UIBundleFileEntry: Codable, Equatable, Sendable {
    public let bytes: UInt64
    public let sha256: String

    public init(bytes: UInt64, sha256: String) {
        self.bytes = bytes
        self.sha256 = sha256
    }
}

/// Per-plugin bundle digest summary inside `ui-bundle-manifest.json`.
public struct UIBundlePluginEntry: Codable, Equatable, Sendable {
    public let files: Int
    public let hash: String

    public init(files: Int, hash: String) {
        self.files = files
        self.hash = hash
    }
}

/// Fail-closed validation errors for `ui-bundle-manifest.json` and hot-reload bundles.
public enum UIBundleError: Error, Equatable, Sendable, CustomStringConvertible {
    case invalidManifest(String)
    case incompatibleAppVersion(required: String, current: String)
    case disallowedAssetPath(String)
    case signatureMissing
    case signatureInvalid(String)
    case integrityFailure(String)
    case quarantinedVersion(String)
    case insecureManifestURL(String)
    case fetchFailed(String)
    case ioFailed(String)

    public var description: String {
        switch self {
        case let .invalidManifest(msg): return "Invalid UI bundle manifest: \(msg)"
        case let .incompatibleAppVersion(req, cur):
            return "UI bundle requires app version >=\(req) (current \(cur))"
        case let .disallowedAssetPath(path):
            return "Disallowed UI bundle path '\(path)' (interpreted web assets only)"
        case .signatureMissing:
            return "UI bundle manifest is missing required Ed25519 signature"
        case let .signatureInvalid(msg):
            return "UI bundle Ed25519 signature check failed: \(msg)"
        case let .integrityFailure(msg):
            return "UI bundle integrity verification failed: \(msg)"
        case let .quarantinedVersion(ver):
            return "UI bundle version '\(ver)' is quarantined after a prior boot failure"
        case let .insecureManifestURL(msg):
            return "Rejected UI bundle manifest URL: \(msg)"
        case let .fetchFailed(msg):
            return "Failed to fetch UI bundle: \(msg)"
        case let .ioFailed(msg):
            return "UI bundle storage error: \(msg)"
        }
    }
}

/// Parsed and validated `ui-bundle-manifest.json` (1:1 with Rust `UiBundleManifest` & TS `UiBundleManifest`).
public struct UIBundleManifest: Codable, Equatable, Sendable {
    public let schemaVersion: Int
    public let uiVersion: String
    public let minAppVersion: String
    public let assetManifestHash: String
    public let files: [String: UIBundleFileEntry]
    public let plugins: [String: UIBundlePluginEntry]
    public let keyId: String?
    public let signature: String?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case uiVersion = "ui_version"
        case minAppVersion = "min_app_version"
        case assetManifestHash = "asset_manifest_hash"
        case files
        case plugins
        case keyId = "key_id"
        case signature
    }

    /// Apple App Store Guideline 2.5.2 allowlist: strictly interpreted web assets + plugin.toml metadata.
    public static let allowedExtensions: Set<String> = [
        "html", "js", "mjs", "css", "json", "svg", "png", "jpg", "jpeg",
        "webp", "ico", "woff2", "woff", "webmanifest", "txt",
    ]

    public static func isValidUIVersion(_ raw: String) -> Bool {
        guard !raw.isEmpty, raw.utf8.count <= ImpromptuConstants.maxUIVersionLength,
              !raw.contains("..") else {
            return false
        }
        var iter = raw.utf8.makeIterator()
        guard let first = iter.next(), isASCIIAlnum(first) else { return false }
        while let b = iter.next() {
            guard isASCIIAlnum(b) || b == UInt8(ascii: ".") || b == UInt8(ascii: "_") || b == UInt8(ascii: "-") else {
                return false
            }
        }
        return true
    }

    public static func parseSemver(_ raw: String) -> (UInt64, UInt64, UInt64)? {
        let parts = raw.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 3 else { return nil }
        var out: [UInt64] = []
        for part in parts {
            guard !part.isEmpty, part.utf8.count <= 9 else { return nil }
            if part.utf8.count > 1 && part.first == "0" { return nil }
            guard part.utf8.allSatisfy({ $0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9") }),
                  let value = UInt64(part) else {
                return nil
            }
            out.append(value)
        }
        return (out[0], out[1], out[2])
    }

    public static func isAllowedPath(_ rel: String) -> Bool {
        guard !rel.isEmpty,
              !rel.hasPrefix("/"),
              !rel.hasSuffix("/"),
              !rel.contains("\\"),
              !rel.contains("//"),
              !rel.contains("%") else {
            return false
        }
        let segs = rel.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard segs.count >= 2, segs.allSatisfy(isSafeSegment) else { return false }
        if segs.count == 3, segs[0] == "plugins", isValidPluginId(segs[1]), segs[2] == "plugin.toml" {
            return true
        }
        if segs[0] == "ui" {
            return hasAllowedExtension(segs[segs.count - 1])
        }
        if segs.count >= 4, segs[0] == "plugins", isValidPluginId(segs[1]),
           segs[2] == "ui" || segs[2] == "assets" {
            return hasAllowedExtension(segs[segs.count - 1])
        }
        return false
    }

    /// Validates HTTPS-only OTA manifest URLs (allowing `http://127.0.0.1:<port>` loopback only for tests/dev).
    public static func isAllowedManifestURL(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let components = URLComponents(string: trimmed),
              components.user == nil,
              components.password == nil,
              components.fragment == nil,
              let scheme = components.scheme?.lowercased(),
              let host = components.host?.lowercased(),
              !host.isEmpty else {
            return false
        }
        if scheme == "https" { return true }
        if scheme == "http" && host == "127.0.0.1" { return true }
        return false
    }

    /// Canonical sorted-key JSON payload covered by optional Ed25519 signature (1:1 with Rust `canonical_signing_payload`).
    public func canonicalSigningPayload() -> Data {
        var out = "{"
        out += "\"asset_manifest_hash\":\(Self.quoteJSON(assetManifestHash)),"
        out += "\"files\":{"
        let sortedFileKeys = files.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
        for (idx, key) in sortedFileKeys.enumerated() {
            if idx > 0 { out += "," }
            let entry = files[key]!
            out += "\(Self.quoteJSON(key)):{\"bytes\":\(entry.bytes),\"sha256\":\(Self.quoteJSON(entry.sha256))}"
        }
        out += "},"
        if let keyId {
            out += "\"key_id\":\(Self.quoteJSON(keyId)),"
        }
        out += "\"min_app_version\":\(Self.quoteJSON(minAppVersion)),"
        out += "\"plugins\":{"
        let sortedPluginKeys = plugins.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
        for (idx, key) in sortedPluginKeys.enumerated() {
            if idx > 0 { out += "," }
            let entry = plugins[key]!
            out += "\(Self.quoteJSON(key)):{\"files\":\(entry.files),\"hash\":\(Self.quoteJSON(entry.hash))}"
        }
        out += "},"
        out += "\"schema_version\":\(schemaVersion),"
        out += "\"ui_version\":\(Self.quoteJSON(uiVersion))"
        out += "}"
        return Data(out.utf8)
    }

    public func validate(currentAppVersion: String?) throws {
        guard schemaVersion == ImpromptuConstants.uiBundleSchemaVersion else {
            throw UIBundleError.invalidManifest("unsupported schema_version \(schemaVersion)")
        }
        guard Self.isValidUIVersion(uiVersion) else {
            throw UIBundleError.invalidManifest("invalid ui_version '\(uiVersion)'")
        }
        guard let minVer = Self.parseSemver(minAppVersion) else {
            throw UIBundleError.invalidManifest("invalid min_app_version '\(minAppVersion)'")
        }
        if let currentAppVersion {
            guard let curVer = Self.parseSemver(currentAppVersion) else {
                throw UIBundleError.invalidManifest("invalid app version '\(currentAppVersion)'")
            }
            if curVer < minVer {
                throw UIBundleError.incompatibleAppVersion(required: minAppVersion, current: currentAppVersion)
            }
        }
        guard Self.isLowerHex(assetManifestHash, length: 16) else {
            throw UIBundleError.invalidManifest("asset_manifest_hash must be 16 lowercase hex chars")
        }
        guard !files.isEmpty, files.count <= ImpromptuConstants.maxUIBundleFiles else {
            throw UIBundleError.invalidManifest("file count \(files.count) outside 1...\(ImpromptuConstants.maxUIBundleFiles)")
        }
        guard files["ui/dist/asset_manifest.json"] != nil else {
            throw UIBundleError.invalidManifest("missing required 'ui/dist/asset_manifest.json'")
        }
        guard files["ui/dist/theme.css"] != nil else {
            throw UIBundleError.invalidManifest("missing required 'ui/dist/theme.css'")
        }
        var totalBytes: UInt64 = 0
        for (rel, entry) in files {
            guard Self.isAllowedPath(rel) else {
                throw UIBundleError.disallowedAssetPath(rel)
            }
            guard entry.bytes <= ImpromptuConstants.maxUIBundleFileBytes else {
                throw UIBundleError.invalidManifest("file '\(rel)' exceeds per-file size limit")
            }
            guard Self.isLowerHex(entry.sha256, length: 64) else {
                throw UIBundleError.invalidManifest("invalid sha256 for '\(rel)'")
            }
            let (next, overflow) = totalBytes.addingReportingOverflow(entry.bytes)
            guard !overflow, next <= ImpromptuConstants.maxUIBundleTotalBytes else {
                throw UIBundleError.invalidManifest("bundle total bytes exceed limit")
            }
            totalBytes = next
        }
        for (plugin, meta) in plugins {
            guard Self.isValidPluginId(plugin), Self.isLowerHex(meta.hash, length: 16), meta.files > 0 else {
                throw UIBundleError.invalidManifest("invalid plugin entry '\(plugin)'")
            }
        }
        if let keyId, !Self.isValidUIVersion(keyId) {
            throw UIBundleError.invalidManifest("invalid key_id '\(keyId)'")
        }
        if let signature, !Self.isLowerHex(signature, length: 128) {
            throw UIBundleError.invalidManifest("invalid Ed25519 signature hex")
        }
    }

    public func verifySignature(publicKeyHex: String) throws {
        guard let sigHex = signature else {
            throw UIBundleError.signatureMissing
        }
        guard Self.isLowerHex(publicKeyHex, length: 64),
              let pubBytes = Self.decodeHex(publicKeyHex) else {
            throw UIBundleError.signatureInvalid("public key must be 64 lowercase hex chars")
        }
        guard Self.isLowerHex(sigHex, length: 128),
              let sigBytes = Self.decodeHex(sigHex) else {
            throw UIBundleError.signatureInvalid("signature must be 128 lowercase hex chars")
        }
        let pubKey: Curve25519.Signing.PublicKey
        do {
            pubKey = try Curve25519.Signing.PublicKey(rawRepresentation: pubBytes)
        } catch {
            throw UIBundleError.signatureInvalid("malformed Ed25519 public key")
        }
        guard pubKey.isValidSignature(sigBytes, for: canonicalSigningPayload()) else {
            throw UIBundleError.signatureInvalid("Ed25519 signature verification failed")
        }
    }

    fileprivate static func sha256Hex(_ data: Data) -> String {
        let digest = SHA256.hash(data: data)
        return digest.map { String(format: "%02x", $0) }.joined()
    }

    fileprivate static func isLowerHex(_ s: String, length: Int) -> Bool {
        s.utf8.count == length && s.utf8.allSatisfy {
            ($0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9")) ||
            ($0 >= UInt8(ascii: "a") && $0 <= UInt8(ascii: "f"))
        }
    }

    fileprivate static func decodeHex(_ s: String) -> Data? {
        let bytes = Array(s.utf8)
        guard bytes.count.isMultiple(of: 2) else { return nil }
        var data = Data(capacity: bytes.count / 2)
        var i = 0
        while i < bytes.count {
            guard let hi = hexNibble(bytes[i]), let lo = hexNibble(bytes[i + 1]) else { return nil }
            data.append((hi << 4) | lo)
            i += 2
        }
        return data
    }

    private static func hexNibble(_ b: UInt8) -> UInt8? {
        if b >= UInt8(ascii: "0") && b <= UInt8(ascii: "9") { return b - UInt8(ascii: "0") }
        if b >= UInt8(ascii: "a") && b <= UInt8(ascii: "f") { return b - UInt8(ascii: "a") + 10 }
        return nil
    }

    private static func isASCIIAlnum(_ b: UInt8) -> Bool {
        (b >= UInt8(ascii: "0") && b <= UInt8(ascii: "9")) ||
        (b >= UInt8(ascii: "A") && b <= UInt8(ascii: "Z")) ||
        (b >= UInt8(ascii: "a") && b <= UInt8(ascii: "z"))
    }

    private static func isValidPluginId(_ raw: String) -> Bool {
        !raw.isEmpty && raw.utf8.count <= 64 && raw.utf8.allSatisfy {
            ($0 >= UInt8(ascii: "a") && $0 <= UInt8(ascii: "z")) ||
            ($0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9")) ||
            $0 == UInt8(ascii: "_") || $0 == UInt8(ascii: "-")
        }
    }

    private static func isSafeSegment(_ seg: String) -> Bool {
        !seg.isEmpty && seg != "." && seg != ".." && !seg.hasPrefix(".") &&
        !seg.contains("\0") &&
        seg.utf8.allSatisfy { $0 >= 0x20 && $0 != 0x7f }
    }

    private static func hasAllowedExtension(_ filename: String) -> Bool {
        guard let dot = filename.lastIndex(of: ".") else { return false }
        let ext = filename[filename.index(after: dot)...].lowercased()
        return allowedExtensions.contains(ext)
    }

    /// Deterministic RFC 8259 JSON string escaper with unescaped `/` so canonical signing
    /// payloads match Rust `serde_json::to_vec` and TypeScript `JSON.stringify` byte-for-byte.
    private static func quoteJSON(_ value: String) -> String {
        var out = "\""
        out.reserveCapacity(value.utf8.count + 2)
        for scalar in value.unicodeScalars {
            switch scalar.value {
            case 0x22: out += "\\\""
            case 0x5C: out += "\\\\"
            case 0x08: out += "\\b"
            case 0x0C: out += "\\f"
            case 0x0A: out += "\\n"
            case 0x0D: out += "\\r"
            case 0x09: out += "\\t"
            case 0x00...0x1F:
                out += String(format: "\\u%04x", scalar.value)
            default:
                out.unicodeScalars.append(scalar)
            }
        }
        out += "\""
        return out
    }
}

/// Wire snapshot returned by `uiBundle.{status,setPinned,reset}` and `ui_bundle_updated`.
public struct UIBundleStatus: Equatable, Sendable {
    public let activeSource: UIBundleSource
    public let activeVersion: String
    public let bundledVersion: String
    public let pinnedToBundled: Bool
    public let lastError: String?
    public let manifestURL: String?

    public init(
        activeSource: UIBundleSource,
        activeVersion: String,
        bundledVersion: String,
        pinnedToBundled: Bool,
        lastError: String? = nil,
        manifestURL: String? = nil
    ) {
        self.activeSource = activeSource
        self.activeVersion = activeVersion
        self.bundledVersion = bundledVersion
        self.pinnedToBundled = pinnedToBundled
        self.lastError = lastError
        self.manifestURL = manifestURL
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "activeSource": .string(activeSource.rawValue),
            "activeVersion": .string(activeVersion),
            "bundledVersion": .string(bundledVersion),
            "pinnedToBundled": .bool(pinnedToBundled),
        ]
        if let lastError, !lastError.isEmpty {
            obj["lastError"] = .string(lastError)
        }
        if let manifestURL, !manifestURL.isEmpty {
            obj["manifestUrl"] = .string(manifestURL)
        }
        return .object(obj)
    }
}

/// Wire result returned by `uiBundle.check`.
public struct UIBundleCheckResult: Equatable, Sendable {
    public let outcome: UIBundleCheckOutcome
    public let status: UIBundleStatus
    public let reason: String?

    public init(outcome: UIBundleCheckOutcome, status: UIBundleStatus, reason: String? = nil) {
        self.outcome = outcome
        self.status = status
        self.reason = reason
    }

    public func toJSONValue() -> JSONValue {
        var obj: [String: JSONValue] = [
            "outcome": .string(outcome.rawValue),
            "status": status.toJSONValue(),
        ]
        if let reason, !reason.isEmpty {
            obj["reason"] = .string(reason)
        }
        return .object(obj)
    }
}

/// Pluggable transport for downloading `ui-bundle-manifest.json` and bundle assets.
public protocol UIBundleFetching: Sendable {
    func fetchData(from url: URL) async throws -> Data
}

/// Default `URLSession` fetcher that bypasses local HTTP cache and rejects non-200 responses.
/// Per-task redirect guard blocking scheme downgrades (`https` -> `http`, including LAN/loopback
/// under `NSAllowsLocalNetworking = true`) and cross-origin (`host`/`port`) redirects.
private final class SameOriginBundleRedirectGuard: NSObject, URLSessionTaskDelegate, Sendable {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        guard let originalURL = task.originalRequest?.url,
              let targetURL = request.url,
              URLSessionUIBundleFetcher.isSameAllowedOrigin(targetURL, as: originalURL) else {
            completionHandler(nil)
            return
        }
        completionHandler(request)
    }
}

public struct URLSessionUIBundleFetcher: UIBundleFetching {
    private static let redirectGuard = SameOriginBundleRedirectGuard()
    private static let defaultSession: URLSession = {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.httpShouldSetCookies = false
        cfg.httpCookieAcceptPolicy = .never
        cfg.urlCredentialStorage = nil
        cfg.timeoutIntervalForRequest = ImpromptuConstants.uiBundleFetchTimeoutSeconds
        cfg.timeoutIntervalForResource = ImpromptuConstants.uiBundleFetchTimeoutSeconds * 2
        return URLSession(configuration: cfg)
    }()

    private let session: URLSession

    public init(session: URLSession? = nil) {
        self.session = session ?? Self.defaultSession
    }

    /// Returns true strictly when both URLs satisfy `UIBundleManifest.isAllowedManifestURL` and
    /// share the exact same scheme, lowercased host, and effective port (blocking all `https` ->
    /// `http` LAN/loopback downgrades and cross-origin redirects).
    public static func isSameAllowedOrigin(_ candidate: URL, as origin: URL) -> Bool {
        guard UIBundleManifest.isAllowedManifestURL(origin.absoluteString),
              UIBundleManifest.isAllowedManifestURL(candidate.absoluteString),
              let originScheme = origin.scheme?.lowercased(),
              let candidateScheme = candidate.scheme?.lowercased(),
              originScheme == candidateScheme,
              let originHost = origin.host?.lowercased(),
              let candidateHost = candidate.host?.lowercased(),
              originHost == candidateHost,
              effectivePort(for: candidate, scheme: candidateScheme) == effectivePort(for: origin, scheme: originScheme) else {
            return false
        }
        return true
    }

    private static func effectivePort(for url: URL, scheme: String) -> Int {
        if let explicit = url.port { return explicit }
        return scheme == "https" ? 443 : 80
    }

    public func fetchData(from url: URL) async throws -> Data {
        guard UIBundleManifest.isAllowedManifestURL(url.absoluteString) else {
            throw UIBundleError.insecureManifestURL("disallowed bundle fetch URL for \(url.lastPathComponent)")
        }
        var request = URLRequest(
            url: url,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: ImpromptuConstants.uiBundleFetchTimeoutSeconds
        )
        request.httpMethod = "GET"
        let (data, response) = try await session.data(for: request, delegate: Self.redirectGuard)
        guard let http = response as? HTTPURLResponse else {
            throw UIBundleError.fetchFailed("non-HTTP response for \(url.lastPathComponent)")
        }
        if (300...399).contains(http.statusCode) {
            throw UIBundleError.insecureManifestURL(
                "blocked cross-origin or cleartext redirect (HTTP \(http.statusCode)) for \(url.lastPathComponent)"
            )
        }
        guard http.statusCode == 200 else {
            throw UIBundleError.fetchFailed("HTTP \(http.statusCode) for \(url.lastPathComponent)")
        }
        guard let finalURL = http.url, Self.isSameAllowedOrigin(finalURL, as: url) else {
            throw UIBundleError.insecureManifestURL("response origin mismatch for \(url.lastPathComponent)")
        }
        return data
    }
}

/// Resolved `Info.plist` OTA UI bundle channel configuration (`specs/mobile-native.md` §2.6).
public struct UIBundleChannelConfig: Equatable, Sendable {
    /// Default single-origin HTTPS `ui-bundle-manifest.json` endpoint (nil if disabled/rejected).
    public let defaultManifestURL: String?
    /// Pinned 64-hex Ed25519 verifying key (preserved verbatim when non-empty so malformed pins fail closed).
    public let requiredPublicKeyHex: String?
    /// True when unattended launch/foreground OTA checks are enabled (requires both HTTPS endpoint and Ed25519 key pin).
    public let autoCheckEnabled: Bool

    public init(
        defaultManifestURL: String?,
        requiredPublicKeyHex: String?,
        autoCheckEnabled: Bool
    ) {
        self.defaultManifestURL = defaultManifestURL
        self.requiredPublicKeyHex = requiredPublicKeyHex
        self.autoCheckEnabled = autoCheckEnabled
    }
}

/// Persisted state file stored at `<Application Support>/ui-bundles/state.json`.
private struct UIBundlePersistedState: Codable, Equatable, Sendable {
    var schemaVersion: Int
    var activeSource: UIBundleSource
    var activeVersion: String
    var bundledVersion: String
    var previousVersion: String?
    var pendingBootVersion: String?
    /// Tracks whether `pendingBootVersion` has actually started loading in `WKWebView`.
    /// Optional so legacy `state.json` without this field defaults to `true` (fail-closed),
    /// while a bundle pre-staged while Demo Mode is closed (`false`) is not falsely
    /// quarantined if iOS terminates the app before Demo Mode is ever opened.
    var pendingBootStarted: Bool?
    var pinnedToBundled: Bool
    var quarantinedVersions: [String]
    var lastError: String?
    var manifestURL: String?
    var lastDefaultManifestURL: String?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case activeSource = "active_source"
        case activeVersion = "active_version"
        case bundledVersion = "bundled_version"
        case previousVersion = "previous_version"
        case pendingBootVersion = "pending_boot_version"
        case pendingBootStarted = "pending_boot_started"
        case pinnedToBundled = "pinned_to_bundled"
        case quarantinedVersions = "quarantined_versions"
        case lastError = "last_error"
        case manifestURL = "manifest_url"
        case lastDefaultManifestURL = "last_default_manifest_url"
    }
}

/// Fail-closed atomic hot-reload UI bundle loader rooted at
/// `<Application Support>/ui-bundles/` (`specs/mobile-native.md` §2.6).
///
/// Downloads & verifies every file's SHA-256 + byte length + optional Ed25519
/// signature into `.staging-<uuid>/`, atomically promotes to
/// `ui-bundles/releases/<ui_version>/`, atomically swaps the `ui-bundles/current`
/// symlink, gates permanent promotion on a 5s `WKWebView` boot-ready handshake,
/// and automatically rolls back to the last-known-good or app-bundled UI on any
/// integrity, signature, or boot failure.
public actor UIBundleManager {
    public nonisolated let bundlesRootURL: URL
    public nonisolated let currentLinkURL: URL
    private let bundledURL: URL?
    private let appVersion: String
    private let requiredPublicKeyHex: String?
    private let defaultManifestURL: String?
    private let fetcher: UIBundleFetching
    private var bundledVersion: String
    private var state: UIBundlePersistedState
    private var initialized = false

    public init(
        appSupportURL: URL,
        bundledURL: URL?,
        appVersion: String,
        requiredPublicKeyHex: String? = nil,
        defaultManifestURL: String? = nil,
        fetcher: UIBundleFetching = URLSessionUIBundleFetcher()
    ) {
        let root = appSupportURL.appendingPathComponent("ui-bundles", isDirectory: true)
        self.bundlesRootURL = root
        self.currentLinkURL = root.appendingPathComponent("current", isDirectory: false)
        self.bundledURL = bundledURL
        self.appVersion = appVersion
        let normalizedKey = requiredPublicKeyHex?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.requiredPublicKeyHex = (normalizedKey?.isEmpty == false) ? normalizedKey : nil
        let normalizedManifest = defaultManifestURL?.trimmingCharacters(in: .whitespacesAndNewlines)
        let validDefault = (normalizedManifest?.isEmpty == false) ? normalizedManifest : nil
        self.defaultManifestURL = validDefault
        self.fetcher = fetcher
        self.bundledVersion = "bundled"
        self.state = UIBundlePersistedState(
            schemaVersion: ImpromptuConstants.uiBundleSchemaVersion,
            activeSource: .bundled,
            activeVersion: "bundled",
            bundledVersion: "bundled",
            previousVersion: nil,
            pendingBootVersion: nil,
            pendingBootStarted: nil,
            pinnedToBundled: false,
            quarantinedVersions: [],
            lastError: nil,
            manifestURL: validDefault,
            lastDefaultManifestURL: validDefault
        )
    }

    /// Resolves the OTA UI bundle channel configuration from `Info.plist`.
    /// - Falls back to `ImpromptuConstants.defaultUIBundleManifestURL` when `IMPUIBundleManifestURL`
    ///   is absent or an unexpanded `$(...)` placeholder; honors an explicit empty string to disable
    ///   the default feed; rejects insecure non-HTTPS overrides.
    /// - Activates the public release-feed `defaultManifestURL` and unattended `autoCheckEnabled`
    ///   only when `IMPUIBundlePublicKeyHex` is a valid 64-char hex Ed25519 verifying key (never
    ///   fetches an unsigned public release feed), while preserving any non-empty malformed key pin
    ///   in `requiredPublicKeyHex` so explicit checks fail closed.
    public static func resolveChannelConfig(infoDictionary: [String: Any]?) -> UIBundleChannelConfig {
        let rawKey = (infoDictionary?[ImpromptuConstants.uiBundlePublicKeyInfoPlistKey] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedKey: String?
        let hasValidKeyPin: Bool
        if let rawKey, !rawKey.isEmpty, !isUnexpandedBuildSetting(rawKey) {
            let lowered = rawKey.lowercased()
            if UIBundleManifest.isLowerHex(lowered, length: 64) {
                resolvedKey = lowered
                hasValidKeyPin = true
            } else {
                resolvedKey = rawKey
                hasValidKeyPin = false
            }
        } else {
            resolvedKey = nil
            hasValidKeyPin = false
        }

        let candidateManifest: String?
        if let rawManifest = infoDictionary?[ImpromptuConstants.uiBundleManifestURLInfoPlistKey] as? String {
            let trimmed = rawManifest.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                candidateManifest = nil
            } else if isUnexpandedBuildSetting(trimmed) {
                candidateManifest = ImpromptuConstants.defaultUIBundleManifestURL
            } else if UIBundleManifest.isAllowedManifestURL(trimmed) {
                candidateManifest = trimmed
            } else {
                candidateManifest = nil
            }
        } else {
            candidateManifest = ImpromptuConstants.defaultUIBundleManifestURL
        }

        let effectiveDefaultManifest = hasValidKeyPin ? candidateManifest : nil
        return UIBundleChannelConfig(
            defaultManifestURL: effectiveDefaultManifest,
            requiredPublicKeyHex: resolvedKey,
            autoCheckEnabled: effectiveDefaultManifest != nil
        )
    }

    /// Resolves a paired host's canonical HTTPS OTA manifest URL
    /// (`<origin>[/<basePath>]/ui-bundle/ui-bundle-manifest.json`), returning nil for insecure origins.
    public static func pairedHostManifestURL(serverBaseURL: String) -> String? {
        let trimmed = serverBaseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard UIBundleManifest.isAllowedManifestURL(trimmed),
              var comps = URLComponents(string: trimmed) else {
            return nil
        }
        comps.query = nil
        comps.fragment = nil
        var path = comps.path
        while path.count > 1 && path.hasSuffix("/") {
            path.removeLast()
        }
        let suffix = "/\(ImpromptuConstants.bundledUIBundleDirectory)/\(ImpromptuConstants.uiBundleManifestFile)"
        comps.path = (path == "/" || path.isEmpty) ? suffix : (path + suffix)
        guard let candidate = comps.url?.absoluteString,
              UIBundleManifest.isAllowedManifestURL(candidate) else {
            return nil
        }
        return candidate
    }

    /// Resolves a validated relative bundle file path (`ui/...` or `plugins/...`) strictly
    /// underneath the same origin and parent directory of `manifestURL` (handling subdirectory
    /// GitHub Pages URLs like `https://<owner>.github.io/<repo>/ui-bundle/ui-bundle-manifest.json`).
    public static func resolveAssetURL(relativePath rel: String, manifestURL: URL) -> URL? {
        guard UIBundleManifest.isAllowedPath(rel),
              UIBundleManifest.isAllowedManifestURL(manifestURL.absoluteString),
              var comps = URLComponents(url: manifestURL, resolvingAgainstBaseURL: true) else {
            return nil
        }
        comps.query = nil
        comps.fragment = nil
        let rawPath = comps.path
        if let lastSlash = rawPath.lastIndex(of: "/") {
            comps.path = String(rawPath[...lastSlash])
        } else {
            comps.path = "/"
        }
        let basePrefix = comps.path
        guard let baseDirURL = comps.url,
              let resolved = URL(string: rel, relativeTo: baseDirURL)?.absoluteURL,
              URLSessionUIBundleFetcher.isSameAllowedOrigin(resolved, as: manifestURL),
              resolved.path.hasPrefix(basePrefix) else {
            return nil
        }
        return resolved
    }

    private static func isUnexpandedBuildSetting(_ value: String) -> Bool {
        (value.hasPrefix("$(") && value.hasSuffix(")")) || (value.hasPrefix("${") && value.hasSuffix("}"))
    }

    /// Verifies an on-disk `ui-bundle` directory fail-closed: manifest schema,
    /// `min_app_version`, optional Ed25519 signature, zero symlinks, zero
    /// missing or undeclared files, exact per-file SHA-256 + byte lengths, and
    /// `ui/dist/asset_manifest.json` canonical hash parity.
    public static func verifyBundleDirectory(
        _ directory: URL,
        currentAppVersion: String?,
        requiredPublicKeyHex: String? = nil
    ) throws -> UIBundleManifest {
        let fm = FileManager.default
        let dirAttrs = try fm.attributesOfItem(atPath: directory.path)
        guard (dirAttrs[.type] as? FileAttributeType) == .typeDirectory else {
            throw UIBundleError.integrityFailure("bundle root is not a regular directory")
        }
        let canonDir = directory.resolvingSymlinksInPath()
        let manifestURL = canonDir.appendingPathComponent(ImpromptuConstants.uiBundleManifestFile)
        let manAttrs: [FileAttributeKey: Any]
        do {
            manAttrs = try fm.attributesOfItem(atPath: manifestURL.path)
        } catch {
            throw UIBundleError.invalidManifest("missing \(ImpromptuConstants.uiBundleManifestFile)")
        }
        guard (manAttrs[.type] as? FileAttributeType) == .typeRegular else {
            throw UIBundleError.invalidManifest("\(ImpromptuConstants.uiBundleManifestFile) must be a regular file")
        }
        let manifestData = try Data(contentsOf: manifestURL)
        let manifest: UIBundleManifest
        do {
            manifest = try JSONDecoder().decode(UIBundleManifest.self, from: manifestData)
        } catch {
            throw UIBundleError.invalidManifest("malformed JSON: \(error.localizedDescription)")
        }
        try manifest.validate(currentAppVersion: currentAppVersion)
        if let requiredPublicKeyHex {
            try manifest.verifySignature(publicKeyHex: requiredPublicKeyHex)
        }

        let actualFiles = try collectRegularFilesNoSymlinks(root: canonDir, current: canonDir)
        let expectedFiles = Set(manifest.files.keys)
        if let missing = expectedFiles.subtracting(actualFiles).sorted().first {
            throw UIBundleError.integrityFailure("missing declared file '\(missing)'")
        }
        if let extra = actualFiles.subtracting(expectedFiles).sorted().first {
            throw UIBundleError.integrityFailure("undeclared file '\(extra)' in bundle")
        }
        for (rel, entry) in manifest.files {
            let fileURL = canonDir.appendingPathComponent(rel)
            let data = try Data(contentsOf: fileURL)
            guard UInt64(data.count) == entry.bytes else {
                throw UIBundleError.integrityFailure(
                    "size mismatch for '\(rel)': expected \(entry.bytes), got \(data.count)"
                )
            }
            let actualSHA = UIBundleManifest.sha256Hex(data)
            guard actualSHA == entry.sha256 else {
                throw UIBundleError.integrityFailure(
                    "sha256 mismatch for '\(rel)': expected \(entry.sha256), got \(actualSHA)"
                )
            }
        }

        let assetManifestURL = canonDir.appendingPathComponent("ui/dist/asset_manifest.json")
        let amData = try Data(contentsOf: assetManifestURL)
        guard let amObj = (try? JSONSerialization.jsonObject(with: amData)) as? [String: Any],
              let amHash = amObj["asset_manifest_hash"] as? String,
              amHash == manifest.assetManifestHash,
              let assets = amObj["assets"] as? [String: [String: Any]] else {
            throw UIBundleError.integrityFailure("ui/dist/asset_manifest.json hash mismatch")
        }
        let computedAMHash = computeCanonicalAssetManifestHash(assets)
        guard computedAMHash == manifest.assetManifestHash else {
            throw UIBundleError.integrityFailure(
                "asset_manifest_hash mismatch: expected \(computedAMHash), got \(manifest.assetManifestHash)"
            )
        }
        return manifest
    }

    /// Ensures `<Application Support>/ui-bundles/` is initialized, orphaned
    /// staging dirs are cleaned, and any unconfirmed prior crash is rolled back.
    public func prepare() throws -> UIBundleStatus {
        if !initialized {
            try bootstrap()
            initialized = true
        }
        return currentStatus()
    }

    public func status() -> UIBundleStatus {
        if !initialized, (try? bootstrap()) != nil {
            initialized = true
        }
        return currentStatus()
    }

    /// Active directory path passed as `ui_assets_root` to `imp_mobile_demo_start` (nil if using compiled-in fallback).
    public func activeAssetsRootPath() -> String? {
        _ = status()
        if FileManager.default.fileExists(atPath: currentLinkURL.path) {
            return currentLinkURL.path
        }
        return bundledURL?.path
    }

    /// Updates the default OTA manifest endpoint (e.g. `<connectedHost>/ui-bundle-manifest.json`).
    public func setDefaultManifestURL(_ rawURL: String?) throws {
        _ = try prepare()
        if let rawURL, !rawURL.isEmpty {
            guard UIBundleManifest.isAllowedManifestURL(rawURL) else {
                throw UIBundleError.insecureManifestURL("manifest URL must use https:// (or 127.0.0.1 loopback)")
            }
            state.manifestURL = rawURL
        } else {
            state.manifestURL = nil
        }
        try persistState()
    }

    /// Fetches `ui-bundle-manifest.json` from `manifestURL` (or configured host URL),
    /// verifies every file's SHA-256 + optional Ed25519 signature in a staging dir,
    /// and atomically activates `<Application Support>/ui-bundles/releases/<ui_version>/`.
    /// Pass `armBootWatchdog: false` when pre-staging while the embedded UI `WKWebView`
    /// is closed so an unrelated app termination before `beginBootAttempt(uiVersion:)`
    /// does not falsely quarantine an unbooted release.
    public func checkAndApply(
        manifestURL rawOverride: String? = nil,
        armBootWatchdog: Bool = true
    ) async -> UIBundleCheckResult {
        do {
            _ = try prepare()
        } catch {
            return UIBundleCheckResult(outcome: .rejected, status: currentStatus(), reason: "\(error)")
        }
        if state.pinnedToBundled {
            return UIBundleCheckResult(outcome: .pinned, status: currentStatus())
        }
        let targetRaw = (rawOverride?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 }
            ?? state.manifestURL
        guard let targetRaw else {
            return UIBundleCheckResult(
                outcome: .upToDate,
                status: currentStatus(),
                reason: "Using app-bundled Impromptu UI (pair a server for live UI updates)."
            )
        }
        guard UIBundleManifest.isAllowedManifestURL(targetRaw), let manifestURL = URL(string: targetRaw) else {
            return reject("Rejected insecure UI bundle manifest URL.")
        }
        do {
            let manifestData = try await fetcher.fetchData(from: manifestURL)
            guard UInt64(manifestData.count) <= ImpromptuConstants.maxUIBundleFileBytes else {
                return reject("UI bundle manifest exceeds maximum size.")
            }
            let manifest: UIBundleManifest
            do {
                manifest = try JSONDecoder().decode(UIBundleManifest.self, from: manifestData)
            } catch {
                return reject("Malformed UI bundle manifest JSON.")
            }
            try manifest.validate(currentAppVersion: appVersion)
            if let requiredPublicKeyHex {
                try manifest.verifySignature(publicKeyHex: requiredPublicKeyHex)
            }
            if state.quarantinedVersions.contains(manifest.uiVersion) {
                throw UIBundleError.quarantinedVersion(manifest.uiVersion)
            }
            if manifest.uiVersion == state.activeVersion &&
                (state.pendingBootVersion == nil || state.pendingBootStarted == false) {
                state.manifestURL = targetRaw
                state.lastError = nil
                try persistState()
                return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
            }
            if manifest.uiVersion == bundledVersion {
                // Switch active pointer back to the immutable bundled UI while preserving
                // `state.quarantinedVersions` (unlike user-initiated `resetToBundled()`).
                try pointCurrentToBundled()
                state.activeSource = .bundled
                state.activeVersion = bundledVersion
                state.previousVersion = nil
                state.pendingBootVersion = nil
                state.pendingBootStarted = nil
                state.lastError = nil
                state.manifestURL = targetRaw
                try persistState()
                pruneUnusedReleases()
                return UIBundleCheckResult(outcome: .updated, status: currentStatus())
            }

            var fetchedFiles: [String: Data] = [:]
            fetchedFiles.reserveCapacity(manifest.files.count)
            for rel in manifest.files.keys.sorted() {
                let entry = manifest.files[rel]!
                guard let fileURL = Self.resolveAssetURL(relativePath: rel, manifestURL: manifestURL) else {
                    throw UIBundleError.insecureManifestURL("cross-origin asset path '\(rel)'")
                }
                let data = try await fetcher.fetchData(from: fileURL)
                guard UInt64(data.count) == entry.bytes else {
                    throw UIBundleError.integrityFailure(
                        "size mismatch for '\(rel)': expected \(entry.bytes), got \(data.count)"
                    )
                }
                let sha = UIBundleManifest.sha256Hex(data)
                guard sha == entry.sha256 else {
                    throw UIBundleError.integrityFailure("sha256 mismatch for '\(rel)'")
                }
                fetchedFiles[rel] = data
            }

            try stageAndActivate(
                manifest: manifest,
                manifestBytes: manifestData,
                files: fetchedFiles,
                armBootWatchdog: armBootWatchdog
            )
            state.manifestURL = targetRaw
            try persistState()
            return UIBundleCheckResult(outcome: .updated, status: currentStatus())
        } catch {
            return reject("\(error)")
        }
    }

    /// Atomically stages a manifest + file map into `.staging-<uuid>/`, runs full
    /// directory verification, renames into `releases/<ui_version>/`, and swaps `current`.
    public func stageAndActivate(
        manifest: UIBundleManifest,
        manifestBytes: Data? = nil,
        files: [String: Data],
        armBootWatchdog: Bool = true
    ) throws {
        _ = try prepare()
        if state.pinnedToBundled {
            throw UIBundleError.invalidManifest("UI bundle is pinned to bundled version")
        }
        try manifest.validate(currentAppVersion: appVersion)
        if let requiredPublicKeyHex {
            try manifest.verifySignature(publicKeyHex: requiredPublicKeyHex)
        }
        if state.quarantinedVersions.contains(manifest.uiVersion) {
            throw UIBundleError.quarantinedVersion(manifest.uiVersion)
        }

        let fm = FileManager.default
        let stagingURL = bundlesRootURL.appendingPathComponent(".staging-\(UUID().uuidString.lowercased())", isDirectory: true)
        try fm.createDirectory(at: stagingURL, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: stagingURL) }

        let encodedManifest: Data
        if let manifestBytes {
            encodedManifest = manifestBytes
        } else {
            let enc = JSONEncoder()
            enc.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
            encodedManifest = try enc.encode(manifest)
        }
        try encodedManifest.write(
            to: stagingURL.appendingPathComponent(ImpromptuConstants.uiBundleManifestFile),
            options: .atomic
        )
        for (rel, data) in files {
            guard UIBundleManifest.isAllowedPath(rel) else {
                throw UIBundleError.disallowedAssetPath(rel)
            }
            let dest = stagingURL.appendingPathComponent(rel)
            try fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: dest)
        }

        _ = try Self.verifyBundleDirectory(
            stagingURL,
            currentAppVersion: appVersion,
            requiredPublicKeyHex: requiredPublicKeyHex
        )

        let destRelease = releaseURL(for: manifest.uiVersion)
        try fm.createDirectory(at: destRelease.deletingLastPathComponent(), withIntermediateDirectories: true)
        if fm.fileExists(atPath: destRelease.path) {
            try fm.removeItem(at: destRelease)
        }
        try fm.moveItem(at: stagingURL, to: destRelease)
        // Only promote a boot-confirmed hot-reload release to `previousVersion` so repeated
        // unconfirmed updates (e.g. while Demo is closed) never clobber or prune the LKG release.
        let prevHot: String?
        if state.activeSource == .hotReload,
           state.activeVersion != manifest.uiVersion,
           state.pendingBootVersion == nil {
            prevHot = state.activeVersion
        } else {
            prevHot = state.previousVersion
        }

        try atomicSwapSymlink(link: currentLinkURL, target: destRelease)

        state.previousVersion = prevHot
        state.activeSource = .hotReload
        state.activeVersion = manifest.uiVersion
        state.pendingBootVersion = manifest.uiVersion
        state.pendingBootStarted = armBootWatchdog
        state.lastError = nil
        try persistState()
        pruneUnusedReleases()
    }

    /// Arms the crash-recovery watchdog when `WKWebView` begins loading a pre-staged
    /// `pendingBootVersion` so a crash mid-boot quarantines it on the next launch.
    public func beginBootAttempt(uiVersion: String) throws {
        _ = try prepare()
        if state.pendingBootVersion == uiVersion,
           state.activeVersion == uiVersion,
           state.pendingBootStarted != true {
            state.pendingBootStarted = true
            try persistState()
        }
    }

    /// Marks the active hot-reload bundle as boot-verified once `WKWebView` completes
    /// its boot-ready handshake within `uiBundleBootTimeoutSeconds` (5.0s).
    public func confirmBootReady(uiVersion: String) throws -> UIBundleStatus {
        _ = try prepare()
        if state.pendingBootVersion == uiVersion && state.activeVersion == uiVersion {
            state.pendingBootVersion = nil
            state.pendingBootStarted = nil
            state.lastError = nil
            try persistState()
            pruneUnusedReleases()
        }
        return currentStatus()
    }

    /// Quarantines the failing hot-reload version and atomically falls back to the
    /// verified last-known-good hot-reload release or the immutable app-bundled UI.
    @discardableResult
    public func rollback(reason: String) throws -> UIBundleStatus {
        _ = try prepare()
        return try performRollback(reason: reason)
    }

    @discardableResult
    private func performRollback(reason: String) throws -> UIBundleStatus {
        let bad = state.pendingBootVersion ?? (state.activeSource == .hotReload ? state.activeVersion : nil)
        if let bad, bad != bundledVersion, !state.quarantinedVersions.contains(bad) {
            state.quarantinedVersions.append(bad)
            state.quarantinedVersions.sort()
        }
        state.pendingBootVersion = nil
        state.pendingBootStarted = nil
        state.lastError = reason

        if !state.pinnedToBundled,
           let prev = state.previousVersion,
           prev != bad,
           !state.quarantinedVersions.contains(prev) {
            let prevDir = releaseURL(for: prev)
            if (try? Self.verifyBundleDirectory(
                prevDir,
                currentAppVersion: appVersion,
                requiredPublicKeyHex: requiredPublicKeyHex
            )) != nil {
                try atomicSwapSymlink(link: currentLinkURL, target: prevDir)
                state.activeSource = .hotReload
                state.activeVersion = prev
                state.previousVersion = nil
                try persistState()
                pruneUnusedReleases()
                return currentStatus()
            }
        }

        try pointCurrentToBundled()
        state.activeSource = .bundled
        state.activeVersion = bundledVersion
        state.previousVersion = nil
        try persistState()
        pruneUnusedReleases()
        return currentStatus()
    }

    /// Pins or unpins the app-bundled UI (`specs/mobile-native.md` §2.6 user control).
    public func setPinnedToBundled(_ pinned: Bool) throws -> UIBundleStatus {
        _ = try prepare()
        state.pinnedToBundled = pinned
        if pinned {
            try pointCurrentToBundled()
            state.activeSource = .bundled
            state.activeVersion = bundledVersion
            state.pendingBootVersion = nil
            state.pendingBootStarted = nil
        }
        try persistState()
        return currentStatus()
    }

    /// Clears all cached hot-reload bundles and restores the app-bundled UI immediately.
    public func resetToBundled() throws -> UIBundleStatus {
        _ = try prepare()
        try pointCurrentToBundled()
        state.activeSource = .bundled
        state.activeVersion = bundledVersion
        state.previousVersion = nil
        state.pendingBootVersion = nil
        state.pendingBootStarted = nil
        state.quarantinedVersions = []
        state.lastError = nil
        try persistState()
        pruneUnusedReleases()
        return currentStatus()
    }

    // MARK: - Internal helpers

    private func bootstrap() throws {
        let fm = FileManager.default
        let releasesDir = bundlesRootURL.appendingPathComponent("releases", isDirectory: true)
        try fm.createDirectory(at: releasesDir, withIntermediateDirectories: true)
        purgeStagingDirectories()

        if let bundledURL, fm.fileExists(atPath: bundledURL.path) {
            let bm = try Self.verifyBundleDirectory(
                bundledURL,
                currentAppVersion: appVersion,
                requiredPublicKeyHex: nil
            )
            bundledVersion = bm.uiVersion
        } else {
            bundledVersion = "bundled"
        }

        let stateURL = bundlesRootURL.appendingPathComponent("state.json")
        if let raw = try? Data(contentsOf: stateURL),
           let loaded = try? JSONDecoder().decode(UIBundlePersistedState.self, from: raw),
           loaded.schemaVersion == ImpromptuConstants.uiBundleSchemaVersion {
            let appUpgradedBundled = loaded.bundledVersion != bundledVersion && bundledVersion != "bundled"
            state = loaded
            state.bundledVersion = bundledVersion
            // Adopt an updated `Info.plist` default manifest URL when no custom/paired-host
            // override was persisted (preserving explicit overrides across app updates).
            if state.manifestURL == loaded.lastDefaultManifestURL {
                state.manifestURL = defaultManifestURL
            }
            state.lastDefaultManifestURL = defaultManifestURL
            if appUpgradedBundled {
                // App bundle shipped a new built-in UI version: promote it cleanly so a
                // prior hot-reload cache never shadows a newer app update.
                state.activeSource = .bundled
                state.activeVersion = bundledVersion
                state.previousVersion = nil
                state.pendingBootVersion = nil
                state.pendingBootStarted = nil
                state.lastError = nil
            }
        } else {
            state.bundledVersion = bundledVersion
            state.activeVersion = bundledVersion
            state.activeSource = .bundled
        }

        if state.pendingBootVersion != nil && state.pendingBootStarted != false {
            _ = try performRollback(reason: "unconfirmed boot handshake on previous launch")
            return
        }
        if state.pinnedToBundled || state.activeSource == .bundled {
            try pointCurrentToBundled()
            state.activeSource = .bundled
            state.activeVersion = bundledVersion
            try persistState()
            return
        }
        let activeDir = releaseURL(for: state.activeVersion)
        if !state.quarantinedVersions.contains(state.activeVersion),
           (try? Self.verifyBundleDirectory(
               activeDir,
               currentAppVersion: appVersion,
               requiredPublicKeyHex: requiredPublicKeyHex
           )) != nil {
            try atomicSwapSymlink(link: currentLinkURL, target: activeDir)
            try persistState()
        } else {
            _ = try performRollback(reason: "cached hot-reload bundle failed startup verification")
        }
    }

    private func reject(_ message: String) -> UIBundleCheckResult {
        state.lastError = message
        try? persistState()
        return UIBundleCheckResult(outcome: .rejected, status: currentStatus(), reason: message)
    }

    private func currentStatus() -> UIBundleStatus {
        UIBundleStatus(
            activeSource: state.activeSource,
            activeVersion: state.activeVersion,
            bundledVersion: bundledVersion,
            pinnedToBundled: state.pinnedToBundled,
            lastError: state.lastError,
            manifestURL: state.manifestURL
        )
    }

    private func releaseURL(for version: String) -> URL {
        bundlesRootURL
            .appendingPathComponent("releases", isDirectory: true)
            .appendingPathComponent(version, isDirectory: true)
    }

    private func pointCurrentToBundled() throws {
        if let bundledURL, FileManager.default.fileExists(atPath: bundledURL.path) {
            try atomicSwapSymlink(link: currentLinkURL, target: bundledURL.resolvingSymlinksInPath())
        } else {
            try? FileManager.default.removeItem(at: currentLinkURL)
        }
    }

    private func persistState() throws {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try enc.encode(state)
        let stateURL = bundlesRootURL.appendingPathComponent("state.json")
        try data.write(to: stateURL, options: .atomic)
    }

    private func atomicSwapSymlink(link: URL, target: URL) throws {
        let fm = FileManager.default
        let tmp = link.deletingLastPathComponent()
            .appendingPathComponent(".current.tmp-\(UUID().uuidString.lowercased())")
        try? fm.removeItem(at: tmp)
        try fm.createSymbolicLink(atPath: tmp.path, withDestinationPath: target.path)
        guard DarwinOrGlibcRename(tmp.path, link.path) == 0 else {
            let code = errno
            try? fm.removeItem(at: tmp)
            throw UIBundleError.ioFailed("atomic symlink rename failed (errno \(code))")
        }
    }

    private func purgeStagingDirectories() {
        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(atPath: bundlesRootURL.path) else { return }
        for name in entries where name.hasPrefix(".staging-") || name.hasPrefix(".current.tmp-") {
            try? fm.removeItem(at: bundlesRootURL.appendingPathComponent(name))
        }
    }

    private func pruneUnusedReleases() {
        let fm = FileManager.default
        let releasesDir = bundlesRootURL.appendingPathComponent("releases", isDirectory: true)
        guard let entries = try? fm.contentsOfDirectory(atPath: releasesDir.path) else { return }
        var keep = Set<String>()
        if state.activeSource == .hotReload { keep.insert(state.activeVersion) }
        if let prev = state.previousVersion { keep.insert(prev) }
        if let pending = state.pendingBootVersion { keep.insert(pending) }
        for name in entries where !keep.contains(name) {
            try? fm.removeItem(at: releasesDir.appendingPathComponent(name))
        }
    }

    private static func collectRegularFilesNoSymlinks(root: URL, current: URL) throws -> Set<String> {
        let fm = FileManager.default
        let names = try fm.contentsOfDirectory(atPath: current.path).sorted()
        var out = Set<String>()
        let rootPrefix = root.path.hasSuffix("/") ? root.path : root.path + "/"
        for name in names {
            let child = current.appendingPathComponent(name)
            let attrs = try fm.attributesOfItem(atPath: child.path)
            let kind = attrs[.type] as? FileAttributeType
            if kind == .typeSymbolicLink {
                throw UIBundleError.integrityFailure("symlink forbidden in UI bundle: \(name)")
            }
            if kind == .typeDirectory {
                out.formUnion(try collectRegularFilesNoSymlinks(root: root, current: child))
            } else if kind == .typeRegular {
                guard child.path.hasPrefix(rootPrefix) else {
                    throw UIBundleError.integrityFailure("path escapes bundle root: \(child.path)")
                }
                let rel = String(child.path.dropFirst(rootPrefix.count))
                if rel == ImpromptuConstants.uiBundleManifestFile { continue }
                out.insert(rel)
            } else {
                throw UIBundleError.integrityFailure("non-regular entry forbidden in UI bundle: \(name)")
            }
        }
        return out
    }

    /// Mirrors `impromptu_ui::asset_pack::compute_asset_manifest_hash` 1:1.
    private static func computeCanonicalAssetManifestHash(_ assets: [String: [String: Any]]) -> String {
        var hasher = SHA256()
        for key in assets.keys.sorted() {
            let sha = (assets[key]?["sha256"] as? String) ?? ""
            hasher.update(data: Data(key.utf8))
            hasher.update(data: Data([0]))
            hasher.update(data: Data(sha.utf8))
            hasher.update(data: Data([0]))
        }
        let digest = hasher.finalize()
        return digest.prefix(8).map { String(format: "%02x", $0) }.joined()
    }
}

private func DarwinOrGlibcRename(_ from: String, _ to: String) -> Int32 {
    from.withCString { src in
        to.withCString { dst in
            rename(src, dst)
        }
    }
}
