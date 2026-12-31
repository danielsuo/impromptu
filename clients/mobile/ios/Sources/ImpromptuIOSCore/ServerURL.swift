import Foundation

/// Validation errors for server URLs, origins, and `impromptu://` URIs.
public enum URLValidationError: Error, Equatable, Sendable, CustomStringConvertible {
    case empty
    case containsControlOrWhitespace
    case unsupportedScheme(String)
    case missingScheme
    case cleartextForbidden(isTailscale: Bool)
    case userInfoForbidden
    case missingHost
    case invalidPort
    case queryOrFragmentForbidden
    case pathTraversalForbidden
    case invalidBasePath
    case invalidURL
    case unsupportedURIVersion
    case unsupportedURIAction(String)
    case missingQueryParameter(String)
    case invalidPairingCode
    case invalidInstanceId
    case invalidRouteToken(String)

    public var description: String {
        switch self {
        case .empty: return "URL must not be empty."
        case .containsControlOrWhitespace: return "URL must not contain whitespace or control characters."
        case let .unsupportedScheme(scheme): return "Unsupported URL scheme '\(scheme)'."
        case .missingScheme: return "URL must include an explicit http:// or https:// scheme."
        case let .cleartextForbidden(isTailscale):
            if isTailscale {
                return "HTTPS is required for Tailscale hosts (100.64.0.0/10, fd7a:115c:a1e0::/48, *.ts.net, and *.beta.tailscale.net). Run `imp setup tailscale` (or `tailscale serve --bg 7700`), then open Settings -> Paired Devices or run `imp pair`."
            }
            return "HTTPS is required for public server hosts. Cleartext http:// is allowed only on local LAN or loopback."
        case .userInfoForbidden: return "URLs containing embedded credentials (user:pass@) are not allowed."
        case .missingHost: return "URL must include a valid host."
        case .invalidPort: return "URL port must be between 1 and 65535."
        case .queryOrFragmentForbidden: return "Server base URL must not include a query string or fragment."
        case .pathTraversalForbidden: return "URL path must not contain traversal segments or backslashes."
        case .invalidBasePath: return "Server base_path is invalid."
        case .invalidURL: return "Malformed URL."
        case .unsupportedURIVersion: return "Unsupported pairing URI version (expected v=1)."
        case let .unsupportedURIAction(action): return "Unsupported impromptu:// action '\(action)'."
        case let .missingQueryParameter(name): return "Missing required parameter '\(name)'."
        case .invalidPairingCode: return "Pairing code is missing or invalid."
        case .invalidInstanceId: return "Invalid instance_id."
        case let .invalidRouteToken(name): return "Invalid deep-link parameter '\(name)'."
        }
    }
}

/// Shared identifier validators matching `specs/mobile-native.md` and Zone A.
public enum Identifiers {
    /// Validates a canonical RFC 4122 UUIDv4 string (case-insensitive).
    public static func isUUIDv4(_ value: String) -> Bool {
        let bytes = Array(value.utf8)
        guard bytes.count == 36 else { return false }
        for (index, byte) in bytes.enumerated() {
            switch index {
            case 8, 13, 18, 23:
                if byte != 0x2D { return false }
            case 14:
                if byte != 0x34 { return false } // '4'
            case 19:
                switch byte {
                case 0x38, 0x39, 0x61, 0x62, 0x41, 0x42: break // 8, 9, a, b
                default: return false
                }
            default:
                if !isASCIIHex(byte) { return false }
            }
        }
        return true
    }

    /// Parses and returns a normalized lowercase UUIDv4 string and `UUID`.
    public static func parsePairingId(_ value: String) -> (canonical: String, uuid: UUID)? {
        guard isUUIDv4(value), let uuid = UUID(uuidString: value) else {
            return nil
        }
        return (value.lowercased(), uuid)
    }

    /// Validates `instance_id` against `/^[A-Za-z0-9._:-]{1,128}$/`.
    public static func isValidInstanceId(_ value: String) -> Bool {
        matchesToken(value, maxLength: 128, allowColon: true)
    }

    /// Validates deep-link `view`, `channel`, and `thread` tokens against `/^[A-Za-z0-9._:-]{1,128}$/`.
    public static func isValidRouteToken(_ value: String) -> Bool {
        matchesToken(value, maxLength: 128, allowColon: true)
    }

    /// Validates a Workbench space (`store`) identifier against `/^[a-z0-9][a-z0-9._-]{0,63}$/`,
    /// excluding the reserved `"all"` aggregate token (matching `clients/mobile/src/pairing.ts`).
    public static func isValidSpaceId(_ value: String) -> Bool {
        guard value != "all" else { return false }
        let bytes = value.utf8
        guard (1...64).contains(bytes.count),
              let first = bytes.first,
              isLowerASCIIAlnum(first) else {
            return false
        }
        for byte in bytes.dropFirst() {
            if isLowerASCIIAlnum(byte) || byte == 0x2E || byte == 0x5F || byte == 0x2D {
                continue
            }
            return false
        }
        return true
    }

    /// Validates `uiVersion` and `assetManifestHash` against `/^[A-Za-z0-9._-]{1,64}$/` (§4.4).
    public static func isValidVersionToken(_ value: String) -> Bool {
        matchesToken(value, maxLength: 64, allowColon: false)
    }

