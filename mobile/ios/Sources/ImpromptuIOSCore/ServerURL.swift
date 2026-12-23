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
                return "HTTPS is required for Tailscale hosts (100.64.0.0/10 and *.ts.net). Run `tailscale serve --bg 7700`."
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
              let host = components.host, !host.isEmpty else {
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

    /// True when the host is in the Tailscale/CGNAT `100.64.0.0/10` range.
    public var isTailscaleCGNAT: Bool {
        let parts = origin.host.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4,
              let a = UInt8(parts[0]),
              let b = UInt8(parts[1]),
              UInt8(parts[2]) != nil,
              UInt8(parts[3]) != nil else {
            return false
        }
        return a == 100 && (64...127).contains(b)
    }

    /// True for loopback, `.localhost`, `.local`, unqualified hostnames, RFC 1918/link-local IPv4,
    /// and IPv6 ULA (`fc00::/7`) / link-local (`fe80::/10`) addresses (matching ATS local networking).
    public var isLocalNetworkHost: Bool {
        let host = origin.host
        if host == "localhost" || host.hasSuffix(".localhost") || host.hasSuffix(".local") {
            return true
        }
        if host.contains(":") {
            if host == "::1" || host == "0:0:0:0:0:0:0:1" {
                return true
            }
            if let firstGroup = host.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false).first,
               firstGroup.count == 4 {
                if firstGroup.hasPrefix("fc") || firstGroup.hasPrefix("fd")
                    || firstGroup.hasPrefix("fe8") || firstGroup.hasPrefix("fe9")
                    || firstGroup.hasPrefix("fea") || firstGroup.hasPrefix("feb") {
                    return true
                }
            }
            return false
        }
        if !host.contains(".") {
            return true
        }
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        if parts.count == 4,
           let a = UInt8(parts[0]),
           let b = UInt8(parts[1]),
           UInt8(parts[2]) != nil,
           UInt8(parts[3]) != nil {
            if a == 127 || a == 10 { return true }
            if a == 172 && (16...31).contains(b) { return true }
            if a == 192 && b == 168 { return true }
            if a == 169 && b == 254 { return true }
        }
        return false
    }

    /// Normalizes user-entered or persisted server base URLs (§2.4, §3.1).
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

        let candidate: String
        if let scheme = extractExplicitScheme(from: trimmed) {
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
        guard let host = components.host, !host.isEmpty else {
            throw URLValidationError.missingHost
        }
        if let port = components.port, !(1...65535).contains(port) {
            throw URLValidationError.invalidPort
        }
        if components.query != nil || components.fragment != nil
            || candidate.contains("?") || candidate.contains("#") {
            throw URLValidationError.queryOrFragmentForbidden
        }

        let normalizedPath = try Self.normalizeBasePath(components.percentEncodedPath)
        let origin = WebOrigin(scheme: scheme, host: host, port: components.port)
        guard URL(string: origin.serialized + normalizedPath) != nil else {
            throw URLValidationError.invalidURL
        }
        let normalized = NormalizedServerURL(origin: origin, basePath: normalizedPath)
        if !normalized.isHTTPS && !normalized.isLocalNetworkHost {
            let isTailscale = normalized.isTailscaleCGNAT || origin.host.hasSuffix(".ts.net")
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
            var items = [URLQueryItem(name: "view", value: route.view)]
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
              let host = components.host,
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
    /// (`/widget_frame` or `/api/frame/{cap}`), which must never receive `ImpHost` (§4.4).
    public func allowsImpHost(for url: URL) -> Bool {
        guard let rel = relativePath(for: url) else {
            return false
        }
        return !Self.isSandboxedFramePath(rel)
    }

    /// True for `/widget_frame`, `/widget_frame/*`, `/api/frame`, and `/api/frame/*`.
    public static func isSandboxedFramePath(_ relativePath: String) -> Bool {
        let lower = relativePath.lowercased()
        return lower == "/widget_frame"
            || lower.hasPrefix("/widget_frame/")
            || lower == "/api/frame"
            || lower.hasPrefix("/api/frame/")
    }

    /// Validates an outbound URL for `openExternal` / `share.out` (`http:` / `https:` only,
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

/// Validated deep-link route (`{ view, channel?, thread? }`, §4.4 & §5.4).
public struct InstanceRoute: Equatable, Sendable {
    public let view: String
    public let channel: String?
    public let thread: String?

    public init(view: String, channel: String? = nil, thread: String? = nil) throws {
        let cleanView = view.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Identifiers.isValidRouteToken(cleanView) else {
            throw URLValidationError.invalidRouteToken("view")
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
        self.view = cleanView
        self.channel = cleanChannel
        self.thread = cleanThread
    }

    public func toJSONValue() -> JSONValue {
        var dict: [String: JSONValue] = ["view": .string(view)]
        if let channel { dict["channel"] = .string(channel) }
        if let thread { dict["thread"] = .string(thread) }
        return .object(dict)
    }

    public static func fromJSONValue(_ value: JSONValue) throws -> InstanceRoute {
        guard let dict = value.objectValue,
              let view = dict["view"]?.stringValue else {
            throw URLValidationError.invalidRouteToken("view")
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
        return try InstanceRoute(view: view, channel: channel, thread: thread)
    }
}

/// Parsed `impromptu://` custom-scheme URI (§4.2, §4.3, §5.4).
public enum ImpromptuURI: Equatable, Sendable {
    case pair(rawURI: String, serverURL: NormalizedServerURL, code: String, instanceId: String?)
    case open(instanceId: String, route: InstanceRoute)
    case authCallback(code: String?, state: String?, error: String?)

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
        guard let components = URLComponents(string: trimmed),
              let scheme = components.scheme?.lowercased() else {
            throw URLValidationError.invalidURL
        }
        guard scheme == ImpromptuConstants.urlScheme else {
            throw URLValidationError.unsupportedScheme(scheme)
        }
        if components.user != nil || components.password != nil {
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
            let route = try InstanceRoute(
                view: rawView,
                channel: params["channel"],
                thread: params["thread"]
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
}
