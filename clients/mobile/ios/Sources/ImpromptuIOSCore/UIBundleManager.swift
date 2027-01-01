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

/// Web surface gated by an independent OTA boot-ready watchdog handshake.
public enum UIBundleBootSurface: String, Codable, Equatable, Sendable {
    case workbench
    case zoneA = "zone_a"
}

/// Resolved Zone A (`www/`) root directory and its active provenance.
public struct ZoneARootResolution: Equatable, Sendable {
    public let rootURL: URL?
    public let source: UIBundleSource
    public let version: String

    public init(rootURL: URL?, source: UIBundleSource, version: String) {
        self.rootURL = rootURL
        self.source = source
        self.version = version
    }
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

    /// True when this manifest declares a non-empty Zone A `www/index.html` entry point.
    public var hasZoneAEntryPoint: Bool {
        guard let entry = files[ImpromptuConstants.uiBundleZoneAEntryPointPath] else {
            return false
        }
        return entry.bytes > 0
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
        if segs[0] == "ui" || segs[0] == "www" {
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

    static func sha256Hex(_ data: Data) -> String {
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

/// Wire snapshot returned by `uiBundle.{status,apply,setPinned,reset}` and `ui_bundle_updated`.
public struct UIBundleStatus: Equatable, Sendable {
    public let activeSource: UIBundleSource
    public let activeVersion: String
    public let bundledVersion: String
    public let pinnedToBundled: Bool
    public let lastError: String?
    public let manifestURL: String?
    /// Verified OTA bundle version staged on disk awaiting explicit user opt-in via
    /// `activateStagedUpdate(...)` (never silently activated; persisted once applied).
    public let pendingUpdateVersion: String?

    public init(
        activeSource: UIBundleSource,
        activeVersion: String,
        bundledVersion: String,
        pinnedToBundled: Bool,
        lastError: String? = nil,
        manifestURL: String? = nil,
        pendingUpdateVersion: String? = nil
    ) {
        self.activeSource = activeSource
        self.activeVersion = activeVersion
        self.bundledVersion = bundledVersion
        self.pinnedToBundled = pinnedToBundled
        self.lastError = lastError
        self.manifestURL = manifestURL
        self.pendingUpdateVersion = pendingUpdateVersion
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
        if let pendingUpdateVersion, !pendingUpdateVersion.isEmpty {
            obj["pendingUpdateVersion"] = .string(pendingUpdateVersion)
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

/// Result of a conditional `ui-bundle-manifest.json` fetch (`ETag` / `If-None-Match`).
public enum UIBundleManifestFetchResponse: Equatable, Sendable {
    case modified(data: Data, etag: String?)
    case notModified
}

/// Pluggable transport for downloading `ui-bundle-manifest.json` and bundle assets.
public protocol UIBundleFetching: Sendable {
    func fetchData(from url: URL) async throws -> Data
    func fetchManifest(from url: URL, ifNoneMatch etag: String?) async throws -> UIBundleManifestFetchResponse
}

public extension UIBundleFetching {
    func fetchManifest(from url: URL, ifNoneMatch etag: String?) async throws -> UIBundleManifestFetchResponse {
        .modified(data: try await fetchData(from: url), etag: nil)
    }
}

/// Default `URLSession` fetcher that bypasses local HTTP cache and accepts only HTTP 200
/// (plus verified conditional HTTP 304 Not Modified on manifest checks).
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

    /// Validates and trims an HTTP `ETag` (strong `"..."` or weak `W/"..."`) for safe persistence
    /// and `If-None-Match` reuse, rejecting control bytes (CRLF injection), unquoted values,
    /// embedded quotes, and oversized headers.
    public static func sanitizeETag(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty,
              trimmed.utf8.count <= ImpromptuConstants.maxUIBundleETagBytes,
              trimmed.utf8.allSatisfy({ $0 >= 0x20 && $0 != 0x7F }),
              StoreWire.stripETagQuotes(trimmed) != nil else {
            return nil
        }
        return trimmed
    }

    /// Builds a cache-bypassing `GET` request, attaching `If-None-Match` only when `etag` passes
    /// `sanitizeETag(_:)`.
    public static func makeGETRequest(
        url: URL,
        ifNoneMatch etag: String? = nil
    ) throws -> (request: URLRequest, sentETag: String?) {
        guard UIBundleManifest.isAllowedManifestURL(url.absoluteString) else {
            throw UIBundleError.insecureManifestURL("disallowed bundle fetch URL for \(url.lastPathComponent)")
        }
        var request = URLRequest(
            url: url,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: ImpromptuConstants.uiBundleFetchTimeoutSeconds
        )
        request.httpMethod = "GET"
        let sentETag = sanitizeETag(etag)
        if let sentETag {
            request.setValue(sentETag, forHTTPHeaderField: "If-None-Match")
        }
        return (request, sentETag)
    }

    /// Validates an HTTP manifest/asset response fail-closed, accepting `304 Not Modified` strictly
    /// when `sentETag` was sent, the response stays on the same allowed origin, and any echoed
    /// `ETag` weakly matches `sentETag`.
    public static func interpretManifestResponse(
        data: Data,
        response: URLResponse,
        requestURL: URL,
        sentETag: String?
    ) throws -> UIBundleManifestFetchResponse {
        guard let http = response as? HTTPURLResponse else {
            throw UIBundleError.fetchFailed("non-HTTP response for \(requestURL.lastPathComponent)")
        }
        if http.statusCode == 304 {
            guard let sentETag else {
                throw UIBundleError.fetchFailed(
                    "unexpected HTTP 304 without If-None-Match for \(requestURL.lastPathComponent)"
                )
            }
            guard let finalURL = http.url, isSameAllowedOrigin(finalURL, as: requestURL) else {
                throw UIBundleError.insecureManifestURL("response origin mismatch for \(requestURL.lastPathComponent)")
            }
            if let rawETag = http.value(forHTTPHeaderField: "ETag") {
                let trimmed = rawETag.trimmingCharacters(in: .whitespaces)
                if !trimmed.isEmpty, !StoreWire.weakETagsMatch(trimmed, sentETag) {
                    throw UIBundleError.fetchFailed(
                        "HTTP 304 ETag mismatch for \(requestURL.lastPathComponent)"
                    )
                }
            }
            return .notModified
        }
        if (300...399).contains(http.statusCode) {
            throw UIBundleError.insecureManifestURL(
                "blocked cross-origin or cleartext redirect (HTTP \(http.statusCode)) for \(requestURL.lastPathComponent)"
            )
        }
        guard http.statusCode == 200 else {
            throw UIBundleError.fetchFailed("HTTP \(http.statusCode) for \(requestURL.lastPathComponent)")
        }
        guard let finalURL = http.url, isSameAllowedOrigin(finalURL, as: requestURL) else {
            throw UIBundleError.insecureManifestURL("response origin mismatch for \(requestURL.lastPathComponent)")
        }
        return .modified(data: data, etag: sanitizeETag(http.value(forHTTPHeaderField: "ETag")))
    }

    public func fetchManifest(
        from url: URL,
        ifNoneMatch etag: String?
    ) async throws -> UIBundleManifestFetchResponse {
        let (request, sentETag) = try Self.makeGETRequest(url: url, ifNoneMatch: etag)
        let (data, response) = try await session.data(for: request, delegate: Self.redirectGuard)
        return try Self.interpretManifestResponse(
            data: data,
            response: response,
            requestURL: url,
            sentETag: sentETag
        )
    }

    public func fetchData(from url: URL) async throws -> Data {
        switch try await fetchManifest(from: url, ifNoneMatch: nil) {
        case let .modified(data, _):
            return data
        case .notModified:
            throw UIBundleError.fetchFailed("unexpected HTTP 304 for \(url.lastPathComponent)")
        }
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

/// Canonical `ui/dist/asset_manifest.json` entry (mirrors `clients/mobile/rust/src/bundle.rs` 1:1).
private struct CanonicalAssetManifestEntry: Decodable {
    let sha256: String
    let sha16: String
    let bytes: UInt64
    let gzipBytes: UInt64
    let mime: String

    enum CodingKeys: String, CodingKey {
        case sha256
        case sha16
        case bytes
        case gzipBytes = "gzip_bytes"
        case mime
    }
}

/// Canonical `ui/dist/asset_manifest.json` document (mirrors `clients/mobile/rust/src/bundle.rs` 1:1).
private struct CanonicalAssetManifest: Decodable {
    let schemaVersion: UInt32
    let assetManifestHash: String
    let uiVersion: String
    let assets: [String: CanonicalAssetManifestEntry]

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case assetManifestHash = "asset_manifest_hash"
        case uiVersion = "ui_version"
        case assets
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
    /// Independent Zone A (`www/`) boot-ready watchdog state for active OTA bundles that
    /// include `www/index.html`, so confirming Zone A does not clear an unbooted Demo check
    /// (and vice versa).
    var pendingZoneABootVersion: String?
    var pendingZoneABootStarted: Bool?
    /// True once the active OTA release's `www/` shell passed its Zone A boot handshake.
    var zoneABootConfirmed: Bool?
    /// Verified release version staged on disk (or `bundledVersion` for a remote rollback)
    /// awaiting explicit user opt-in before swapping `ui-bundles/current`.
    var stagedVersion: String?
    var pinnedToBundled: Bool
    var quarantinedVersions: [String]
    var lastError: String?
    var manifestURL: String?
    var lastDefaultManifestURL: String?
    /// Last verified `HTTP 200` manifest `ETag`, scoped to `manifestETagURL` and
    /// `manifestETagAppVersion` so conditional `If-None-Match` never crosses feeds or app upgrades.
    var manifestETag: String?
    var manifestETagURL: String?
    var manifestETagAppVersion: String?

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case activeSource = "active_source"
        case activeVersion = "active_version"
        case bundledVersion = "bundled_version"
        case previousVersion = "previous_version"
        case pendingBootVersion = "pending_boot_version"
        case pendingBootStarted = "pending_boot_started"
        case pendingZoneABootVersion = "pending_zone_a_boot_version"
        case pendingZoneABootStarted = "pending_zone_a_boot_started"
        case zoneABootConfirmed = "zone_a_boot_confirmed"
        case stagedVersion = "staged_version"
        case pinnedToBundled = "pinned_to_bundled"
        case quarantinedVersions = "quarantined_versions"
        case lastError = "last_error"
        case manifestURL = "manifest_url"
        case lastDefaultManifestURL = "last_default_manifest_url"
        case manifestETag = "manifest_etag"
        case manifestETagURL = "manifest_etag_url"
        case manifestETagAppVersion = "manifest_etag_app_version"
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
    private let bundledZoneAURL: URL?
    private let appVersion: String
    private let requiredPublicKeyHex: String?
    private let defaultManifestURL: String?
    private let fetcher: UIBundleFetching
    private struct InFlightCheck {
        let id: UUID
        let targetURL: String
        let armBootWatchdog: Bool
        let activateImmediately: Bool
        let task: Task<UIBundleCheckResult, Never>
    }

    private var bundledVersion: String
    private var state: UIBundlePersistedState
    private var initialized = false
    private var inFlightCheck: InFlightCheck?

    public init(
        appSupportURL: URL,
        bundledURL: URL?,
        bundledZoneAURL: URL? = nil,
        appVersion: String,
        requiredPublicKeyHex: String? = nil,
        defaultManifestURL: String? = nil,
        fetcher: UIBundleFetching = URLSessionUIBundleFetcher()
    ) {
        let root = appSupportURL.appendingPathComponent("ui-bundles", isDirectory: true)
        self.bundlesRootURL = root
        self.currentLinkURL = root.appendingPathComponent("current", isDirectory: false)
        self.bundledURL = bundledURL
        self.bundledZoneAURL = bundledZoneAURL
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
            pendingZoneABootVersion: nil,
            pendingZoneABootStarted: nil,
            zoneABootConfirmed: nil,
            stagedVersion: nil,
            pinnedToBundled: false,
            quarantinedVersions: [],
            lastError: nil,
            manifestURL: validDefault,
            lastDefaultManifestURL: validDefault,
            manifestETag: nil,
            manifestETagURL: nil,
            manifestETagAppVersion: nil
        )
    }

    /// Resolves the OTA UI bundle channel configuration from `Info.plist`.
    /// - Falls back to `defaultPublicKeyHex` (`ImpromptuConstants.defaultUIBundlePublicKeyHex`)
    ///   when `IMPUIBundlePublicKeyHex` is absent or an unexpanded `$(...)` placeholder; honors an
    ///   explicit empty string to disable OTA (failing closed with `requiredPublicKeyHex = nil`).
    /// - Falls back to `ImpromptuConstants.defaultUIBundleManifestURL` when `IMPUIBundleManifestURL`
    ///   is absent or an unexpanded `$(...)` placeholder; honors an explicit empty string to disable
    ///   the default feed; rejects insecure non-HTTPS overrides.
    /// - Activates the public release-feed `defaultManifestURL` and unattended `autoCheckEnabled`
    ///   only when the resolved key is a valid 64-char hex Ed25519 verifying key (never fetches an
    ///   unsigned release feed), while preserving any non-empty malformed key pin in
    ///   `requiredPublicKeyHex` so explicit checks fail closed.
    public static func resolveChannelConfig(
        infoDictionary: [String: Any]?,
        defaultPublicKeyHex: String = ImpromptuConstants.defaultUIBundlePublicKeyHex
    ) -> UIBundleChannelConfig {
        let fallbackKey = defaultPublicKeyHex.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidateKey: String?
        if let rawKey = infoDictionary?[ImpromptuConstants.uiBundlePublicKeyInfoPlistKey] as? String {
            let trimmed = rawKey.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                candidateKey = nil
            } else if isUnexpandedBuildSetting(trimmed) {
                candidateKey = fallbackKey.isEmpty ? nil : fallbackKey
            } else {
                candidateKey = trimmed
            }
        } else {
            candidateKey = fallbackKey.isEmpty ? nil : fallbackKey
        }
        let resolvedKey: String?
        let hasValidKeyPin: Bool
        if let candidateKey {
            let lowered = candidateKey.lowercased()
            if UIBundleManifest.isLowerHex(lowered, length: 64) {
                resolvedKey = lowered
                hasValidKeyPin = true
            } else {
                resolvedKey = candidateKey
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

    /// Resolves a validated relative bundle file path (`ui/...`, `plugins/...`, or `www/...`) strictly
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
        let assetManifest: CanonicalAssetManifest
        do {
            assetManifest = try JSONDecoder().decode(CanonicalAssetManifest.self, from: amData)
        } catch {
            throw UIBundleError.integrityFailure("invalid ui/dist/asset_manifest.json: \(error.localizedDescription)")
        }
        let computedAMHash = computeCanonicalAssetManifestHash(assetManifest.assets)
        guard assetManifest.schemaVersion == 1,
              assetManifest.assetManifestHash == computedAMHash,
              assetManifest.uiVersion == assetManifest.assetManifestHash else {
            throw UIBundleError.integrityFailure(
                "ui/dist/asset_manifest.json failed canonical digest verification (expected \(computedAMHash))"
            )
        }
        guard assetManifest.assetManifestHash == manifest.assetManifestHash else {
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

    /// Resolves the active Zone A (`www/`) directory and provenance.
    ///
    /// Returns the canonical `releases/<activeVersion>/www` directory (never the mutable
    /// `current` symlink or a parent directory) only when `activeSource == .hotReload`,
    /// the release is unpinned and unquarantined, full signature/SHA-256 verification
    /// succeeds, and `www/index.html` is a non-empty regular file. Otherwise falls back
    /// cleanly to `bundledFallback ?? bundledZoneAURL` (including for older OTA manifests
    /// that omit `www/` while still serving OTA Workbench/Demo UI).
    public func resolveZoneARoot(bundledFallback: URL? = nil) -> ZoneARootResolution {
        _ = status()
        let fallbackURL = (bundledFallback ?? bundledZoneAURL)?.standardizedFileURL
        let fallback = ZoneARootResolution(
            rootURL: fallbackURL,
            source: .bundled,
            version: bundledVersion
        )
        guard initialized,
              !state.pinnedToBundled,
              let pinnedPublicKeyHex = try? requirePinnedPublicKey(),
              state.activeSource == .hotReload,
              UIBundleManifest.isValidUIVersion(state.activeVersion),
              !state.quarantinedVersions.contains(state.activeVersion) else {
            return fallback
        }
        let activeDir = releaseURL(for: state.activeVersion)
        guard let verified = try? Self.verifyBundleDirectory(
            activeDir,
            currentAppVersion: appVersion,
            requiredPublicKeyHex: pinnedPublicKeyHex
        ),
              verified.uiVersion == state.activeVersion,
              verified.hasZoneAEntryPoint else {
            return fallback
        }
        let fm = FileManager.default
        let wwwDir = activeDir
            .resolvingSymlinksInPath()
            .appendingPathComponent(ImpromptuConstants.bundledZoneADirectory, isDirectory: true)
            .standardizedFileURL
        let indexURL = wwwDir.appendingPathComponent(ImpromptuConstants.zoneAEntryPointFile, isDirectory: false)
        guard let wwwAttrs = try? fm.attributesOfItem(atPath: wwwDir.path),
              (wwwAttrs[.type] as? FileAttributeType) == .typeDirectory,
              let indexAttrs = try? fm.attributesOfItem(atPath: indexURL.path),
              (indexAttrs[.type] as? FileAttributeType) == .typeRegular else {
            return fallback
        }
        return ZoneARootResolution(
            rootURL: wwwDir,
            source: .hotReload,
            version: state.activeVersion
        )
    }

    /// Returns the active verified OTA bundle's `www/` directory URL when present and
    /// opted in, else falls back cleanly to `bundledFallback ?? bundledZoneAURL`.
    public func resolveZoneARootURL(bundledFallback: URL? = nil) -> URL? {
        resolveZoneARoot(bundledFallback: bundledFallback).rootURL
    }

    /// Returns the persisted verified manifest `ETag` (optionally scoped to `manifestURL`).
    public func cachedManifestETag(for manifestURL: String? = nil) -> String? {
        _ = status()
        guard state.manifestETagAppVersion == appVersion else { return nil }
        if let manifestURL, state.manifestETagURL != manifestURL {
            return nil
        }
        return state.manifestETag
    }

    /// Fetches `ui-bundle-manifest.json` from the configured signed release feed (or a
    /// same-origin `manifestURL` path for tests) using conditional `If-None-Match` when a
    /// verified `ETag` is persisted for the same URL and app version, verifies the required
    /// pinned Ed25519 signature + every file's SHA-256 in a staging dir, and atomically
    /// stages/activates `<Application Support>/ui-bundles/releases/<ui_version>/`.
    /// Fails closed before any network request when no valid Ed25519 public key is pinned
    /// or when `manifestURL` points outside the configured `defaultManifestURL` origin.
    /// Concurrent calls for the same manifest URL coalesce onto the single in-flight check;
    /// calls for a different URL wait for the active check to finish so state never interleaves.
    /// Pass `activateImmediately: false` to stage the verified release on disk under
    /// `releases/<ui_version>/` without swapping `ui-bundles/current` or changing `activeVersion`
    /// until the user explicitly opts in via `activateStagedUpdate(armBootWatchdog:)`.
    /// Pass `armBootWatchdog: false` when activating while the embedded UI `WKWebView` is closed
    /// (or immediately before `beginBootAttempt(uiVersion:)`) so an unrelated app termination
    /// before loading does not falsely quarantine an unbooted release.
    public func checkAndApply(
        manifestURL rawOverride: String? = nil,
        armBootWatchdog: Bool = true,
        activateImmediately: Bool = true
    ) async -> UIBundleCheckResult {
        do {
            _ = try prepare()
        } catch {
            return UIBundleCheckResult(outcome: .rejected, status: currentStatus(), reason: "\(error)")
        }
        while true {
            if state.pinnedToBundled {
                return UIBundleCheckResult(outcome: .pinned, status: currentStatus())
            }
            do {
                _ = try requirePinnedPublicKey()
            } catch {
                return reject("\(error)")
            }
            let overrideRaw = (rawOverride?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap {
                $0.isEmpty ? nil : $0
            }
            guard let defaultRaw = defaultManifestURL else {
                if overrideRaw != nil {
                    return reject("Rejected UI bundle manifest URL override: no signed OTA release feed is configured.")
                }
                return UIBundleCheckResult(
                    outcome: .upToDate,
                    status: currentStatus(),
                    reason: "Using app-bundled Impromptu UI (no signed OTA release feed configured)."
                )
            }
            guard UIBundleManifest.isAllowedManifestURL(defaultRaw), let defaultURL = URL(string: defaultRaw) else {
                return reject("Rejected insecure UI bundle manifest URL.")
            }
            let targetRaw = overrideRaw ?? state.manifestURL ?? defaultRaw
            guard UIBundleManifest.isAllowedManifestURL(targetRaw), let manifestURL = URL(string: targetRaw) else {
                return reject("Rejected insecure UI bundle manifest URL.")
            }
            guard URLSessionUIBundleFetcher.isSameAllowedOrigin(manifestURL, as: defaultURL) else {
                return reject("Rejected cross-origin UI bundle manifest URL override.")
            }
            if let existing = inFlightCheck {
                if existing.targetURL == targetRaw,
                   existing.activateImmediately == activateImmediately,
                   !activateImmediately || existing.armBootWatchdog == armBootWatchdog {
                    return await existing.task.value
                }
                _ = await existing.task.value
                continue
            }
            let checkID = UUID()
            let task = Task {
                await self.performCheckAndApply(
                    checkID: checkID,
                    targetRaw: targetRaw,
                    manifestURL: manifestURL,
                    armBootWatchdog: armBootWatchdog,
                    activateImmediately: activateImmediately
                )
            }
            inFlightCheck = InFlightCheck(
                id: checkID,
                targetURL: targetRaw,
                armBootWatchdog: armBootWatchdog,
                activateImmediately: activateImmediately,
                task: task
            )
            return await task.value
        }
    }

    private func performCheckAndApply(
        checkID: UUID,
        targetRaw: String,
        manifestURL: URL,
        armBootWatchdog: Bool,
        activateImmediately: Bool
    ) async -> UIBundleCheckResult {
        defer {
            if inFlightCheck?.id == checkID {
                inFlightCheck = nil
            }
        }
        if state.pinnedToBundled {
            return UIBundleCheckResult(outcome: .pinned, status: currentStatus())
        }
        let canUseETag = state.manifestETagURL == targetRaw
            && state.manifestETagAppVersion == appVersion
            && (state.pendingBootVersion == nil || state.pendingBootStarted == false)
            && (state.pendingZoneABootVersion == nil || state.pendingZoneABootStarted == false)
            && (!activateImmediately || state.stagedVersion == nil)
        let sentETag = canUseETag ? URLSessionUIBundleFetcher.sanitizeETag(state.manifestETag) : nil
        do {
            let fetched = try await fetcher.fetchManifest(from: manifestURL, ifNoneMatch: sentETag)
            if state.pinnedToBundled {
                return UIBundleCheckResult(outcome: .pinned, status: currentStatus())
            }
            let manifestData: Data
            let responseETag: String?
            switch fetched {
            case .notModified:
                guard let sentETag else {
                    return reject("Unexpected HTTP 304 Not Modified without If-None-Match.")
                }
                guard state.manifestETagURL == targetRaw,
                      state.manifestETagAppVersion == appVersion,
                      state.manifestETag == sentETag else {
                    return UIBundleCheckResult(
                        outcome: .upToDate,
                        status: currentStatus(),
                        reason: "UI bundle state changed during check; retry to refresh."
                    )
                }
                if state.lastError != nil || state.manifestURL != targetRaw {
                    state.manifestURL = targetRaw
                    state.lastError = nil
                    try persistState()
                }
                return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
            case let .modified(data, rawETag):
                manifestData = data
                responseETag = URLSessionUIBundleFetcher.sanitizeETag(rawETag)
            }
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
            try manifest.verifySignature(publicKeyHex: try requirePinnedPublicKey())
            if state.quarantinedVersions.contains(manifest.uiVersion) {
                throw UIBundleError.quarantinedVersion(manifest.uiVersion)
            }
            let workbenchBootIdle = state.pendingBootVersion == nil || state.pendingBootStarted == false
            let zoneABootIdle = state.pendingZoneABootVersion == nil || state.pendingZoneABootStarted == false
            if manifest.uiVersion == state.activeVersion && workbenchBootIdle && zoneABootIdle {
                let hadStaged = state.stagedVersion != nil
                state.stagedVersion = nil
                state.manifestURL = targetRaw
                state.lastError = nil
                recordManifestETag(responseETag, for: targetRaw)
                try persistState()
                if hadStaged {
                    pruneUnusedReleases()
                }
                return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
            }
            if !activateImmediately, manifest.uiVersion == state.activeVersion {
                // Never overwrite the actively-booting release directory while its handshake runs.
                return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
            }
            if !activateImmediately,
               let staged = state.stagedVersion,
               manifest.uiVersion == staged,
               isStagedVersionValid(staged) {
                state.manifestURL = targetRaw
                state.lastError = nil
                recordManifestETag(responseETag, for: targetRaw)
                try persistState()
                return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
            }
            if manifest.uiVersion == bundledVersion {
                if !activateImmediately {
                    state.stagedVersion = bundledVersion
                    state.lastError = nil
                    state.manifestURL = targetRaw
                    recordManifestETag(responseETag, for: targetRaw)
                    try persistState()
                    pruneUnusedReleases()
                    return UIBundleCheckResult(outcome: .updated, status: currentStatus())
                }
                // Switch active pointer back to the immutable bundled UI while preserving
                // `state.quarantinedVersions` (unlike user-initiated `resetToBundled()`).
                try pointCurrentToBundled()
                state.activeSource = .bundled
                state.activeVersion = bundledVersion
                state.previousVersion = nil
                clearPendingBootState()
                state.stagedVersion = nil
                state.lastError = nil
                state.manifestURL = targetRaw
                recordManifestETag(responseETag, for: targetRaw)
                try persistState()
                pruneUnusedReleases()
                return UIBundleCheckResult(outcome: .updated, status: currentStatus())
            }

            let sortedKeys = manifest.files.keys.sorted()
            var fetchPlan: [(String, UIBundleFileEntry, URL)] = []
            fetchPlan.reserveCapacity(sortedKeys.count)
            for rel in sortedKeys {
                let entry = manifest.files[rel]!
                guard let fileURL = Self.resolveAssetURL(relativePath: rel, manifestURL: manifestURL) else {
                    throw UIBundleError.insecureManifestURL("cross-origin asset path '\(rel)'")
                }
                fetchPlan.append((rel, entry, fileURL))
            }
            let fetcher = self.fetcher
            let fetchedFiles = try await withThrowingTaskGroup(
                of: (String, Data).self,
                returning: [String: Data].self
            ) { group in
                let initialCount = min(max(1, ImpromptuConstants.maxUIBundleFetchConcurrency), fetchPlan.count)
                for idx in 0..<initialCount {
                    let item = fetchPlan[idx]
                    group.addTask {
                        try await Self.fetchAndVerifyAsset(rel: item.0, entry: item.1, url: item.2, fetcher: fetcher)
                    }
                }
                var nextIndex = initialCount
                var collected: [String: Data] = [:]
                collected.reserveCapacity(fetchPlan.count)
                while let (rel, data) = try await group.next() {
                    collected[rel] = data
                    if nextIndex < fetchPlan.count {
                        let item = fetchPlan[nextIndex]
                        nextIndex += 1
                        group.addTask {
                            try await Self.fetchAndVerifyAsset(rel: item.0, entry: item.1, url: item.2, fetcher: fetcher)
                        }
                    }
                }
                return collected
            }

            if state.pinnedToBundled {
                return UIBundleCheckResult(outcome: .pinned, status: currentStatus())
            }
            if activateImmediately {
                try stageAndActivate(
                    manifest: manifest,
                    manifestBytes: manifestData,
                    files: fetchedFiles,
                    armBootWatchdog: armBootWatchdog
                )
                state.manifestURL = targetRaw
                recordManifestETag(responseETag, for: targetRaw)
                try persistState()
            } else {
                if manifest.uiVersion == state.activeVersion {
                    return UIBundleCheckResult(outcome: .upToDate, status: currentStatus())
                }
                _ = try stageVerifiedRelease(
                    manifest: manifest,
                    manifestBytes: manifestData,
                    files: fetchedFiles
                )
                state.stagedVersion = manifest.uiVersion
                state.lastError = nil
                state.manifestURL = targetRaw
                recordManifestETag(responseETag, for: targetRaw)
                try persistState()
                pruneUnusedReleases()
            }
            return UIBundleCheckResult(outcome: .updated, status: currentStatus())
        } catch {
            return reject("\(error)")
        }
    }

    private static func fetchAndVerifyAsset(
        rel: String,
        entry: UIBundleFileEntry,
        url: URL,
        fetcher: UIBundleFetching
    ) async throws -> (String, Data) {
        let data = try await fetcher.fetchData(from: url)
        guard UInt64(data.count) == entry.bytes else {
            throw UIBundleError.integrityFailure(
                "size mismatch for '\(rel)': expected \(entry.bytes), got \(data.count)"
            )
        }
        let sha = UIBundleManifest.sha256Hex(data)
        guard sha == entry.sha256 else {
            throw UIBundleError.integrityFailure("sha256 mismatch for '\(rel)'")
        }
        return (rel, data)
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
        let destRelease = try stageVerifiedRelease(
            manifest: manifest,
            manifestBytes: manifestBytes,
            files: files
        )
        try activateReleaseDirectory(
            destRelease,
            version: manifest.uiVersion,
            hasZoneA: manifest.hasZoneAEntryPoint,
            armBootWatchdog: armBootWatchdog
        )
        clearManifestETag()
        try persistState()
        pruneUnusedReleases()
    }

    /// Re-verifies and atomically activates the user-opted-in `stagedVersion`, persisting it as
    /// the active bundle in `state.json` so every subsequent launch boots it automatically
    /// (falling back only if the 4 s boot watchdog fails). Returns `nil` when nothing is staged.
    public func activateStagedUpdate(armBootWatchdog: Bool = false) throws -> UIBundleStatus? {
        _ = try prepare()
        if state.pinnedToBundled {
            throw UIBundleError.invalidManifest("UI bundle is pinned to bundled version")
        }
        guard let staged = state.stagedVersion else {
            return nil
        }
        if staged == bundledVersion {
            try pointCurrentToBundled()
            state.activeSource = .bundled
            state.activeVersion = bundledVersion
            state.previousVersion = nil
            clearPendingBootState()
            state.stagedVersion = nil
            state.lastError = nil
            try persistState()
            pruneUnusedReleases()
            return currentStatus()
        }
        if state.quarantinedVersions.contains(staged) {
            let err = UIBundleError.quarantinedVersion(staged)
            state.stagedVersion = nil
            state.lastError = "\(err)"
            clearManifestETag()
            try? persistState()
            pruneUnusedReleases()
            throw err
        }
        let stagedDir = releaseURL(for: staged)
        let verifiedManifest: UIBundleManifest
        do {
            let pinnedPublicKeyHex = try requirePinnedPublicKey()
            let verified = try Self.verifyBundleDirectory(
                stagedDir,
                currentAppVersion: appVersion,
                requiredPublicKeyHex: pinnedPublicKeyHex
            )
            guard verified.uiVersion == staged else {
                throw UIBundleError.integrityFailure(
                    "staged bundle version mismatch: expected '\(staged)', got '\(verified.uiVersion)'"
                )
            }
            verifiedManifest = verified
        } catch {
            state.stagedVersion = nil
            state.lastError = "\(error)"
            clearManifestETag()
            try? persistState()
            pruneUnusedReleases()
            throw error
        }
        try activateReleaseDirectory(
            stagedDir,
            version: staged,
            hasZoneA: verifiedManifest.hasZoneAEntryPoint,
            armBootWatchdog: armBootWatchdog
        )
        try persistState()
        pruneUnusedReleases()
        return currentStatus()
    }

    private func stageVerifiedRelease(
        manifest: UIBundleManifest,
        manifestBytes: Data?,
        files: [String: Data]
    ) throws -> URL {
        if state.pinnedToBundled {
            throw UIBundleError.invalidManifest("UI bundle is pinned to bundled version")
        }
        let pinnedPublicKeyHex = try requirePinnedPublicKey()
        try manifest.validate(currentAppVersion: appVersion)
        try manifest.verifySignature(publicKeyHex: pinnedPublicKeyHex)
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
            requiredPublicKeyHex: pinnedPublicKeyHex
        )

        let destRelease = releaseURL(for: manifest.uiVersion)
        try fm.createDirectory(at: destRelease.deletingLastPathComponent(), withIntermediateDirectories: true)
        if fm.fileExists(atPath: destRelease.path) {
            try fm.removeItem(at: destRelease)
        }
        try fm.moveItem(at: stagingURL, to: destRelease)
        return destRelease
    }

    private func activateReleaseDirectory(
        _ destRelease: URL,
        version: String,
        hasZoneA: Bool,
        armBootWatchdog: Bool
    ) throws {
        // Only promote a boot-confirmed hot-reload release to `previousVersion` so repeated
        // unconfirmed updates never clobber or prune the LKG release. A release whose Zone A
        // shell is confirmed while Demo Mode was never opened also qualifies as LKG so
        // Zone A-only users recover to their last working Zone A OTA bundle.
        let fullyConfirmed = state.pendingBootVersion == nil && state.pendingZoneABootVersion == nil
        let zoneAConfirmedBeforeDemo = state.pendingZoneABootVersion == nil &&
            state.zoneABootConfirmed == true &&
            state.pendingBootStarted == false
        let prevHot: String?
        if state.activeSource == .hotReload,
           state.activeVersion != version,
           fullyConfirmed || zoneAConfirmedBeforeDemo {
            prevHot = state.activeVersion
        } else {
            prevHot = state.previousVersion
        }

        try atomicSwapSymlink(link: currentLinkURL, target: destRelease)

        state.previousVersion = prevHot
        state.activeSource = .hotReload
        state.activeVersion = version
        state.pendingBootVersion = version
        state.pendingBootStarted = armBootWatchdog
        state.pendingZoneABootVersion = hasZoneA ? version : nil
        state.pendingZoneABootStarted = hasZoneA ? false : nil
        state.zoneABootConfirmed = false
        state.stagedVersion = nil
        state.lastError = nil
    }

    /// Arms the crash-recovery watchdog when `WKWebView` begins loading a pending OTA
    /// release on `surface` so a crash mid-boot quarantines it on the next launch.
    public func beginBootAttempt(
        uiVersion: String,
        surface: UIBundleBootSurface = .workbench
    ) throws {
        _ = try prepare()
        guard state.activeVersion == uiVersion else { return }
        switch surface {
        case .workbench:
            if state.pendingBootVersion == uiVersion, state.pendingBootStarted != true {
                state.pendingBootStarted = true
                try persistState()
            }
        case .zoneA:
            if state.pendingZoneABootVersion == uiVersion, state.pendingZoneABootStarted != true {
                state.pendingZoneABootStarted = true
                try persistState()
            }
        }
    }

    /// Marks the active hot-reload bundle as boot-verified for `surface` once `WKWebView`
    /// completes its boot-ready handshake within `uiBundleBootTimeoutSeconds` (4.0s).
    public func confirmBootReady(
        uiVersion: String,
        surface: UIBundleBootSurface = .workbench
    ) throws -> UIBundleStatus {
        _ = try prepare()
        guard state.activeVersion == uiVersion else { return currentStatus() }
        switch surface {
        case .workbench:
            if state.pendingBootVersion == uiVersion {
                state.pendingBootVersion = nil
                state.pendingBootStarted = nil
                state.lastError = nil
                try persistState()
                pruneUnusedReleases()
            }
        case .zoneA:
            if state.pendingZoneABootVersion == uiVersion {
                state.pendingZoneABootVersion = nil
                state.pendingZoneABootStarted = nil
                state.zoneABootConfirmed = true
                state.lastError = nil
                try persistState()
                pruneUnusedReleases()
            }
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
        let bad = state.pendingBootVersion
            ?? state.pendingZoneABootVersion
            ?? (state.activeSource == .hotReload ? state.activeVersion : nil)
        if let bad, bad != bundledVersion, !state.quarantinedVersions.contains(bad) {
            state.quarantinedVersions.append(bad)
            state.quarantinedVersions.sort()
        }
        clearPendingBootState()
        if let bad, state.stagedVersion == bad {
            state.stagedVersion = nil
        }
        state.lastError = reason
        clearManifestETag()

        if !state.pinnedToBundled,
           let pinnedPublicKeyHex = try? requirePinnedPublicKey(),
           let prev = state.previousVersion,
           prev != bad,
           !state.quarantinedVersions.contains(prev) {
            let prevDir = releaseURL(for: prev)
            if (try? Self.verifyBundleDirectory(
                prevDir,
                currentAppVersion: appVersion,
                requiredPublicKeyHex: pinnedPublicKeyHex
            )) != nil {
                try atomicSwapSymlink(link: currentLinkURL, target: prevDir)
                state.activeSource = .hotReload
                state.activeVersion = prev
                state.previousVersion = nil
                if state.stagedVersion == prev {
                    state.stagedVersion = nil
                }
                try persistState()
                pruneUnusedReleases()
                return currentStatus()
            }
        }

        try pointCurrentToBundled()
        state.activeSource = .bundled
        state.activeVersion = bundledVersion
        state.previousVersion = nil
        if state.stagedVersion == bundledVersion {
            state.stagedVersion = nil
        }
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
            clearPendingBootState()
            state.stagedVersion = nil
            clearManifestETag()
        }
        try persistState()
        if pinned {
            pruneUnusedReleases()
        }
        return currentStatus()
    }

    /// Clears all cached hot-reload bundles and restores the app-bundled UI immediately.
    public func resetToBundled() throws -> UIBundleStatus {
        _ = try prepare()
        try pointCurrentToBundled()
        state.activeSource = .bundled
        state.activeVersion = bundledVersion
        state.previousVersion = nil
        clearPendingBootState()
        state.stagedVersion = nil
        state.quarantinedVersions = []
        state.lastError = nil
        clearManifestETag()
        try persistState()
        pruneUnusedReleases()
        return currentStatus()
    }

    // MARK: - Internal helpers

    private func requirePinnedPublicKey() throws -> String {
        guard let key = requiredPublicKeyHex else {
            throw UIBundleError.signatureInvalid("missing pinned Ed25519 public key")
        }
        guard UIBundleManifest.isLowerHex(key, length: 64) else {
            throw UIBundleError.signatureInvalid("public key must be 64 lowercase hex chars")
        }
        return key
    }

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
            // Always pin to the configured release-feed manifest URL so any legacy
            // persisted paired-host override is discarded on launch.
            state.manifestURL = defaultManifestURL
            state.lastDefaultManifestURL = defaultManifestURL
            if appUpgradedBundled {
                // App bundle shipped a new built-in UI version: promote it cleanly so a
                // prior hot-reload cache never shadows a newer app update.
                state.activeSource = .bundled
                state.activeVersion = bundledVersion
                state.previousVersion = nil
                clearPendingBootState()
                state.stagedVersion = nil
                state.lastError = nil
                clearManifestETag()
            } else if let sanitized = URLSessionUIBundleFetcher.sanitizeETag(state.manifestETag),
                      state.manifestETagURL == state.manifestURL,
                      state.manifestETagAppVersion == appVersion {
                state.manifestETag = sanitized
            } else {
                clearManifestETag()
            }
            if let staged = state.stagedVersion, !isStagedVersionValid(staged) {
                state.stagedVersion = nil
                clearManifestETag()
                pruneUnusedReleases()
            }
        } else {
            state.bundledVersion = bundledVersion
            state.activeVersion = bundledVersion
            state.activeSource = .bundled
        }

        let unconfirmedWorkbench = state.pendingBootVersion != nil && state.pendingBootStarted != false
        let unconfirmedZoneA = state.pendingZoneABootVersion != nil && state.pendingZoneABootStarted != false
        if unconfirmedWorkbench || unconfirmedZoneA {
            let reason = unconfirmedZoneA
                ? "unconfirmed Zone A boot handshake on previous launch"
                : "unconfirmed boot handshake on previous launch"
            _ = try performRollback(reason: reason)
            return
        }
        if state.pinnedToBundled || state.activeSource == .bundled {
            try pointCurrentToBundled()
            state.activeSource = .bundled
            state.activeVersion = bundledVersion
            if state.stagedVersion == bundledVersion {
                state.stagedVersion = nil
                clearManifestETag()
            }
            try persistState()
            return
        }
        let activeDir = releaseURL(for: state.activeVersion)
        if let pinnedPublicKeyHex = try? requirePinnedPublicKey(),
           !state.quarantinedVersions.contains(state.activeVersion),
           (try? Self.verifyBundleDirectory(
               activeDir,
               currentAppVersion: appVersion,
               requiredPublicKeyHex: pinnedPublicKeyHex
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

    private func recordManifestETag(_ etag: String?, for manifestURL: String) {
        if let sanitized = URLSessionUIBundleFetcher.sanitizeETag(etag) {
            state.manifestETag = sanitized
            state.manifestETagURL = manifestURL
            state.manifestETagAppVersion = appVersion
        } else {
            clearManifestETag()
        }
    }

    private func clearPendingBootState() {
        state.pendingBootVersion = nil
        state.pendingBootStarted = nil
        state.pendingZoneABootVersion = nil
        state.pendingZoneABootStarted = nil
        state.zoneABootConfirmed = nil
    }

    private func clearManifestETag() {
        state.manifestETag = nil
        state.manifestETagURL = nil
        state.manifestETagAppVersion = nil
    }

    private func isStagedVersionValid(_ staged: String) -> Bool {
        guard !state.pinnedToBundled,
              staged != state.activeVersion,
              !state.quarantinedVersions.contains(staged) else {
            return false
        }
        if staged == bundledVersion {
            return true
        }
        guard UIBundleManifest.isValidUIVersion(staged) else {
            return false
        }
        guard let pinnedPublicKeyHex = try? requirePinnedPublicKey(),
              let verified = try? Self.verifyBundleDirectory(
                  releaseURL(for: staged),
                  currentAppVersion: appVersion,
                  requiredPublicKeyHex: pinnedPublicKeyHex
              ) else {
            return false
        }
        return verified.uiVersion == staged
    }

    private func currentStatus() -> UIBundleStatus {
        UIBundleStatus(
            activeSource: state.activeSource,
            activeVersion: state.activeVersion,
            bundledVersion: bundledVersion,
            pinnedToBundled: state.pinnedToBundled,
            lastError: state.lastError,
            manifestURL: state.manifestURL,
            pendingUpdateVersion: state.stagedVersion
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
        if let pendingZoneA = state.pendingZoneABootVersion { keep.insert(pendingZoneA) }
        if let staged = state.stagedVersion, staged != bundledVersion { keep.insert(staged) }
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

    /// Mirrors `impromptu_ui::asset_pack::compute_asset_manifest_hash` and
    /// `clients/mobile/rust/src/bundle.rs::compute_asset_manifest_hash` 1:1.
    private static func computeCanonicalAssetManifestHash(
        _ assets: [String: CanonicalAssetManifestEntry]
    ) -> String {
        var hasher = SHA256()
        let sortedKeys = assets.keys.sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
        for key in sortedKeys {
            guard let entry = assets[key] else { continue }
            let record = "\(key)\0\(entry.sha256)\0\(entry.sha16)\0\(entry.bytes)\0\(entry.gzipBytes)\0\(entry.mime)\n"
            hasher.update(data: Data(record.utf8))
        }
        let digest = hasher.finalize()
        return digest.prefix(8).map { String(format: "%02x", $0) }.joined()
    }
}

/// Outcome of a bounded OTA `WKWebView` boot-ready watchdog wait.
public enum UIBundleBootWatchdogOutcome: Equatable, Sendable {
    case ready
    case timedOut
    case cancelled
}

/// Bounded, commit-gated boot-ready watchdog for OTA web surfaces.
///
/// Races polling against an independent deadline sleep via unstructured tasks (rather
/// than `withTaskGroup`, which waits for cancelled children to exit) so even a hung
/// JavaScript probe that ignores cancellation resolves as `.timedOut` on schedule.
public enum UIBundleBootWatchdog {
    @MainActor
    private final class Gate {
        private var continuation: CheckedContinuation<UIBundleBootWatchdogOutcome, Never>?
        private var pollTask: Task<Void, Never>?
        private var deadlineTask: Task<Void, Never>?
        private var finished = false

        func install(
            continuation: CheckedContinuation<UIBundleBootWatchdogOutcome, Never>,
            pollTask: Task<Void, Never>,
            deadlineTask: Task<Void, Never>
        ) {
            if finished {
                pollTask.cancel()
                deadlineTask.cancel()
                continuation.resume(returning: .cancelled)
                return
            }
            self.continuation = continuation
            self.pollTask = pollTask
            self.deadlineTask = deadlineTask
        }

        func finish(_ outcome: UIBundleBootWatchdogOutcome) {
            guard !finished else { return }
            finished = true
            let cont = continuation
            let poll = pollTask
            let deadline = deadlineTask
            continuation = nil
            pollTask = nil
            deadlineTask = nil
            poll?.cancel()
            deadline?.cancel()
            cont?.resume(returning: outcome)
        }
    }

    @MainActor
    public static func awaitReady(
        timeoutSeconds: TimeInterval = ImpromptuConstants.uiBundleBootTimeoutSeconds,
        pollIntervalNanoseconds: UInt64 = 150_000_000,
        isActive: @escaping @MainActor () -> Bool = { true },
        isCommitted: @escaping @MainActor () -> Bool,
        probeReady: @escaping @MainActor () async -> Bool
    ) async -> UIBundleBootWatchdogOutcome {
        if Task.isCancelled {
            return .cancelled
        }
        let clampedTimeout = (timeoutSeconds.isNaN || timeoutSeconds <= 0) ? 0 : min(timeoutSeconds, 3_600)
        let timeoutNs = UInt64((clampedTimeout * 1_000_000_000.0).rounded(.towardZero))
        let intervalNs = max(UInt64(1_000_000), pollIntervalNanoseconds)
        let gate = Gate()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                if Task.isCancelled {
                    gate.finish(.cancelled)
                    continuation.resume(returning: .cancelled)
                    return
                }
                let pollTask = Task { @MainActor in
                    while !Task.isCancelled {
                        try? await Task.sleep(nanoseconds: intervalNs)
                        guard !Task.isCancelled else { return }
                        // Never probe before the new navigation commits, or the
                        // pre-reload DOM could mask a broken OTA bundle.
                        guard isCommitted() else { continue }
                        let ready = await probeReady()
                        guard !Task.isCancelled, isCommitted() else { continue }
                        if ready {
                            gate.finish(.ready)
                            return
                        }
                    }
                }
                let deadlineTask = Task { @MainActor in
                    var elapsedNs: UInt64 = 0
                    while !Task.isCancelled && elapsedNs < timeoutNs {
                        let wasActive = isActive()
                        let stepNs = min(intervalNs, timeoutNs - elapsedNs)
                        try? await Task.sleep(for: .nanoseconds(stepNs), clock: SuspendingClock())
                        guard !Task.isCancelled else { return }
                        if wasActive && isActive() {
                            elapsedNs += stepNs
                        }
                    }
                    guard !Task.isCancelled else { return }
                    gate.finish(.timedOut)
                }
                gate.install(
                    continuation: continuation,
                    pollTask: pollTask,
                    deadlineTask: deadlineTask
                )
            }
        } onCancel: {
            Task { @MainActor in
                gate.finish(.cancelled)
            }
        }
    }
}

/// The three supported OTA UI bundle check triggers (zero background polling timers).
public enum UIBundleUpdateTrigger: String, Equatable, Sendable {
    case coldLaunch = "cold_launch"
    case foreground
    case manual
}

/// Reason an unattended OTA UI bundle check was skipped without touching the network.
public enum UIBundleCheckSkipReason: String, Equatable, Sendable {
    case autoCheckDisabled = "auto_check_disabled"
    case coldLaunchAlreadyTriggered = "cold_launch_already_triggered"
    case cooldownActive = "cooldown_active"
    case offline
}

/// Result returned by `UIBundleUpdateCoordinator.triggerCheck(...)`.
public enum UIBundleUpdateDecision: Equatable, Sendable {
    case skipped(UIBundleCheckSkipReason)
    case completed(result: UIBundleCheckResult, deduplicated: Bool, pendingReloadVersion: String?)
}

/// User-facing status for manual "Check for UI Update" feedback and deferred-reload prompts.
public enum UIBundleInlineStatus: Equatable, Sendable {
    case idle
    case checking
    case upToDate(version: String)
    case updateReady(version: String)
    case pinned(version: String)
    case error(message: String)

    public var displayText: String? {
        switch self {
        case .idle:
            return nil
        case .checking:
            return "Checking…"
        case let .upToDate(version):
            return "Up to date (\(version))"
        case .updateReady:
            return "UI update ready — Reload"
        case let .pinned(version):
            return "Pinned to bundled UI (\(version))"
        case let .error(message):
            return message
        }
    }
}

/// Coordinates the 3 OTA UI bundle check triggers (cold launch, foreground with a 30 s wall-clock
/// cooldown, and manual cooldown-bypassing check), deduplicates concurrent in-flight checks, and
/// stages verified updates for explicit user opt-in (never silently activating or force-reloading
/// a live `WKWebView` mid-session; once applied via `applyPendingUpdate`, persisted on disk for
/// all subsequent launches with boot-watchdog rollback only on boot failure).
///
/// Uses wall-clock milliseconds (`EpochClock.nowMs`) rather than `ProcessInfo.systemUptime`
/// because `systemUptime` pauses during iOS deep sleep.
@MainActor
public final class UIBundleUpdateCoordinator {
    private struct InFlight {
        let id: UUID
        let manifestURL: String?
        let generation: UInt64
        let task: Task<UIBundleCheckResult, Never>
    }

    private let manager: UIBundleManager
    private let channelConfig: UIBundleChannelConfig
    public let cooldownSeconds: TimeInterval
    private let nowMs: @Sendable () -> Int64
    private var inFlight: InFlight?
    private var isApplyingUpdate = false
    private var stateGeneration: UInt64 = 0

    public private(set) var lastCheckedAtMs: Int64?
    public private(set) var didTriggerColdLaunch = false
    public private(set) var pendingReloadVersion: String?
    public private(set) var isReloadBannerDismissed = false
    public private(set) var inlineStatus: UIBundleInlineStatus = .idle

    public var isCheckInFlight: Bool {
        inFlight != nil
    }

    /// Version to display in the quiet non-blocking reload pill, or `nil` when none is pending
    /// or the user dismissed the current version's pill.
    public var visibleReloadBannerVersion: String? {
        isReloadBannerDismissed ? nil : pendingReloadVersion
    }

    public init(
        manager: UIBundleManager,
        channelConfig: UIBundleChannelConfig,
        cooldownSeconds: TimeInterval = ImpromptuConstants.uiBundleAutoCheckMinIntervalSeconds,
        nowMs: @escaping @Sendable () -> Int64 = { EpochClock.nowMs() }
    ) {
        self.manager = manager
        self.channelConfig = channelConfig
        let maxCooldownSeconds = Double(Int64.max / 2_000)
        if cooldownSeconds.isNaN || cooldownSeconds <= 0 {
            self.cooldownSeconds = 0
        } else {
            self.cooldownSeconds = min(cooldownSeconds, maxCooldownSeconds)
        }
        self.nowMs = nowMs
    }

    /// Evaluates `trigger`, stages any verified update with `activateImmediately: false` (never
    /// silently activating or reloading the WebView), and records `pendingReloadVersion` until the
    /// user explicitly opts in via `applyPendingUpdate(onActivated:)`.
    public func triggerCheck(
        _ trigger: UIBundleUpdateTrigger,
        manifestURL: String? = nil,
        isOnline: Bool = true,
        isWebViewActive: @escaping @MainActor () -> Bool,
        loadedVersion: @escaping @MainActor () -> String? = { nil }
    ) async -> UIBundleUpdateDecision {
        let effectiveOverride = (manifestURL?.trimmingCharacters(in: .whitespacesAndNewlines))
            .flatMap { $0.isEmpty ? nil : $0 }
        let targetManifest: String?

        switch trigger {
        case .coldLaunch, .foreground:
            guard channelConfig.autoCheckEnabled else {
                return .skipped(.autoCheckDisabled)
            }
            if let existing = inFlight {
                if trigger == .coldLaunch {
                    didTriggerColdLaunch = true
                }
                let result = await existing.task.value
                await finishInFlight(
                    id: existing.id,
                    result: result,
                    isWebViewActive: isWebViewActive,
                    loadedVersion: loadedVersion,
                    forceShowBanner: false
                )
                return .completed(
                    result: result,
                    deduplicated: true,
                    pendingReloadVersion: pendingReloadVersion
                )
            }
            let now = nowMs()
            if trigger == .coldLaunch {
                guard !didTriggerColdLaunch else {
                    return .skipped(.coldLaunchAlreadyTriggered)
                }
                guard isOnline else {
                    return .skipped(.offline)
                }
            } else {
                let cooldownMs = Int64((cooldownSeconds * 1_000.0).rounded(.towardZero))
                if let last = lastCheckedAtMs, now >= last, now - last < cooldownMs {
                    return .skipped(.cooldownActive)
                }
                guard isOnline else {
                    return .skipped(.offline)
                }
            }
            didTriggerColdLaunch = true
            lastCheckedAtMs = now
            targetManifest = effectiveOverride ?? channelConfig.defaultManifestURL

        case .manual:
            while let existing = inFlight {
                if effectiveOverride == nil || effectiveOverride == existing.manifestURL {
                    inlineStatus = .checking
                    let result = await existing.task.value
                    await finishInFlight(
                        id: existing.id,
                        result: result,
                        isWebViewActive: isWebViewActive,
                        loadedVersion: loadedVersion,
                        forceShowBanner: true
                    )
                    if result.outcome != .rejected, let pending = pendingReloadVersion {
                        isReloadBannerDismissed = false
                        inlineStatus = .updateReady(version: pending)
                    }
                    return .completed(
                        result: result,
                        deduplicated: true,
                        pendingReloadVersion: pendingReloadVersion
                    )
                }
                let prior = await existing.task.value
                await finishInFlight(
                    id: existing.id,
                    result: prior,
                    isWebViewActive: isWebViewActive,
                    loadedVersion: loadedVersion,
                    forceShowBanner: false
                )
            }
            didTriggerColdLaunch = true
            lastCheckedAtMs = nowMs()
            inlineStatus = .checking
            targetManifest = effectiveOverride
        }

        let checkID = UUID()
        let manager = self.manager
        let task = Task {
            await manager.checkAndApply(
                manifestURL: targetManifest,
                armBootWatchdog: false,
                activateImmediately: false
            )
        }
        inFlight = InFlight(
            id: checkID,
            manifestURL: targetManifest,
            generation: stateGeneration,
            task: task
        )
        let result = await task.value
        await finishInFlight(
            id: checkID,
            result: result,
            isWebViewActive: isWebViewActive,
            loadedVersion: loadedVersion,
            forceShowBanner: trigger == .manual
        )
        if trigger == .manual, result.outcome != .rejected, let pending = pendingReloadVersion {
            isReloadBannerDismissed = false
            inlineStatus = .updateReady(version: pending)
        }
        return .completed(
            result: result,
            deduplicated: false,
            pendingReloadVersion: pendingReloadVersion
        )
    }

    /// Reconciles `pendingReloadVersion` after an out-of-band bundle status change (e.g.
    /// launch hydration, `BGProcessingTask` pre-stage, boot-ready confirmation, or rollback).
    public func recordExternalStatus(
        _ status: UIBundleStatus,
        isWebViewActive: Bool,
        loadedVersion: String?
    ) {
        guard !status.pinnedToBundled else {
            clearPendingReload()
            return
        }
        if let pending = status.pendingUpdateVersion {
            setPendingReload(version: pending, forceShow: false)
        } else if isWebViewActive, let loadedVersion, status.activeVersion != loadedVersion {
            setPendingReload(version: status.activeVersion, forceShow: false)
        } else {
            clearPendingReload()
        }
    }

    /// Hides the update/reload pill for the currently staged version while keeping it staged on
    /// disk (unactivated) until the user opts in via menu, manual check, or a later launch.
    public func dismissReloadBanner() {
        guard pendingReloadVersion != nil else { return }
        isReloadBannerDismissed = true
    }

    /// Clears transient manual-check feedback (`upToDate`, `pinned`, `error`), restoring
    /// `updateReady` if a verified update is still waiting for user opt-in.
    public func dismissTransientStatus() {
        switch inlineStatus {
        case .upToDate, .pinned, .error:
            inlineStatus = pendingReloadVersion.map { .updateReady(version: $0) } ?? .idle
        case .idle, .checking, .updateReady:
            break
        }
    }

    /// Clears any pending update/reload version (e.g. after applying, resetting, or pinning).
    public func clearPendingReload() {
        stateGeneration &+= 1
        pendingReloadVersion = nil
        isReloadBannerDismissed = false
        if case .updateReady = inlineStatus {
            inlineStatus = .idle
        }
    }

    /// Activates and persists the staged update on disk only when the user explicitly opts in,
    /// then invokes `onActivated` (e.g. to reload the live `WKWebView` and arm its boot watchdog).
    @discardableResult
    public func applyPendingUpdate(
        onActivated: @MainActor (UIBundleStatus) async -> Void
    ) async -> UIBundleStatus? {
        guard !isApplyingUpdate, let expected = pendingReloadVersion else { return nil }
        isApplyingUpdate = true
        stateGeneration &+= 1
        defer { isApplyingUpdate = false }
        do {
            let activated: UIBundleStatus
            if let promoted = try await manager.activateStagedUpdate(armBootWatchdog: false) {
                activated = promoted
            } else {
                let current = await manager.status()
                guard current.activeVersion == expected else {
                    clearPendingReload()
                    return nil
                }
                activated = current
            }
            clearPendingReload()
            inlineStatus = .upToDate(version: activated.activeVersion)
            await onActivated(activated)
            return activated
        } catch {
            let current = await manager.status()
            if let staged = current.pendingUpdateVersion {
                pendingReloadVersion = staged
            } else {
                clearPendingReload()
            }
            inlineStatus = .error(message: "\(error)")
            return nil
        }
    }

    private func finishInFlight(
        id: UUID,
        result: UIBundleCheckResult,
        isWebViewActive: @MainActor () -> Bool,
        loadedVersion: @MainActor () -> String?,
        forceShowBanner: Bool
    ) async {
        guard let active = inFlight, active.id == id else { return }
        inFlight = nil
        var effectiveResult = result
        if active.generation != stateGeneration {
            let genBeforeRefresh = stateGeneration
            let fresh = await manager.status()
            guard stateGeneration == genBeforeRefresh, !isApplyingUpdate else {
                if case .checking = inlineStatus {
                    inlineStatus = .idle
                }
                return
            }
            effectiveResult = UIBundleCheckResult(
                outcome: fresh.pinnedToBundled ? .pinned : result.outcome,
                status: fresh,
                reason: result.reason
            )
        }
        recordCheckResult(
            effectiveResult,
            isWebViewActive: isWebViewActive(),
            loadedVersion: loadedVersion(),
            forceShowBanner: forceShowBanner
        )
    }

    private func recordCheckResult(
        _ result: UIBundleCheckResult,
        isWebViewActive: Bool,
        loadedVersion: String?,
        forceShowBanner: Bool
    ) {
        switch result.outcome {
        case .updated, .upToDate:
            if let staged = result.status.pendingUpdateVersion {
                setPendingReload(version: staged, forceShow: forceShowBanner)
            } else if isWebViewActive,
                      let loadedVersion,
                      loadedVersion != result.status.activeVersion {
                setPendingReload(version: result.status.activeVersion, forceShow: forceShowBanner)
            } else {
                clearPendingReload()
                inlineStatus = .upToDate(version: result.status.activeVersion)
            }
        case .pinned:
            clearPendingReload()
            inlineStatus = .pinned(version: result.status.bundledVersion)
        case .rolledBack:
            if let staged = result.status.pendingUpdateVersion {
                pendingReloadVersion = staged
            } else {
                clearPendingReload()
            }
            inlineStatus = .error(message: result.reason ?? "Reverted to \(result.status.activeVersion).")
        case .rejected:
            inlineStatus = .error(message: result.reason ?? "UI update check failed.")
        }
    }

    private func setPendingReload(version: String, forceShow: Bool) {
        if pendingReloadVersion != version || forceShow {
            isReloadBannerDismissed = false
        }
        pendingReloadVersion = version
        inlineStatus = .updateReady(version: version)
    }
}

private func DarwinOrGlibcRename(_ from: String, _ to: String) -> Int32 {
    from.withCString { src in
        to.withCString { dst in
            rename(src, dst)
        }
    }
}