    /// Validates a pairing code input (8-char Crockford Base32 with optional hyphen, or base64url QR secret).
    public static func isValidPairingCodeInput(_ value: String) -> Bool {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 128 else { return false }
        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                return false
            }
        }
        return true
    }

    private static let crockfordAlphabet = Set("0123456789ABCDEFGHJKMNPQRSTVWXYZ".utf8)

    /// Strictly normalizes an 8-char Crockford Base32 short code (`XXXX-XXXX`) or validates
    /// a 16..128-char base64url QR secret, matching `parsePairingCode` in `clients/mobile/src/pairing.ts`.
    public static func normalizePairingCode(_ value: String) -> String? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if let short = normalizeShortCode(trimmed) {
            return short
        }
        return isValidQRSecret(trimmed) ? trimmed : nil
    }

    /// Validates a 16..128-char base64url QR or Cloud Mode B bootstrap pairing token.
    public static func isValidQRSecret(_ value: String) -> Bool {
        let bytes = value.utf8
        guard (16...128).contains(bytes.count) else { return false }
        for byte in bytes {
            let ok = (0x30...0x39).contains(byte)
                || (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || byte == 0x5F || byte == 0x2D
            if !ok { return false }
        }
        return true
    }

    private static func normalizeShortCode(_ trimmed: String) -> String? {
        let bytes = trimmed.utf8
        guard !bytes.isEmpty, bytes.count <= 16 else { return nil }
        var out: [UInt8] = []
        out.reserveCapacity(8)
        for byte in bytes {
            if byte == 0x2D || byte == 0x20 { continue }
            let upper = (0x61...0x7A).contains(byte) ? byte - 0x20 : byte
            let mapped: UInt8
            if upper == 0x4F {
                mapped = 0x30 // O -> 0
            } else if upper == 0x49 || upper == 0x4C {
                mapped = 0x31 // I/L -> 1
            } else if crockfordAlphabet.contains(upper) {
                mapped = upper
            } else {
                return nil
            }
            guard out.count < 8 else { return nil }
            out.append(mapped)
        }
        guard out.count == 8 else { return nil }
        let formatted = Array(out[0..<4]) + [0x2D] + Array(out[4..<8])
        return String(decoding: formatted, as: UTF8.self)
    }

    private static func matchesToken(_ value: String, maxLength: Int, allowColon: Bool) -> Bool {
        let bytes = value.utf8
        guard !bytes.isEmpty, bytes.count <= maxLength else { return false }
        for byte in bytes {
            let isAlphaNum = (0x30...0x39).contains(byte)
                || (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
            if isAlphaNum || byte == 0x2E || byte == 0x5F || byte == 0x2D {
                continue
            }
            if allowColon && byte == 0x3A {
                continue
            }
            return false
        }
        return true
    }

    private static func isLowerASCIIAlnum(_ byte: UInt8) -> Bool {
        (0x30...0x39).contains(byte) || (0x61...0x7A).contains(byte)
    }

    private static func isASCIIHex(_ byte: UInt8) -> Bool {
        (0x30...0x39).contains(byte)
            || (0x41...0x46).contains(byte)
            || (0x61...0x66).contains(byte)
    }
}

/// Canonical `(scheme, host, effectivePort)` web origin.
public struct WebOrigin: Equatable, Hashable, Sendable {
    public let scheme: String
    /// Lowercase host without surrounding IPv6 brackets.
    public let host: String
    /// Explicit non-default port (`nil` when using the scheme's default port 80/443).
    public let explicitPort: Int?

    public init(scheme: String, host: String, port: Int?) {
        let lowerScheme = scheme.lowercased()
        var lowerHost = host.lowercased()
        if lowerHost.hasPrefix("["), lowerHost.hasSuffix("]"), lowerHost.count >= 2 {
            lowerHost.removeFirst()
            lowerHost.removeLast()
        }
        self.scheme = lowerScheme
        self.host = lowerHost
        if let port, port > 0, port != Self.defaultPort(for: lowerScheme) {
            self.explicitPort = port
        } else {
            self.explicitPort = nil
        }
    }

    public static func defaultPort(for scheme: String) -> Int? {
        switch scheme.lowercased() {
        case "http": return 80
        case "https": return 443
        default: return nil
        }
    }

    public var effectivePort: Int? {
        explicitPort ?? Self.defaultPort(for: scheme)
    }

    public var hostForURL: String {
        host.contains(":") ? "[\(host)]" : host
    }

    /// Serialized origin matching `window.location.origin` (e.g. `https://host:8443`).
    public var serialized: String {
        if let explicitPort {
            return "\(scheme)://\(hostForURL):\(explicitPort)"
        }
        return "\(scheme)://\(hostForURL)"
    }

    public static func from(url: URL) -> WebOrigin? {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              let scheme = components.scheme, !scheme.isEmpty,
              let host = components.encodedHost, !host.isEmpty else {
            return nil
        }
        return WebOrigin(scheme: scheme, host: host, port: components.port)
    }
}

/// Normalized Impromptu server URL: `origin` + `basePath` (no trailing slash).
public struct NormalizedServerURL: Equatable, Hashable, Sendable {
    public let origin: WebOrigin
    /// `""` for root mount, or `"/subpath"` with leading slash and no trailing slash.
    public let basePath: String

    public var baseURLString: String {
        origin.serialized + basePath
    }

    public var isHTTPS: Bool {
        origin.scheme == "https"
    }

    private enum HostKind {
        case tailscaleDNS
        case tailscaleCGNAT
        case loopback
        case lan
        case publicHost
    }

    private static let tailscaleDNSSuffixes = [".ts.net", ".beta.tailscale.net"]

    /// True when the host is in Tailscale CGNAT (`100.64.0.0/10`) or IPv6 ULA (`fd7a:115c:a1e0::/48`),
    /// including IPv4-mapped `::ffff:100.64.0.0/10`.
    public var isTailscaleCGNAT: Bool {
        Self.classifyHost(origin.host) == .tailscaleCGNAT
    }

    /// True when the host is a `*.ts.net` or `*.beta.tailscale.net` subdomain (optional trailing dot).
    public var isTailscaleDNS: Bool {
        Self.classifyHost(origin.host) == .tailscaleDNS
    }

    /// True for loopback hosts (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`, `::ffff:127.0.0.0/8`).
    public var isLoopbackHost: Bool {
        Self.classifyHost(origin.host) == .loopback
    }

    /// True for loopback, `.localhost`, `.local`, unqualified hostnames, RFC 1918/link-local IPv4,
    /// and non-Tailscale IPv6 ULA (`fc00::/7` excluding `fd7a:115c:a1e0::/48`) / link-local (`fe80::/10`).
    public var isLocalNetworkHost: Bool {
        let kind = Self.classifyHost(origin.host)
        return kind == .loopback || kind == .lan
    }

    /// Normalizes user-entered or persisted server base URLs.
    public static func parse(
        _ raw: String,
        requireExplicitScheme: Bool = false
    ) throws -> NormalizedServerURL {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw URLValidationError.empty
        }
        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                throw URLValidationError.containsControlOrWhitespace
            }
        }
        if trimmed.contains("\\") {
            throw URLValidationError.pathTraversalForbidden
        }

        var candidate: String
        let bareAuthEnd = trimmed.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? trimmed.endIndex
        let bareAuthority = String(trimmed[..<bareAuthEnd])
        let bareRest = String(trimmed[bareAuthEnd...])
        if !trimmed.contains("://"), parseIPv6(bareAuthority) != nil {
            guard !requireExplicitScheme else {
                throw URLValidationError.missingScheme
            }
            candidate = "https://[\(bareAuthority)]\(bareRest)"
        } else if let scheme = extractExplicitScheme(from: trimmed) {
            let lower = scheme.lowercased()
            guard lower == "http" || lower == "https" else {
                throw URLValidationError.unsupportedScheme(lower)
            }
            guard trimmed.dropFirst(scheme.count).hasPrefix("://") else {
                throw URLValidationError.invalidURL
            }
            candidate = trimmed
        } else if requireExplicitScheme {
            throw URLValidationError.missingScheme
        } else {
            candidate = "https://\(trimmed)"
        }

        guard let schemeRange = candidate.range(of: "://") else {
            throw URLValidationError.invalidURL
        }
        let afterScheme = candidate[schemeRange.upperBound...]
        let authEnd = afterScheme.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? afterScheme.endIndex
        var rawAuthority = String(afterScheme[..<authEnd])
        if !rawAuthority.contains("@"),
           !rawAuthority.hasPrefix("["),
           parseIPv6(rawAuthority) != nil {
            let schemePrefix = String(candidate[..<schemeRange.lowerBound]).lowercased()
            let rawRest = String(afterScheme[authEnd...])
            rawAuthority = "[\(rawAuthority)]"
            candidate = "\(schemePrefix)://\(rawAuthority)\(rawRest)"
        }

        guard let components = URLComponents(string: candidate) else {
            throw URLValidationError.invalidURL
        }
        guard let scheme = components.scheme?.lowercased(),
              scheme == "http" || scheme == "https" else {
            throw URLValidationError.unsupportedScheme(components.scheme ?? "")
        }
        if components.user != nil || components.password != nil || authorityContainsAtSign(candidate) {
            throw URLValidationError.userInfoForbidden
        }
        // Use encodedHost instead of host/percentEncodedHost: Foundation IDNA-decodes punycode
        // in host (breaking ASCII round-trips) and re-percent-encodes it in percentEncodedHost.
        guard let encodedHost = components.encodedHost, !encodedHost.isEmpty else {
            throw URLValidationError.missingHost
        }
        if let port = components.port, !(1...65535).contains(port) {
            throw URLValidationError.invalidPort
        }
        if components.query != nil || components.fragment != nil
            || candidate.contains("?") || candidate.contains("#") {
            throw URLValidationError.queryOrFragmentForbidden
        }
        guard let rawHost = Self.extractAuthorityHost(rawAuthority),
              Self.isValidServerHost(rawHost),
              Self.isValidServerHost(encodedHost) else {
            throw URLValidationError.invalidURL
        }

        let normalizedPath = try Self.normalizeBasePath(components.percentEncodedPath)
        let origin = WebOrigin(scheme: scheme, host: encodedHost, port: components.port)
        guard URL(string: origin.serialized + normalizedPath) != nil else {
            throw URLValidationError.invalidURL
        }
        let normalized = NormalizedServerURL(origin: origin, basePath: normalizedPath)
        if !normalized.isHTTPS && !normalized.isLocalNetworkHost {
            let isTailscale = normalized.isTailscaleCGNAT || normalized.isTailscaleDNS
            throw URLValidationError.cleartextForbidden(isTailscale: isTailscale)
        }
        return normalized
    }

    /// Normalizes a `base_path` (`""` or `"/a/b"`), rejecting traversal, backslashes, and encoded slashes/dots.
    public static func normalizeBasePath(_ raw: String) throws -> String {
        if raw.isEmpty || raw == "/" {
            return ""
        }
        guard raw.hasPrefix("/") else {
            throw URLValidationError.invalidBasePath
        }
        if raw.contains("\\") || containsEncodedTraversal(raw) {
            throw URLValidationError.pathTraversalForbidden
        }
        var trimmed = raw
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        if trimmed == "/" {
            return ""
        }
        let segments = trimmed.dropFirst().split(separator: "/", omittingEmptySubsequences: false)
        for segment in segments {
            if segment.isEmpty || segment == "." || segment == ".." {
                throw URLValidationError.pathTraversalForbidden
            }
        }
        return trimmed
    }

    /// Resolves a relative endpoint path (e.g. `"/api/hello"`) onto `baseURLString`.
    public func endpointURL(_ path: String) -> URL? {
        let suffix = path.hasPrefix("/") ? path : "/\(path)"
        return URL(string: baseURLString + suffix)
    }

    /// Online entry URL (`<base_url>/`), optionally appending validated deep-link query params (§5.4).
    public func onlineEntryURL(route: InstanceRoute? = nil) -> URL? {
        guard var components = URLComponents(string: baseURLString + "/") else {
            return nil
        }
        if let route {
            var items: [URLQueryItem] = []
            if let store = route.store, !store.isEmpty {
                items.append(URLQueryItem(name: "store", value: store))
            }
            items.append(URLQueryItem(name: "view", value: route.view))
            if let channel = route.channel, !channel.isEmpty {
                items.append(URLQueryItem(name: "channel", value: channel))
            }
            if let thread = route.thread, !thread.isEmpty {
                items.append(URLQueryItem(name: "thread", value: thread))
            }
            components.queryItems = items
        }
        return components.url
    }

    /// Exact cold-offline shell URL `<base_url>/shell.html?v=<warmed_ui_version>` with zero extra
    /// query parameters so WebKit's HTTP cache key matches strictly (§3.3, §5.4).
    public func offlineShellURL(warmedUIVersion: String) -> URL? {
        guard Identifiers.isValidVersionToken(warmedUIVersion) else {
            return nil
        }
        return URL(string: "\(baseURLString)/shell.html?v=\(warmedUIVersion)")
    }

    /// Returns the path relative to `basePath` (always starting with `"/"`) if `url` matches
    /// exact `(origin, basePath)` without traversal or encoded-slash tricks; otherwise `nil`.
    public func relativePath(for url: URL) -> String? {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.user == nil,
              components.password == nil,
              let scheme = components.scheme,
              let host = components.encodedHost,
              !host.isEmpty else {
            return nil
        }
        let candidateOrigin = WebOrigin(scheme: scheme, host: host, port: components.port)
        guard candidateOrigin == origin else {
            return nil
        }
        let encodedPath = components.percentEncodedPath
        if encodedPath.contains("\\") || Self.containsEncodedTraversal(encodedPath) {
            return nil
        }
        let path = encodedPath.isEmpty ? "/" : encodedPath
        for segment in path.split(separator: "/", omittingEmptySubsequences: true) {
            if segment == "." || segment == ".." {
                return nil
            }
        }
        if basePath.isEmpty {
            return path
        }
        if path == basePath {
            return "/"
        }
        guard path.hasPrefix(basePath + "/") else {
            return nil
        }
        return String(path.dropFirst(basePath.count))
    }

    /// True if `url` is strictly inside `(origin, basePath)`.
    public func contains(_ url: URL) -> Bool {
        relativePath(for: url) != nil
    }

    /// True if `url` is inside `(origin, basePath)` AND is NOT a sandboxed frame route
    /// (`/widget_frame`, `/imp-frame.html`, `/frame/*`, or `/api/frame/{cap}`), which must never
    /// receive `ImpHost` (§4.4).
    public func allowsImpHost(for url: URL) -> Bool {
        guard let rel = relativePath(for: url) else {
            return false
        }
        return !Self.isSandboxedFramePath(rel)
    }

    /// True for `/widget_frame{,/*}`, `/imp-frame.html`, `/frame{,/*}`, and `/api/frame{,/*}`.
    public static func isSandboxedFramePath(_ relativePath: String) -> Bool {
        let lower = relativePath.lowercased()
        return lower == "/widget_frame"
            || lower.hasPrefix("/widget_frame/")
            || lower == "/imp-frame.html"
            || lower == "/frame"
            || lower.hasPrefix("/frame/")
            || lower == "/api/frame"
            || lower.hasPrefix("/api/frame/")
    }

    /// Validates an outbound URL for `openExternal` (`http:` / `https:` only,
    /// rejecting `javascript:`, `file:`, `data:`, `impromptu:`, and embedded credentials).
    public static func validateExternalURL(_ raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 8_192 else { return nil }
        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                return nil
            }
        }
        guard let components = URLComponents(string: trimmed),
              let scheme = components.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              components.user == nil,
              components.password == nil,
              !authorityContainsAtSign(trimmed),
              let host = components.host,
              !host.isEmpty else {
            return nil
        }
        if let port = components.port, !(1...65535).contains(port) {
            return nil
        }
        return components.url
    }

    private static func parseIPv4(_ host: String) -> (UInt8, UInt8, UInt8, UInt8)? {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return nil }
        var nums: [UInt8] = []
        nums.reserveCapacity(4)
        for part in parts {
            let bytes = part.utf8
            guard (1...3).contains(bytes.count),
                  bytes.allSatisfy({ (0x30...0x39).contains($0) }),
                  !(bytes.count > 1 && bytes.first == 0x30),
                  let n = UInt8(part) else {
                return nil
            }
            nums.append(n)
        }
        return (nums[0], nums[1], nums[2], nums[3])
    }

    private static func classifyIPv4(_ v4: (UInt8, UInt8, UInt8, UInt8)) -> HostKind {
        let (a, b, _, _) = v4
        if a == 127 { return .loopback }
        if a == 100 && (64...127).contains(b) { return .tailscaleCGNAT }
        if a == 10
            || (a == 172 && (16...31).contains(b))
            || (a == 192 && b == 168)
            || (a == 169 && b == 254) {
            return .lan
        }
        return .publicHost
    }

    private static func parseIPv6GroupList(_ part: String, allowTrailingIPv4: Bool) -> [UInt16]? {
        if part.isEmpty { return [] }
        let tokens = part.split(separator: ":", omittingEmptySubsequences: false)
        var out: [UInt16] = []
        for (index, token) in tokens.enumerated() {
            if token.contains(".") {
                guard allowTrailingIPv4,
                      index == tokens.count - 1,
                      let v4 = parseIPv4(String(token)) else {
                    return nil
                }
                out.append((UInt16(v4.0) << 8) | UInt16(v4.1))
                out.append((UInt16(v4.2) << 8) | UInt16(v4.3))
                continue
            }
            let bytes = token.utf8
            guard (1...4).contains(bytes.count),
                  bytes.allSatisfy({ (0x30...0x39).contains($0) || (0x61...0x66).contains($0) }),
                  let value = UInt16(token, radix: 16) else {
                return nil
            }
            out.append(value)
        }
        return out
    }

    private static func parseIPv6(_ raw: String) -> [UInt16]? {
        let lower = raw.lowercased()
        guard !lower.isEmpty,
              lower.contains(":"),
              !lower.contains("%"),
              !lower.contains("["),
              !lower.contains("]") else {
            return nil
        }
        let halves = lower.components(separatedBy: "::")
        guard halves.count <= 2 else { return nil }
        if halves.count == 1 {
            guard let groups = parseIPv6GroupList(halves[0], allowTrailingIPv4: true),
                  groups.count == 8 else {
                return nil
            }
            return groups
        }
        guard let left = parseIPv6GroupList(halves[0], allowTrailingIPv4: false),
              let right = parseIPv6GroupList(halves[1], allowTrailingIPv4: true),
              left.count + right.count < 8 else {
            return nil
        }
        return left + Array(repeating: 0, count: 8 - left.count - right.count) + right
    }

    private static func classifyIPv6(_ g: [UInt16]) -> HostKind {
        if g[0] == 0 && g[1] == 0 && g[2] == 0 && g[3] == 0 && g[4] == 0 {
            if g[5] == 0 && g[6] == 0 && g[7] == 1 { return .loopback }
            if g[5] == 0xFFFF {
                return classifyIPv4((
                    UInt8((g[6] >> 8) & 0xFF),
                    UInt8(g[6] & 0xFF),
                    UInt8((g[7] >> 8) & 0xFF),
                    UInt8(g[7] & 0xFF)
                ))
            }
            return .publicHost
        }
        if g[0] == 0xFD7A && g[1] == 0x115C && g[2] == 0xA1E0 {
            return .tailscaleCGNAT
        }
        if (g[0] & 0xFE00) == 0xFC00 || (g[0] & 0xFFC0) == 0xFE80 {
            return .lan
        }
        return .publicHost
    }

    private static func extractAuthorityHost(_ rawAuthority: String) -> String? {
        if rawAuthority.hasPrefix("[") {
            guard let close = rawAuthority.firstIndex(of: "]") else {
                return nil
            }
            let hostEnd = rawAuthority.index(after: close)
            let rest = rawAuthority[hostEnd...]
            if !rest.isEmpty {
                guard rest.hasPrefix(":"),
                      rest.dropFirst().utf8.allSatisfy({ (0x30...0x39).contains($0) }) else {
                    return nil
                }
            }
            return String(rawAuthority[..<hostEnd])
        }
        if let colon = rawAuthority.firstIndex(of: ":") {
            let port = rawAuthority[rawAuthority.index(after: colon)...]
            guard port.utf8.allSatisfy({ (0x30...0x39).contains($0) }) else {
                return nil
            }
            return String(rawAuthority[..<colon])
        }
        return rawAuthority
    }

    private static func isValidServerHost(_ rawHost: String) -> Bool {
        // Require printable ASCII without '%' before lowercasing so non-ASCII case folds
        // (such as U+212A -> 'k') and percent-encoded hosts are rejected fail-closed.
        let rawBytes = rawHost.utf8
        guard !rawBytes.isEmpty,
              rawBytes.allSatisfy({ (0x21...0x7E).contains($0) && $0 != 0x25 }) else {
            return false
        }
        let host = rawHost.lowercased()
        if host.contains("[") || host.contains("]") {
            guard host.hasPrefix("["), host.hasSuffix("]"), host.count > 2 else {
                return false
            }
            return parseIPv6(String(host.dropFirst().dropLast())) != nil
        }
        if host.contains(":") {
            return parseIPv6(host) != nil
        }
        if parseIPv4(host) != nil {
            return true
        }
        let dns = host.hasSuffix(".") ? String(host.dropLast()) : host
        guard (1...253).contains(dns.utf8.count) else {
            return false
        }
        let labels = dns.split(separator: ".", omittingEmptySubsequences: false)
        for label in labels {
            let bytes = label.utf8
            guard (1...63).contains(bytes.count),
                  bytes.first != 0x2D,
                  bytes.last != 0x2D,
                  bytes.allSatisfy({
                      (0x61...0x7A).contains($0)
                          || (0x30...0x39).contains($0)
                          || $0 == 0x2D
                  }) else {
                return false
            }
        }
        guard let last = labels.last else {
            return false
        }
        let lastBytes = last.utf8
        if lastBytes.allSatisfy({ (0x30...0x39).contains($0) }) {
            return false
        }
        // Reject WHATWG hex IPv4 final labels (e.g. 0x7f000001, 0x64400001, 127.0.0.0x1)
        // so Swift and WHATWG URL parsers cannot diverge on numeric IPv4 hosts.
        if last.hasPrefix("0x"),
           lastBytes.dropFirst(2).allSatisfy({
               (0x30...0x39).contains($0) || (0x61...0x66).contains($0)
           }) {
            return false
        }
        return true
    }

    private static func hasValidSubdomainSuffix(_ host: String, suffix: String) -> Bool {
        guard host.hasSuffix(suffix), host.count > suffix.count else { return false }
        let prefix = host.dropLast(suffix.count)
        return prefix.split(separator: ".", omittingEmptySubsequences: false).allSatisfy { !$0.isEmpty }
    }

    private static func classifyHost(_ rawHost: String) -> HostKind {
        let h = rawHost.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !h.isEmpty else { return .publicHost }
        if h.hasPrefix("[") || h.hasSuffix("]") {
            guard h.hasPrefix("["), h.hasSuffix("]"), h.count >= 2,
                  let v6 = parseIPv6(String(h.dropFirst().dropLast())) else {
                return .publicHost
            }
            return classifyIPv6(v6)
        }
        if h.contains(":") {
            guard let v6 = parseIPv6(h) else { return .publicHost }
            return classifyIPv6(v6)
        }
        let dns = h.hasSuffix(".") ? String(h.dropLast()) : h
        guard !dns.isEmpty,
              !dns.hasPrefix("."),
              !dns.hasSuffix("."),
              !dns.contains("..") else {
            return .publicHost
        }
        if let v4 = parseIPv4(dns) {
            return classifyIPv4(v4)
        }
        if dns == "localhost" || hasValidSubdomainSuffix(dns, suffix: ".localhost") {
            return .loopback
        }
        if tailscaleDNSSuffixes.contains(where: { hasValidSubdomainSuffix(dns, suffix: $0) }) {
            return .tailscaleDNS
        }
        if hasValidSubdomainSuffix(dns, suffix: ".local") || !dns.contains(".") {
            return .lan
        }
        return .publicHost
    }

    private static func containsEncodedTraversal(_ path: String) -> Bool {
        let lower = path.lowercased()
        return lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c")
    }

    private static func authorityContainsAtSign(_ raw: String) -> Bool {
        guard let range = raw.range(of: "://") else { return false }
        let rest = raw[range.upperBound...]
        let end = rest.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? rest.endIndex
        return rest[..<end].contains("@")
    }

    private static func extractExplicitScheme(from value: String) -> String? {
        if value.hasPrefix("[") {
            return nil
        }
        guard let colon = value.firstIndex(of: ":") else {
            return nil
        }
        let prefix = String(value[..<colon])
        guard let first = prefix.utf8.first,
              (0x41...0x5A).contains(first) || (0x61...0x7A).contains(first) else {
            return nil
        }
        for byte in prefix.utf8.dropFirst() {
            let ok = (0x41...0x5A).contains(byte)
                || (0x61...0x7A).contains(byte)
                || (0x30...0x39).contains(byte)
                || byte == 0x2B || byte == 0x2D || byte == 0x2E
            if !ok { return nil }
        }
        let tail = value[value.index(after: colon)...]
        if tail.hasPrefix("//") {
            return prefix
        }
        // Distinguish `host:7700/path` (no scheme) from `javascript:alert(1)` / `data:text/html`.
        let portEnd = tail.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? tail.endIndex
        let portSlice = tail[..<portEnd]
        if !portSlice.isEmpty,
           portSlice.count <= 5,
           portSlice.utf8.allSatisfy({ (0x30...0x39).contains($0) }) {
            return nil
        }
        return prefix
    }
}

/// Validated deep-link route (`{ store?, view, channel?, thread? }`).
public struct InstanceRoute: Equatable, Sendable {
    public let store: String?
    public let view: String
    public let channel: String?
    public let thread: String?

    public init(
        view: String,
        channel: String? = nil,
        thread: String? = nil,
        store: String? = nil
    ) throws {
        let cleanView = view.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Identifiers.isValidRouteToken(cleanView) else {
            throw URLValidationError.invalidRouteToken("view")
        }
        var cleanStore: String?
        if let store {
            let trimmed = store.trimmingCharacters(in: .whitespacesAndNewlines)
            guard Identifiers.isValidSpaceId(trimmed) else {
                throw URLValidationError.invalidRouteToken("store")
            }
            cleanStore = trimmed
        }
        var cleanChannel: String?
        if let channel {
            let trimmed = channel.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                guard Identifiers.isValidRouteToken(trimmed) else {
                    throw URLValidationError.invalidRouteToken("channel")
                }
                cleanChannel = trimmed
            }
        }
        var cleanThread: String?
        if let thread {
            let trimmed = thread.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                guard Identifiers.isValidRouteToken(trimmed) else {
                    throw URLValidationError.invalidRouteToken("thread")
                }
                cleanThread = trimmed
            }
        }
        self.store = cleanStore
        self.view = cleanView
        self.channel = cleanChannel
        self.thread = cleanThread
    }

    public func toJSONValue() -> JSONValue {
        var dict: [String: JSONValue] = ["view": .string(view)]
        if let store { dict["store"] = .string(store) }
        if let channel { dict["channel"] = .string(channel) }
        if let thread { dict["thread"] = .string(thread) }
        return .object(dict)
    }

    public static func fromJSONValue(_ value: JSONValue) throws -> InstanceRoute {
        guard let dict = value.objectValue,
              let view = dict["view"]?.stringValue else {
            throw URLValidationError.invalidRouteToken("view")
        }
        let store: String?
        if let raw = dict["store"], !raw.isNull {
            guard let str = raw.stringValue else {
                throw URLValidationError.invalidRouteToken("store")
            }
            store = str
        } else {
            store = nil
        }
        let channel: String?
        if let raw = dict["channel"], !raw.isNull {
            guard let str = raw.stringValue else {
                throw URLValidationError.invalidRouteToken("channel")
            }
            channel = str
        } else {
            channel = nil
        }
        let thread: String?
        if let raw = dict["thread"], !raw.isNull {
            guard let str = raw.stringValue else {
                throw URLValidationError.invalidRouteToken("thread")
            }
            thread = str
        } else {
            thread = nil
        }
        return try InstanceRoute(view: view, channel: channel, thread: thread, store: store)
    }
}

/// Parsed `impromptu://` custom-scheme URI or unified `https://.../pair#code=...` pairing link.
public enum ImpromptuURI: Equatable, Sendable {
    case pair(rawURI: String, serverURL: NormalizedServerURL, code: String, instanceId: String?)
    case open(instanceId: String, route: InstanceRoute)
    case authCallback(code: String?, state: String?, error: String?)

    private static let forbiddenFragmentCodeBytes = Set("&#?=%+".utf8)
    private static let allowedWebFragmentKeys: Set<String> = ["code", "store", "iid", "v"]
    private static let allowedNativeFragmentKeys: Set<String> = ["code", "store", "url", "iid", "v"]

    private static func parseFragmentParams(
        _ rawFragment: String,
        allowedKeys: Set<String>
    ) throws -> [String: String] {
        guard !rawFragment.isEmpty, !rawFragment.contains("#") else {
            throw URLValidationError.invalidPairingCode
        }
        var params: [String: String] = [:]
        for part in rawFragment.split(separator: "&", omittingEmptySubsequences: false) {
            guard !part.isEmpty, let eq = part.firstIndex(of: "=") else {
                throw URLValidationError.invalidPairingCode
            }
            let key = String(part[..<eq])
            let rawValue = String(part[part.index(after: eq)...])
            guard allowedKeys.contains(key), params[key] == nil, !rawValue.isEmpty else {
                throw URLValidationError.invalidPairingCode
            }
            params[key] = rawValue
        }
        return params
    }

    private static func parseFragmentPairingCode(_ rawCode: String) throws -> String {
        guard !rawCode.isEmpty,
              !rawCode.utf8.contains(where: { forbiddenFragmentCodeBytes.contains($0) }),
              let code = Identifiers.normalizePairingCode(rawCode) else {
            throw URLValidationError.invalidPairingCode
        }
        return code
    }

    private static func decodeFragmentComponent(_ rawValue: String) throws -> String {
        guard !rawValue.contains("+"),
              let decoded = rawValue.removingPercentEncoding,
              !decoded.isEmpty else {
            throw URLValidationError.invalidURL
        }
        for scalar in decoded.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                throw URLValidationError.containsControlOrWhitespace
            }
        }
        return decoded
    }

    private static func parseStoreTarget(
        _ rawStore: String,
        relativeTo baseURL: NormalizedServerURL?
    ) throws -> NormalizedServerURL {
        let decoded = try decodeFragmentComponent(rawStore)
        if decoded.hasPrefix("/") {
            guard let baseURL else {
                throw URLValidationError.invalidURL
            }
            var clean = decoded
            while clean.count > 1 && clean.hasSuffix("/") {
                clean.removeLast()
            }
            let prefix = baseURL.basePath.isEmpty ? "/stores/" : "\(baseURL.basePath)/stores/"
            let storeId: String
            if clean.hasPrefix("/stores/") {
                storeId = String(clean.dropFirst("/stores/".count))
            } else if !baseURL.basePath.isEmpty && clean.hasPrefix(prefix) {
                storeId = String(clean.dropFirst(prefix.count))
            } else {
                throw URLValidationError.invalidURL
            }
            guard StoreConnectionPool.isValidStoreId(storeId) else {
                throw URLValidationError.invalidURL
            }
            let resolvedPath = baseURL.basePath.isEmpty ? "/stores/\(storeId)" : "\(baseURL.basePath)/stores/\(storeId)"
            return try NormalizedServerURL.parse(
                "\(baseURL.origin.serialized)\(resolvedPath)",
                requireExplicitScheme: true
            )
        }
        return try NormalizedServerURL.parse(decoded, requireExplicitScheme: true)
    }

    public static func parse(_ raw: String) throws -> ImpromptuURI {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 4_096 else {
            throw URLValidationError.invalidURL
        }
        for scalar in trimmed.unicodeScalars {
            if scalar.value <= 0x20 || scalar.value == 0x7F {
                throw URLValidationError.containsControlOrWhitespace
            }
        }
        let lowerPrefix = trimmed.prefix(8).lowercased()
        if lowerPrefix.hasPrefix("https://") || lowerPrefix.hasPrefix("http://") {
            return try parseWebPairingURI(trimmed)
        }
        guard let components = URLComponents(string: trimmed),
              let scheme = components.scheme?.lowercased() else {
            throw URLValidationError.invalidURL
        }
        guard scheme == ImpromptuConstants.urlScheme else {
            throw URLValidationError.unsupportedScheme(scheme)
        }
        if components.user != nil || components.password != nil || components.port != nil {
            throw URLValidationError.userInfoForbidden
        }
        let action = (components.host ?? "").lowercased()
        let path = components.path
        let items = components.queryItems ?? []
        var params: [String: String] = [:]
        for item in items {
            // Reject duplicate conflicting keys by failing closed.
            if params[item.name] != nil {
                throw URLValidationError.invalidURL
            }
            params[item.name] = item.value ?? ""
        }

        switch action {
        case "pair":
            guard path.isEmpty || path == "/" else {
                throw URLValidationError.unsupportedURIAction("pair\(path)")
            }
            if let rawFragment = components.percentEncodedFragment {
                guard components.percentEncodedQuery == nil else {
                    throw URLValidationError.queryOrFragmentForbidden
                }
                let frag = try parseFragmentParams(rawFragment, allowedKeys: allowedNativeFragmentKeys)
                if let version = frag["v"], version != "1" {
                    throw URLValidationError.unsupportedURIVersion
                }
                if frag["store"] != nil && frag["url"] != nil {
                    throw URLValidationError.invalidURL
                }
                guard let rawStore = frag["store"] ?? frag["url"] else {
                    throw URLValidationError.missingQueryParameter("store")
                }
                let serverURL = try parseStoreTarget(rawStore, relativeTo: nil)
                guard let rawCode = frag["code"] else {
                    throw URLValidationError.invalidPairingCode
                }
                let code = try parseFragmentPairingCode(rawCode)
                var instanceId: String?
                if let rawIid = frag["iid"] {
                    let iid = try decodeFragmentComponent(rawIid)
                    guard Identifiers.isValidInstanceId(iid) else {
                        throw URLValidationError.invalidInstanceId
                    }
                    instanceId = iid
                }
                return .pair(rawURI: trimmed, serverURL: serverURL, code: code, instanceId: instanceId)
            }
            guard params["v"] == "1" else {
                throw URLValidationError.unsupportedURIVersion
            }
            guard let rawURL = params["url"], !rawURL.isEmpty else {
                throw URLValidationError.missingQueryParameter("url")
            }
            let serverURL = try NormalizedServerURL.parse(rawURL, requireExplicitScheme: true)
            guard let code = params["code"], Identifiers.isValidPairingCodeInput(code) else {
                throw URLValidationError.invalidPairingCode
            }
            var instanceId: String?
            if let iid = params["iid"], !iid.isEmpty {
                guard Identifiers.isValidInstanceId(iid) else {
                    throw URLValidationError.invalidInstanceId
                }
                instanceId = iid
            }
            return .pair(rawURI: trimmed, serverURL: serverURL, code: code, instanceId: instanceId)

        case "open":
            guard path.isEmpty || path == "/" else {
                throw URLValidationError.unsupportedURIAction("open\(path)")
            }
            guard let instanceId = params["instance"], !instanceId.isEmpty else {
                throw URLValidationError.missingQueryParameter("instance")
            }
            guard Identifiers.isValidInstanceId(instanceId) else {
                throw URLValidationError.invalidInstanceId
            }
            let rawView = params["view"].flatMap { $0.isEmpty ? nil : $0 } ?? "chat"
            let rawStore = params["store"].flatMap { $0.isEmpty ? nil : $0 }
            let route = try InstanceRoute(
                view: rawView,
                channel: params["channel"],
                thread: params["thread"],
                store: rawStore
            )
            return .open(instanceId: instanceId, route: route)

        case "auth":
            guard path == "/callback" else {
                throw URLValidationError.unsupportedURIAction("auth\(path)")
            }
            let code = params["code"].flatMap { $0.isEmpty ? nil : $0 }
            let state = params["state"].flatMap { $0.isEmpty ? nil : $0 }
            let error = params["error"].flatMap { $0.isEmpty ? nil : $0 }
            return .authCallback(code: code, state: state, error: error)

        default:
            throw URLValidationError.unsupportedURIAction(action)
        }
    }

    private static func parseWebPairingURI(_ trimmed: String) throws -> ImpromptuURI {
        if trimmed.contains("\\") {
            throw URLValidationError.pathTraversalForbidden
        }
        guard let schemeRange = trimmed.range(of: "://") else {
            throw URLValidationError.invalidURL
        }
        let scheme = String(trimmed[..<schemeRange.lowerBound]).lowercased()
        let afterScheme = trimmed[schemeRange.upperBound...]
        let authEnd = afterScheme.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? afterScheme.endIndex
        let rawAuthority = String(afterScheme[..<authEnd])
        let rawRest = String(afterScheme[authEnd...])

        guard !rawAuthority.isEmpty else {
            throw URLValidationError.missingHost
        }
        if rawAuthority.contains("@") {
            throw URLValidationError.userInfoForbidden
        }

        let beforeHash: String
        let rawFragment: String?
        if let hashIdx = rawRest.firstIndex(of: "#") {
            beforeHash = String(rawRest[..<hashIdx])
            rawFragment = String(rawRest[rawRest.index(after: hashIdx)...])
        } else {
            beforeHash = rawRest
            rawFragment = nil
        }

        if let queryIdx = beforeHash.firstIndex(of: "?") {
            return try parseCloudBootstrapPairingURI(
                trimmed: trimmed,
                scheme: scheme,
                rawAuthority: rawAuthority,
                rawPath: String(beforeHash[..<queryIdx]),
                rawQuery: String(beforeHash[beforeHash.index(after: queryIdx)...]),
                rawFragment: rawFragment
            )
        }

        let cleanPath = (beforeHash.count > 1 && beforeHash.hasSuffix("/"))
            ? String(beforeHash.dropLast())
            : beforeHash
        guard !cleanPath.isEmpty, !cleanPath.hasSuffix("/") else {
            throw URLValidationError.invalidBasePath
        }
        let validatedPath = try NormalizedServerURL.normalizeBasePath(cleanPath)
        guard validatedPath == "/pair" || validatedPath.hasSuffix("/pair") else {
            throw URLValidationError.invalidURL
        }
        let basePath = validatedPath == "/pair" ? "" : String(validatedPath.dropLast("/pair".count))

        let serverURL = try NormalizedServerURL.parse(
            "\(scheme)://\(rawAuthority)\(basePath)",
            requireExplicitScheme: true
        )
        if !serverURL.isHTTPS && !serverURL.isLoopbackHost {
            throw URLValidationError.cleartextForbidden(
                isTailscale: serverURL.isTailscaleCGNAT || serverURL.isTailscaleDNS
            )
        }

        guard let rawFragment else {
            throw URLValidationError.invalidPairingCode
        }
        let frag = try parseFragmentParams(rawFragment, allowedKeys: allowedWebFragmentKeys)
        if let version = frag["v"], version != "1" {
            throw URLValidationError.unsupportedURIVersion
        }
        guard let rawCode = frag["code"] else {
            throw URLValidationError.invalidPairingCode
        }
        let code = try parseFragmentPairingCode(rawCode)
        let targetURL: NormalizedServerURL
        if let rawStore = frag["store"] {
            targetURL = try parseStoreTarget(rawStore, relativeTo: serverURL)
            if !targetURL.isHTTPS && !targetURL.isLoopbackHost {
                throw URLValidationError.cleartextForbidden(
                    isTailscale: targetURL.isTailscaleCGNAT || targetURL.isTailscaleDNS
                )
            }
        } else {
            targetURL = serverURL
        }
        var instanceId: String?
        if let rawIid = frag["iid"] {
            let iid = try decodeFragmentComponent(rawIid)
            guard Identifiers.isValidInstanceId(iid) else {
                throw URLValidationError.invalidInstanceId
            }
            instanceId = iid
        }
        return .pair(rawURI: trimmed, serverURL: targetURL, code: code, instanceId: instanceId)
    }

    /// Parses a strict Cloud Mode B `https://<host>[<base_path>]/?pair=<token>` pairing link
    /// (single `pair` query parameter, no fragment, non-`/pair` path, HTTPS only).
    /// All other `http(s)://` pairing URLs containing `?` (including `/pair?code=...`) fail closed.
    private static func parseCloudBootstrapPairingURI(
        trimmed: String,
        scheme: String,
        rawAuthority: String,
        rawPath: String,
        rawQuery: String,
        rawFragment: String?
    ) throws -> ImpromptuURI {
        guard rawFragment == nil,
              rawQuery.hasPrefix("pair="),
              !rawQuery.contains("&") else {
            throw URLValidationError.queryOrFragmentForbidden
        }
        let cleanPath: String
        if rawPath.isEmpty || rawPath == "/" {
            cleanPath = ""
        } else if rawPath.hasSuffix("/") {
            cleanPath = String(rawPath.dropLast())
            guard !cleanPath.hasSuffix("/") else {
                throw URLValidationError.invalidBasePath
            }
        } else {
            cleanPath = rawPath
        }
        let basePath = cleanPath.isEmpty ? "" : try NormalizedServerURL.normalizeBasePath(cleanPath)
        if basePath == "/pair" || basePath.hasSuffix("/pair") {
            throw URLValidationError.queryOrFragmentForbidden
        }
        let serverURL = try NormalizedServerURL.parse(
            "\(scheme)://\(rawAuthority)\(basePath)",
            requireExplicitScheme: true
        )
        guard serverURL.isHTTPS else {
            throw URLValidationError.cleartextForbidden(
                isTailscale: serverURL.isTailscaleCGNAT || serverURL.isTailscaleDNS
            )
        }
        let rawToken = String(rawQuery.dropFirst("pair=".count))
        guard Identifiers.isValidQRSecret(rawToken) else {
            throw URLValidationError.invalidPairingCode
        }
        return .pair(rawURI: trimmed, serverURL: serverURL, code: rawToken, instanceId: nil)
    }

    /// Returns `true` when `rawQueryOrFragment` carries a `pair=<value>` parameter whose value
    /// is at least 16 bytes (avoiding false positives on unrelated links like `?pair=2`).
    private static func containsPairingTokenParam(_ rawQueryOrFragment: String?) -> Bool {
        guard let raw = rawQueryOrFragment, !raw.isEmpty else { return false }
        for part in raw.split(separator: "&", omittingEmptySubsequences: false) {
            guard let eq = part.firstIndex(of: "=") else { continue }
            let key = part[..<eq]
            guard key == "pair" else { continue }
            let value = part[part.index(after: eq)...]
            if value.utf8.count >= 16 {
                return true
            }
        }
        return false
    }

    /// Classifies an outbound `http(s)://` URL so single-use Cloud Mode B `/?pair=<token>` links
    /// are never auto-redeemed inside an isolated `SFSafariViewController` cookie jar.
    public static func classifyExternalURL(_ url: URL) -> ExternalURLDisposition? {
        guard let safe = NormalizedServerURL.validateExternalURL(url.absoluteString),
              let components = URLComponents(url: safe, resolvingAgainstBaseURL: false) else {
            return nil
        }
        let isHTTPS = components.scheme?.lowercased() == "https"
        let hasPairQuery = containsPairingTokenParam(components.percentEncodedQuery)
        let hasPairFragment = containsPairingTokenParam(components.percentEncodedFragment)
        if isHTTPS && hasPairQuery {
            if case let .pair(rawURI, _, _, _) = try? ImpromptuURI.parse(safe.absoluteString) {
                return .routeToZoneAPairing(rawURI: rawURI)
            }
            return .openInSystemBrowser(safe)
        }
        if isHTTPS && hasPairFragment {
            return .openInSystemBrowser(safe)
        }
        return .openInSafariViewController(safe)
    }
}

/// Host routing decision for a validated outbound `http(s)://` URL.
public enum ExternalURLDisposition: Equatable, Sendable {
    /// Open in an in-app `SFSafariViewController`.
    case openInSafariViewController(URL)
    /// Hand a strict Cloud Mode B `https://<host>[<base_path>]/?pair=<token>` link to Zone A
    /// for mandatory exact-origin confirmation without burning it in `SFSafariViewController`.
    case routeToZoneAPairing(rawURI: String)
    /// Open an HTTPS URL carrying a non-canonical `pair=` token (e.g. extra query params or
    /// `#pair=`) in the user's default browser rather than an isolated `SFSafariViewController`.
    case openInSystemBrowser(URL)
}

#if DEBUG
/// Debug-only launch override (`--live-url <url>` or `IMP_DEV_LIVE_URL`) pointing the native iOS
/// shell straight at a live Impromptu host for rapid UI iteration.
///
/// Strictly excluded from Release and TestFlight builds. Reuses
/// `NormalizedServerURL.parse(_:requireExplicitScheme:)` so only explicit `http://` (loopback/LAN,
/// matching ATS `NSAllowsLocalNetworking`) and `https://` base URLs without credentials, query,
/// fragment, or path traversal are accepted.
public enum DebugLiveHostConfig {
    public static let environmentKey = "IMP_DEV_LIVE_URL"
    public static let launchArgumentFlag = "--live-url"

    /// Resolves and validates a live-host override from process arguments (preferred) or
    /// environment variables. When `--live-url` is explicitly supplied, a missing or invalid value
    /// returns `nil` instead of silently falling back to `IMP_DEV_LIVE_URL`.
    public static func resolve(
        environment: [String: String] = ProcessInfo.processInfo.environment,
        arguments: [String] = ProcessInfo.processInfo.arguments
    ) -> NormalizedServerURL? {
        var explicitArgValue: String?
        var sawExplicitFlag = false
        let args = Array(arguments.dropFirst())
        var idx = 0
        while idx < args.count {
            let arg = args[idx]
            if arg == launchArgumentFlag {
                sawExplicitFlag = true
                if idx + 1 < args.count {
                    explicitArgValue = args[idx + 1]
                    idx += 2
                } else {
                    explicitArgValue = nil
                    idx += 1
                }
            } else if arg.hasPrefix(launchArgumentFlag + "=") {
                sawExplicitFlag = true
                explicitArgValue = String(arg.dropFirst(launchArgumentFlag.count + 1))
                idx += 1
            } else {
                idx += 1
            }
        }

        let raw: String?
        if sawExplicitFlag {
            raw = explicitArgValue
        } else {
            raw = environment[environmentKey]
        }
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty,
              trimmed.utf8.count <= 2_048 else {
            return nil
        }
        return try? NormalizedServerURL.parse(trimmed, requireExplicitScheme: true)
    }

    /// Canonical root `URL` (`<origin><basePath>/`) loaded into the Debug live-host `WKWebView`.
    public static func entryURL(for serverURL: NormalizedServerURL) -> URL? {
        URL(string: serverURL.baseURLString + "/")
    }
}
#endif
